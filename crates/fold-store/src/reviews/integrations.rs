use std::collections::HashMap;

use fold_core::merge::ConflictReport;
use fold_core::reviews::{HumanReviewMark, ReviewFact, VersionReviews, kept_human_approval};
use fold_core::revision::StoredRevision;
use fold_core::{
    ChangesetId, IntegrationId, ProposalId, ReviewBatchId, TaskId, TaskStatus, Timestamp,
    WorkspaceId,
};
use sqlx::{SqliteConnection, SqliteExecutor};

use super::{
    ProposalRow, ReviewTarget, get_proposal, review_facts, review_facts_of, review_target,
};
use crate::error::StoreError;
use crate::store::WriteTx;
use crate::tasks;
use crate::workspaces::{RevisionRow, insert_revision, live_task_workspace};

/// What the integration gates of a proposal read, and the task workspace an integration archives, as one connection sees them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationFacts {
    pub proposal: ProposalRow,
    /// The current version.
    pub target: ReviewTarget,
    /// The reviews of the current version only.
    pub reviews: Vec<ReviewFact>,
    pub human_review: Option<HumanReviewMark>,
    /// A human approval of an earlier version stands on the current version for the human review gate only, by [`human_approval_kept`].
    pub human_approval_kept: bool,
    /// The task carries the label of the area Main.
    pub main_task: bool,
    pub prerequisites: Vec<(TaskId, TaskStatus)>,
    pub live_workspace: Option<WorkspaceId>,
}

/// The facts of `proposal`, or `None` when it does not exist. Run it in one read transaction, or on the writer's connection inside the write that acts on them.
pub async fn integration_facts(
    conn: &mut SqliteConnection,
    proposal: ProposalId,
) -> Result<Option<IntegrationFacts>, StoreError> {
    let Some(row) = get_proposal(&mut *conn, proposal).await? else {
        return Ok(None);
    };
    let target = review_target(&mut *conn, proposal)
        .await?
        .ok_or(StoreError::Corrupt("proposal_versions.version"))?;
    let reviews = review_facts(&mut *conn, proposal, target.version).await?;
    let human_review = tasks::fetch(conn, row.task)
        .await?
        .ok_or(StoreError::Corrupt("proposals.task_id"))?
        .human_review;
    let human_approval_kept =
        human_approval_kept(&mut *conn, proposal, human_review.as_ref()).await?;
    let main_task = tasks::labels_for_conn(&mut *conn, row.task)
        .await?
        .iter()
        .any(|label| label.name.is_main());
    let prerequisites = tasks::prerequisite_statuses(&mut *conn, row.task).await?;
    let live_workspace = live_task_workspace(&mut *conn, row.task)
        .await?
        .map(|live| live.id);
    Ok(Some(IntegrationFacts {
        proposal: row,
        target,
        reviews,
        human_review,
        human_approval_kept,
        main_task,
        prerequisites,
        live_workspace,
    }))
}

/// Whether a human approval of an earlier version of `proposal` stands on its current version because every version since only resolves an integration conflict, as `fold_core::reviews::kept_human_approval` decides from the stored `conflict_only` flags and the reviews of each version. Without `mark` it reads nothing, and when the current version is not conflict-only it reads only the flags. The reviews are read from the newest version that is not conflict-only onward: the rule starts again at such a version, so the versions before it cannot change the result.
pub async fn human_approval_kept(
    conn: &mut SqliteConnection,
    proposal: ProposalId,
    mark: Option<&HumanReviewMark>,
) -> Result<bool, StoreError> {
    if mark.is_none() {
        return Ok(false);
    }
    let number = proposal.to_db();
    let flags = sqlx::query!(
        r#"SELECT v.version AS "version!: i64", v.conflict_only AS "conflict_only!: bool"
           FROM proposal_versions v
           JOIN proposals p ON p.id = v.proposal_id
           WHERE p.number = ?1
           ORDER BY v.version"#,
        number
    )
    .fetch_all(&mut *conn)
    .await?;
    let flags = flags
        .into_iter()
        .map(|row| Ok((version_number(row.version)?, row.conflict_only)))
        .collect::<Result<Vec<_>, StoreError>>()?;
    let chain = conflict_chain(&flags);
    let mut read = Vec::with_capacity(chain.len());
    for (version, conflict_only) in chain {
        read.push((
            review_facts(&mut *conn, proposal, *version).await?,
            *conflict_only,
        ));
    }
    Ok(kept_from_chain(mark, &read))
}

/// [`human_approval_kept`] for each `(proposal, mark)` of `proposals`: whether a human approval of an earlier version stands on the current version. A proposal appears once in the answer even when the list names it twice, and a proposal that does not exist is `false`. Two queries read the versions' flags and the reviews of every proposal's chain at once, whatever the length of the list, as the JSON value they bind keeps it under SQLite's limit on bound parameters.
pub async fn human_approvals_kept(
    conn: &mut SqliteConnection,
    proposals: &[(ProposalId, &HumanReviewMark)],
) -> Result<HashMap<ProposalId, bool>, StoreError> {
    let mut kept: HashMap<ProposalId, bool> = proposals
        .iter()
        .map(|(proposal, _)| (*proposal, false))
        .collect();
    if proposals.is_empty() {
        return Ok(kept);
    }
    let numbers = serde_json::Value::from(
        proposals
            .iter()
            .map(|(proposal, _)| proposal.to_db())
            .collect::<Vec<_>>(),
    )
    .to_string();
    let rows = sqlx::query!(
        r#"SELECT p.number AS "proposal!: i64", v.version AS "version!: i64", v.conflict_only AS "conflict_only!: bool"
           FROM proposals p
           JOIN proposal_versions v ON v.proposal_id = p.id
           WHERE p.number IN (SELECT value FROM json_each(?1))
           ORDER BY p.number, v.version"#,
        numbers
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut flags: HashMap<ProposalId, Vec<(u32, bool)>> = HashMap::new();
    for row in rows {
        let proposal =
            ProposalId::try_from_db(row.proposal).ok_or(StoreError::Corrupt("proposals.number"))?;
        flags
            .entry(proposal)
            .or_default()
            .push((version_number(row.version)?, row.conflict_only));
    }
    let targets: Vec<(ProposalId, u32)> = flags
        .iter()
        .flat_map(|(proposal, flags)| {
            conflict_chain(flags)
                .iter()
                .map(move |(version, _)| (*proposal, *version))
        })
        .collect();
    let facts = review_facts_of(&mut *conn, &targets).await?;
    for (proposal, mark) in proposals {
        let Some(flags) = flags.get(proposal) else {
            continue;
        };
        let read: Vec<(Vec<ReviewFact>, bool)> = conflict_chain(flags)
            .iter()
            .map(|(version, conflict_only)| {
                (
                    facts
                        .get(&(*proposal, *version))
                        .cloned()
                        .unwrap_or_default(),
                    *conflict_only,
                )
            })
            .collect();
        kept.insert(*proposal, kept_from_chain(Some(mark), &read));
    }
    Ok(kept)
}

fn version_number(version: i64) -> Result<u32, StoreError> {
    u32::try_from(version).map_err(|_| StoreError::Corrupt("proposal_versions.version"))
}

/// The versions whose reviews decide the kept approval, oldest first: empty unless the current version is conflict-only, else from the newest version that is not conflict-only onward, since the rule starts again at such a version.
fn conflict_chain(flags: &[(u32, bool)]) -> &[(u32, bool)] {
    if !flags
        .last()
        .is_some_and(|(_, conflict_only)| *conflict_only)
    {
        return &[];
    }
    let start = flags
        .iter()
        .rposition(|(_, conflict_only)| !conflict_only)
        .unwrap_or(0);
    &flags[start..]
}

fn kept_from_chain(mark: Option<&HumanReviewMark>, chain: &[(Vec<ReviewFact>, bool)]) -> bool {
    let versions: Vec<VersionReviews<'_>> = chain
        .iter()
        .map(|(reviews, conflict_only)| VersionReviews {
            reviews,
            conflict_only: *conflict_only,
        })
        .collect();
    kept_human_approval(mark, &versions)
}

/// What an integration brings onto main: a version of a proposal, the newest commit of the Git remote, or a changeset of the main workspace with the Git commit message the main agent wrote. A proposal of a sync task carries the remote commit its task resolves, so the Git writers see it as merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationSubject<'a> {
    Proposal {
        proposal: ProposalId,
        version: u32,
        remote_commit: Option<&'a str>,
        /// The submitted review batch whose members this integration publishes together.
        batch: Option<ReviewBatchId>,
    },
    Pull {
        remote_commit: &'a str,
    },
    Direct {
        changeset: ChangesetId,
        message: &'a str,
    },
    /// A change of the project folder by a human, with the id of the human's Git commit when it is one, and the title it was made with, such as one of `fld untrack`.
    Record {
        remote_commit: Option<&'a str>,
        message: Option<&'a str>,
    },
}

/// One integration attempt as the `integrations` row records it. `number` comes from the `integration` counter; `actor` is a worker name or `human:<name>`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewIntegration<'a> {
    pub number: IntegrationId,
    pub subject: IntegrationSubject<'a>,
    pub actor: &'a str,
    pub created_at: Timestamp,
}

/// Records a succeeded integration and inserts the revision it made, in the caller's write. `stored` names `new.number` as its integration. The two rows name each other and `integrations` refuses `UPDATE`, so the integration row is inserted first with the row id the revision is about to take (the writer is the only one, so it is the next row id), and both foreign keys are checked at commit. The revision must be the next revision; the caller moves `main` to it afterwards.
pub async fn insert_succeeded(
    tx: &mut WriteTx,
    new: &NewIntegration<'_>,
    stored: &StoredRevision,
) -> Result<RevisionRow, StoreError> {
    if stored.revision().integration != Some(new.number) {
        return Err(StoreError::Invalid(
            "the revision does not name the integration",
        ));
    }
    insert(tx, new, "succeeded", "{}").await?;
    let row = insert_revision(tx, stored).await?;
    let (number, revision) = (new.number.to_db(), row.number.to_db());
    let linked = sqlx::query_scalar!(
        r#"SELECT COUNT(*) AS "count!: i64"
           FROM integrations i JOIN revisions r ON r.id = i.revision_id
           WHERE i.number = ?1 AND r.number = ?2"#,
        number,
        revision
    )
    .fetch_one(tx.conn())
    .await?;
    if linked == 1 {
        Ok(row)
    } else {
        Err(StoreError::Corrupt("integrations.revision_id"))
    }
}

/// Records an integration the gates refused, with `report` (JSON text holding the refusal code and ids). No revision is named.
pub async fn insert_refused(
    tx: &mut WriteTx,
    new: &NewIntegration<'_>,
    report: &str,
) -> Result<(), StoreError> {
    insert(tx, new, "refused", report).await
}

/// Records an integration whose merge conflicted, with its report. No revision is named and main does not move.
pub async fn insert_conflicted(
    tx: &mut WriteTx,
    new: &NewIntegration<'_>,
    report: &ConflictReport,
) -> Result<(), StoreError> {
    let report =
        serde_json::to_string(report).map_err(|_| StoreError::Invalid("the conflict report"))?;
    insert(tx, new, "conflicted", &report).await
}

/// Sets the conflict flag of an open proposal, which puts the task back with its author until a new version clears it. False, with nothing changed, when the proposal is not open.
pub async fn mark_conflicted(
    tx: &mut WriteTx,
    proposal: ProposalId,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let (number, now) = (proposal.to_db(), now.as_millis());
    let updated = sqlx::query!(
        "UPDATE proposals SET conflicted = 1, updated_at = ?2 WHERE number = ?1 AND state = 'open'",
        number,
        now
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok(updated == 1)
}

/// Clears the conflict flag of an open proposal whose current version is `version`, without a new version: for a hold that main no longer asks for. False, with nothing changed, when the proposal is not open, not flagged or has another current version.
pub async fn clear_conflicted(
    tx: &mut WriteTx,
    proposal: ProposalId,
    version: u32,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let (number, version, now) = (proposal.to_db(), i64::from(version), now.as_millis());
    let updated = sqlx::query!(
        "UPDATE proposals SET conflicted = 0, updated_at = ?3
          WHERE number = ?1 AND state = 'open' AND conflicted = 1
            AND (SELECT MAX(v.version) FROM proposal_versions v WHERE v.proposal_id = proposals.id) = ?2",
        number,
        version,
        now
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok(updated == 1)
}

/// Sends an open proposal back to its author because the integration checks of its current version failed; a new version clears the flag. False when the proposal is not open.
pub async fn mark_checks_failed(
    tx: &mut WriteTx,
    proposal: ProposalId,
    now: Timestamp,
) -> Result<bool, StoreError> {
    let (number, now) = (proposal.to_db(), now.as_millis());
    let updated = sqlx::query!(
        "UPDATE proposals SET checks_failed = 1, updated_at = ?2 WHERE number = ?1 AND state = 'open'",
        number,
        now
    )
    .execute(tx.conn())
    .await?
    .rows_affected();
    Ok(updated == 1)
}

/// The report of the latest `conflicted` integration of `version` of `proposal`, as it was stored; `None` when that version never conflicted.
pub async fn conflict_report(
    executor: impl SqliteExecutor<'_>,
    proposal: ProposalId,
    version: u32,
) -> Result<Option<ConflictReport>, StoreError> {
    let (number, version) = (proposal.to_db(), i64::from(version));
    let report = sqlx::query_scalar!(
        r#"SELECT i.report
           FROM integrations i
           JOIN proposal_versions v ON v.id = i.version_id
           JOIN proposals p ON p.id = v.proposal_id
           WHERE p.number = ?1 AND v.version = ?2 AND i.result = 'conflicted'
           ORDER BY i.id DESC
           LIMIT 1"#,
        number,
        version
    )
    .fetch_optional(executor)
    .await?;
    report
        .map(|text| {
            serde_json::from_str(&text).map_err(|_| StoreError::Corrupt("integrations.report"))
        })
        .transpose()
}

async fn insert(
    tx: &mut WriteTx,
    new: &NewIntegration<'_>,
    result: &str,
    report: &str,
) -> Result<(), StoreError> {
    let number = new.number.to_db();
    let (kind, proposal, version, remote_commit, batch) = match new.subject {
        IntegrationSubject::Proposal {
            proposal,
            version,
            remote_commit,
            batch,
        } => (
            "proposal",
            Some(proposal.to_db()),
            Some(i64::from(version)),
            remote_commit,
            batch.map(ReviewBatchId::to_db),
        ),
        IntegrationSubject::Pull { remote_commit } => {
            ("pull", None, None, Some(remote_commit), None)
        }
        IntegrationSubject::Direct { .. } => ("direct", None, None, None, None),
        IntegrationSubject::Record { remote_commit, .. } => {
            ("record", None, None, remote_commit, None)
        }
    };
    let (changeset, message) = match new.subject {
        IntegrationSubject::Direct { changeset, message } => {
            (Some(changeset.to_db()), Some(message))
        }
        IntegrationSubject::Record { message, .. } => (None, message),
        IntegrationSubject::Proposal { .. } | IntegrationSubject::Pull { .. } => (None, None),
    };
    let succeeded = result == "succeeded";
    let created_at = new.created_at.as_millis();
    sqlx::query!(
        "INSERT INTO integrations
             (number, kind, proposal_id, version_id, remote_commit, result, revision_id, report, actor, created_at,
              changeset_id, message, review_batch_id)
         VALUES (
             ?1, ?2,
             (SELECT id FROM proposals WHERE number = ?3),
             (SELECT v.id FROM proposal_versions v JOIN proposals p ON p.id = v.proposal_id
              WHERE p.number = ?3 AND v.version = ?4),
             ?5, ?6,
             CASE WHEN ?7 THEN (SELECT COALESCE(MAX(id), 0) + 1 FROM revisions) END,
             ?8, ?9, ?10,
             (SELECT id FROM changesets WHERE number = ?11),
             ?12,
             (SELECT id FROM review_batches WHERE number = ?13)
         )",
        number,
        kind,
        proposal,
        version,
        remote_commit,
        result,
        succeeded,
        report,
        new.actor,
        created_at,
        changeset,
        message,
        batch
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

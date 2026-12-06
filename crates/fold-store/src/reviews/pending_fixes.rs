use fold_core::object::ObjectHash;
use fold_core::reviews::ProposalIntent;
use fold_core::{AgentName, ProposalId, RevisionId, Timestamp, WorkerName, WorkspaceId};
use sqlx::SqliteExecutor;

use crate::columns::{count, time};
use crate::error::StoreError;
use crate::store::WriteTx;

/// A reviewer's fix that waits for the author's turn to end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingFixRow {
    pub proposal: ProposalId,
    /// The version the fix starts from.
    pub version: u32,
    /// The reviewer's review checkout that holds the fix.
    pub checkout: WorkspaceId,
    /// The reviewer's worker row id, and its name.
    pub worker_id: i64,
    pub worker: WorkerName,
    pub base: RevisionId,
    pub tree: ObjectHash,
    pub evidence: String,
    pub intent: Option<ProposalIntent>,
    /// The fixed paths, as the reviewer named them.
    pub files: Vec<String>,
    pub checks_changed: bool,
    pub created_at: Timestamp,
}

/// The inputs of [`insert`].
#[derive(Debug, Clone, Copy)]
pub struct NewPendingFix<'a> {
    pub proposal: ProposalId,
    pub version: u32,
    pub checkout: WorkspaceId,
    pub worker_id: i64,
    pub base: RevisionId,
    pub tree: ObjectHash,
    pub evidence: &'a str,
    pub intent: Option<&'a ProposalIntent>,
    pub files: &'a [String],
    pub checks_changed: bool,
}

/// What [`insert`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingFixInsert {
    Inserted,
    /// The proposal already has a pending fix, which stays as it is.
    Exists,
}

/// Stores a pending fix in the caller's write. A proposal holds one pending fix at most: a second is [`PendingFixInsert::Exists`] by the unique proposal column, never a replace. A proposal, version, checkout or base revision that does not exist is refused.
pub async fn insert(
    tx: &mut WriteTx,
    new: &NewPendingFix<'_>,
    now: Timestamp,
) -> Result<PendingFixInsert, StoreError> {
    let proposal = new.proposal.to_db();
    let version = i64::from(new.version);
    let checkout = new.checkout.to_db();
    let (base, tree) = (new.base.to_db(), new.tree.to_string());
    let intent = new.intent.map(super::intents::encode).transpose()?;
    let files = serde_json::to_string(new.files)
        .map_err(|_| StoreError::Invalid("the fixed paths do not encode"))?;
    let checks_changed = i64::from(new.checks_changed);
    let now = now.as_millis();
    let inserted = sqlx::query!(
        "INSERT INTO pending_review_fixes (proposal_id, version, checkout_id, worker_id, base_revision_id,
                                           tree_hash, evidence, intent, files, checks_changed, created_at)
         SELECT p.id, ?2, w.id, ?4, r.id, ?6, ?7, ?8, ?9, ?10, ?11
         FROM proposals p, workspaces w, revisions r
         WHERE p.number = ?1 AND w.number = ?3 AND r.number = ?5",
        proposal,
        version,
        checkout,
        new.worker_id,
        base,
        tree,
        new.evidence,
        intent,
        files,
        checks_changed,
        now
    )
    .execute(tx.conn())
    .await;
    match inserted {
        Ok(done) if done.rows_affected() == 1 => Ok(PendingFixInsert::Inserted),
        Ok(_) => Err(StoreError::Invalid(
            "the proposal, checkout or base revision does not exist",
        )),
        Err(error) => {
            let error = StoreError::from(error);
            if error.unique_violation() {
                Ok(PendingFixInsert::Exists)
            } else {
                Err(error)
            }
        }
    }
}

/// The pending fix of `proposal`, if it has one.
pub async fn get(
    db: impl SqliteExecutor<'_>,
    proposal: ProposalId,
) -> Result<Option<PendingFixRow>, StoreError> {
    Ok(select(db, Some(proposal), None).await?.pop())
}

/// The pending fixes of the proposals that a worker of `author` wrote, by proposal number; every pending fix when `author` is `None`.
pub async fn list_by_author(
    db: impl SqliteExecutor<'_>,
    author: Option<&AgentName>,
) -> Result<Vec<PendingFixRow>, StoreError> {
    select(db, None, author).await
}

/// Deletes the pending fix of `proposal` in the caller's write and returns it; `None` when it had none.
pub async fn delete(
    tx: &mut WriteTx,
    proposal: ProposalId,
) -> Result<Option<PendingFixRow>, StoreError> {
    let Some(row) = get(tx.conn(), proposal).await? else {
        return Ok(None);
    };
    let number = proposal.to_db();
    sqlx::query!(
        "DELETE FROM pending_review_fixes
         WHERE proposal_id = (SELECT p.id FROM proposals p WHERE p.number = ?)",
        number
    )
    .execute(tx.conn())
    .await?;
    Ok(Some(row))
}

async fn select(
    db: impl SqliteExecutor<'_>,
    proposal: Option<ProposalId>,
    author: Option<&AgentName>,
) -> Result<Vec<PendingFixRow>, StoreError> {
    let proposal = proposal.map(ProposalId::to_db);
    let author = author.map(AgentName::as_str);
    let rows = sqlx::query!(
        r#"SELECT p.number AS "proposal!: i64", f.version AS "version!: i64",
                  w.number AS "checkout!: i64", f.worker_id AS "worker_id!: i64",
                  k.name AS "worker!: String", r.number AS "base!: i64",
                  f.tree_hash AS "tree!: String", f.evidence AS "evidence!: String",
                  f.intent AS "intent?: String", f.files AS "files!: String",
                  f.checks_changed AS "checks_changed!: bool", f.created_at AS "created_at!: i64"
           FROM pending_review_fixes f
           JOIN proposals p ON p.id = f.proposal_id
           JOIN workspaces w ON w.id = f.checkout_id
           JOIN workers k ON k.id = f.worker_id
           JOIN revisions r ON r.id = f.base_revision_id
           WHERE (?1 IS NULL OR p.number = ?1)
             AND (?2 IS NULL OR EXISTS (
                   SELECT 1 FROM workers a JOIN agents g ON g.id = a.agent_id
                   WHERE a.id = p.author_worker_id AND g.name = ?2))
           ORDER BY p.number"#,
        proposal,
        author
    )
    .fetch_all(db)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(PendingFixRow {
                proposal: ProposalId::try_from_db(row.proposal)
                    .ok_or(StoreError::Corrupt("proposals.number"))?,
                version: count(row.version, "pending_review_fixes.version")?,
                checkout: WorkspaceId::try_from_db(row.checkout)
                    .ok_or(StoreError::Corrupt("workspaces.number"))?,
                worker_id: row.worker_id,
                worker: WorkerName::parse(&row.worker)
                    .map_err(|_| StoreError::Corrupt("workers.name"))?,
                base: RevisionId::try_from_db(row.base)
                    .ok_or(StoreError::Corrupt("revisions.number"))?,
                tree: row
                    .tree
                    .parse()
                    .map_err(|_| StoreError::Corrupt("pending_review_fixes.tree_hash"))?,
                evidence: row.evidence,
                intent: super::intents::decode(
                    row.intent.as_deref(),
                    "pending_review_fixes.intent",
                )?,
                files: serde_json::from_str(&row.files)
                    .map_err(|_| StoreError::Corrupt("pending_review_fixes.files"))?,
                checks_changed: row.checks_changed,
                created_at: time(row.created_at, "pending_review_fixes.created_at")?,
            })
        })
        .collect()
}

use fold_core::object::ObjectHash;
use fold_core::reviews::ProposalIntent;
use fold_core::revision::{Revision, StoredRevision};
use fold_core::{
    ChangesetId, IdKind, IntegrationId, ProposalId, ReviewBatchId, RevisionId, TaskId, Timestamp,
};
use sqlx::{Executor, Sqlite, SqlitePool};

use super::refs;
use crate::counters;
use crate::error::StoreError;
use crate::store::{Store, WriteTx};

/// The most revisions one `list_recent` or `ancestors` call returns.
pub const MAX_PAGE: usize = 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevisionRow {
    pub number: RevisionId,
    pub hash: ObjectHash,
    pub tree_hash: ObjectHash,
    pub parent: Option<RevisionId>,
    pub created_at: Timestamp,
    /// Where the first revision of a project that an older fold made came from; `None` on every revision fold makes now.
    pub import_source: Option<String>,
    pub integration: Option<IntegrationInfo>,
    /// The Git commit the revision became in the project folder's repository `.git`; `None` until it is written.
    pub commit: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationKind {
    Proposal,
    Pull,
    /// A changeset of the main workspace that the main agent brought onto main on the user's word.
    Direct,
    /// A change of the project folder by a human: what `fld record` read from the folder, or a Git commit the human made there.
    Record,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegrationInfo {
    /// The number the revision encoding records.
    pub number: IntegrationId,
    pub kind: IntegrationKind,
    pub actor: String,
    /// The Git commit a pull brought in, a sync task resolved, or an integration merged as the waiting human change it resolved.
    pub remote_commit: Option<String>,
    /// The Git commit of the human change the integration recorded or resolved; a pull that resolved one brought in another commit as well.
    pub human_commit: Option<String>,
    pub proposal: Option<IntegratedProposal>,
    /// The changeset a direct change brought onto main.
    pub changeset: Option<ChangesetId>,
    /// The Git commit message the main agent wrote for a direct change.
    pub message: Option<String>,
    /// The review batch whose members integrated together with this proposal.
    pub batch: Option<ReviewBatchId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntegratedProposal {
    pub number: ProposalId,
    pub title: String,
    /// The version that was integrated.
    pub version: u32,
    pub task: TaskId,
    pub task_title: String,
    pub agent: String,
    pub worker: String,
    /// The intent of the integrated version; `None` for a version made before intents existed.
    pub intent: Option<ProposalIntent>,
}

/// The genesis revision `r0` for `tree`, the start of every project: no parent, no integration. The caller stores it with `fold-vcs` before `create_initial_revision`.
pub fn genesis_revision(tree: ObjectHash, now: Timestamp) -> Revision {
    Revision {
        tree,
        parent: None,
        number: RevisionId::GENESIS,
        integration: None,
        created_at: now,
    }
}

/// A first revision numbered `r1`, as a project that an older fold made starts: no parent, no integration. The code reads it as the genesis, as it reads `r0`.
pub fn initial_revision(tree: ObjectHash, now: Timestamp) -> Result<Revision, StoreError> {
    Ok(Revision {
        tree,
        parent: None,
        number: RevisionId::from_number(1).ok_or(StoreError::Corrupt("revision number 1"))?,
        integration: None,
        created_at: now,
    })
}

/// Inserts `stored` in the caller's write transaction. Its number must be the next revision number and the parent's number plus one, and its integration must already have a row.
pub async fn insert_revision(
    tx: &mut WriteTx,
    stored: &StoredRevision,
) -> Result<RevisionRow, StoreError> {
    insert(tx, stored, None).await
}

async fn insert(
    tx: &mut WriteTx,
    stored: &StoredRevision,
    import_source: Option<&str>,
) -> Result<RevisionRow, StoreError> {
    let revision = stored.revision();
    let parent_id = match &revision.parent {
        None => None,
        Some(parent_hash) => {
            let parent_hash = parent_hash.to_string();
            let parent = sqlx::query!(
                r#"SELECT id AS "id!: i64", number FROM revisions WHERE hash = ?"#,
                parent_hash
            )
            .fetch_optional(tx.conn())
            .await?
            .ok_or(StoreError::Invalid("the parent revision does not exist"))?;
            if parent.number + 1 != revision.number.to_db() {
                return Err(StoreError::Invalid(
                    "the revision number is not the parent's number plus one",
                ));
            }
            Some(parent.id)
        }
    };
    let integration_id = match revision.integration {
        None => None,
        Some(integration) => {
            let number = integration.to_db();
            let id = sqlx::query_scalar!(
                r#"SELECT id AS "id!: i64" FROM integrations WHERE number = ?"#,
                number
            )
            .fetch_optional(tx.conn())
            .await?
            .ok_or(StoreError::Invalid("the integration does not exist"))?;
            Some(id)
        }
    };
    // The genesis takes no number from the counter, so the first revision after it is `r1`.
    let allocated = if revision.number == RevisionId::GENESIS {
        RevisionId::GENESIS.number()
    } else {
        counters::allocate(tx, IdKind::Revision).await?
    };
    if allocated != revision.number.number() {
        return Err(StoreError::Invalid(
            "the revision number is not the next revision number",
        ));
    }
    let number = revision.number.to_db();
    let hash_text = stored.hash().to_string();
    let tree_text = revision.tree.to_string();
    let created_at = revision.created_at.as_millis();
    sqlx::query!(
        "INSERT INTO revisions (number, hash, tree_hash, parent_id, integration_id, import_source, created_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
        number,
        hash_text,
        tree_text,
        parent_id,
        integration_id,
        import_source,
        created_at
    )
    .execute(tx.conn())
    .await?;
    one(tx.conn(), revision.number)
        .await?
        .ok_or(StoreError::Corrupt("revisions.number"))
}

/// Creates the genesis and the `main` ref in one transaction. `stored` holds `genesis_revision(..)`, or `initial_revision(..)` for a project shaped as an older fold made it, and the caller wrote its tree and its object first. `import_source` names where such a first `r1` came from; fold passes `None`.
pub async fn create_initial_revision(
    store: &Store,
    stored: &StoredRevision,
    import_source: Option<&str>,
) -> Result<RevisionRow, StoreError> {
    let revision = stored.revision();
    if revision.parent.is_some() || revision.integration.is_some() {
        return Err(StoreError::Invalid(
            "the initial revision has no parent and no integration",
        ));
    }
    store
        .write(async |tx| {
            let row = insert(tx, stored, import_source).await?;
            refs::create_main(tx, row.number).await?;
            Ok(row)
        })
        .await
}

/// The genesis: the one revision without a parent, `r0` in every project fold makes now. `None` before it exists.
pub async fn genesis(pool: &SqlitePool) -> Result<Option<RevisionRow>, StoreError> {
    let number = sqlx::query_scalar!(
        r#"SELECT number AS "number!: i64" FROM revisions WHERE parent_id IS NULL ORDER BY number LIMIT 1"#
    )
    .fetch_optional(pool)
    .await?;
    match number {
        None => Ok(None),
        Some(number) => one(pool, revision_id(number)?).await,
    }
}

/// The revision the `main` ref names, or `None` before the genesis exists.
pub async fn head(pool: &SqlitePool) -> Result<Option<RevisionRow>, StoreError> {
    let number = sqlx::query_scalar!(
        r#"SELECT r.number AS "number!: i64"
           FROM refs JOIN revisions r ON r.id = refs.revision_id
           WHERE refs.name = 'main'"#
    )
    .fetch_optional(pool)
    .await?;
    match number {
        None => Ok(None),
        Some(number) => one(pool, revision_id(number)?).await,
    }
}

pub async fn get_by_number(
    pool: &SqlitePool,
    number: RevisionId,
) -> Result<RevisionRow, StoreError> {
    one(pool, number)
        .await?
        .ok_or(StoreError::RevisionNotFound(number))
}

/// The revision `number` read on `executor`, so a command can read it inside its own write transaction, where the read pool of [`get_by_number`] is not the connection that writes; `None` when there is none.
pub async fn find_revision<'e, E>(
    executor: E,
    number: RevisionId,
) -> Result<Option<RevisionRow>, StoreError>
where
    E: Executor<'e, Database = Sqlite>,
{
    one(executor, number).await
}

pub async fn get_by_hash(
    pool: &SqlitePool,
    hash: &ObjectHash,
) -> Result<Option<RevisionRow>, StoreError> {
    let hash = hash.to_string();
    let number = sqlx::query_scalar!(
        r#"SELECT number AS "number!: i64" FROM revisions WHERE hash = ?"#,
        hash
    )
    .fetch_optional(pool)
    .await?;
    match number {
        None => Ok(None),
        Some(number) => one(pool, revision_id(number)?).await,
    }
}

/// Newest first, at most `limit` (capped at [`MAX_PAGE`]). `before` pages: it returns the revisions numbered below it.
pub async fn list_recent(
    pool: &SqlitePool,
    limit: usize,
    before: Option<RevisionId>,
) -> Result<Vec<RevisionRow>, StoreError> {
    let below = before.map_or(i64::MAX, |before| before.to_db() - 1);
    newest_first(pool, below, page(limit)).await
}

/// Every revision numbered above `after`, oldest first, for the Git export.
pub async fn list_after(
    pool: &SqlitePool,
    after: RevisionId,
) -> Result<Vec<RevisionRow>, StoreError> {
    oldest_first(pool, after.to_db() + 1, i64::MAX, NO_LIMIT).await
}

/// The revisions below `from`, newest first, at most `limit`. Every revision's parent is the revision numbered one lower, so numbers are the ancestry.
pub async fn ancestors(
    pool: &SqlitePool,
    from: RevisionId,
    limit: usize,
) -> Result<Vec<RevisionRow>, StoreError> {
    get_by_number(pool, from).await?;
    list_recent(pool, limit, Some(from)).await
}

/// SQLite reads a negative `LIMIT` as no limit.
const NO_LIMIT: i64 = -1;

fn page(limit: usize) -> i64 {
    i64::try_from(limit.min(MAX_PAGE)).unwrap_or(0)
}

fn revision_id(number: i64) -> Result<RevisionId, StoreError> {
    RevisionId::try_from_db(number).ok_or(StoreError::Corrupt("revisions.number"))
}

/// The columns of one revision with its integration, shared by the two ordered reads.
struct RawRow {
    number: i64,
    hash: String,
    tree_hash: String,
    parent: Option<i64>,
    created_at: i64,
    import_source: Option<String>,
    integration_number: Option<i64>,
    integration_kind: Option<String>,
    integration_actor: Option<String>,
    remote_commit: Option<String>,
    human_commit: Option<String>,
    changeset_number: Option<i64>,
    integration_message: Option<String>,
    proposal_number: Option<i64>,
    proposal_title: Option<String>,
    version: Option<i64>,
    task_number: Option<i64>,
    task_title: Option<String>,
    agent: Option<String>,
    worker: Option<String>,
    git_commit: Option<String>,
    batch_number: Option<i64>,
    intent: Option<String>,
}

async fn one<'e, E>(executor: E, number: RevisionId) -> Result<Option<RevisionRow>, StoreError>
where
    E: Executor<'e, Database = Sqlite>,
{
    let number = number.to_db();
    Ok(oldest_first(executor, number, number, 1)
        .await?
        .into_iter()
        .next())
}

// The two reads differ only in their sort order; both walk the unique index on `number`.
async fn oldest_first<'e, E>(
    executor: E,
    from: i64,
    to: i64,
    limit: i64,
) -> Result<Vec<RevisionRow>, StoreError>
where
    E: Executor<'e, Database = Sqlite>,
{
    let rows = sqlx::query_as!(
        RawRow,
        r#"SELECT r.number AS "number!: i64", r.hash AS "hash!", r.tree_hash AS "tree_hash!",
                  p.number AS "parent?: i64", r.created_at AS "created_at!: i64", r.import_source,
                  i.number AS "integration_number?: i64", i.kind AS "integration_kind?",
                  i.actor AS "integration_actor?",
                  COALESCE(i.remote_commit, hc.commit_id) AS "remote_commit?: String",
                  hc.commit_id AS "human_commit?: String",
                  cs.number AS "changeset_number?: i64", i.message AS "integration_message?",
                  pr.number AS "proposal_number?: i64", pr.title AS "proposal_title?",
                  v.version AS "version?: i64", t.number AS "task_number?: i64",
                  t.title AS "task_title?", a.name AS "agent?", w.name AS "worker?",
                  rc."commit" AS "git_commit?", rb.number AS "batch_number?: i64",
                  vi.intent AS "intent?: String"
           FROM revisions r
           LEFT JOIN revisions p ON p.id = r.parent_id
           LEFT JOIN integrations i ON i.id = r.integration_id
           LEFT JOIN proposals pr ON pr.id = i.proposal_id
           LEFT JOIN tasks t ON t.id = pr.task_id
           LEFT JOIN workers w ON w.id = pr.author_worker_id
           LEFT JOIN agents a ON a.id = w.agent_id
           LEFT JOIN proposal_versions v ON v.id = i.version_id
           LEFT JOIN proposal_version_intents vi ON vi.version_id = v.id
           LEFT JOIN revision_commits rc ON rc.revision_id = r.id
           LEFT JOIN changesets cs ON cs.id = i.changeset_id
           LEFT JOIN human_changes hc ON hc.integration_id = i.id
           LEFT JOIN review_batches rb ON rb.id = i.review_batch_id
           WHERE r.number BETWEEN ?1 AND ?2
           ORDER BY r.number ASC
           LIMIT ?3"#,
        from,
        to,
        limit
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter().map(row).collect()
}

async fn newest_first<'e, E>(
    executor: E,
    to: i64,
    limit: i64,
) -> Result<Vec<RevisionRow>, StoreError>
where
    E: Executor<'e, Database = Sqlite>,
{
    let rows = sqlx::query_as!(
        RawRow,
        r#"SELECT r.number AS "number!: i64", r.hash AS "hash!", r.tree_hash AS "tree_hash!",
                  p.number AS "parent?: i64", r.created_at AS "created_at!: i64", r.import_source,
                  i.number AS "integration_number?: i64", i.kind AS "integration_kind?",
                  i.actor AS "integration_actor?",
                  COALESCE(i.remote_commit, hc.commit_id) AS "remote_commit?: String",
                  hc.commit_id AS "human_commit?: String",
                  cs.number AS "changeset_number?: i64", i.message AS "integration_message?",
                  pr.number AS "proposal_number?: i64", pr.title AS "proposal_title?",
                  v.version AS "version?: i64", t.number AS "task_number?: i64",
                  t.title AS "task_title?", a.name AS "agent?", w.name AS "worker?",
                  rc."commit" AS "git_commit?", rb.number AS "batch_number?: i64",
                  vi.intent AS "intent?: String"
           FROM revisions r
           LEFT JOIN revisions p ON p.id = r.parent_id
           LEFT JOIN integrations i ON i.id = r.integration_id
           LEFT JOIN proposals pr ON pr.id = i.proposal_id
           LEFT JOIN tasks t ON t.id = pr.task_id
           LEFT JOIN workers w ON w.id = pr.author_worker_id
           LEFT JOIN agents a ON a.id = w.agent_id
           LEFT JOIN proposal_versions v ON v.id = i.version_id
           LEFT JOIN proposal_version_intents vi ON vi.version_id = v.id
           LEFT JOIN revision_commits rc ON rc.revision_id = r.id
           LEFT JOIN changesets cs ON cs.id = i.changeset_id
           LEFT JOIN human_changes hc ON hc.integration_id = i.id
           LEFT JOIN review_batches rb ON rb.id = i.review_batch_id
           WHERE r.number <= ?1
           ORDER BY r.number DESC
           LIMIT ?2"#,
        to,
        limit
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter().map(row).collect()
}

fn row(raw: RawRow) -> Result<RevisionRow, StoreError> {
    let integration = match (raw.integration_number, raw.integration_kind) {
        (Some(number), Some(kind)) => Some(IntegrationInfo {
            number: IntegrationId::try_from_db(number)
                .ok_or(StoreError::Corrupt("integrations.number"))?,
            kind: match kind.as_str() {
                "proposal" => IntegrationKind::Proposal,
                "pull" => IntegrationKind::Pull,
                "direct" => IntegrationKind::Direct,
                "record" => IntegrationKind::Record,
                _ => return Err(StoreError::Corrupt("integrations.kind")),
            },
            actor: raw
                .integration_actor
                .ok_or(StoreError::Corrupt("integrations.actor"))?,
            remote_commit: raw.remote_commit,
            human_commit: raw.human_commit,
            changeset: raw
                .changeset_number
                .map(|number| {
                    ChangesetId::try_from_db(number).ok_or(StoreError::Corrupt("changesets.number"))
                })
                .transpose()?,
            message: raw.integration_message,
            batch: raw
                .batch_number
                .map(|number| {
                    ReviewBatchId::try_from_db(number)
                        .ok_or(StoreError::Corrupt("review_batches.number"))
                })
                .transpose()?,
            proposal: match (
                raw.proposal_number,
                raw.proposal_title,
                raw.version,
                raw.task_number,
                raw.task_title,
                raw.agent,
                raw.worker,
            ) {
                (
                    Some(number),
                    Some(title),
                    Some(version),
                    Some(task),
                    Some(task_title),
                    Some(agent),
                    Some(worker),
                ) => Some(IntegratedProposal {
                    number: ProposalId::try_from_db(number)
                        .ok_or(StoreError::Corrupt("proposals.number"))?,
                    title,
                    version: u32::try_from(version)
                        .map_err(|_| StoreError::Corrupt("proposal_versions.version"))?,
                    task: TaskId::try_from_db(task).ok_or(StoreError::Corrupt("tasks.number"))?,
                    task_title,
                    agent,
                    worker,
                    intent: crate::reviews::intents::decode(
                        raw.intent.as_deref(),
                        "proposal_version_intents.intent",
                    )?,
                }),
                _ => None,
            },
        }),
        _ => None,
    };
    Ok(RevisionRow {
        number: revision_id(raw.number)?,
        hash: parse_hash(&raw.hash, "revisions.hash")?,
        tree_hash: parse_hash(&raw.tree_hash, "revisions.tree_hash")?,
        parent: match raw.parent {
            None => None,
            Some(parent) => Some(
                RevisionId::try_from_db(parent)
                    .ok_or(StoreError::Corrupt("revisions.parent_id"))?,
            ),
        },
        created_at: Timestamp::from_millis(raw.created_at)
            .map_err(|_| StoreError::Corrupt("revisions.created_at"))?,
        import_source: raw.import_source,
        integration,
        commit: raw.git_commit,
    })
}

fn parse_hash(text: &str, column: &'static str) -> Result<ObjectHash, StoreError> {
    text.parse().map_err(|_| StoreError::Corrupt(column))
}

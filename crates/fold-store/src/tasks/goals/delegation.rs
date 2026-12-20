use std::collections::BTreeSet;

use fold_core::tasks::delegation::{DelegatedOp, Delegation, DigestEncoding, Limits};
use fold_core::{GoalId, Timestamp};
use sqlx::SqliteConnection;

use crate::columns::{count, optional_time, time};
use crate::{StoreError, WriteTx};

/// The stored delegation of one goal version: its sealed terms and digest, and the person's grant and withdrawal when they exist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegationRecord {
    pub terms: Delegation,
    pub digest: String,
    pub grant: Option<Grant>,
    pub revocation: Option<Revocation>,
}

/// What a reader of a goal version learns about its terms besides the terms themselves: the digest a person grants, and the grant and withdrawal when they exist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegationState {
    pub digest: String,
    pub grant: Option<Grant>,
    pub revocation: Option<Revocation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Grant {
    pub digest: String,
    pub granted_by: String,
    pub at: Timestamp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Revocation {
    pub revoked_by: String,
    pub reason: String,
    pub at: Timestamp,
}

/// Writes the terms and their sets. The caller inserts them before the version row, which seals them.
pub(super) async fn insert_terms(
    tx: &mut WriteTx,
    goal_id: i64,
    goal: GoalId,
    version: u32,
    terms: &Delegation,
) -> Result<(), StoreError> {
    let encoding = DigestEncoding::CURRENT;
    let digest = terms.digest_in(goal, version, encoding);
    let encoding = encoding as i64;
    let version = i64::from(version);
    let op = |op: DelegatedOp| terms.permits(op);
    let (publish, split, order, prerequisite, retry) = (
        op(DelegatedOp::Publish),
        op(DelegatedOp::Split),
        op(DelegatedOp::Order),
        op(DelegatedOp::AddPrerequisite),
        op(DelegatedOp::Retry),
    );
    let limits = terms.limits;
    let expires_at = terms.expires_at.map(Timestamp::as_millis);
    let spend = terms
        .max_spend_micro_usd
        .map(i64::try_from)
        .transpose()
        .map_err(|_| StoreError::Invalid("spending ceiling out of range"))?;
    sqlx::query!(
        "INSERT INTO goal_delegations
             (goal_id, version, digest, encoding, op_publish, op_split, op_order, op_add_prerequisite, op_retry,
              allow_main_approves, max_tasks_per_revision, max_revisions, max_retries, expires_at, max_spend_micro_usd)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        goal_id, version, digest, encoding, publish, split, order, prerequisite, retry,
        terms.allow_main_approves, limits.max_tasks_per_revision, limits.max_revisions,
        limits.max_retries, expires_at, spend
    )
    .execute(tx.conn())
    .await?;
    for area in &terms.areas {
        sqlx::query!(
            "INSERT INTO goal_delegation_areas (goal_id, version, area) VALUES (?, ?, ?)",
            goal_id,
            version,
            area
        )
        .execute(tx.conn())
        .await?;
    }
    for kind in &terms.kinds {
        sqlx::query!(
            "INSERT INTO goal_delegation_kinds (goal_id, version, kind) VALUES (?, ?, ?)",
            goal_id,
            version,
            kind
        )
        .execute(tx.conn())
        .await?;
    }
    for model in &terms.models {
        sqlx::query!(
            "INSERT INTO goal_delegation_models (goal_id, version, model) VALUES (?, ?, ?)",
            goal_id,
            version,
            model
        )
        .execute(tx.conn())
        .await?;
    }
    for area in &terms.human_review_areas {
        sqlx::query!(
            "INSERT INTO goal_delegation_review_areas (goal_id, version, area) VALUES (?, ?, ?)",
            goal_id,
            version,
            area
        )
        .execute(tx.conn())
        .await?;
    }
    for provider in &terms.providers {
        sqlx::query!(
            "INSERT INTO goal_delegation_providers (goal_id, version, provider) VALUES (?, ?, ?)",
            goal_id,
            version,
            provider
        )
        .execute(tx.conn())
        .await?;
    }
    for payer in &terms.payers {
        sqlx::query!(
            "INSERT INTO goal_delegation_payers (goal_id, version, payer) VALUES (?, ?, ?)",
            goal_id,
            version,
            payer
        )
        .execute(tx.conn())
        .await?;
    }
    for resource in &terms.external_resources {
        sqlx::query!(
            "INSERT INTO goal_delegation_resources (goal_id, version, resource) VALUES (?, ?, ?)",
            goal_id,
            version,
            resource
        )
        .execute(tx.conn())
        .await?;
    }
    Ok(())
}

/// The terms of a version by its row id, `None` when it is planned plan by plan.
pub(super) async fn read_terms(
    conn: &mut SqliteConnection,
    goal_id: i64,
    version: i64,
) -> Result<Option<(Delegation, String)>, StoreError> {
    let Some(row) = sqlx::query!(
        r#"SELECT digest, op_publish AS "op_publish: bool", op_split AS "op_split: bool",
                  op_order AS "op_order: bool", op_add_prerequisite AS "op_add_prerequisite: bool",
                  op_retry AS "op_retry: bool", allow_main_approves AS "allow_main_approves: bool",
                  max_tasks_per_revision, max_revisions, max_retries, expires_at, max_spend_micro_usd
           FROM goal_delegations WHERE goal_id = ? AND version = ?"#,
        goal_id,
        version
    )
    .fetch_optional(&mut *conn)
    .await?
    else {
        return Ok(None);
    };
    let operations = [
        (row.op_publish, DelegatedOp::Publish),
        (row.op_split, DelegatedOp::Split),
        (row.op_order, DelegatedOp::Order),
        (row.op_add_prerequisite, DelegatedOp::AddPrerequisite),
        (row.op_retry, DelegatedOp::Retry),
    ]
    .into_iter()
    .filter_map(|(on, op)| on.then_some(op))
    .collect();
    let sets = sqlx::query!(
        r#"SELECT 'area' AS "set!: String", area AS "value!: String" FROM goal_delegation_areas WHERE goal_id = ?1 AND version = ?2
           UNION ALL SELECT 'kind', kind FROM goal_delegation_kinds WHERE goal_id = ?1 AND version = ?2
           UNION ALL SELECT 'model', model FROM goal_delegation_models WHERE goal_id = ?1 AND version = ?2
           UNION ALL SELECT 'review', area FROM goal_delegation_review_areas WHERE goal_id = ?1 AND version = ?2
           UNION ALL SELECT 'provider', provider FROM goal_delegation_providers WHERE goal_id = ?1 AND version = ?2
           UNION ALL SELECT 'payer', payer FROM goal_delegation_payers WHERE goal_id = ?1 AND version = ?2
           UNION ALL SELECT 'resource', resource FROM goal_delegation_resources WHERE goal_id = ?1 AND version = ?2"#,
        goal_id,
        version
    )
    .fetch_all(conn)
    .await?;
    let mut areas = BTreeSet::new();
    let mut kinds = BTreeSet::new();
    let mut models = BTreeSet::new();
    let mut human_review_areas = BTreeSet::new();
    let mut providers = BTreeSet::new();
    let mut payers = BTreeSet::new();
    let mut external_resources = BTreeSet::new();
    for item in sets {
        let set = match item.set.as_str() {
            "area" => &mut areas,
            "kind" => &mut kinds,
            "model" => &mut models,
            "review" => &mut human_review_areas,
            "provider" => &mut providers,
            "payer" => &mut payers,
            _ => &mut external_resources,
        };
        set.insert(item.value);
    }
    let terms = Delegation {
        operations,
        areas,
        kinds,
        models,
        human_review_areas,
        allow_main_approves: row.allow_main_approves,
        limits: Limits {
            max_tasks_per_revision: count(
                row.max_tasks_per_revision,
                "goal_delegations.max_tasks_per_revision",
            )?,
            max_revisions: count(row.max_revisions, "goal_delegations.max_revisions")?,
            max_retries: count(row.max_retries, "goal_delegations.max_retries")?,
        },
        expires_at: optional_time(row.expires_at, "goal_delegations.expires_at")?,
        providers,
        payers,
        max_spend_micro_usd: row
            .max_spend_micro_usd
            .map(u64::try_from)
            .transpose()
            .map_err(|_| StoreError::Corrupt("goal_delegations.max_spend_micro_usd"))?,
        external_resources,
    };
    Ok(Some((terms, row.digest)))
}

/// The delegation of one version with its grant and withdrawal, `None` when the version proposes none.
pub async fn delegation(
    conn: &mut SqliteConnection,
    goal: GoalId,
    version: u32,
) -> Result<Option<DelegationRecord>, StoreError> {
    let number = goal.to_db();
    let Some(id) = sqlx::query_scalar!("SELECT id FROM goals WHERE number = ?", number)
        .fetch_optional(&mut *conn)
        .await?
    else {
        return Ok(None);
    };
    let version = i64::from(version);
    let Some((terms, digest)) = read_terms(conn, id, version).await? else {
        return Ok(None);
    };
    let state = read_state(conn, id, version, digest).await?;
    Ok(Some(DelegationRecord {
        terms,
        digest: state.digest,
        grant: state.grant,
        revocation: state.revocation,
    }))
}

/// The grant and withdrawal of a version whose terms have `digest`, by the version's row id.
pub(super) async fn read_state(
    conn: &mut SqliteConnection,
    goal_id: i64,
    version: i64,
    digest: String,
) -> Result<DelegationState, StoreError> {
    let row = sqlx::query!(
        r#"SELECT g.digest AS "grant_digest?: String", g.granted_by AS "granted_by?: String",
                  g.created_at AS "granted_at?: i64", r.revoked_by AS "revoked_by?: String",
                  r.reason AS "reason?: String", r.created_at AS "revoked_at?: i64"
           FROM goal_delegations d
           LEFT JOIN goal_delegation_grants g ON g.goal_id = d.goal_id AND g.version = d.version
           LEFT JOIN goal_delegation_revocations r ON r.goal_id = d.goal_id AND r.version = d.version
           WHERE d.goal_id = ? AND d.version = ?"#,
        goal_id,
        version
    )
    .fetch_one(conn)
    .await?;
    let grant = match (row.grant_digest, row.granted_by, row.granted_at) {
        (Some(digest), Some(granted_by), Some(at)) => Some(Grant {
            digest,
            granted_by,
            at: time(at, "goal_delegation_grants.created_at")?,
        }),
        (None, None, None) => None,
        _ => return Err(StoreError::Corrupt("goal_delegation_grants")),
    };
    let revocation = match (row.revoked_by, row.reason, row.revoked_at) {
        (Some(revoked_by), Some(reason), Some(at)) => Some(Revocation {
            revoked_by,
            reason,
            at: time(at, "goal_delegation_revocations.created_at")?,
        }),
        (None, None, None) => None,
        _ => return Err(StoreError::Corrupt("goal_delegation_revocations")),
    };
    Ok(DelegationState {
        digest,
        grant,
        revocation,
    })
}

/// Records a person's grant of the exact terms named by `digest`. The approval of the version is written first, in the same or an earlier transaction.
pub async fn grant(
    tx: &mut WriteTx,
    goal: GoalId,
    version: u32,
    digest: &str,
    granted_by: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let number = goal.to_db();
    let version = i64::from(version);
    let at = now.as_millis();
    sqlx::query!(
        "INSERT INTO goal_delegation_grants (goal_id, version, digest, granted_by, created_at)
         VALUES ((SELECT id FROM goals WHERE number = ?), ?, ?, ?, ?)",
        number,
        version,
        digest,
        granted_by,
        at
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

/// Records the withdrawal of a granted delegation. It changes no task, claim or candidate.
pub async fn revoke(
    tx: &mut WriteTx,
    goal: GoalId,
    version: u32,
    revoked_by: &str,
    reason: &str,
    now: Timestamp,
) -> Result<(), StoreError> {
    let number = goal.to_db();
    let version = i64::from(version);
    let at = now.as_millis();
    sqlx::query!(
        "INSERT INTO goal_delegation_revocations (goal_id, version, revoked_by, reason, created_at)
         VALUES ((SELECT id FROM goals WHERE number = ?), ?, ?, ?, ?)",
        number,
        version,
        revoked_by,
        reason,
        at
    )
    .execute(tx.conn())
    .await?;
    Ok(())
}

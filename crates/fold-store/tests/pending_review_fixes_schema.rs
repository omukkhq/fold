use fold_core::object::ObjectHash;
use fold_core::reviews::{IntentPart, ProposalIntent};
use fold_core::{AgentName, ProposalId, RevisionId, Timestamp, WorkspaceId};
use fold_store::reviews::pending_fixes::{self, NewPendingFix, PendingFixInsert};
use fold_store::workspaces::{closed_directories, gc_roots};
use fold_store::{Store, StoreError};

use crate::common::{count, exec, open};

/// `backend` wrote `P-1` (v1) of `T-1` in `ws-1`; `review` is a reviewer whose checkout of it is `ws-2`, closed but not removed. `frontend` wrote `P-2` (v1) of `T-2`.
const SEED: &str = r#"
INSERT INTO agents (id, name, created_at) VALUES (1, 'backend', 0), (2, 'review', 0), (3, 'frontend', 0);
INSERT INTO workers (id, agent_id, name, created_at) VALUES (1, 1, 'backend', 0), (2, 2, 'review', 0), (3, 3, 'frontend', 0);
INSERT INTO tasks (id, number, title, created_by, created_at, updated_at) VALUES (1, 1, 'one', 'backend', 0, 0), (2, 2, 'two', 'frontend', 0, 0);
INSERT INTO revisions (id, number, hash, tree_hash, created_at) VALUES (1, 1, '0101010101010101010101010101010101010101010101010101010101010101', '0202020202020202020202020202020202020202020202020202020202020202', 0);
INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at) VALUES (1, 1, 1, 1, 'task', 'ws/t-1', 1, 'active', 0), (3, 3, 2, 3, 'task', 'ws/t-2', 1, 'active', 0);
INSERT INTO workspaces (id, number, task_id, worker_id, kind, path, base_revision_id, state, created_at, closed_at) VALUES (2, 2, 1, 2, 'task', 'ws/review-p-1', 1, 'archived', 0, 5);
INSERT INTO changesets (id, number, workspace_id, task_id, base_revision_id, tree_hash, message, stats, created_by, created_at) VALUES (1, 1, 1, 1, 1, '0303030303030303030303030303030303030303030303030303030303030303', 'm', '{"files_added":1,"files_modified":0,"files_deleted":0}', 'backend', 0), (2, 2, 3, 2, 1, '0404040404040404040404040404040404040404040404040404040404040404', 'm', '{"files_added":1,"files_modified":0,"files_deleted":0}', 'frontend', 0);
INSERT INTO proposals (id, number, task_id, author_worker_id, title, created_at, updated_at) VALUES (1, 1, 1, 1, 'p', 0, 0), (2, 2, 2, 3, 'q', 0, 0);
INSERT INTO proposal_versions (proposal_id, version, base_revision_id, tree_hash, head_changeset_id, created_by, created_at) VALUES (1, 1, 1, '0303030303030303030303030303030303030303030303030303030303030303', 1, 'backend', 0), (2, 1, 1, '0404040404040404040404040404040404040404040404040404040404040404', 2, 'frontend', 0);
"#;

const FIXED: [u8; 32] = [7; 32];

#[cfg(test)]
async fn seeded() -> (tempfile::TempDir, Store) {
    let (dir, _paths, store) = open().await;
    for statement in SEED.lines().filter(|line| !line.is_empty()) {
        exec(&store, statement).await.unwrap();
    }
    (dir, store)
}

#[cfg(test)]
fn p(number: u32) -> ProposalId {
    ProposalId::from_number(number).unwrap()
}

#[cfg(test)]
fn intent() -> ProposalIntent {
    ProposalIntent {
        summary: "Gives the page its title.".to_owned(),
        parts: vec![IntentPart {
            name: "Page".to_owned(),
            does: "Adds the title.".to_owned(),
            files: vec!["page.txt".to_owned()],
        }],
        ..ProposalIntent::default()
    }
}

#[cfg(test)]
fn pending<'a>(
    proposal: u32,
    files: &'a [String],
    intent: Option<&'a ProposalIntent>,
) -> NewPendingFix<'a> {
    NewPendingFix {
        proposal: p(proposal),
        version: 1,
        checkout: WorkspaceId::from_number(2).unwrap(),
        worker_id: 2,
        base: RevisionId::from_number(1).unwrap(),
        tree: ObjectHash::from_bytes(FIXED),
        evidence: "Review fixes by review on v1:\n- page.txt: the page had no title\nChecks:\nnone",
        intent,
        files,
        checks_changed: false,
    }
}

#[cfg(test)]
async fn insert(store: &Store, new: &NewPendingFix<'_>) -> Result<PendingFixInsert, StoreError> {
    store
        .write(async |tx| pending_fixes::insert(tx, new, Timestamp::from_millis(9).unwrap()).await)
        .await
}

#[cfg(test)]
fn files() -> Vec<String> {
    vec!["page.txt".to_owned()]
}

#[tokio::test]
async fn a_proposal_holds_one_pending_fix_that_reads_back_and_deletes() {
    let (_dir, store) = seeded().await;
    let files = files();
    let intent = intent();
    let first = pending(1, &files, Some(&intent));
    assert_eq!(
        insert(&store, &first).await.unwrap(),
        PendingFixInsert::Inserted
    );
    // A second fix of the same proposal never replaces the first.
    let other = ["other.txt".to_owned()];
    let second = NewPendingFix {
        files: &other,
        ..pending(1, &files, None)
    };
    assert_eq!(
        insert(&store, &second).await.unwrap(),
        PendingFixInsert::Exists
    );

    let row = pending_fixes::get(store.read(), p(1))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.version, 1);
    assert_eq!(row.checkout, WorkspaceId::from_number(2).unwrap());
    assert_eq!(row.worker.as_str(), "review");
    assert_eq!(row.worker_id, 2);
    assert_eq!(row.base, RevisionId::from_number(1).unwrap());
    assert_eq!(row.tree, ObjectHash::from_bytes(FIXED));
    assert_eq!(row.files, files);
    assert_eq!(row.intent, Some(intent));
    assert!(!row.checks_changed);
    assert_eq!(row.created_at, Timestamp::from_millis(9).unwrap());
    assert!(
        pending_fixes::get(store.read(), p(2))
            .await
            .unwrap()
            .is_none()
    );

    let deleted = store
        .write(async |tx| pending_fixes::delete(tx, p(1)).await)
        .await
        .unwrap();
    assert_eq!(deleted, Some(row));
    assert!(
        pending_fixes::get(store.read(), p(1))
            .await
            .unwrap()
            .is_none()
    );
    let again = store
        .write(async |tx| pending_fixes::delete(tx, p(1)).await)
        .await
        .unwrap();
    assert_eq!(again, None);
}

#[tokio::test]
async fn the_pending_fixes_list_by_the_author_of_their_proposal() {
    let (_dir, store) = seeded().await;
    let files = files();
    insert(&store, &pending(1, &files, None)).await.unwrap();
    insert(&store, &pending(2, &files, None)).await.unwrap();
    let of = async |name: Option<&str>| -> Vec<ProposalId> {
        let name = name.map(|name| AgentName::parse(name).unwrap());
        pending_fixes::list_by_author(store.read(), name.as_ref())
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.proposal)
            .collect()
    };
    assert_eq!(of(Some("backend")).await, vec![p(1)]);
    assert_eq!(of(Some("frontend")).await, vec![p(2)]);
    assert!(of(Some("review")).await.is_empty());
    assert_eq!(of(None).await, vec![p(1), p(2)]);
}

#[tokio::test]
async fn a_fix_of_a_missing_proposal_checkout_or_revision_is_refused() {
    let (_dir, store) = seeded().await;
    let files = files();
    for new in [
        pending(9, &files, None),
        NewPendingFix {
            checkout: WorkspaceId::from_number(9).unwrap(),
            ..pending(1, &files, None)
        },
        NewPendingFix {
            base: RevisionId::from_number(9).unwrap(),
            ..pending(1, &files, None)
        },
    ] {
        let refused = insert(&store, &new).await.unwrap_err();
        assert!(matches!(refused, StoreError::Invalid(_)), "{refused}");
    }
    assert_eq!(
        count(&store, "SELECT COUNT(*) FROM pending_review_fixes").await,
        0
    );
}

/// One row as SQL, with `column` replaced by `value`.
#[cfg(test)]
fn row_with(column: &str, value: &str) -> String {
    let mut values = vec![
        ("proposal_id", "1".to_owned()),
        ("version", "1".to_owned()),
        ("checkout_id", "2".to_owned()),
        ("worker_id", "2".to_owned()),
        ("base_revision_id", "1".to_owned()),
        ("tree_hash", "'t9'".to_owned()),
        ("evidence", "'checked'".to_owned()),
        ("intent", "NULL".to_owned()),
        ("files", "'[\"page.txt\"]'".to_owned()),
        ("checks_changed", "0".to_owned()),
        ("created_at", "1".to_owned()),
    ];
    for (name, current) in &mut values {
        if *name == column {
            *current = value.to_owned();
        }
    }
    let names: Vec<&str> = values.iter().map(|(name, _)| *name).collect();
    let values: Vec<&str> = values.iter().map(|(_, value)| value.as_str()).collect();
    format!(
        "INSERT INTO pending_review_fixes ({}) VALUES ({})",
        names.join(", "),
        values.join(", ")
    )
}

#[tokio::test]
async fn the_database_refuses_a_row_that_breaks_a_key_or_a_check() {
    let (_dir, store) = seeded().await;
    for (column, value) in [
        ("proposal_id", "9"),
        ("version", "2"),
        ("checkout_id", "9"),
        ("worker_id", "9"),
        ("base_revision_id", "9"),
        ("tree_hash", "NULL"),
        ("evidence", "''"),
        ("intent", "'not json'"),
        ("intent", "'{\"parts\": []}'"),
        ("files", "'not json'"),
        ("files", "'{}'"),
        ("files", "'[]'"),
        ("checks_changed", "2"),
        ("created_at", "NULL"),
    ] {
        let refused = exec(&store, &row_with(column, value)).await;
        assert!(refused.is_err(), "{column} = {value} was stored");
    }
    exec(&store, &row_with("intent", "NULL")).await.unwrap();
    let again = exec(&store, &row_with("intent", "NULL")).await.unwrap_err();
    assert!(again.unique_violation(), "{again}");
}

#[tokio::test]
async fn a_pending_tree_is_a_gc_root_and_its_checkout_stays_until_the_fix_is_gone() {
    let (_dir, store) = seeded().await;
    let files = files();
    let tree = ObjectHash::from_bytes(FIXED);
    let checkout = WorkspaceId::from_number(2).unwrap();
    let listed = async || -> bool {
        closed_directories(store.read(), Some(checkout), None)
            .await
            .unwrap()
            .iter()
            .any(|closed| closed.id == checkout)
    };
    assert!(!gc_roots(store.read()).await.unwrap().contains(&tree));
    assert!(listed().await);

    insert(&store, &pending(1, &files, None)).await.unwrap();
    assert!(gc_roots(store.read()).await.unwrap().contains(&tree));
    assert!(!listed().await);

    store
        .write(async |tx| pending_fixes::delete(tx, p(1)).await)
        .await
        .unwrap();
    assert!(!gc_roots(store.read()).await.unwrap().contains(&tree));
    assert!(listed().await);
}

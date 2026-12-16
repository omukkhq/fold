pub mod agents;
pub mod error;
pub mod events;
pub mod messages;
pub mod projects;
pub mod reviews;
pub mod tasks;
pub mod workspaces;

/// 32 bytes from the OS random source as URL-safe base64, for secrets and opaque references.
fn random_secret() -> Result<String, fold_core::FoldError> {
    use base64::Engine as _;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    let mut secret = [0_u8; 32];
    getrandom::fill(&mut secret).map_err(|error| {
        fold_core::FoldError::new(
            fold_core::codes::INTERNAL_ERROR,
            format!("the OS random source failed: {error}"),
        )
    })?;
    Ok(URL_SAFE_NO_PAD.encode(secret))
}

/// The error a fired failpoint returns, as a crash at that point would stop the command.
#[cfg(feature = "failpoints")]
pub(crate) fn fired(name: &str) -> fold_core::FoldError {
    fold_core::FoldError::new(fold_core::codes::FAILPOINT, format!("{name} fired"))
}

/// The time of a worker restart, which moves an existing row's `started_at`, and of every row the owed-work queries compare with `started_at` (reviews, conflicted integrations, ended check runs, send-backs, proposal versions and review-again requests), read on the writer inside the transaction that writes it: the clock, but at least 1 ms after the newest `started_at`. The owed-work queries count a row as owed when its time is greater than `started_at`. So a row that commits after a start gets a greater time even when the clock reads the same millisecond or steps back, and a restart, which reads the same clock later, lands at or after every row that committed before it, so an equal time means the row came first. The first start of a new reviewer takes the same floor, since versions of its proposals can be dated by it. The first start of a new agent of another role reads the clock in its own transaction without it: no rows of that agent's own work come before its start, except a review of a proposal a new task worker takes over, which at worst resumes it once more. A clock that steps back can likewise resume a worker once more for work it was told; it never leaves work unowed.
pub(crate) async fn start_ordered_now(
    tx: &mut fold_store::WriteTx,
    clock: &dyn fold_core::Clock,
) -> Result<fold_core::Timestamp, fold_store::StoreError> {
    let now = clock.now();
    let newest = fold_store::agents::newest_process_start(tx.conn()).await?;
    Ok(newest
        .and_then(|newest| newest.checked_add(std::time::Duration::from_millis(1)))
        .map_or(now, |after| now.max(after)))
}

/// A listing's `limit`: 0 is refused with `invalid_request`, a value over `max` is lowered to it, and `None` stays `None` for the listing's own default.
pub(crate) fn page_limit(
    limit: Option<u32>,
    max: u32,
) -> Result<Option<u32>, fold_core::FoldError> {
    match limit {
        Some(0) => Err(fold_core::FoldError::new(
            fold_core::codes::INVALID_REQUEST,
            "limit must be at least 1",
        )
        .with_details([("field", serde_json::json!("limit"))])
        .with_hint("leave out limit for the default page, or pass a limit of 1 or more")),
        limit => Ok(limit.map(|limit| limit.min(max))),
    }
}

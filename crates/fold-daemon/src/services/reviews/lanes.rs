use std::sync::Arc;

use fold_core::events::types;
use fold_core::object::ObjectHash;
use fold_core::reviews::Verdict;
use fold_core::reviews::checks::{ChecksFile, Lane};
use fold_core::reviews::lanes::{LaneMember, LanePlace, RefreshEnd, lane_places, refresh_end};
use fold_core::{Actor, FoldError, HumanName, NewEvent, ProposalId, RevisionId, TaskId, codes};
use fold_store::reviews::{self, ProposalState};
use fold_store::{StoreError, workspaces};
use serde_json::json;

use super::conflicts::{ConflictedReason, conflicted_reason};
use super::queue::IntegrationQueue;
use super::{ProposalFilter, ProposalListing, ProposalSummary, ReviewError, ReviewService};
use crate::services::events::EventBuffer;
use crate::services::tasks::recompute;
use crate::services::workspaces::StoredChecks;

impl ReviewService {
    /// main's own `fold-checks.toml`, whose [`lanes_of`] place every member, so one definition orders a lane whatever a proposal's own copy of the file says.
    async fn main_checks(&self) -> Result<Arc<StoredChecks>, ReviewError> {
        let head = workspaces::head(self.store.read())
            .await?
            .ok_or(StoreError::Corrupt("refs.main"))?;
        Ok(self.workspaces.stored_checks(head.tree_hash).await?)
    }

    /// The place of every open proposal whose current version changes a path of one of main's lanes, from the paths the version changes against its own base and the time of the proposal's first approval on any version.
    pub(crate) async fn lane_places(&self) -> Result<Vec<LanePlace>, ReviewError> {
        let checks = self.main_checks().await?;
        let Some(file) = lanes_of(&checks) else {
            return Ok(Vec::new());
        };
        let read = self.store.read();
        let mut targets = Vec::new();
        {
            // One connection for the rows of every proposal, given back before any tree is read.
            let mut conn = read.acquire().await.map_err(StoreError::from)?;
            for row in reviews::list_proposals(&mut *conn, Some(ProposalState::Open), None).await? {
                if let Some(target) = reviews::review_target(&mut *conn, row.id).await? {
                    targets.push((row.id, target));
                }
            }
        }
        let mut placed = Vec::new();
        for (proposal, target) in targets {
            if let Some(lane) = self
                .lane_of_change(file, target.base_tree, target.tree)
                .await?
            {
                placed.push((proposal, lane));
            }
        }
        if placed.is_empty() {
            return Ok(Vec::new());
        }
        let mut members = Vec::with_capacity(placed.len());
        let mut conn = read.acquire().await.map_err(StoreError::from)?;
        for (proposal, lane) in placed {
            let first_approval = reviews::list_reviews(&mut *conn, proposal)
                .await?
                .into_iter()
                .filter(|review| review.verdict == Verdict::Approve)
                .map(|review| review.created_at)
                .min();
            members.push(LaneMember {
                proposal,
                lane: lane.name.clone(),
                first_approval,
            });
        }
        Ok(lane_places(&members))
    }

    async fn lane_of_change<'a>(
        &self,
        file: &'a ChecksFile,
        base: ObjectHash,
        tree: ObjectHash,
    ) -> Result<Option<&'a Lane>, ReviewError> {
        let changed = self.workspaces.tree_changes(base, tree).await?;
        Ok(file.lane_of(&changed))
    }

    /// The place of `proposal` when it waits behind another member of its lane.
    pub(super) async fn lane_hold(
        &self,
        proposal: ProposalId,
    ) -> Result<Option<LanePlace>, ReviewError> {
        Ok(self
            .lane_places()
            .await?
            .into_iter()
            .find(|place| place.proposal == proposal && place.held()))
    }

    /// The lane of `proposal` when main moved in it since the version's base: the version changes a path of a lane of main, and main's head `head_tree` differs from the version's base in a path of that lane, such as a member that integrated first. `None` for a proposal outside every lane and for a lane main did not move in.
    pub(super) async fn moved_lane(
        &self,
        proposal: ProposalId,
        head_tree: ObjectHash,
    ) -> Result<Option<String>, ReviewError> {
        Ok(self
            .moved_lane_with_refresh(proposal, head_tree)
            .await?
            .map(|moved| moved.lane))
    }

    /// The lane main moved in since the version's base, as [`ReviewService::moved_lane`] finds it, when that lane names a `refresh`: the version goes to its approving reviewer to redo the step on the new main instead of starting its integration run.
    pub(super) async fn refresh_due(
        &self,
        proposal: ProposalId,
        head_tree: ObjectHash,
    ) -> Result<Option<MovedLane>, ReviewError> {
        Ok(self
            .moved_lane_with_refresh(proposal, head_tree)
            .await?
            .filter(|moved| moved.refresh.is_some()))
    }

    /// [`ReviewService::moved_lane`] with the lane's `refresh` text.
    pub(super) async fn moved_lane_with_refresh(
        &self,
        proposal: ProposalId,
        head_tree: ObjectHash,
    ) -> Result<Option<MovedLane>, ReviewError> {
        let checks = self.main_checks().await?;
        let Some(file) = lanes_of(&checks) else {
            return Ok(None);
        };
        let Some(target) = reviews::review_target(self.store.read(), proposal).await? else {
            return Ok(None);
        };
        let Some(lane) = self
            .lane_of_change(file, target.base_tree, target.tree)
            .await?
        else {
            return Ok(None);
        };
        let moved = self
            .workspaces
            .tree_changes(target.base_tree, head_tree)
            .await?;
        Ok(moved
            .iter()
            .any(|path| lane.matches(path))
            .then(|| MovedLane {
                lane: lane.name.clone(),
                refresh: lane.refresh.clone(),
            }))
    }
}

/// The checks file of `checks` when it names a lane; `None` without a file, for an invalid one and for one without a `[[serial]]` table.
fn lanes_of(checks: &StoredChecks) -> Option<&ChecksFile> {
    checks.file.as_ref().filter(|file| !file.lanes.is_empty())
}

/// A lane that main moved in since a version's base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct MovedLane {
    pub lane: String,
    /// The lane's `refresh` text: the step the approving reviewer redoes on the new main.
    pub refresh: Option<String>,
}

impl ReviewService {
    /// The proposals of `filter` with the place of each lane member among all open proposals and the automatic integration queue.
    pub async fn list_proposals_in_lanes(
        &self,
        filter: ProposalFilter,
    ) -> Result<(Vec<ProposalSummary>, Vec<LanePlace>, IntegrationQueue), ReviewError> {
        let proposals = self.list_proposals(filter).await?;
        let lanes = self.lane_places().await?;
        let queue = self.integration_queue_in(&lanes).await?;
        Ok((proposals, lanes, queue))
    }

    /// [`ReviewService::list_proposals_for`] with the place of each lane member among all open proposals and the reason of each listed open proposal flagged `conflicted`.
    pub async fn list_proposals_in_lanes_for(
        &self,
        filter: ProposalFilter,
        human: Option<&HumanName>,
    ) -> Result<LaneListing, ReviewError> {
        let listing = self.list_proposals_for(filter, human).await?;
        let lanes = self.lane_places().await?;
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        let mut conflicted = Vec::new();
        for summary in &listing.proposals {
            if summary.state != ProposalState::Open || !summary.conflicted {
                continue;
            }
            if let Some(reason) =
                conflicted_reason(&mut read, summary.id, summary.current_version).await?
            {
                conflicted.push((summary.id, reason));
            }
        }
        read.commit().await.map_err(StoreError::from)?;
        let queue = self.integration_queue_in(&lanes).await?;
        Ok(LaneListing {
            listing,
            lanes,
            conflicted,
            queue,
        })
    }

    /// The places of the open lane members that wait for a reviewer's fix on main: flagged with a conflict, or with failed integration checks after their lane moved.
    pub async fn lane_fixes(&self) -> Result<Vec<LanePlace>, ReviewError> {
        let places = self.lane_places().await?;
        let mut fixes = Vec::new();
        for place in places {
            let row = reviews::get_proposal(self.store.read(), place.proposal).await?;
            if row.is_some_and(|row| row.state == ProposalState::Open && row.conflicted) {
                fixes.push(place);
            }
        }
        Ok(fixes)
    }
}

/// An open proposal flagged for its lane's refresh: the version and the lane its hold names.
struct RefreshHold {
    proposal: ProposalId,
    task: TaskId,
    version: u32,
    lane: String,
}

impl ReviewService {
    /// Ends the hold of each open proposal flagged for its lane's refresh that main's `fold-checks.toml` no longer asks for: [`ReviewService::refresh_due`], the rule that records a refresh, finds none due for the version on the current main. [`refresh_end`] names why from main's lane of the name the hold names: gone, without a `refresh`, or not moved since the version's base. Each end is one write that clears the flag and appends `proposal.lane_refresh_ended`, so the automatic integration takes the version again; its own merge records a refresh again when one is due on a later main. A content conflict and a lane's failed integration checks keep their flag, and nothing ends while main's checks file is invalid. Returns the proposals whose hold ended.
    pub async fn end_lane_refreshes(&self) -> Result<Vec<ProposalId>, ReviewError> {
        let holds = self.refresh_holds().await?;
        if holds.is_empty() {
            return Ok(Vec::new());
        }
        let head = workspaces::head(self.store.read())
            .await?
            .ok_or(StoreError::Corrupt("refs.main"))?;
        let checks = self.workspaces.stored_checks(head.tree_hash).await?;
        if checks.is_invalid() {
            return Ok(Vec::new());
        }
        let mut ended = Vec::new();
        for hold in holds {
            let lane = checks
                .file
                .as_ref()
                .and_then(|file| file.lanes.iter().find(|lane| lane.name == hold.lane));
            let due = self
                .refresh_due(hold.proposal, head.tree_hash)
                .await?
                .is_some();
            let Some(end) = refresh_end(lane, due) else {
                continue;
            };
            if self.record_refresh_end(&hold, end, head.number).await? {
                ended.push(hold.proposal);
            }
        }
        Ok(ended)
    }

    /// The open proposals flagged for their lane's refresh, in number order.
    async fn refresh_holds(&self) -> Result<Vec<RefreshHold>, ReviewError> {
        let mut read = self.store.read().begin().await.map_err(StoreError::from)?;
        let open = reviews::list_proposals(&mut *read, Some(ProposalState::Open), None).await?;
        let mut holds = Vec::new();
        for row in open.into_iter().filter(|row| row.conflicted) {
            if let Some(ConflictedReason::LaneRefresh { lane, .. }) =
                conflicted_reason(&mut read, row.id, row.current_version).await?
            {
                holds.push(RefreshHold {
                    proposal: row.id,
                    task: row.task,
                    version: row.current_version,
                    lane,
                });
            }
        }
        read.commit().await.map_err(StoreError::from)?;
        Ok(holds)
    }

    /// Clears the flag of `hold` with `proposal.lane_refresh_ended` in one write, by fold. False, with nothing written, when main moved past `main`, or the version is no longer flagged for that lane's refresh, so the next move of main decides again.
    async fn record_refresh_end(
        &self,
        hold: &RefreshHold,
        end: RefreshEnd,
        main: RevisionId,
    ) -> Result<bool, ReviewError> {
        let clock = &*self.clock;
        let mut buffer = EventBuffer::new();
        let ended = self
            .store
            .write(async |tx| {
                let now = crate::services::start_ordered_now(tx, clock).await?;
                if workspaces::main_head(tx.conn()).await? != Some(main) {
                    return Ok(false);
                }
                let still_held = matches!(
                    conflicted_reason(tx.conn(), hold.proposal, hold.version).await?,
                    Some(ConflictedReason::LaneRefresh { ref lane, .. }) if *lane == hold.lane
                );
                if !still_held
                    || !reviews::clear_conflicted(tx, hold.proposal, hold.version, now).await?
                {
                    return Ok(false);
                }
                let event = NewEvent::new(
                    types::PROPOSAL_LANE_REFRESH_ENDED,
                    Actor::System.event_actor(),
                )?
                .task(hold.task)
                .proposal(hold.proposal)
                .revision(main)
                .data(json!({
                    "proposal": hold.proposal.to_string(),
                    "version": hold.version,
                    "lane": hold.lane,
                    "reason": end.as_str(),
                    "main_revision": main.to_string(),
                }))?;
                buffer.append(tx, &event, now).await?;
                buffer.extend(recompute(tx, &[hold.task], now).await?.events);
                Ok::<_, ReviewError>(true)
            })
            .await?;
        if ended {
            self.bus.publish(buffer);
            tracing::info!(proposal = %hold.proposal, version = hold.version, revision = %main, reason = end.as_str(), "main no longer asks for the lane's refresh; the proposal goes back into the integration queue");
        }
        Ok(ended)
    }
}

/// A proposal listing with what the lanes and the handoffs add to it.
#[derive(Debug, Clone)]
pub struct LaneListing {
    pub listing: ProposalListing,
    /// The place of every open lane member, listed or not.
    pub lanes: Vec<LanePlace>,
    /// The reason of each listed open proposal flagged `conflicted`.
    pub conflicted: Vec<(ProposalId, ConflictedReason)>,
    /// The automatic integration queue of the whole project, listed or not.
    pub queue: IntegrationQueue,
}

/// The refusal of an integration of a lane member behind the front: `invalid_request` with the reason `lane_held`, the lane and the position.
pub(super) fn lane_held_refusal(place: &LanePlace) -> FoldError {
    let reason = place.reason().unwrap_or_default();
    FoldError::new(
        codes::INVALID_REQUEST,
        format!(
            "{} waits for its turn in {reason}, so fold did not integrate it",
            place.proposal
        ),
    )
    .with_details([
        ("reason", json!("lane_held")),
        ("proposal", json!(place.proposal.to_string())),
        ("lane", json!(place.lane)),
        ("position", json!(place.position)),
    ])
    .with_hint("the members of a lane integrate one at a time in the order of their first approval; fold integrates this one when the members ahead of it are integrated or closed")
}

/// The note on a conflict or a failed integration check of a lane member, for the reviewer that fixes it and for the review lead.
pub(crate) fn lane_moved_note(lane: &str) -> String {
    format!(
        "Lane {lane} moved: another member of the lane integrated after this version was made, so fix it on the new main."
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_refusal_names_the_lane_and_the_position() {
        let place = LanePlace {
            proposal: ProposalId::from_number(7).unwrap(),
            lane: "migrations".to_owned(),
            position: Some(2),
            ahead: 1,
        };
        let error = lane_held_refusal(&place);
        assert_eq!(error.code(), codes::INVALID_REQUEST);
        assert!(
            error
                .message()
                .contains("P-7 waits for its turn in lane migrations, position 2")
        );
        let details = serde_json::to_value(error.details()).unwrap();
        assert_eq!(details["reason"], "lane_held");
        assert_eq!(details["position"], 2);
        assert!(lane_moved_note("migrations").starts_with("Lane migrations moved"));
    }
}

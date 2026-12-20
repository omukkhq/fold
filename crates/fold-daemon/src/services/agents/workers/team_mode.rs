use fold_core::events::types;
use fold_core::policy::{self, TeamMode};
use fold_core::{Actor, FoldError, NewEvent, Timestamp};
use fold_store::agents;
use serde_json::json;

use super::super::{AgentError, AgentService};
use crate::services::events::EventBuffer;

/// The project's team mode, and who chose it and when; `set` is `None` for a project that never chose, which uses the standard team.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamModeState {
    pub mode: TeamMode,
    /// The event actor label of the person and the time of the newest choice.
    pub set: Option<(String, Timestamp)>,
}

impl AgentService {
    pub async fn team_mode(&self) -> Result<TeamModeState, AgentError> {
        Ok(match agents::team_mode(self.store.read()).await? {
            Some(row) => TeamModeState {
                mode: row.mode,
                set: Some((row.set_by, row.set_at)),
            },
            None => TeamModeState {
                mode: TeamMode::default(),
                set: None,
            },
        })
    }

    /// A named human chooses the team mode: the choice and `team_mode.changed` go in one transaction, so it outlives a restart and the start queue reads it at its next pass. A worker that runs keeps running when the mode changes; a waiting start that the new mode refuses drops at the queue's next pass. Choosing the mode the project has already changes nothing and appends no event.
    pub async fn set_team_mode(
        &self,
        actor: &Actor,
        mode: TeamMode,
    ) -> Result<TeamModeState, AgentError> {
        let starter = self.starter(actor).await?;
        policy::can_set_team_mode(&starter).map_err(FoldError::from)?;
        let by = actor.event_actor();
        let now = self.clock.now();
        let mut buffer = EventBuffer::new();
        self.store
            .write(async |tx| {
                let old = agents::team_mode(tx.conn())
                    .await?
                    .map(|row| row.mode)
                    .unwrap_or_default();
                if old == mode {
                    return Ok::<_, AgentError>(());
                }
                agents::record_team_mode(tx, mode, by.as_str(), now).await?;
                let event = NewEvent::new(types::TEAM_MODE_CHANGED, by.clone())?
                    .data(json!({"mode": mode.as_str(), "old": old.as_str()}))?;
                buffer.append(tx, &event, now).await?;
                Ok(())
            })
            .await?;
        self.bus.publish(buffer);
        self.team_mode().await
    }
}

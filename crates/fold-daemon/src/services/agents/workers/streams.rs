use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use fold_core::stall::OpenCall;
use fold_core::{AgentName, Timestamp};

use super::output::{Activity, ToolEvent};
use crate::support::lock;

/// What the supervisor reads of each running worker process's output, by the service clock, for the stall rule: the time of its newest line and the calls of its own turn that have no result yet. A subagent's lines count as output, but only the worker's own calls open and end. It lives in memory only, so a daemon that starts again counts from its start.
#[derive(Debug, Default)]
pub struct WorkerStreams {
    agents: Mutex<HashMap<AgentName, Stream>>,
    /// The workers that a daemon start runs again and that wait for their resume group, with the time each began to wait. Their rows keep a running state without a process meanwhile.
    queued: Mutex<HashMap<AgentName, Timestamp>>,
}

#[derive(Debug)]
struct Stream {
    /// The process the entry belongs to, so the end of an older process never removes a newer one's.
    generation: u64,
    last_output_at: Timestamp,
    /// By the runtime's id of the call.
    open: BTreeMap<String, OpenCall>,
}

/// A running process's stream as the stall rule reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamFacts {
    pub last_output_at: Timestamp,
    /// The oldest open call.
    pub open_call: Option<OpenCall>,
}

impl WorkerStreams {
    /// A process of `agent` started at `at`; it replaces whatever an older process left.
    pub(crate) fn started(&self, agent: &AgentName, generation: u64, at: Timestamp) {
        lock(&self.queued).remove(agent);
        lock(&self.agents).insert(
            agent.clone(),
            Stream {
                generation,
                last_output_at: at,
                open: BTreeMap::new(),
            },
        );
    }

    /// Every output advances the clock, including activity within a nested call.
    pub(super) fn line(
        &self,
        agent: &AgentName,
        generation: u64,
        at: Timestamp,
        activity: Activity,
    ) {
        let mut agents = lock(&self.agents);
        let Some(stream) = agents
            .get_mut(agent)
            .filter(|stream| stream.generation == generation)
        else {
            return;
        };
        stream.last_output_at = stream.last_output_at.max(at);
        match activity {
            Activity::Tools {
                nested: false,
                calls,
            } => {
                for call in calls {
                    match call {
                        ToolEvent::Opened { id, kind, .. } => {
                            stream
                                .open
                                .entry(id)
                                .or_insert(OpenCall { kind, since: at });
                        }
                        ToolEvent::Closed { id } => {
                            stream.open.remove(&id);
                        }
                    }
                }
            }
            // Cancellation can leave a call without an individual close.
            Activity::Settled => stream.open.clear(),
            Activity::Output | Activity::Tools { nested: true, .. } => {}
        }
    }

    /// The process `generation` of `agent` ended.
    pub(crate) fn ended(&self, agent: &AgentName, generation: u64) {
        let mut agents = lock(&self.agents);
        if agents
            .get(agent)
            .is_some_and(|stream| stream.generation == generation)
        {
            agents.remove(agent);
        }
    }

    /// `agent` waits for its resume group since `at`.
    pub(crate) fn queue(&self, agent: &AgentName, at: Timestamp) {
        lock(&self.queued).entry(agent.clone()).or_insert(at);
    }

    /// `agent` waits for its resume group no more.
    pub(crate) fn unqueue(&self, agent: &AgentName) {
        lock(&self.queued).remove(agent);
    }

    /// Since when `agent` waits for its resume group; `None` when it does not wait.
    pub fn queued_since(&self, agent: &AgentName) -> Option<Timestamp> {
        lock(&self.queued).get(agent).copied()
    }

    /// The stream of the running process of `agent`; `None` when no process of it started since the daemon did.
    pub fn facts(&self, agent: &AgentName) -> Option<StreamFacts> {
        let agents = lock(&self.agents);
        let stream = agents.get(agent)?;
        Some(StreamFacts {
            last_output_at: stream.last_output_at,
            open_call: stream.open.values().min_by_key(|call| call.since).copied(),
        })
    }
}

#[cfg(test)]
mod tests {
    use fold_core::stall::CallKind;

    use super::*;

    fn at(millis: i64) -> Timestamp {
        Timestamp::from_millis(millis).unwrap()
    }

    fn opened(id: &str, kind: CallKind, nested: bool) -> Activity {
        Activity::Tools {
            nested,
            calls: vec![ToolEvent::Opened {
                id: id.to_owned(),
                kind,
                may_write: true,
            }],
        }
    }

    fn closed(id: &str, nested: bool) -> Activity {
        Activity::Tools {
            nested,
            calls: vec![ToolEvent::Closed { id: id.to_owned() }],
        }
    }

    #[test]
    fn a_call_is_open_from_its_use_to_its_result_and_every_line_is_output() {
        let streams = WorkerStreams::default();
        let agent = AgentName::parse("web-worker").unwrap();
        assert_eq!(streams.facts(&agent), None);
        streams.started(&agent, 1, at(0));
        assert_eq!(
            streams.facts(&agent),
            Some(StreamFacts {
                last_output_at: at(0),
                open_call: None
            })
        );
        streams.line(&agent, 1, at(10), opened("a", CallKind::Command, false));
        streams.line(&agent, 1, at(20), opened("b", CallKind::Subagent, false));
        streams.line(&agent, 1, at(25), opened("c", CallKind::Tool, true));
        streams.line(&agent, 1, at(30), closed("a", true));
        let facts = streams.facts(&agent).unwrap();
        assert_eq!(facts.last_output_at, at(30));
        assert_eq!(
            facts.open_call,
            Some(OpenCall {
                kind: CallKind::Command,
                since: at(10)
            }),
            "the oldest call; a subagent's own call opens nothing"
        );
        streams.line(&agent, 1, at(40), closed("a", false));
        assert_eq!(
            streams.facts(&agent).unwrap().open_call,
            Some(OpenCall {
                kind: CallKind::Subagent,
                since: at(20)
            })
        );
        streams.line(&agent, 1, at(45), closed("b", false));
        assert_eq!(streams.facts(&agent).unwrap().open_call, None);
        streams.line(&agent, 1, at(46), opened("d", CallKind::Tool, false));
        streams.line(&agent, 1, at(50), Activity::Settled);
        assert_eq!(
            streams.facts(&agent),
            Some(StreamFacts {
                last_output_at: at(50),
                open_call: None
            }),
            "the turn's result ends its calls"
        );
    }

    #[test]
    fn repeated_tool_frames_do_not_restart_the_stall_deadline() {
        let streams = WorkerStreams::default();
        let agent = AgentName::parse("web-worker").unwrap();
        streams.started(&agent, 1, at(0));
        streams.line(&agent, 1, at(10), opened("a", CallKind::Command, false));
        streams.line(&agent, 1, at(20), opened("a", CallKind::Command, false));
        streams.line(&agent, 1, at(30), Activity::Output);
        streams.line(&agent, 1, at(15), closed("other", false));
        let facts = streams.facts(&agent).unwrap();
        assert_eq!(facts.last_output_at, at(30));
        assert_eq!(facts.open_call.unwrap().since, at(10));
    }

    #[test]
    fn only_the_current_process_changes_the_stream() {
        let streams = WorkerStreams::default();
        let agent = AgentName::parse("web-worker").unwrap();
        streams.started(&agent, 1, at(0));
        streams.started(&agent, 2, at(5));
        streams.line(&agent, 1, at(10), opened("a", CallKind::Command, false));
        assert_eq!(streams.facts(&agent).unwrap().open_call, None);
        assert_eq!(streams.facts(&agent).unwrap().last_output_at, at(5));
        streams.ended(&agent, 1);
        assert!(streams.facts(&agent).is_some(), "an older end keeps it");
        streams.ended(&agent, 2);
        assert_eq!(streams.facts(&agent), None);
        streams.line(&agent, 2, at(20), closed("a", false));
        assert_eq!(streams.facts(&agent), None);
    }

    #[test]
    fn a_worker_waits_for_its_group_until_it_starts_or_leaves() {
        let streams = WorkerStreams::default();
        let agent = AgentName::parse("web-worker").unwrap();
        assert_eq!(streams.queued_since(&agent), None);
        streams.queue(&agent, at(0));
        streams.queue(&agent, at(5));
        assert_eq!(
            streams.queued_since(&agent),
            Some(at(0)),
            "the first wait counts"
        );
        streams.started(&agent, 1, at(10));
        assert_eq!(streams.queued_since(&agent), None);
        streams.queue(&agent, at(20));
        streams.unqueue(&agent);
        assert_eq!(streams.queued_since(&agent), None);
    }
}

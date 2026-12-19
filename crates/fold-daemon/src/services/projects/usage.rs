use fold_core::Timestamp;
use fold_core::cost::{Amount, LoginPart};
use fold_store::projects;

use super::ProjectError;
use crate::daemon::DaemonState;
use crate::projects::Slot;

/// One project's turns on one login part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectShare {
    pub slug: String,
    pub name: String,
    pub amount: Amount,
    /// False when the project's turns on the part reported no cost, so `amount`'s cost is unknown rather than zero.
    pub cost_reported: bool,
}

/// What one login part ran across the open projects: its total and each project's share. Projects never share a worker, so the workers add up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionUsage {
    pub part: LoginPart,
    /// The sum of `projects`; its cost counts only the shares whose cost is known.
    pub total: Amount,
    /// False when no share's cost is known.
    pub cost_reported: bool,
    /// The most expensive first, then by slug.
    pub projects: Vec<ProjectShare>,
}

/// The usage of every login part on the host, across the same registered projects that the project list shows. A shared project's socket does not serve it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostUsage {
    /// The most expensive first.
    pub connections: Vec<ConnectionUsage>,
    /// The registered projects in fold whose turns are not counted, because the daemon has them not open or could not read their store, by slug.
    pub not_counted: Vec<String>,
}

/// Each login part's turns since `since`, or of all time, across the open projects: a turn counts for the launch that ran it, never for a project's current selection, so a switch in one project leaves the earlier turns under the connection that ran them. A removed project is left out; one that is in fold but not open, or whose store cannot be read, is named in `not_counted`.
pub async fn connection_usage(
    state: &DaemonState,
    since: Option<Timestamp>,
) -> Result<HostUsage, ProjectError> {
    let registrations = projects::list_registrations(state.registry.read()).await?;
    let mut connections: Vec<ConnectionUsage> = Vec::new();
    let mut not_counted = Vec::new();
    for registration in registrations {
        if registration.removed_at.is_some() {
            continue;
        }
        let row = registration.row;
        let Some(Slot::Open(handle)) = state.projects.slot(&row.slug) else {
            not_counted.push(row.slug);
            continue;
        };
        let parts = match handle.agents().login_usage(since).await {
            Ok(parts) => parts,
            Err(error) => {
                tracing::warn!(project = %row.slug, code = error.log_code(), "the usage of the project could not be read");
                not_counted.push(row.slug);
                continue;
            }
        };
        for usage in parts {
            // An unknown cost is no zero: the total adds only the known ones.
            let counted = Amount {
                cost_micro_usd: if usage.cost_reported {
                    usage.amount.cost_micro_usd
                } else {
                    0
                },
                ..usage.amount
            };
            let share = ProjectShare {
                slug: row.slug.clone(),
                name: row.name.clone(),
                amount: usage.amount,
                cost_reported: usage.cost_reported,
            };
            match connections
                .iter_mut()
                .find(|entry| entry.part == usage.part)
            {
                Some(entry) => {
                    entry.total = plus(entry.total, counted);
                    entry.cost_reported |= usage.cost_reported;
                    entry.projects.push(share);
                }
                None => connections.push(ConnectionUsage {
                    part: usage.part,
                    total: counted,
                    cost_reported: usage.cost_reported,
                    projects: vec![share],
                }),
            }
        }
    }
    for entry in &mut connections {
        entry.projects.sort_by(|a, b| {
            b.amount
                .cost_micro_usd
                .cmp(&a.amount.cost_micro_usd)
                .then_with(|| a.slug.cmp(&b.slug))
        });
    }
    connections.sort_by(|a, b| {
        b.total
            .cost_micro_usd
            .cmp(&a.total.cost_micro_usd)
            .then_with(|| a.part.cmp(&b.part))
    });
    Ok(HostUsage {
        connections,
        not_counted,
    })
}

fn plus(a: Amount, b: Amount) -> Amount {
    Amount {
        cost_micro_usd: a.cost_micro_usd.saturating_add(b.cost_micro_usd),
        tokens: a.tokens.plus(b.tokens),
        turns: a.turns.saturating_add(b.turns),
        workers: a.workers.saturating_add(b.workers),
    }
}

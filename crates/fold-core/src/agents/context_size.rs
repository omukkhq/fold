use crate::Role;

/// The context of a turn's caller requests, each the input, cache read and cache write of one request: its first request, and its largest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnContext {
    pub first: u64,
    pub peak: u64,
}

impl TurnContext {
    /// The context after one more request of the turn.
    #[must_use]
    pub fn with_request(context: Option<Self>, tokens: u64) -> Self {
        match context {
            None => Self {
                first: tokens,
                peak: tokens,
            },
            Some(seen) => Self {
                first: seen.first,
                peak: seen.peak.max(tokens),
            },
        }
    }
}

/// A turn's cache writes by the lifetime the runtime wrote them for.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheWrites {
    pub five_minutes: u64,
    pub one_hour: u64,
}

impl CacheWrites {
    /// The split of `total` cache writes, or `None` when the parts do not add up to it, so a split the runtime reported in part is never stored.
    pub fn of(five_minutes: u64, one_hour: u64, total: u64) -> Option<Self> {
        (five_minutes.checked_add(one_hour) == Some(total)).then_some(Self {
            five_minutes,
            one_hour,
        })
    }
}

/// What one stored turn measured of its context; `None` where the turn did not report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnContextFacts {
    pub role: Role,
    pub context: Option<TurnContext>,
    pub cache_writes: Option<CacheWrites>,
}

/// The median, the 90th percentile and the largest of some sizes, each one of the sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spread {
    pub median: u64,
    pub p90: u64,
    pub max: u64,
}

impl Spread {
    /// The spread of `sizes`; `None` for no size, which is unknown, not zero.
    pub fn of(mut sizes: Vec<u64>) -> Option<Self> {
        sizes.sort_unstable();
        Some(Self {
            median: nearest_rank(&sizes, 50)?,
            p90: nearest_rank(&sizes, 90)?,
            max: *sizes.last()?,
        })
    }
}

/// The value at `percent` of `sorted` by the nearest rank: the smallest value that at least `percent` percent of the values do not exceed.
pub fn nearest_rank(sorted: &[u64], percent: usize) -> Option<u64> {
    let rank = (sorted.len().saturating_mul(percent)).div_ceil(100).max(1);
    sorted.get(rank - 1).copied()
}

/// One role's context over its turns: how many turns reported their requests, the spread of each turn's first request and of each turn's largest, and the cache writes by lifetime of the turns that reported the split.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleContext {
    pub role: Role,
    pub turns: u64,
    pub context_reports: u64,
    pub first: Option<Spread>,
    pub peak: Option<Spread>,
    pub cache_reports: u64,
    pub cache_writes: CacheWrites,
}

/// The context of each role that has a turn in `turns`, in the order of [`Role::ALL`].
pub fn by_role(turns: &[TurnContextFacts]) -> Vec<RoleContext> {
    Role::ALL
        .into_iter()
        .filter_map(|role| {
            let own: Vec<&TurnContextFacts> =
                turns.iter().filter(|turn| turn.role == role).collect();
            if own.is_empty() {
                return None;
            }
            let contexts: Vec<TurnContext> = own.iter().filter_map(|turn| turn.context).collect();
            let splits: Vec<CacheWrites> =
                own.iter().filter_map(|turn| turn.cache_writes).collect();
            let count = |len: usize| u64::try_from(len).unwrap_or(u64::MAX);
            Some(RoleContext {
                role,
                turns: count(own.len()),
                context_reports: count(contexts.len()),
                first: Spread::of(contexts.iter().map(|context| context.first).collect()),
                peak: Spread::of(contexts.iter().map(|context| context.peak).collect()),
                cache_reports: count(splits.len()),
                cache_writes: splits.iter().fold(CacheWrites::default(), |sum, split| {
                    CacheWrites {
                        five_minutes: sum.five_minutes.saturating_add(split.five_minutes),
                        one_hour: sum.one_hour.saturating_add(split.one_hour),
                    }
                }),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_take_the_nearest_rank() {
        assert_eq!(nearest_rank(&[], 50), None);
        assert_eq!(nearest_rank(&[7], 90), Some(7));
        let sizes: Vec<u64> = (1..=10).collect();
        assert_eq!(nearest_rank(&sizes, 50), Some(5));
        assert_eq!(nearest_rank(&sizes, 90), Some(9));
        assert_eq!(nearest_rank(&sizes, 100), Some(10));
        assert_eq!(nearest_rank(&sizes[..3], 50), Some(2));
        assert_eq!(nearest_rank(&sizes[..3], 90), Some(3));
        assert_eq!(nearest_rank(&sizes[..4], 50), Some(2));
    }

    #[test]
    fn a_turn_keeps_its_first_request_and_its_largest() {
        let one = TurnContext::with_request(None, 30_000);
        assert_eq!(
            one,
            TurnContext {
                first: 30_000,
                peak: 30_000
            }
        );
        let two = TurnContext::with_request(Some(one), 45_000);
        let three = TurnContext::with_request(Some(two), 40_000);
        assert_eq!(
            three,
            TurnContext {
                first: 30_000,
                peak: 45_000
            }
        );
    }

    #[test]
    fn a_cache_split_is_kept_only_when_it_adds_up() {
        assert_eq!(
            CacheWrites::of(0, 96, 96),
            Some(CacheWrites {
                five_minutes: 0,
                one_hour: 96
            })
        );
        assert_eq!(CacheWrites::of(10, 80, 96), None);
        assert_eq!(CacheWrites::of(u64::MAX, 1, 0), None);
    }

    #[test]
    fn each_role_spreads_the_turns_that_reported_and_counts_the_rest() {
        let turn = |role, sizes: Option<(u64, u64)>, split: Option<(u64, u64)>| TurnContextFacts {
            role,
            context: sizes.map(|(first, peak)| TurnContext { first, peak }),
            cache_writes: split.map(|(five_minutes, one_hour)| CacheWrites {
                five_minutes,
                one_hour,
            }),
        };
        let turns = [
            turn(Role::Reviewer, Some((40_000, 52_000)), Some((0, 900))),
            turn(Role::AreaLead, Some((30_000, 30_000)), Some((100, 0))),
            turn(Role::AreaLead, Some((31_000, 60_000)), None),
            turn(Role::AreaLead, None, None),
            turn(Role::AreaLead, Some((29_000, 33_000)), Some((0, 50))),
        ];
        let roles = by_role(&turns);
        assert_eq!(roles.len(), 2, "a role without a turn is left out");
        assert_eq!(
            roles[0],
            RoleContext {
                role: Role::AreaLead,
                turns: 4,
                context_reports: 3,
                first: Some(Spread {
                    median: 30_000,
                    p90: 31_000,
                    max: 31_000
                }),
                peak: Some(Spread {
                    median: 33_000,
                    p90: 60_000,
                    max: 60_000
                }),
                cache_reports: 2,
                cache_writes: CacheWrites {
                    five_minutes: 100,
                    one_hour: 50
                },
            }
        );
        assert_eq!(roles[1].role, Role::Reviewer);
        let unknown = by_role(&[turn(Role::TaskWorker, None, None)]);
        assert_eq!(
            unknown,
            [RoleContext {
                role: Role::TaskWorker,
                turns: 1,
                context_reports: 0,
                first: None,
                peak: None,
                cache_reports: 0,
                cache_writes: CacheWrites::default(),
            }],
            "a turn recorded before the measure is unknown, not zero"
        );
    }
}

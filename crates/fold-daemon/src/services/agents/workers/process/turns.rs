use std::sync::Mutex;

use fold_store::agents::TurnTotals;

use crate::push::Receipt;
use crate::support::lock;

/// The turn of one worker process and the lines fold wrote into it, with the receipts of their notices.
///
/// Claude Code runs one turn at a time and ends it with one result. A user line that reaches it while a turn runs never starts a turn of its own: Claude Code queues it and adds it to the next request of the running turn, which comes after the next user frame of the session's own loop, such as a tool result. A line that comes as the turn ends can miss it, and Claude Code then starts a new turn for it with its own result. So a line that opened its turn has been read by the model's first answer in that turn, and a line that joined a running turn only by an answer after a later request boundary: a turn start or such a user frame. A joined line that no boundary followed before its turn ended waits for the next turn, so its message is never marked read before the model was shown it.
pub(super) struct Turns<R = Receipt>(Mutex<Ledger<R>>);

impl<R> Default for Turns<R> {
    fn default() -> Self {
        Self(Mutex::new(Ledger {
            open: false,
            joined: 0,
            boundaries: 0,
            lines: Vec::new(),
        }))
    }
}

struct Ledger<R> {
    /// A turn was written or started and its result has not come.
    open: bool,
    /// The lines written while the open turn ran.
    joined: u64,
    /// The request boundaries seen so far.
    boundaries: u64,
    /// The lines whose receipts are not settled yet, in the order of their writes.
    lines: Vec<Line<R>>,
}

struct Line<R> {
    /// The line opened its turn, or waited for the turn that Claude Code started without a new line.
    opened: bool,
    /// `boundaries` when the line was written.
    after: u64,
    receipt: Option<R>,
}

impl<R> Line<R> {
    fn shown(&self, boundaries: u64) -> bool {
        self.opened || boundaries > self.after
    }
}

/// The receipts that the end of a turn settles.
pub(super) struct Settled<R = Receipt> {
    pub taken: Vec<R>,
    pub dropped: Vec<R>,
}

impl<R> Turns<R> {
    /// Whether a turn was written or started and its result has not come.
    pub(super) fn is_open(&self) -> bool {
        lock(&self.0).open
    }

    /// Whether a turn was open, and closes it without settling its lines: for the result of a turn whose process fold let go of, which counts once.
    pub(super) fn take_open(&self) -> bool {
        std::mem::take(&mut lock(&self.0).open)
    }

    /// The lines written while the open turn ran, which wait for its end.
    pub(super) fn joined(&self) -> u64 {
        let ledger = lock(&self.0);
        if ledger.open { ledger.joined } else { 0 }
    }

    /// Records a user line written to stdin: it opens a turn when none runs, and joins the running one otherwise.
    pub(super) fn written(&self, receipt: Option<R>) {
        let mut ledger = lock(&self.0);
        let after = ledger.boundaries;
        let opened = !ledger.open;
        if opened {
            ledger.open = true;
            ledger.joined = 0;
        } else {
            ledger.joined += 1;
        }
        if receipt.is_some() {
            ledger.lines.push(Line {
                opened,
                after,
                receipt,
            });
        }
    }

    /// A request boundary: a turn start, or a user frame of the session's own loop. A turn that `starts` while none is open is one that Claude Code began for lines it had queued, and the waiting lines are its own.
    pub(super) fn boundary(&self, starts: bool) {
        let mut ledger = lock(&self.0);
        ledger.boundaries += 1;
        if starts && !ledger.open {
            ledger.open = true;
            ledger.joined = 0;
            for line in &mut ledger.lines {
                line.opened = true;
            }
        }
    }

    /// The receipts that a model answer has read: those of the lines that their turn showed the model.
    pub(super) fn answered(&self) -> Vec<R> {
        let mut ledger = lock(&self.0);
        let boundaries = ledger.boundaries;
        let mut taken = Vec::new();
        for line in &mut ledger.lines {
            if line.shown(boundaries)
                && let Some(receipt) = line.receipt.take()
            {
                taken.push(receipt);
            }
        }
        ledger.lines.retain(|line| line.receipt.is_some());
        taken
    }

    /// Ends the open turn with its result. A turn whose model `read` its input takes the receipts of every line it showed the model; the joined lines it never showed wait for the next turn. A turn that never reached the model, that waits or that an interrupt or error ended drops every receipt that is not settled, so their messages are owed again.
    pub(super) fn ended(&self, read: bool) -> Settled<R> {
        let mut ledger = lock(&self.0);
        ledger.open = false;
        ledger.joined = 0;
        let boundaries = ledger.boundaries;
        let mut settled = Settled {
            taken: Vec::new(),
            dropped: Vec::new(),
        };
        if !read {
            settled.dropped = std::mem::take(&mut ledger.lines)
                .into_iter()
                .filter_map(|line| line.receipt)
                .collect();
            return settled;
        }
        let mut waiting = Vec::new();
        for line in std::mem::take(&mut ledger.lines) {
            if line.shown(boundaries) {
                settled.taken.extend(line.receipt);
            } else {
                waiting.push(Line {
                    opened: false,
                    ..line
                });
            }
        }
        ledger.lines = waiting;
        settled
    }

    /// The receipts of every line no turn settled, when the process ends.
    pub(super) fn drain(&self) -> Vec<R> {
        let mut ledger = lock(&self.0);
        ledger.open = false;
        ledger.joined = 0;
        std::mem::take(&mut ledger.lines)
            .into_iter()
            .filter_map(|line| line.receipt)
            .collect()
    }
}

/// Whether the turn of `totals` reached the model, so it showed the model the lines it took: the usage it reports holds a token, or, without a usage, its split by model does. A turn that reports no tokens at all read nothing.
pub(super) fn reached_model(totals: &TurnTotals) -> bool {
    let used = totals
        .input_tokens
        .saturating_add(totals.output_tokens)
        .saturating_add(totals.cache_read_tokens)
        .saturating_add(totals.cache_write_tokens);
    used > 0 || totals.models.iter().any(|model| model.tokens.total() > 0)
}

#[cfg(test)]
mod tests {
    use fold_core::agents::cost::{Tokens, TurnModel};

    use super::*;

    #[test]
    fn only_a_turn_with_tokens_of_its_own_reached_the_model() {
        assert!(!reached_model(&TurnTotals::default()));
        assert!(reached_model(&TurnTotals {
            tokens_reported: true,
            output_tokens: 3,
            ..TurnTotals::default()
        }));
        assert!(reached_model(&TurnTotals {
            tokens_reported: true,
            cache_read_tokens: 120,
            ..TurnTotals::default()
        }));
        assert!(reached_model(&TurnTotals {
            models: vec![TurnModel {
                model: "claude-haiku-5-5".to_owned(),
                cost_micro_usd: 10,
                tokens: Tokens {
                    input: 4,
                    output: 2,
                    cache_read: 0,
                    cache_write: 0,
                },
                thinking_tokens: None,
            }],
            ..TurnTotals::default()
        }));
        // Such a turn drops what it holds instead of taking it.
        let turns = turns();
        turns.written(Some(1));
        let settled = turns.ended(reached_model(&TurnTotals {
            tokens_reported: true,
            ..TurnTotals::default()
        }));
        assert!(settled.taken.is_empty());
        assert_eq!(settled.dropped, [1]);
    }

    fn turns() -> Turns<u32> {
        Turns::default()
    }

    #[test]
    fn a_line_written_while_no_turn_runs_opens_one_that_its_first_answer_reads() {
        let turns = turns();
        turns.written(Some(1));
        assert!(turns.is_open());
        assert_eq!(turns.joined(), 0);
        turns.boundary(true);
        assert_eq!(turns.answered(), [1]);
        let settled = turns.ended(true);
        assert!(settled.taken.is_empty() && settled.dropped.is_empty());
        assert!(!turns.is_open());
    }

    #[test]
    fn a_turn_that_ended_well_without_an_answer_still_read_the_line_that_opened_it() {
        let turns = turns();
        turns.written(Some(1));
        let settled = turns.ended(true);
        assert_eq!(settled.taken, [1]);
        assert!(turns.answered().is_empty());
    }

    #[test]
    fn lines_written_during_a_turn_join_it_and_the_turn_ends_once() {
        let turns = turns();
        turns.written(None);
        turns.boundary(true);
        assert!(turns.answered().is_empty());
        for receipt in [1, 2, 3] {
            turns.written(Some(receipt));
        }
        assert!(turns.is_open());
        assert_eq!(turns.joined(), 3);
        // An answer to a request that left before the next boundary has not seen them.
        assert!(turns.answered().is_empty());
        turns.boundary(false);
        assert_eq!(turns.answered(), [1, 2, 3]);
        let settled = turns.ended(true);
        assert!(settled.taken.is_empty() && settled.dropped.is_empty());
        assert!(!turns.is_open());
        assert_eq!(turns.joined(), 0);
    }

    #[test]
    fn a_joined_line_shown_by_a_boundary_is_read_at_the_end_of_a_turn_without_another_answer() {
        let turns = turns();
        turns.written(None);
        turns.written(Some(1));
        turns.boundary(false);
        assert_eq!(turns.ended(true).taken, [1]);
    }

    #[test]
    fn a_line_that_came_as_the_turn_ended_waits_for_the_turn_claude_code_starts_for_it() {
        let turns = turns();
        turns.written(None);
        turns.boundary(true);
        turns.written(Some(1));
        let settled = turns.ended(true);
        assert!(settled.taken.is_empty() && settled.dropped.is_empty());
        assert!(
            !turns.is_open(),
            "no turn opens for the line until Claude Code starts one"
        );
        assert!(turns.answered().is_empty());
        turns.boundary(true);
        assert!(turns.is_open(), "the turn Claude Code started is open");
        assert_eq!(turns.answered(), [1]);
        let settled = turns.ended(true);
        assert!(settled.taken.is_empty() && settled.dropped.is_empty());
        assert!(!turns.is_open());
    }

    #[test]
    fn a_line_that_missed_its_turn_is_owed_again_when_the_process_ends_first() {
        let turns = turns();
        turns.written(None);
        turns.written(Some(1));
        assert!(turns.ended(true).taken.is_empty());
        assert_eq!(turns.drain(), [1]);
    }

    #[test]
    fn a_line_that_missed_its_turn_joins_the_next_written_turn() {
        let turns = turns();
        turns.written(None);
        turns.written(Some(1));
        assert!(turns.ended(true).taken.is_empty());
        turns.written(Some(2));
        assert_eq!(turns.joined(), 0, "the new line opened the turn");
        turns.boundary(true);
        assert_eq!(turns.answered(), [1, 2]);
    }

    #[test]
    fn a_turn_that_never_reached_the_model_drops_every_receipt_it_held() {
        let turns = turns();
        turns.written(Some(1));
        turns.written(Some(2));
        turns.boundary(false);
        let settled = turns.ended(false);
        assert!(settled.taken.is_empty());
        assert_eq!(settled.dropped, [1, 2]);
        assert!(!turns.is_open());
    }

    #[test]
    fn a_receipt_taken_at_an_answer_stays_read_when_the_turn_fails_later() {
        let turns = turns();
        turns.written(Some(1));
        turns.boundary(true);
        assert_eq!(turns.answered(), [1]);
        turns.written(Some(2));
        let settled = turns.ended(false);
        assert_eq!(settled.dropped, [2]);
    }

    #[test]
    fn a_result_without_an_open_turn_owes_nothing() {
        let turns = turns();
        let settled = turns.ended(true);
        assert!(settled.taken.is_empty() && settled.dropped.is_empty());
        assert!(!turns.is_open());
    }
}

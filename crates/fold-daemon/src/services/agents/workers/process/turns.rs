use std::sync::Mutex;

use fold_store::agents::TurnTotals;

use crate::push::Receipt;
use crate::support::lock;

/// The turn of one worker process and the lines fold wrote into it, with the receipts of their notices.
///
/// Claude Code runs one turn at a time and ends it with one result. A user line that reaches it while a turn runs never starts a turn of its own: Claude Code queues it and adds it to the next request of the running turn, which comes after the next user frame of the session's own loop, such as a tool result. A line that comes as the turn ends can miss it, and Claude Code then starts a new turn for it with its own result. So a line that opened its turn has been read by the model's first answer in that turn, and a line that joined a running turn only by an answer after a later request boundary: such a user frame, or the start of a later turn. The start of the turn that its opening line asked for shows the model only that line and the lines carried from an earlier turn, never a line that joined before that start. A joined line that no boundary followed before its turn ended waits for the next turn, so its message is never marked read before the model was shown it, and the ledger counts that turn as open until Claude Code starts it.
pub(super) struct Turns<R = Receipt>(Mutex<Ledger<R>>);

impl<R> Default for Turns<R> {
    fn default() -> Self {
        Self(Mutex::new(Ledger {
            open: false,
            pending: false,
            joined: 0,
            joined_after: 0,
            boundaries: 0,
            lines: Vec::new(),
        }))
    }
}

struct Ledger<R> {
    /// A turn was written or started and its result has not come.
    open: bool,
    /// A turn ended while a line that joined it still waited for a request boundary, so Claude Code starts a turn of its own for that line; no boundary has started it yet.
    pending: bool,
    /// The lines written while the open turn ran.
    joined: u64,
    /// `boundaries` when the newest joined line was written.
    joined_after: u64,
    /// The request boundaries seen so far.
    boundaries: u64,
    /// The lines whose receipts are not settled yet, in the order of their writes.
    lines: Vec<Line<R>>,
}

struct Line<R> {
    /// The line opened its turn, or it was carried from an earlier turn into the turn that Claude Code started for it or that a new line opened.
    opened: bool,
    /// The line missed the turn it joined and waits for the next one.
    carried: bool,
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
    /// Whether a turn was written or started and its result has not come, including the turn that Claude Code is about to start for a line that missed the turn it joined.
    pub(super) fn is_open(&self) -> bool {
        let ledger = lock(&self.0);
        ledger.open || ledger.pending
    }

    /// Whether a turn was open, and closes it without settling its lines: for the result of a turn whose process fold let go of, which counts once. The turn that Claude Code is about to start for a line that missed its turn counts as open, since fold no longer sees that turn start once it let go of the process.
    pub(super) fn take_open(&self) -> bool {
        let mut ledger = lock(&self.0);
        let open = ledger.open || ledger.pending;
        ledger.open = false;
        ledger.pending = false;
        open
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
            ledger.pending = false;
            ledger.joined = 0;
        } else {
            ledger.joined += 1;
            ledger.joined_after = after;
        }
        if receipt.is_some() {
            ledger.lines.push(Line {
                opened,
                carried: false,
                after,
                receipt,
            });
        }
    }

    /// A request boundary: a turn start, or a user frame of the session's own loop. A turn that `starts` while none is open is one that Claude Code began for lines it had queued, and the waiting lines are its own. A turn that `starts` while one is open is the start of the turn its opening line asked for: it shows the model that line and the lines carried from an earlier turn, but not the lines that joined after the opening line, which Claude Code queues for the next request of the turn or for a turn of their own.
    pub(super) fn boundary(&self, starts: bool) {
        let mut ledger = lock(&self.0);
        if starts && ledger.open {
            for line in &mut ledger.lines {
                if line.carried {
                    line.opened = true;
                }
            }
            return;
        }
        ledger.boundaries += 1;
        if starts {
            ledger.open = true;
            ledger.pending = false;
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

    /// Ends the open turn with its result. A turn whose model `read` its input takes the receipts of every line it showed the model; the joined lines it never showed wait for the next turn. With `queues`, the runtime starts a turn of its own for such a line, as Claude Code does, so the ledger stays open until that turn starts and the worker is not taken for idle in between. A turn that never reached the model, that waits or that an interrupt or error ended drops every receipt that is not settled, so their messages are owed again.
    pub(super) fn ended(&self, read: bool, queues: bool) -> Settled<R> {
        let mut ledger = lock(&self.0);
        let missed = ledger.open && ledger.joined > 0 && ledger.joined_after == ledger.boundaries;
        ledger.pending = read && queues && missed;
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
                    carried: true,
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
        ledger.pending = false;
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
        let settled = turns.ended(
            reached_model(&TurnTotals {
                tokens_reported: true,
                ..TurnTotals::default()
            }),
            true,
        );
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
        let settled = turns.ended(true, true);
        assert!(settled.taken.is_empty() && settled.dropped.is_empty());
        assert!(!turns.is_open());
    }

    #[test]
    fn a_turn_that_ended_well_without_an_answer_still_read_the_line_that_opened_it() {
        let turns = turns();
        turns.written(Some(1));
        let settled = turns.ended(true, true);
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
        let settled = turns.ended(true, true);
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
        assert_eq!(turns.ended(true, true).taken, [1]);
    }

    #[test]
    fn a_line_that_came_as_the_turn_ended_waits_for_the_turn_claude_code_starts_for_it() {
        let turns = turns();
        turns.written(None);
        turns.boundary(true);
        turns.written(Some(1));
        let settled = turns.ended(true, true);
        assert!(settled.taken.is_empty() && settled.dropped.is_empty());
        assert!(
            turns.is_open(),
            "the turn Claude Code starts for the line counts as open before it starts"
        );
        assert_eq!(turns.joined(), 0, "no turn runs that a line could join");
        assert!(turns.answered().is_empty());
        turns.boundary(true);
        assert!(turns.is_open(), "the turn Claude Code started is open");
        assert_eq!(turns.answered(), [1]);
        let settled = turns.ended(true, true);
        assert!(settled.taken.is_empty() && settled.dropped.is_empty());
        assert!(!turns.is_open());
    }

    #[test]
    fn a_line_that_missed_its_turn_keeps_the_ledger_open_only_where_the_runtime_starts_a_turn_for_it()
     {
        // A line without a receipt, such as a notice of fold, starts Claude Code's turn too.
        for receipt in [None, Some(1)] {
            let ledger = turns();
            ledger.written(None);
            ledger.written(receipt);
            ledger.ended(true, true);
            assert!(ledger.is_open());
            assert_eq!(ledger.drain(), receipt.into_iter().collect::<Vec<_>>());
            assert!(
                !ledger.is_open(),
                "the process ended before the turn started"
            );
        }
        let ledger = turns();
        ledger.written(None);
        ledger.written(Some(1));
        ledger.ended(true, false);
        assert!(
            !ledger.is_open(),
            "a runtime that queues no turn for the line"
        );
        let ledger = turns();
        ledger.written(None);
        ledger.written(Some(1));
        assert_eq!(ledger.ended(false, true).dropped, [1]);
        assert!(
            !ledger.is_open(),
            "a turn that read nothing gave the line's message back to the wakes"
        );
        let ledger = turns();
        ledger.written(None);
        ledger.written(Some(1));
        ledger.boundary(false);
        assert_eq!(ledger.ended(true, true).taken, [1]);
        assert!(!ledger.is_open(), "the line was shown in its own turn");
        let ledger = turns();
        ledger.written(None);
        ledger.written(Some(1));
        ledger.ended(true, true);
        ledger.written(Some(2));
        ledger.boundary(true);
        assert_eq!(ledger.answered(), [1, 2]);
        ledger.ended(true, true);
        assert!(!ledger.is_open(), "the next turn took the line");
    }

    #[test]
    fn a_line_that_joined_before_its_turn_started_is_not_read_by_that_turn_and_waits_for_the_next()
    {
        let turns = turns();
        turns.written(Some(1));
        turns.written(Some(2));
        turns.boundary(true);
        assert_eq!(turns.answered(), [1]);
        let settled = turns.ended(true, true);
        assert!(settled.taken.is_empty() && settled.dropped.is_empty());
        assert!(
            turns.is_open(),
            "the worker waits for the turn Claude Code starts for the line"
        );
        turns.boundary(true);
        assert_eq!(turns.answered(), [2]);
        turns.ended(true, true);
        assert!(!turns.is_open());
    }

    /// Recorded from Claude Code 2.1.355 with `claude-haiku-5-5`: two user lines written before Claude Code reported the start of the first turn ran as two turns, each with its own `system/init` and result, and the first answer named only the first line's word.
    #[test]
    fn a_line_written_before_the_first_turn_started_gets_a_turn_of_its_own_as_claude_code_runs_it()
    {
        use crate::services::agents::claude::ClaudeMessage;
        use crate::services::agents::workers::output::{RowChange, effect_of};

        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/claude/queued_before_init.jsonl");
        let turns = turns();
        turns.written(Some(1));
        turns.written(Some(2));
        let mut read = Vec::new();
        let mut open_at_results = Vec::new();
        for line in std::fs::read_to_string(path).unwrap().lines() {
            let effect = effect_of(ClaudeMessage::parse(line).unwrap(), true);
            if effect.input {
                turns.boundary(false);
            }
            match effect.change {
                RowChange::TurnStarted { .. } => turns.boundary(true),
                RowChange::Context { tokens, .. } if tokens > 0 => read.push(turns.answered()),
                RowChange::TurnEnded { .. } => {
                    read.push(turns.ended(true, true).taken);
                    open_at_results.push(turns.is_open());
                }
                _ => {}
            }
        }
        read.retain(|receipts| !receipts.is_empty());
        assert_eq!(read, [[1], [2]], "each line is read by its own turn");
        assert_eq!(
            open_at_results,
            [true, false],
            "the first turn's end leaves the turn of the second line open until it starts"
        );
    }

    #[test]
    fn a_line_that_missed_its_turn_is_owed_again_when_the_process_ends_first() {
        let turns = turns();
        turns.written(None);
        turns.written(Some(1));
        assert!(turns.ended(true, true).taken.is_empty());
        assert_eq!(turns.drain(), [1]);
    }

    #[test]
    fn a_line_that_missed_its_turn_joins_the_next_written_turn() {
        let turns = turns();
        turns.written(None);
        turns.written(Some(1));
        assert!(turns.ended(true, true).taken.is_empty());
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
        let settled = turns.ended(false, true);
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
        let settled = turns.ended(false, true);
        assert_eq!(settled.dropped, [2]);
    }

    #[test]
    fn the_turn_claude_code_starts_for_a_line_that_missed_its_turn_counts_once_after_fold_let_go() {
        let turns = turns();
        turns.written(None);
        turns.written(Some(1));
        turns.ended(true, true);
        assert!(turns.take_open());
        assert!(!turns.is_open());
        assert!(!turns.take_open(), "only one result counts");
    }

    #[test]
    fn a_result_without_an_open_turn_owes_nothing() {
        let turns = turns();
        let settled = turns.ended(true, true);
        assert!(settled.taken.is_empty() && settled.dropped.is_empty());
        assert!(!turns.is_open());
    }
}

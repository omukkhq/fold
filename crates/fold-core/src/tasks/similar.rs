use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use crate::{RequestId, TaskId};

/// The most matches [`similar`] returns: enough to show the likely duplicates, short enough that the result of `create_request` stays compact.
pub const MAX_MATCHES: usize = 5;

/// The most shared tokens a [`Match`] names: enough to show why it matched without repeating the candidate's text.
pub const MAX_SHARED: usize = 3;

/// The score of one shared `@path` mention; a shared rare word scores 1. Two items that name the same file are as likely about the same work as two that share three rare words, so one path alone reaches [`MIN_SCORE`].
pub const PATH_WEIGHT: u32 = 3;

/// The lowest score that [`similar`] lists: one shared `@path`, or three shared rare words. One or two rare words in common happen by chance on a large board, and a list of chance matches teaches agents to skip it.
pub const MIN_SCORE: u32 = 3;

/// The fewest characters of a word that counts: shorter pieces such as `rs` or `is` say nothing about the subject.
const MIN_WORD_CHARS: usize = 3;

/// The lowest rare limit: a token that at most two candidates hold is always rare. With fewer than 40 candidates `candidates / RARE_DIVISOR` is under 2, and a word that two items share is still a sign of the same subject.
const RARE_FLOOR: usize = 2;

/// The share of the candidates, as a divisor, that a token may reach and still be rare: a token in more than one item of 20 is part of the board's common vocabulary.
const RARE_DIVISOR: usize = 20;

/// The most candidates that may hold a token for it to be rare: `max(RARE_FLOOR, candidates / RARE_DIVISOR)`.
fn rare_limit(candidates: usize) -> usize {
    (candidates / RARE_DIVISOR).max(RARE_FLOOR)
}

/// Frequent English words of three or more letters. A small board, where every word is rare by [`rare_limit`], would otherwise match two items that share only such words.
const STOP_WORDS: &[&str] = &[
    "about", "after", "all", "also", "and", "any", "are", "because", "been", "before", "both",
    "but", "can", "could", "does", "each", "for", "from", "has", "have", "here", "into", "its",
    "not", "now", "one", "only", "other", "should", "some", "such", "than", "that", "the", "their",
    "them", "then", "there", "they", "this", "under", "was", "were", "what", "when", "where",
    "which", "while", "who", "will", "with", "would", "you", "your",
];

/// An open task or request to compare with. Tasks sort before requests, then by number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CandidateId {
    Task(TaskId),
    Request(RequestId),
}

/// The text of one candidate: a request without a title passes an empty one.
#[derive(Debug, Clone, Copy)]
pub struct Candidate<'a> {
    pub id: CandidateId,
    pub title: &'a str,
    pub body: &'a str,
}

/// A candidate that shares rare tokens with the new text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub id: CandidateId,
    pub score: u32,
    /// The shared `@path` mentions first, each with its `@`, then the shared words, rarest first, at most [`MAX_SHARED`].
    pub shared: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Token {
    Path(String),
    Word(String),
}

impl Token {
    fn weight(&self) -> u32 {
        match self {
            Token::Path(_) => PATH_WEIGHT,
            Token::Word(_) => 1,
        }
    }

    fn label(&self) -> String {
        match self {
            Token::Path(path) => format!("@{path}"),
            Token::Word(word) => word.clone(),
        }
    }
}

/// The candidates whose title or body shares rare tokens with `text`, by score, highest first, then by id; at most [`MAX_MATCHES`] of them, each with a score of at least [`MIN_SCORE`].
///
/// The text is compared after Unicode `to_lowercase`. An `@` mention up to the next white space, trailing punctuation trimmed, is one path token when it holds a `/` or a `.`, so a person such as `@tanim` is no path; the rest is split into words on every character that is not alphanumeric. A token is rare when at most [`rare_limit`] candidates hold it, so a word that many open items use scores nothing. The cost is linear in the length of all the text.
pub fn similar(text: &str, candidates: &[Candidate<'_>]) -> Vec<Match> {
    let query = tokens(text);
    if query.is_empty() {
        return Vec::new();
    }
    let shared: Vec<HashSet<Token>> = candidates
        .iter()
        .map(|candidate| {
            let mut own = tokens(candidate.title);
            own.extend(tokens(candidate.body));
            own.retain(|token| query.contains(token));
            own
        })
        .collect();
    let mut frequency: HashMap<&Token, usize> = HashMap::new();
    for token in shared.iter().flatten() {
        *frequency.entry(token).or_default() += 1;
    }
    let rare_limit = rare_limit(candidates.len());
    let mut matches: Vec<Match> = candidates
        .iter()
        .zip(&shared)
        .filter_map(|(candidate, own)| {
            let mut rare: Vec<(&Token, usize)> = own
                .iter()
                .filter_map(|token| {
                    let count = frequency.get(token).copied().unwrap_or(0);
                    (count <= rare_limit).then_some((token, count))
                })
                .collect();
            let score = rare.iter().fold(0_u32, |score, (token, _)| {
                score.saturating_add(token.weight())
            });
            if score < MIN_SCORE {
                return None;
            }
            rare.sort_by(|(a, a_count), (b, b_count)| {
                let key = |token: &Token, count: usize| match token {
                    Token::Path(text) => (0, count, text.clone()),
                    Token::Word(text) => (1, count, text.clone()),
                };
                key(a, *a_count).cmp(&key(b, *b_count))
            });
            Some(Match {
                id: candidate.id,
                score,
                shared: rare
                    .iter()
                    .take(MAX_SHARED)
                    .map(|(token, _)| token.label())
                    .collect(),
            })
        })
        .collect();
    matches.sort_by_key(|found| (Reverse(found.score), found.id));
    matches.truncate(MAX_MATCHES);
    matches
}

/// Whether `name`, such as `rust-test`, occurs in `text` as a whole token, compared after Unicode `to_lowercase`: not inside a longer word or name such as `rust-tests`, not as an `@` mention, and not as a part of a path such as `web/src` or a file name such as `web.ts`. A full stop after it ends a sentence and does not join it. A name with a hyphen, such as `rust-test`, is matched whole on purpose: `rust` or `test` alone names no check.
pub fn names_token(text: &str, name: &str) -> bool {
    let name = name.to_lowercase();
    if name.is_empty() {
        return false;
    }
    let text = text.to_lowercase();
    text.match_indices(&name).any(|(start, found)| {
        let before = text.get(..start).and_then(|head| head.chars().next_back());
        let mut after = text.get(start + found.len()..).unwrap_or_default().chars();
        let free_before = before.is_none_or(|c| !joins(c) && c != '@' && c != '.');
        let free_after = match after.next() {
            None => true,
            Some('.') => after.next().is_none_or(|c| !c.is_alphanumeric()),
            Some(c) => !joins(c),
        };
        free_before && free_after
    })
}

/// A character that makes the text around a name one longer token.
fn joins(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | '/')
}

fn tokens(text: &str) -> HashSet<Token> {
    let text = text.to_lowercase();
    let mut found = HashSet::new();
    for chunk in text.split_whitespace() {
        let words = match mention_start(chunk) {
            Some(at) => {
                let path = chunk
                    .get(at + 1..)
                    .unwrap_or_default()
                    .trim_end_matches(|c: char| {
                        !c.is_alphanumeric() && !matches!(c, '/' | '_' | '-')
                    });
                if path.contains(['/', '.']) {
                    found.insert(Token::Path(path.to_owned()));
                }
                chunk.get(..at).unwrap_or_default()
            }
            None => chunk,
        };
        for word in words.split(|c: char| !c.is_alphanumeric()) {
            if word.chars().count() >= MIN_WORD_CHARS && !STOP_WORDS.contains(&word) {
                found.insert(Token::Word(word.to_owned()));
            }
        }
    }
    found
}

/// The byte offset of the chunk's first `@` that starts a mention: one that does not follow an alphanumeric character, as the `@` of an email address does.
fn mention_start(chunk: &str) -> Option<usize> {
    let mut previous = None;
    for (at, c) in chunk.char_indices() {
        if c == '@' && !previous.is_some_and(char::is_alphanumeric) {
            return Some(at);
        }
        previous = Some(c);
    }
    None
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use proptest::prelude::*;

    use super::*;

    fn task(number: u32) -> CandidateId {
        CandidateId::Task(TaskId::from_number(number).unwrap())
    }

    fn request(number: u32) -> CandidateId {
        CandidateId::Request(RequestId::from_number(number).unwrap())
    }

    fn candidate<'a>(id: CandidateId, title: &'a str, body: &'a str) -> Candidate<'a> {
        Candidate { id, title, body }
    }

    #[test]
    fn similar_lists_a_candidate_with_the_same_path() {
        let candidates = [
            candidate(
                request(1),
                "",
                "The board shows stale cards; see @web/src/board.ts.",
            ),
            candidate(
                task(4),
                "Add a label colour",
                "Labels need a colour picker.",
            ),
        ];
        let found = similar(
            "A second bug in (@web/src/board.ts): cards jump",
            &candidates,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, request(1));
        assert!(found[0].score >= PATH_WEIGHT);
        assert_eq!(found[0].shared[0], "@web/src/board.ts");
    }

    #[test]
    fn similar_lists_a_candidate_with_three_shared_rare_words() {
        let candidates = [
            candidate(
                task(7),
                "Flaky router test",
                "serves_static_files fails at random",
            ),
            candidate(task(8), "Router docs", "Write the router docs"),
        ];
        let found = similar(
            "The router test serves_static_files is flaky again",
            &candidates,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, task(7));
        assert!(found[0].score >= MIN_SCORE);
        assert_eq!(found[0].shared.len(), MAX_SHARED);
    }

    #[test]
    fn similar_skips_words_that_many_candidates_share() {
        let bodies: Vec<String> = (1..=60)
            .map(|n| format!("Item {n}: the router test fails on the board"))
            .collect();
        let candidates: Vec<Candidate<'_>> = (1..=60)
            .zip(&bodies)
            .map(|(n, body)| candidate(task(n), "", body))
            .collect();
        assert!(similar("Router test fails on the board", &candidates).is_empty());
    }

    #[test]
    fn similar_needs_more_than_two_shared_words() {
        let candidates = [candidate(task(1), "Router fails", "The router fails")];
        assert!(similar("router fails in the web app", &candidates).is_empty());
    }

    #[test]
    fn similar_compares_non_ascii_text_in_lower_case() {
        let candidates = [candidate(
            request(3),
            "Größe der Überprüfung",
            "Die Prüfung schlägt fehl",
        )];
        let found = similar("GRÖSSE? Nein: größe, ÜBERPRÜFUNG, schlägt", &candidates);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].shared, ["größe", "schlägt", "überprüfung"]);
    }

    #[test]
    fn empty_text_or_no_candidates_match_nothing() {
        let candidates = [candidate(task(1), "Anything", "@web/src/board.ts")];
        assert!(similar("", &candidates).is_empty());
        assert!(similar("   ", &candidates).is_empty());
        assert!(similar("see @web/src/board.ts", &[]).is_empty());
    }

    #[test]
    fn a_tie_is_broken_by_id_with_tasks_first() {
        let candidates = [
            candidate(request(2), "", "@a/x.rs"),
            candidate(task(9), "", "@a/y.rs"),
            candidate(task(3), "", "@a/z.rs"),
        ];
        let ids: Vec<CandidateId> = similar("@a/x.rs @a/y.rs @a/z.rs", &candidates)
            .into_iter()
            .map(|found| found.id)
            .collect();
        assert_eq!(ids, [task(3), task(9), request(2)]);
    }

    #[test]
    fn the_highest_score_comes_first_and_at_most_five_are_listed() {
        let paths: Vec<String> = (1..=8).map(|n| format!("@a/{n}.rs")).collect();
        let mut candidates: Vec<Candidate<'_>> = (1..=8)
            .zip(&paths)
            .map(|(n, path)| candidate(task(n), "", path))
            .collect();
        candidates.push(candidate(task(20), "", "@a/2.rs and @a/1.rs"));
        let found = similar(&paths.join(" "), &candidates);
        let ids: Vec<CandidateId> = found.iter().map(|item| item.id).collect();
        assert_eq!(ids, [task(20), task(1), task(2), task(3), task(4)]);
        assert_eq!(found[0].score, 2 * PATH_WEIGHT);
        assert_eq!(found[0].shared, ["@a/1.rs", "@a/2.rs"]);
    }

    #[test]
    fn a_person_or_an_email_address_is_no_path() {
        let candidates = [candidate(task(1), "", "Ask @tanim, mail a@b.c")];
        assert!(similar("Ask @tanim, mail a@b.c", &candidates).is_empty());
    }

    #[test]
    fn the_words_of_a_path_mention_do_not_count_again() {
        let candidates = [candidate(task(1), "", "crates fold daemon services")];
        assert!(similar("@crates/fold-daemon/services/x.rs", &candidates).is_empty());
    }

    #[test]
    fn a_few_thousand_candidates_finish_quickly() {
        let bodies: Vec<String> = (1..=5000)
            .map(|n| {
                format!(
                    "Task number {n} changes @crates/fold-daemon/src/file{n}.rs and the \
                     words alpha{n} beta{n} gamma{n}, with common router board text."
                )
            })
            .collect();
        let candidates: Vec<Candidate<'_>> = (1..=5000)
            .zip(&bodies)
            .map(|(n, body)| candidate(task(n), "A title", body))
            .collect();
        #[expect(
            clippy::disallowed_methods,
            reason = "the test measures the matcher's own run time; the matcher reads no clock"
        )]
        let started = Instant::now();
        let found = similar(
            "Again @crates/fold-daemon/src/file4321.rs with alpha4321 beta4321",
            &candidates,
        );
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].id, task(4321));
    }

    #[test]
    fn names_token_finds_a_whole_check_name() {
        assert!(names_token("The `rust-test` check fails", "rust-test"));
        assert!(names_token("It fails in rust-test.", "rust-test"));
        assert!(names_token("RUST-TEST, again", "rust-test"));
        assert!(names_token("web", "web"));
        assert!(names_token("the web check: flaky", "web"));
    }

    #[test]
    fn names_token_skips_a_name_inside_a_longer_token() {
        assert!(!names_token("see @web/src/x.ts", "web"));
        assert!(!names_token("ask @web about it", "web"));
        assert!(!names_token("the file web.ts", "web"));
        assert!(!names_token("the folder src/web", "web"));
        assert!(!names_token("the rust-tests check", "rust-test"));
        assert!(!names_token("the webapp", "web"));
        assert!(!names_token("anything", ""));
        assert!(!names_token("see web/src/rust-test.ts", "rust-test"));
        assert!(!names_token("ask @rust-test", "rust-test"));
    }

    #[test]
    fn a_short_word_is_ignored() {
        let candidates = [candidate(task(1), "", "ui of db is ok")];
        assert!(similar("ui of db is ok", &candidates).is_empty());
    }

    #[test]
    fn a_token_held_twice_by_one_candidate_counts_once() {
        let candidates = [candidate(
            task(1),
            "Router router",
            "router @a/b.rs @a/b.rs ROUTER",
        )];
        let found = similar("router router @a/b.rs", &candidates);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].score, PATH_WEIGHT + 1);
    }

    #[test]
    fn the_rare_limit_grows_with_one_in_twenty_candidates() {
        assert_eq!(rare_limit(0), 2);
        assert_eq!(rare_limit(40), 2);
        assert_eq!(rare_limit(41), 2);
        assert_eq!(rare_limit(59), 2);
        assert_eq!(rare_limit(60), 3);
    }

    #[test]
    fn a_path_held_by_more_candidates_than_the_rare_limit_scores_nothing() {
        let candidates: Vec<Candidate<'_>> = (1..=41)
            .map(|n| candidate(task(n), "", if n <= 3 { "@a/b.rs" } else { "other" }))
            .collect();
        assert!(similar("@a/b.rs", &candidates).is_empty());
        let found = similar("@a/b.rs", &candidates[1..]);
        assert_eq!(found.len(), 2);
    }

    proptest! {
        #[test]
        fn similar_never_panics_and_keeps_its_bounds(
            text in "\\PC{0,80}",
            bodies in proptest::collection::vec("\\PC{0,80}", 0..12),
        ) {
            let candidates: Vec<Candidate<'_>> = (1..)
                .zip(&bodies)
                .map(|(n, body)| candidate(task(n), "", body))
                .collect();
            let found = similar(&text, &candidates);
            prop_assert!(found.len() <= MAX_MATCHES);
            for pair in found.windows(2) {
                prop_assert!((Reverse(pair[0].score), pair[0].id) < (Reverse(pair[1].score), pair[1].id));
            }
            for item in &found {
                prop_assert!(item.score >= MIN_SCORE);
                prop_assert!(item.shared.len() <= MAX_SHARED);
            }
            let _ = names_token(&text, bodies.first().map_or("", String::as_str));
        }
    }
}

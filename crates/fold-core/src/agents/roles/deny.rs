/// The shell words that open or join a command without being one, so `if psql; then ...` and `! psql` still name `psql` as the command.
const RESERVED_WORDS: [&str; 11] = [
    "!", "{", "}", "if", "then", "else", "elif", "do", "while", "until", "time",
];

/// The first of `rules`, the Claude Code rules of [`super::check_deny_rules`], that denies `command`; `None` lets it run. A host shell tool runs the same rules that Claude Code's `permissions.deny` applies to a Claude Code worker. `command` is split into its simple commands at `;`, `&`, `|`, newlines, parentheses, `$(` and backquotes, also inside double quotes, and each is matched on its own, so `cd ws && psql` is denied by `Bash(psql:*)`. A simple command is matched by its words with quotes removed and single spaces between, without leading variable assignments and reserved words, again with its first word cut to the file name when that word is a path, and when that word is `env`, again without `env` and the assignments and options after it. `Bash(<prefix>:*)` and `Bash(<prefix> *)` deny the prefix alone or followed by a space; any other `*` matches any text; a rule without `*` denies only that exact command. The split reads the common forms, not the whole shell language: the OS sandbox is the boundary, and the rules only stop the commands a project names.
pub fn denied_command<'a>(rules: &'a [String], command: &str) -> Option<&'a str> {
    let commands: Vec<String> = simple_commands(command)
        .into_iter()
        .flat_map(|words| match_forms(&words))
        .collect();
    rules.iter().map(String::as_str).find(|rule| {
        bash_spec(rule).is_some_and(|spec| commands.iter().any(|text| spec_matches(&spec, text)))
    })
}

/// The spec of a `Bash(<spec>)` rule with its whitespace collapsed to single spaces.
fn bash_spec(rule: &str) -> Option<String> {
    let spec = rule.trim().strip_prefix("Bash(")?.strip_suffix(')')?;
    Some(collapse_spaces(spec))
}

fn collapse_spaces(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn spec_matches(spec: &str, text: &str) -> bool {
    let prefix = spec
        .strip_suffix(":*")
        .or_else(|| spec.strip_suffix(" *"))
        .map(str::trim_end);
    match prefix {
        Some(prefix) => glob(prefix, text) || glob(&format!("{prefix} *"), text),
        None => glob(spec, text),
    }
}

/// Whether `pattern`, in which `*` matches any text, matches all of `text`.
fn glob(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() && pattern[p] == text[t] {
            p += 1;
            t += 1;
        } else if let Some((star_p, star_t)) = star {
            p = star_p + 1;
            t = star_t + 1;
            star = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// The texts a simple command is matched by: its words, with a path as its first word the same words with that word cut to its file name, and after an `env` first word the command that `env` runs.
fn match_forms(words: &[String]) -> Vec<String> {
    let start = words
        .iter()
        .position(|word| !is_assignment(word) && !RESERVED_WORDS.contains(&word.as_str()))
        .unwrap_or(words.len());
    let words = &words[start..];
    let mut forms = command_forms(words);
    if words
        .first()
        .is_some_and(|first| first.rsplit('/').next() == Some("env"))
    {
        let run = words
            .iter()
            .skip(1)
            .position(|word| !is_assignment(word) && !word.starts_with('-'))
            .map_or(words.len(), |at| at + 1);
        forms.extend(command_forms(&words[run..]));
    }
    forms
}

/// `words` joined, and with a path as the first word, joined again with that word cut to its file name.
fn command_forms(words: &[String]) -> Vec<String> {
    let Some((first, rest)) = words.split_first() else {
        return Vec::new();
    };
    let join = |first: &str| {
        std::iter::once(first)
            .chain(rest.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let mut forms = vec![join(first)];
    if let Some((_, name)) = first.rsplit_once('/')
        && !name.is_empty()
    {
        forms.push(join(name));
    }
    forms
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        name.chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// A construct whose closing character ends a substitution or subshell; a substitution remembers whether it opened inside double quotes, which hold again after it.
enum Open {
    Subshell,
    Dollar { was_double: bool },
    Backtick { was_double: bool },
}

#[derive(Default)]
struct Splitter {
    commands: Vec<Vec<String>>,
    words: Vec<String>,
    word: Option<String>,
}

impl Splitter {
    fn push(&mut self, c: char) {
        self.word.get_or_insert_with(String::new).push(c);
    }

    fn end_word(&mut self) {
        if let Some(word) = self.word.take() {
            self.words.push(word);
        }
    }

    fn end_command(&mut self) {
        self.end_word();
        if !self.words.is_empty() {
            self.commands.push(std::mem::take(&mut self.words));
        }
    }
}

/// The words of each simple command of `command`, with quotes and backslashes removed.
fn simple_commands(command: &str) -> Vec<Vec<String>> {
    let mut split = Splitter::default();
    let mut chars = command.chars().peekable();
    let (mut single, mut double) = (false, false);
    let mut open: Vec<Open> = Vec::new();
    while let Some(c) = chars.next() {
        if single {
            if c == '\'' {
                single = false;
            } else {
                split.push(c);
            }
            continue;
        }
        if double {
            match c {
                '"' => double = false,
                '\\' => {
                    if let Some(next) = chars.next() {
                        split.push(next);
                    }
                }
                // A substitution inside double quotes runs a command too; the quotes hold again once it closes.
                '`' => {
                    open.push(Open::Backtick { was_double: true });
                    double = false;
                    split.end_command();
                }
                '$' if chars.peek() == Some(&'(') => {
                    chars.next();
                    open.push(Open::Dollar { was_double: true });
                    double = false;
                    split.end_command();
                }
                _ => split.push(c),
            }
            continue;
        }
        match c {
            '\'' => {
                single = true;
                split.word.get_or_insert_with(String::new);
            }
            '"' => {
                double = true;
                split.word.get_or_insert_with(String::new);
            }
            '\\' => match chars.next() {
                Some('\n') | None => {}
                Some(next) => split.push(next),
            },
            '#' if split.word.is_none() => {
                for skipped in chars.by_ref() {
                    if skipped == '\n' {
                        break;
                    }
                }
                split.end_command();
            }
            ';' | '&' | '|' | '\n' => split.end_command(),
            '(' => {
                open.push(Open::Subshell);
                split.end_command();
            }
            ')' => {
                match open.last() {
                    Some(Open::Dollar { was_double }) => {
                        double = *was_double;
                        open.pop();
                    }
                    Some(Open::Subshell) => {
                        open.pop();
                    }
                    Some(Open::Backtick { .. }) | None => {}
                }
                split.end_command();
            }
            '`' => {
                if let Some(Open::Backtick { was_double }) = open.last() {
                    double = *was_double;
                    open.pop();
                } else {
                    open.push(Open::Backtick { was_double: false });
                }
                split.end_command();
            }
            '$' if chars.peek() == Some(&'(') => {
                chars.next();
                open.push(Open::Dollar { was_double: false });
                split.end_command();
            }
            c if c.is_whitespace() => split.end_word(),
            c => split.push(c),
        }
    }
    split.end_command();
    split.commands
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn rules(rules: &[&str]) -> Vec<String> {
        rules.iter().map(|rule| (*rule).to_owned()).collect()
    }

    #[test]
    fn a_prefix_rule_denies_its_command_at_a_word_boundary() {
        let rules = rules(&["Bash(psql:*)", "Bash(docker exec:*)"]);
        for command in [
            "psql",
            "psql -h prod",
            "  psql\t-h prod",
            "docker exec -it db sh",
            "docker   exec db",
        ] {
            assert!(denied_command(&rules, command).is_some(), "{command}");
        }
        for command in [
            "psqlx",
            "pg_dump",
            "docker ps",
            "docker execute",
            "echo psql",
        ] {
            assert_eq!(denied_command(&rules, command), None, "{command}");
        }
        assert_eq!(
            denied_command(&rules, "docker exec db"),
            Some("Bash(docker exec:*)")
        );
    }

    #[test]
    fn every_simple_command_of_a_compound_is_matched() {
        let rules = rules(&["Bash(psql:*)"]);
        for command in [
            "cd /ws && psql -c 'select 1'",
            "true || psql",
            "ls; psql",
            "ls\npsql",
            "cat q.sql | psql",
            "sleep 1 & psql",
            "(psql)",
            "echo $(psql -c x)",
            "echo \"rows: $(psql -c 'select 1')\"",
            "echo `psql`",
            "echo \"`psql`\"",
            "if psql; then echo ok; fi",
            "! psql",
            "{ psql; }",
            "PGHOST=prod PGUSER=me psql",
            "/usr/bin/psql -h prod",
            "'psql' -h prod",
            "p\"sql\" -h prod",
            "ps\\ql",
            "echo \"$(date)\"; psql",
            "x=\"`id`\" && psql",
            "echo \"$(echo \"x\")\" | psql",
            "echo \"a $(b) c\" `true` && psql",
            "env PGHOST=prod psql -h x",
            "env -i PGHOST=prod /usr/bin/psql",
            "/usr/bin/env psql",
        ] {
            assert_eq!(
                denied_command(&rules, command),
                Some("Bash(psql:*)"),
                "{command}"
            );
        }
        for command in [
            "echo 'psql; psql'",
            "echo \"a | psql\"",
            "grep psql notes.txt",
            "ls # psql",
            "x=psql",
            "./psql-docs.sh",
            "echo \"$(date) ; psql\"",
            "echo \"`date` | psql\"",
            "env X=psql true",
        ] {
            assert_eq!(denied_command(&rules, command), None, "{command}");
        }
    }

    #[test]
    fn a_rule_without_a_prefix_denies_only_its_exact_command() {
        let rules = rules(&["Bash(rm -rf /srv/data)"]);
        assert!(denied_command(&rules, "rm  -rf   /srv/data").is_some());
        assert!(denied_command(&rules, "cd /ws && rm -rf /srv/data").is_some());
        assert_eq!(denied_command(&rules, "rm -rf /srv/data/old"), None);
        assert_eq!(denied_command(&rules, "rm -rf /srv"), None);
    }

    #[test]
    fn a_wildcard_matches_any_text_and_a_trailing_one_a_word_boundary() {
        let rules = rules(&["Bash(git push * main)", "Bash(kubectl *)"]);
        assert!(denied_command(&rules, "git push origin main").is_some());
        assert!(denied_command(&rules, "git push -f origin main").is_some());
        assert_eq!(denied_command(&rules, "git push origin dev"), None);
        assert!(denied_command(&rules, "kubectl").is_some());
        assert!(denied_command(&rules, "kubectl delete pod x").is_some());
        assert_eq!(denied_command(&rules, "kubectlx get"), None);
    }

    #[test]
    fn rules_that_are_not_bash_rules_deny_nothing() {
        let rules = rules(&["Read(/srv/**)", "Bash(psql", "psql:*"]);
        assert_eq!(denied_command(&rules, "psql"), None);
        assert_eq!(denied_command(&[], "psql"), None);
    }

    #[test]
    fn the_first_denying_rule_is_named() {
        let rules = rules(&["Bash(docker:*)", "Bash(docker exec:*)"]);
        assert_eq!(
            denied_command(&rules, "docker exec db"),
            Some("Bash(docker:*)")
        );
    }

    proptest! {
        #[test]
        fn a_prefix_rule_denies_its_word_wherever_it_runs(
            word in "[a-z][a-z0-9_-]{0,11}",
            args in "[a-z0-9 ./=-]{0,20}",
            before in prop::sample::select(vec!["", "cd /ws && ", "true; ", "x | ", "A=1 ", "(", "echo $("]),
        ) {
            prop_assume!(!RESERVED_WORDS.contains(&word.as_str()));
            let rules = vec![format!("Bash({word}:*)")];
            let command = format!("{before}{word} {args}");
            prop_assert_eq!(denied_command(&rules, &command), Some(rules[0].as_str()));
        }

        #[test]
        fn a_prefix_rule_never_denies_a_longer_word(
            word in "[a-z][a-z0-9_]{0,11}",
            tail in "[a-z0-9_]{1,6}",
            args in "[a-z0-9 ./-]{0,20}",
        ) {
            let rules = vec![format!("Bash({word}:*)")];
            let command = format!("{word}{tail} {args}");
            prop_assert_eq!(denied_command(&rules, &command), None);
        }
    }
}

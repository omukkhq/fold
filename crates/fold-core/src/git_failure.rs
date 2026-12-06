use crate::codes;

/// The most lines of Git's standard error that an error keeps.
pub const TAIL_LINES: usize = 10;

/// The most bytes of Git's standard error that an error keeps.
pub const TAIL_BYTES: usize = 2048;

const REDACTED: &str = "<redacted>";

/// Words that start a token of a well-known host.
const TOKEN_PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "glptt-",
    "xoxb-",
    "xoxp-",
];

/// Names whose `name=value` or `name:value` pair holds a secret.
const SECRET_NAMES: &[&str] = &[
    "access_token",
    "private_token",
    "auth_token",
    "token",
    "password",
    "passwd",
    "secret",
    "api_key",
    "apikey",
];

/// Lines that carry a header with credentials are dropped whole.
const SECRET_LINES: &[&str] = &["authorization", "cookie"];

/// The causes of a failed Git command that fold names with their own error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitCause {
    KeyRefused,
    HostKeyUnknown,
    RepositoryNotFound,
    NetworkUnreachable,
}

impl GitCause {
    pub fn code(self) -> &'static str {
        match self {
            Self::KeyRefused => codes::GIT_KEY_REFUSED,
            Self::HostKeyUnknown => codes::GIT_HOST_KEY_UNKNOWN,
            Self::RepositoryNotFound => codes::GIT_REPOSITORY_NOT_FOUND,
            Self::NetworkUnreachable => codes::GIT_NETWORK_UNREACHABLE,
        }
    }

    pub fn summary(self) -> &'static str {
        match self {
            Self::KeyRefused => "the remote refused the SSH key",
            Self::HostKeyUnknown => "the host key of the remote is unknown or has changed",
            Self::RepositoryNotFound => "the remote repository was not found or needs access",
            Self::NetworkUnreachable => "the remote could not be reached",
        }
    }

    /// The next step for the cause. `daemon_user` is the user whose files and SSH key Git uses, which is the user the daemon runs as.
    pub fn hint(self, daemon_user: Option<&str>) -> String {
        match self {
            Self::KeyRefused => {
                let user = daemon_user.unwrap_or("the user the daemon runs as");
                format!(
                    "Git uses the SSH key of {user}, the user the daemon runs as, and the remote refused it: add the public key of that user to the remote, or use an HTTPS URL"
                )
            }
            Self::HostKeyUnknown => {
                let user = daemon_user.unwrap_or("the user the daemon runs as");
                format!(
                    "the known_hosts file of {user}, the user the daemon runs as, does not hold the host key of the remote: connect once as that user with `ssh <host>` and accept the key, or fix the changed key"
                )
            }
            Self::RepositoryNotFound => "check the URL of the remote and that the user the daemon runs as may read the repository; for HTTPS the daemon has no way to ask for a password".to_owned(),
            Self::NetworkUnreachable => {
                "check the host name in the URL and that the machine of the daemon can reach the remote, then try again".to_owned()
            }
        }
    }
}

/// The cause that the standard error of a failed Git command names, or `None` for any other text. The first cause that matches wins, in the order of the variants: a refused key also prints "Could not read from remote repository", which is no cause by itself.
pub fn classify(stderr: &str) -> Option<GitCause> {
    let text = stderr.to_ascii_lowercase();
    let has = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
    if has(&["permission denied (publickey", "sign_and_send_pubkey"]) {
        Some(GitCause::KeyRefused)
    } else if has(&[
        "host key verification failed",
        "host key is known for",
        "remote host identification has changed",
    ]) {
        Some(GitCause::HostKeyUnknown)
    } else if has(&[
        "repository not found",
        "does not appear to be a git repository",
        "authentication failed",
        "could not read username",
        "could not read password",
        "http basic: access denied",
        "the requested url returned error: 403",
        "the requested url returned error: 404",
    ]) || (text.contains("repository '") && text.contains("' not found"))
    {
        Some(GitCause::RepositoryNotFound)
    } else if has(&[
        "could not resolve host",
        "name or service not known",
        "temporary failure in name resolution",
        "network is unreachable",
        "no route to host",
        "connection timed out",
        "operation timed out",
        "connection refused",
        "connection reset by peer",
        "failed to connect to",
    ]) {
        Some(GitCause::NetworkUnreachable)
    } else {
        None
    }
}

/// The end of Git's standard error that is safe to show: credentials removed, control characters gone, at most [`TAIL_LINES`] lines and [`TAIL_BYTES`] bytes. Credentials go before the cut, so a cut cannot leave the half of a token.
pub fn tail(stderr: &str) -> String {
    let cleaned: String = redact(stderr)
        .chars()
        .map(|c| match c {
            '\r' => '\n',
            c if c.is_control() && c != '\n' && c != '\t' => ' ',
            c => c,
        })
        .collect();
    let lines: Vec<&str> = cleaned
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .collect();
    let kept = &lines[lines.len().saturating_sub(TAIL_LINES)..];
    let joined = kept.join("\n");
    let mut start = joined.len().saturating_sub(TAIL_BYTES);
    while !joined.is_char_boundary(start) {
        start += 1;
    }
    joined[start..].to_owned()
}

/// `text` without the user info of URLs, the lines of credential headers, the value after `Bearer` or `Basic`, the values of secret names and the words that start like a token of a known host.
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let lower = line.to_ascii_lowercase();
        if SECRET_LINES.iter().any(|name| lower.contains(name)) {
            out.push_str(REDACTED);
        } else {
            out.push_str(&redact_line(&redact_user_info(line)));
        }
    }
    out
}

/// Replaces `user:token@` and `user@` of every `scheme://` authority.
fn redact_user_info(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(at) = rest.find("://") {
        let (head, tail) = rest.split_at(at + 3);
        out.push_str(head);
        let end = tail
            .find(|c: char| {
                c.is_whitespace() || matches!(c, '/' | '?' | '#' | '\'' | '"' | '<' | '>')
            })
            .unwrap_or(tail.len());
        let (authority, after) = tail.split_at(end);
        match authority.rfind('@') {
            Some(at_sign) => {
                out.push_str(REDACTED);
                out.push_str(&authority[at_sign..]);
            }
            None => out.push_str(authority),
        }
        rest = after;
    }
    out.push_str(rest);
    out
}

/// Redacts word by word: a word is a run of characters up to a space.
fn redact_line(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut after_scheme = false;
    for (index, word) in line.split(' ').enumerate() {
        if index > 0 {
            out.push(' ');
        }
        let trimmed = word.trim_matches(|c: char| matches!(c, '\'' | '"' | ',' | ';' | '(' | ')'));
        let lower = trimmed.to_ascii_lowercase();
        if after_scheme {
            out.push_str(REDACTED);
            after_scheme = false;
        } else if lower == "bearer" || lower == "basic" {
            out.push_str(word);
            after_scheme = true;
        } else if TOKEN_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        {
            out.push_str(REDACTED);
        } else {
            out.push_str(&redact_pairs(word));
        }
    }
    out
}

/// Replaces the value of each `name=value`, `name:value` and `name=value&…` pair whose name is a secret name.
fn redact_pairs(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let mut first = true;
    for piece in word.split('&') {
        if !first {
            out.push('&');
        }
        first = false;
        let lower = piece.to_ascii_lowercase();
        let hit = SECRET_NAMES.iter().find_map(|name| {
            let at = lower.find(name)?;
            let after = at + name.len();
            let sep = lower[after..].chars().next()?;
            let before_ok = at == 0 || !lower[..at].ends_with(|c: char| c.is_ascii_alphanumeric());
            (matches!(sep, '=' | ':') && before_ok).then_some(after + 1)
        });
        match hit {
            Some(value_start) if value_start < piece.len() => {
                out.push_str(&piece[..value_start]);
                out.push_str(REDACTED);
            }
            _ => out.push_str(piece),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_REFUSED: &str = "git@github.com: Permission denied (publickey).\nfatal: Could not read from remote repository.\n\nPlease make sure you have the correct access rights\nand the repository exists.\n";
    const KEY_REFUSED_HOST: &str = "ssh: connect: debug\nGit@git.example.org: Permission denied (publickey,password).\nfatal: Could not read from remote repository.\n";
    const HOST_UNKNOWN: &str = "No ED25519 host key is known for git.example.org and you have requested strict checking.\nHost key verification failed.\nfatal: Could not read from remote repository.\n";
    const HOST_CHANGED: &str = "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n@    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\nHost key verification failed.\n";
    const NOT_FOUND_HTTPS: &str = "remote: Repository not found.\nfatal: repository 'https://github.com/acme/none.git/' not found\n";
    const NOT_FOUND_LOCAL: &str = "fatal: '/srv/none.git' does not appear to be a git repository\nfatal: Could not read from remote repository.\n";
    const NO_ACCESS_HTTPS: &str =
        "fatal: could not read Username for 'https://github.com': terminal prompts disabled\n";
    const AUTH_FAILED: &str = "remote: HTTP Basic: Access denied\nfatal: Authentication failed for 'https://gitlab.example.org/acme/app.git/'\n";
    const NO_HOST: &str = "ssh: Could not resolve hostname git.nowhere.test: Name or service not known\nfatal: Could not read from remote repository.\n";
    const NO_HTTP_HOST: &str = "fatal: unable to access 'https://git.nowhere.test/a.git/': Could not resolve host: git.nowhere.test\n";
    const UNREACHABLE: &str = "ssh: connect to host 10.0.0.9 port 22: Network is unreachable\nfatal: Could not read from remote repository.\n";
    const CONNECTION_REFUSED: &str = "fatal: unable to access 'http://127.0.0.1:1/a.git/': Failed to connect to 127.0.0.1 port 1 after 0 ms: Connection refused\n";
    const OTHER: &str =
        "error: failed to push some refs\nhint: Updates were rejected because the tip is behind\n";

    #[test]
    fn recorded_samples_map_to_their_cause() {
        let cases = [
            (KEY_REFUSED, Some(GitCause::KeyRefused)),
            (KEY_REFUSED_HOST, Some(GitCause::KeyRefused)),
            (HOST_UNKNOWN, Some(GitCause::HostKeyUnknown)),
            (HOST_CHANGED, Some(GitCause::HostKeyUnknown)),
            (NOT_FOUND_HTTPS, Some(GitCause::RepositoryNotFound)),
            (NOT_FOUND_LOCAL, Some(GitCause::RepositoryNotFound)),
            (NO_ACCESS_HTTPS, Some(GitCause::RepositoryNotFound)),
            (AUTH_FAILED, Some(GitCause::RepositoryNotFound)),
            (NO_HOST, Some(GitCause::NetworkUnreachable)),
            (NO_HTTP_HOST, Some(GitCause::NetworkUnreachable)),
            (UNREACHABLE, Some(GitCause::NetworkUnreachable)),
            (CONNECTION_REFUSED, Some(GitCause::NetworkUnreachable)),
            (OTHER, None),
            ("", None),
            ("fatal: Could not read from remote repository.\n", None),
        ];
        for (stderr, cause) in cases {
            assert_eq!(classify(stderr), cause, "{stderr}");
        }
    }

    #[test]
    fn each_cause_has_its_own_stable_code_and_a_hint() {
        let causes = [
            (GitCause::KeyRefused, "git_key_refused"),
            (GitCause::HostKeyUnknown, "git_host_key_unknown"),
            (GitCause::RepositoryNotFound, "git_repository_not_found"),
            (GitCause::NetworkUnreachable, "git_network_unreachable"),
        ];
        for (cause, code) in causes {
            assert_eq!(cause.code(), code);
            assert!(codes::ALL.contains(&code));
            assert!(!cause.summary().is_empty());
            assert!(!cause.hint(None).is_empty());
        }
    }

    #[test]
    fn the_key_hint_names_the_daemon_user() {
        let hint = GitCause::KeyRefused.hint(Some("fold-daemon"));
        assert!(hint.contains("fold-daemon"));
        assert!(hint.contains("SSH key"));
        assert!(
            GitCause::KeyRefused
                .hint(None)
                .contains("the user the daemon runs as")
        );
        assert!(
            GitCause::HostKeyUnknown
                .hint(Some("fold-daemon"))
                .contains("fold-daemon")
        );
    }

    #[test]
    fn user_info_of_a_url_is_removed() {
        for (input, kept) in [
            (
                "fatal: unable to access 'https://alice:ghp_abcdef123456@github.com/acme/app.git/': The requested URL returned error: 403",
                "<redacted>@github.com/acme/app.git/'",
            ),
            (
                "fatal: repository 'https://oauth2:tok@host.example/x.git' not found",
                "<redacted>@host.example/x.git",
            ),
            (
                "remote: ssh://git@host.example:2222/x.git",
                "<redacted>@host.example:2222",
            ),
            (
                "fetching https://host.example/x.git",
                "https://host.example/x.git",
            ),
        ] {
            let out = redact(input);
            assert!(out.contains(kept), "{out}");
            for secret in ["alice", "ghp_abcdef123456", "oauth2", "tok@", "git@"] {
                assert!(!out.contains(secret), "{secret} in {out}");
            }
        }
    }

    #[test]
    fn tokens_and_authorization_text_are_removed() {
        for input in [
            "> Authorization: Bearer abc123SECRET",
            "authorization: basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==",
            "Set-Cookie: session=SECRET9",
            "using token ghp_SECRET9abc for the push",
            "fatal: could not use github_pat_SECRET9_xyz here",
            "retry with Bearer SECRET9 failed",
            "GET /x?access_token=SECRET9&page=2 refused",
            "password=SECRET9 was refused",
            "private_token:SECRET9",
            "glpat-SECRET9 expired",
        ] {
            let out = redact(input);
            assert!(
                !out.contains("SECRET9") && !out.contains("abc123") && !out.contains("QWxh"),
                "{out}"
            );
            assert!(out.contains(REDACTED), "{out}");
        }
        assert_eq!(redact("page=2&other=x"), "page=2&other=x");
        assert_eq!(redact("tokenizer: ready"), "tokenizer: ready");
    }

    #[test]
    fn the_tail_is_bounded_by_lines_and_bytes() {
        let many: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        let kept = tail(&many);
        assert_eq!(kept.lines().count(), TAIL_LINES);
        assert!(kept.starts_with("line 21") && kept.ends_with("line 30"));

        let long = format!("{}\nend", "é".repeat(5000));
        let kept = tail(&long);
        assert!(kept.len() <= TAIL_BYTES);
        assert!(kept.ends_with("end"));
        assert!(kept.is_char_boundary(0));
    }

    #[test]
    fn the_tail_drops_progress_and_control_characters() {
        let kept = tail("Receiving: 10%\rReceiving: 90%\r\n\u{1b}[31mfatal: boom\u{1b}[0m\n\n");
        assert_eq!(kept, "Receiving: 10%\nReceiving: 90%\n [31mfatal: boom [0m");
    }

    #[test]
    fn a_token_the_cut_would_split_is_removed_before_the_cut() {
        let text = format!("fatal: https://u:SECRET9@h.example/x\n{}", "x\n".repeat(20));
        assert!(!tail(&text).contains("SECRET9"));
        let single = format!("{} https://u:SECRET9@h.example/x", "a".repeat(TAIL_BYTES));
        let kept = tail(&single);
        assert!(!kept.contains("SECRET9") && !kept.contains("u:"));
    }
}

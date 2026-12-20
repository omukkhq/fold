use std::path::Path;

use fold_core::accounts::{AccountName, OVERRIDING_ENV, token_is_old};
use fold_core::config::{ANTHROPIC, Runtime};
use fold_core::{FoldError, ProjectConfig, ProjectPaths, Timestamp};
use fold_daemon::services::agents::accounts::AccountEntry;
use fold_daemon::services::agents::accounts::omp::Registration;

use super::Check;
use super::environment::DaemonReport;
use crate::output;

const NAME: &str = "accounts";
const PROJECT_NAME: &str = "account";

/// The host's accounts: whether each token is still young enough, and whether the workers' environment sets a variable that Claude Code takes before an account's token while a project names an account. `used` names the accounts that registered projects name.
pub(crate) fn accounts_verdict(
    listed: &Result<Vec<AccountEntry>, FoldError>,
    used: &[AccountName],
    report: &DaemonReport,
    now: Timestamp,
) -> Check {
    let accounts = match listed {
        Ok(accounts) => accounts,
        Err(error) => {
            return Check::warn(
                NAME,
                format!("fold cannot read the host's accounts: {}", error.message()),
                error
                    .hint()
                    .unwrap_or("check fold's data folder accounts/")
                    .to_owned(),
            );
        }
    };
    if accounts.is_empty() {
        return Check::ok(NAME, "no available named accounts");
    }
    let overriding: Vec<&str> = match report {
        DaemonReport::Report(environment) if !used.is_empty() => OVERRIDING_ENV
            .into_iter()
            .filter(|name| environment.sign_in_variables.iter().any(|set| set == name))
            .collect(),
        _ => Vec::new(),
    };
    if !overriding.is_empty() {
        let names: Vec<&str> = accounts
            .iter()
            .filter(|entry| !entry.native && used.contains(&entry.name))
            .map(|entry| entry.name.as_str())
            .collect();
        if !names.is_empty() {
            return Check::warn(
                NAME,
                format!(
                    "the workers' environment sets {}, which Claude Code uses before an account's token, so the account {} has no effect",
                    overriding.join(", "),
                    names.join(", ")
                ),
                "remove these variables from the environment the daemon gives its workers (see daemon environment), then `fld restart`",
            );
        }
    }
    let old: Vec<&AccountEntry> = accounts
        .iter()
        .filter(|account| !account.native && token_is_old(account.added_at, now))
        .collect();
    if let Some(first) = old.first() {
        let words: Vec<String> = old
            .iter()
            .map(|account| {
                format!(
                    "{} (added {})",
                    account.name,
                    output::local_time(account.added_at)
                )
            })
            .collect();
        return Check::warn(
            NAME,
            format!(
                "the token of {} is older than 11 months, and a token of claude setup-token lasts one year",
                words.join(", ")
            ),
            format!(
                "run `claude setup-token`, then `fld account update {}` with the new token on stdin",
                first.name
            ),
        );
    }
    let names: Vec<&str> = accounts
        .iter()
        .map(|account| account.name.as_str())
        .collect();
    Check::ok(NAME, format!("accounts: {}", names.join(", ")))
}

/// The account `.fold/config.toml` of the project at `root` names, if the config can be read.
pub(crate) fn named_account(root: &Path) -> Option<AccountName> {
    project_config(root)?.account
}

/// `.fold/config.toml` of the project at `root`, if it can be read.
pub(crate) fn project_config(root: &Path) -> Option<ProjectConfig> {
    let text = std::fs::read_to_string(ProjectPaths::new(root).config()).ok()?;
    ProjectConfig::from_toml(&text).ok()
}

/// A registration alone is insufficient: workers also need a safe native login folder. A named Anthropic account can hold a Claude Code login and an omp login, and each role on Anthropic needs the login of its own harness. The omp logins are read on their own, so an index fold cannot read matters only where a verdict needs it.
pub(crate) fn project_account_verdict(
    config: Option<&ProjectConfig>,
    listed: &Result<Vec<AccountEntry>, FoldError>,
    omp: &Result<Vec<Registration>, FoldError>,
) -> Check {
    let Some((config, name)) =
        config.and_then(|config| config.account.as_ref().map(|name| (config, name)))
    else {
        return Check::ok(
            PROJECT_NAME,
            "the workers use default, Claude Code's own login",
        );
    };
    let Ok(accounts) = listed else {
        return Check::warn(
            PROJECT_NAME,
            format!(
                "the project names the account {name}, and fold cannot read the host's accounts"
            ),
            "check fold's data folder accounts/",
        );
    };
    let claude = accounts.iter().any(|account| &account.name == name);
    let omp_login = omp.as_ref().ok().map(|logins| {
        logins
            .iter()
            .any(|login| &login.name == name && login.provider == ANTHROPIC)
    });
    let runtimes = config.provider_runtimes(ANTHROPIC);
    let needs_omp = runtimes.contains(&Runtime::Omp);
    if (!claude || needs_omp) && omp_login.is_none() {
        return Check::warn(
            PROJECT_NAME,
            format!(
                "the project names the account {name}, and fold cannot read the host's omp logins"
            ),
            "check the file omp.json in fold's data folder accounts/: only its owner may read it",
        );
    }
    let omp_login = omp_login.unwrap_or(false);
    if !claude && (runtimes.contains(&Runtime::Claude) || !omp_login) {
        let held = if omp_login {
            ", which has only an omp login on this host, so no Claude Code worker can start"
        } else {
            ", which is missing or unusable on this host, so no worker can start"
        };
        return Check::fail(
            PROJECT_NAME,
            format!("the project names the account {name}{held}"),
            format!(
                "run `fld account list`. If {name} has no Claude Code login, add one with `fld account login {name}` on Linux or `fld account add {name}` with a setup token on stdin. Otherwise check the native login files and their permissions or select another account with `fld account use <name>`"
            ),
        );
    }
    if needs_omp && !omp_login {
        return Check::fail(
            PROJECT_NAME,
            format!(
                "the project names the account {name}, which has no omp login on this host, so its omp reviewers cannot start"
            ),
            format!(
                "add one with `fld account login {name} --provider anthropic --runtime omp`, or select default in the project's Settings → Accounts"
            ),
        );
    }
    let message = match (claude, omp_login) {
        (true, true) => format!(
            "the workers and fld claude use the account {name}: its Claude Code login and its omp login"
        ),
        (true, false) => format!("the workers and fld claude use the account {name}"),
        _ => format!("the workers use the omp login of the account {name}"),
    };
    Check::ok(PROJECT_NAME, message)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::Status;
    use super::super::environment::WorkerEnvironment;
    use super::*;

    fn entry(name: &str, added_at: Timestamp) -> AccountEntry {
        AccountEntry {
            name: AccountName::parse(name).unwrap(),
            added_at,
            native: false,
        }
    }

    fn report(variables: &[&str]) -> DaemonReport {
        DaemonReport::Report(WorkerEnvironment {
            sign_in_variables: variables.iter().map(|name| (*name).to_owned()).collect(),
            ..WorkerEnvironment::default()
        })
    }

    #[test]
    fn doctor_names_an_old_token_and_a_variable_that_overrides_the_account() {
        let now = Timestamp::from_millis(1_800_000_000_000).unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        let young = now.checked_sub(day * 30).unwrap();
        let old = now.checked_sub(day * 340).unwrap();
        let none = accounts_verdict(&Ok(Vec::new()), &[], &report(&[]), now);
        assert_eq!(none.status, Status::Ok);
        let fine = accounts_verdict(&Ok(vec![entry("work-a", young)]), &[], &report(&[]), now);
        assert_eq!(
            (fine.status, fine.message.as_str()),
            (Status::Ok, "accounts: work-a")
        );
        let aged = accounts_verdict(
            &Ok(vec![entry("work-a", young), entry("work-b", old)]),
            &[],
            &report(&[]),
            now,
        );
        assert_eq!(aged.status, Status::Warn);
        assert!(aged.message.contains("work-b (added "), "{}", aged.message);
        assert!(!aged.message.contains("work-a"));
        assert!(aged.fix.unwrap().contains("fld account update work-b"));
        let used = [AccountName::parse("work-a").unwrap()];
        let accounts = Ok(vec![entry("work-a", young)]);
        for variable in ["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"] {
            let overridden = accounts_verdict(&accounts, &used, &report(&[variable, "HOME"]), now);
            assert_eq!(overridden.status, Status::Warn);
            assert!(
                overridden.message.contains(variable),
                "{}",
                overridden.message
            );
            assert!(overridden.message.contains("account work-a has no effect"));
            assert!(overridden.fix.unwrap().contains("fld restart"));
        }
        let unused = accounts_verdict(&accounts, &[], &report(&["ANTHROPIC_API_KEY"]), now);
        assert_eq!(unused.status, Status::Ok, "no project uses an account");
        let unreadable = accounts_verdict(
            &Err(FoldError::new(fold_core::codes::ACCOUNTS_IO, "x").with_hint("check accounts/")),
            &[],
            &report(&[]),
            now,
        );
        assert_eq!(unreadable.status, Status::Warn);
    }

    #[test]
    fn native_logins_do_not_trigger_setup_token_expiry_or_override_warnings() {
        let now = Timestamp::from_millis(1_800_000_000_000).unwrap();
        let old = now.checked_sub(Duration::from_secs(365 * 86400)).unwrap();
        let native = AccountEntry {
            native: true,
            ..entry("native", old)
        };
        let report = report(&["ANTHROPIC_API_KEY"]);
        let used = [native.name.clone(), AccountName::parse("token").unwrap()];
        let listed = Ok(vec![native, entry("token", now)]);
        let only_native = accounts_verdict(&listed, &used[..1], &report, now);
        assert_eq!(only_native.status, Status::Ok);
        let both = accounts_verdict(&listed, &used, &report, now);
        assert_eq!(both.status, Status::Warn);
        assert!(both.message.contains("account token has no effect"));
        assert!(!both.message.contains("native"));
    }

    fn config(text: &str) -> ProjectConfig {
        ProjectConfig::from_toml(text).unwrap()
    }

    fn omp_login(name: &str, provider: &str, added_at: Timestamp) -> Registration {
        Registration {
            name: AccountName::parse(name).unwrap(),
            provider: provider.to_owned(),
            added_at,
            profile: format!("fold-{name}"),
        }
    }

    #[test]
    fn a_project_that_names_a_missing_account_fails() {
        let now = Timestamp::from_millis(1_800_000_000_000).unwrap();
        let listed = Ok(vec![entry("work-a", now)]);
        let none = Ok(Vec::new());
        let work_a = AccountName::parse("work-a").unwrap();
        assert_eq!(
            project_account_verdict(None, &listed, &none).status,
            Status::Ok
        );
        assert_eq!(
            project_account_verdict(Some(&config("")), &listed, &none).status,
            Status::Ok
        );
        assert_eq!(
            project_account_verdict(Some(&config("account = 'work-a'")), &listed, &none).status,
            Status::Ok
        );
        let missing = project_account_verdict(Some(&config("account = 'gone'")), &listed, &none);
        assert_eq!(missing.status, Status::Fail);
        assert!(missing.fix.unwrap().contains("fld account add gone"));
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".fold")).unwrap();
        assert_eq!(named_account(dir.path()), None);
        std::fs::write(
            dir.path().join(".fold/config.toml"),
            "account = \"work-a\"\n",
        )
        .unwrap();
        assert_eq!(named_account(dir.path()), Some(work_a));
    }

    #[test]
    fn a_project_account_needs_the_login_of_each_harness_its_anthropic_roles_run_on() {
        let now = Timestamp::from_millis(1_800_000_000_000).unwrap();
        let claude = Ok(vec![entry("work", now)]);
        let nothing = Ok(Vec::new());
        let omp = Ok(vec![
            omp_login("work", "anthropic", now),
            omp_login("codex", "openai-codex", now),
        ]);
        let unreadable: Result<Vec<Registration>, FoldError> =
            Err(FoldError::new(fold_core::codes::ACCOUNTS_IO, "x"));
        let plain = config("account = 'work'");
        let reviewer = config(
            "account = 'work'\n[roles.reviewer]\nruntime = 'omp'\nmodel = 'anthropic/claude-opus-5-5'\n",
        );
        // An account with only an omp login is not missing, but Claude Code roles cannot use it.
        let only_omp = project_account_verdict(Some(&plain), &nothing, &omp);
        assert_eq!(only_omp.status, Status::Fail);
        assert!(
            only_omp.message.contains("has only an omp login"),
            "{}",
            only_omp.message
        );
        assert!(only_omp.fix.unwrap().contains("fld account login work"));
        // An omp reviewer on Anthropic needs the omp login of the account too.
        let no_omp = project_account_verdict(Some(&reviewer), &claude, &Ok(Vec::new()));
        assert_eq!(no_omp.status, Status::Fail);
        assert!(
            no_omp.message.contains("has no omp login"),
            "{}",
            no_omp.message
        );
        assert!(
            no_omp
                .fix
                .unwrap()
                .contains("fld account login work --provider anthropic --runtime omp")
        );
        let both = project_account_verdict(Some(&reviewer), &claude, &omp);
        assert_eq!(
            (both.status, both.message.as_str()),
            (
                Status::Ok,
                "the workers and fld claude use the account work: its Claude Code login and its omp login"
            )
        );
        // An omp login of another provider is no part of the Anthropic account.
        let other = config("account = 'codex'");
        assert_eq!(
            project_account_verdict(Some(&other), &nothing, &omp).status,
            Status::Fail
        );
        // An omp index fold cannot read never stops a Claude Code verdict, only one that needs it.
        assert_eq!(
            project_account_verdict(Some(&plain), &claude, &unreadable).status,
            Status::Ok
        );
        assert_eq!(
            project_account_verdict(Some(&reviewer), &claude, &unreadable).status,
            Status::Warn
        );
    }
}

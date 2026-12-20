use std::borrow::Cow;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::Args;
use fold_core::accounts::{AccountName, DEFAULT_ACCOUNT};
use fold_core::profiles::{
    Inventory, PlannedRoute, looks_like_credential, project_fingerprint, safe_model_label,
};
use fold_core::roles::default_model;
use fold_core::{FoldError, ProjectConfig, Role, codes};
use fold_daemon::services::agents::accounts::{self, AccountEntry};
use serde::Serialize;
use sqlx::{ConnectOptions, Connection};

use super::AccountError;
use crate::doctor::read_only_options;
use crate::init::host_paths;
use crate::output;
use crate::serve::{Dirs, current_thread_runtime};
use crate::shared_project::caller_uid;

mod files;

const REDACTED: &str = "[redacted]";

#[derive(Args, Debug)]
#[command(
    after_help = "Run without --plan first. Use the project fingerprint, not its name, in [grants.<fingerprint>]. Each role names one profile, for example reviewer = [\"review\"]. Preview shows project role settings before area, task or start overrides. It does not check sign-in, pay for a turn, or switch accounts."
)]
pub(super) struct PreviewArgs {
    /// Preview a host TOML file in $XDG_CONFIG_HOME/fold (default ~/.config/fold). Pass its name or absolute path. Never put credentials in the plan
    #[arg(long, value_name = "FILE")]
    plan: Option<PathBuf>,
    /// Print the inventory and proposed routes as JSON
    #[arg(long)]
    json: bool,
}

struct Registration {
    slug: String,
    root: String,
    created_at: i64,
}

fn registered(path: &Path) -> Result<Vec<Registration>, AccountError> {
    let failure = || {
        FoldError::new(codes::INTERNAL_ERROR, "cannot read the host registry")
            .with_hint("check access to registry.db and use the fold version that wrote it")
    };
    if !path.try_exists().map_err(|_| failure())? {
        return Ok(Vec::new());
    }
    // With a WAL, even a read-only SQLite connection can create a missing shared-memory file. Ignoring the WAL instead could miss committed registrations.
    let options = read_only_options(path).busy_timeout(Duration::from_secs(2));
    if path
        .with_extension("db-wal")
        .try_exists()
        .map_err(|_| failure())?
        && !path.with_extension("db-shm").is_file()
    {
        return Err(FoldError::new(
            codes::INTERNAL_ERROR,
            "the host registry has a WAL but no shared-memory file",
        )
        .with_hint("let the host daemon open the registry, then run `fld account preview` again")
        .into());
    }
    let runtime = current_thread_runtime().map_err(AccountError::Runtime)?;
    runtime.block_on(async {
        let mut connection = options.connect().await.map_err(|_| failure())?;
        let rows = sqlx::query_as!(
            Registration,
            "SELECT slug, root, created_at FROM projects WHERE removed_at IS NULL ORDER BY slug"
        )
        .fetch_all(&mut connection)
        .await;
        let _ = connection.close().await;
        rows.map_err(|_| failure().into())
    })
}

#[derive(Serialize)]
struct Preview<'a> {
    plan: Option<Plan<'a>>,
    projects: Vec<Project<'a>>,
}

#[derive(Serialize)]
struct Plan<'a> {
    profiles: Vec<&'a str>,
    grant_fingerprints: Vec<&'a str>,
}

#[derive(Serialize)]
struct Project<'a> {
    slug: String,
    fingerprint: String,
    account: Option<Account>,
    issue: Option<&'static str>,
    roles: Vec<RolePreview<'a>>,
}

#[derive(Serialize)]
struct Account {
    name: AccountLabel,
    /// The account's Claude Code login, or `omp` for an Anthropic account that has only an omp login.
    kind: AccountKind,
    status: &'static str,
    /// Whether the Anthropic account has an omp login, which an omp role on Anthropic uses.
    omp_login: bool,
}

#[derive(Serialize)]
#[serde(untagged)]
enum AccountLabel {
    Named(AccountName),
    Label(&'static str),
}

impl AccountLabel {
    fn as_str(&self) -> &str {
        match self {
            Self::Named(name) => name.as_str(),
            Self::Label(label) => label,
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum AccountKind {
    Default,
    Native,
    Named,
    Omp,
    Missing,
}

impl Account {
    /// `omp` holds the names of the host's omp logins of Anthropic, each of which is a part of the Anthropic account of its name.
    fn current(name: Option<AccountName>, accounts: &[AccountEntry], omp: &[AccountName]) -> Self {
        let Some(name) = name else {
            return Self {
                name: AccountLabel::Label(DEFAULT_ACCOUNT),
                kind: AccountKind::Default,
                status: "unverified",
                omp_login: false,
            };
        };
        let omp_login = omp.contains(&name);
        let (kind, status) = match accounts.binary_search_by(|entry| entry.name.cmp(&name)) {
            Ok(index) if accounts[index].native => (AccountKind::Native, "unverified"),
            Ok(_) => (AccountKind::Named, "unverified"),
            Err(_) if omp_login => (AccountKind::Omp, "unverified"),
            Err(_) => (AccountKind::Missing, "unavailable"),
        };
        let name = if looks_like_credential(name.as_str()) {
            AccountLabel::Label(REDACTED)
        } else {
            AccountLabel::Named(name)
        };
        Self {
            name,
            kind,
            status,
            omp_login,
        }
    }
}

#[derive(Serialize)]
struct RolePreview<'a> {
    role: Role,
    current_model: Option<Cow<'static, str>>,
    #[serde(flatten)]
    candidate: Candidate<'a>,
}

#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum Candidate<'a> {
    Interactive,
    Unconfigured,
    Unverified { route: PlannedRoute<'a> },
    Unavailable { reason: String },
}

impl<'a> Candidate<'a> {
    fn for_role(plan: Option<&'a Inventory>, fingerprint: &str, role: Role) -> Self {
        let Some(plan) = plan else {
            return Self::Unconfigured;
        };
        // A current Claude model is a point of comparison, not a request to override the host's candidate model.
        match plan.route(fingerprint, role, None) {
            Ok(Some(route)) => Self::Unverified { route },
            Ok(None) => Self::Unconfigured,
            Err(error) => Self::Unavailable {
                reason: error.to_string(),
            },
        }
    }
}

fn roles<'a>(
    mut config: ProjectConfig,
    plan: Option<&'a Inventory>,
    fingerprint: &str,
) -> Vec<RolePreview<'a>> {
    Role::ALL
        .into_iter()
        .map(|role| {
            let interactive = role == Role::Main && !config.main.supervised;
            let (current_model, candidate) = if interactive {
                (None, Candidate::Interactive)
            } else {
                let model = config
                    .roles
                    .remove(role.as_str())
                    .and_then(|settings| settings.model);
                let current = match model {
                    Some(name) if safe_model_label(&name) => Some(Cow::Owned(name)),
                    Some(_) => Some(Cow::Borrowed(REDACTED)),
                    None => default_model(role).map(Cow::Borrowed),
                };
                (current, Candidate::for_role(plan, fingerprint, role))
            };
            RolePreview {
                role,
                current_model,
                candidate,
            }
        })
        .collect()
}

fn project<'a>(
    row: Registration,
    accounts: &[AccountEntry],
    omp: &[AccountName],
    plan: Option<&'a Inventory>,
) -> Project<'a> {
    // The host binds a grant to a registration, not to the slug or anything in the project's files.
    let fingerprint = project_fingerprint(&row.root, row.created_at);
    let (account, issue, roles) = match files::project(&row.root, caller_uid()) {
        Ok(mut config) => (
            Some(Account::current(config.account.take(), accounts, omp)),
            None,
            roles(config, plan, &fingerprint),
        ),
        Err(reason) => (None, Some(reason), Vec::new()),
    };
    Project {
        slug: if looks_like_credential(&row.slug) {
            REDACTED.to_owned()
        } else {
            row.slug
        },
        fingerprint,
        account,
        issue,
        roles,
    }
}

pub(super) fn run(
    args: &PreviewArgs,
    dirs: &Dirs,
    out: &mut impl Write,
) -> Result<(), AccountError> {
    let host = host_paths(dirs)?;
    let rows = registered(&host.registry_db())?;
    let inventory = args
        .plan
        .as_deref()
        .map(|path| files::plan(dirs, path, &rows))
        .transpose()?;
    let accounts = accounts::available(&host.accounts_dir())?;
    // An omp index fold cannot read shows its Anthropic accounts as missing, and never stops the preview of the rest.
    let omp: Vec<AccountName> = accounts::omp::list(&host.accounts_dir())
        .unwrap_or_default()
        .into_iter()
        .filter(|login| login.provider == fold_core::config::ANTHROPIC)
        .map(|login| login.name)
        .collect();
    let preview = Preview {
        plan: inventory.as_ref().map(|plan| Plan {
            profiles: plan.profile_names().collect(),
            grant_fingerprints: plan.grant_fingerprints().collect(),
        }),
        projects: rows
            .into_iter()
            .map(|row| project(row, &accounts, &omp, inventory.as_ref()))
            .collect(),
    };
    if args.json {
        serde_json::to_writer_pretty(&mut *out, &preview).map_err(io::Error::other)?;
        output::line(out, "")?;
    } else {
        preview.print(out)?;
    }
    Ok(())
}

impl Preview<'_> {
    fn print(&self, out: &mut impl Write) -> io::Result<()> {
        output::line(
            out,
            "Preview only. No account or setting changed. No provider or login was checked.",
        )?;
        if let Some(plan) = &self.plan {
            output::line(
                out,
                &format!("Candidate profiles: {}", plan.profiles.join(", ")),
            )?;
            output::line(
                out,
                &format!("Project grants: {}", plan.grant_fingerprints.join(", ")),
            )?;
        } else {
            output::line(
                out,
                "Use --plan FILE to preview host profiles. Use project fingerprints for grants.",
            )?;
        }
        if self.projects.is_empty() {
            output::line(out, "No registered projects.")?;
        }
        for project in &self.projects {
            output::line(
                out,
                &format!(
                    "{} (fingerprint {})",
                    output::escape_control(&project.slug),
                    project.fingerprint
                ),
            )?;
            if let Some(issue) = project.issue {
                output::line(out, &format!("  unavailable: {issue}"))?;
            }
            if let Some(account) = &project.account {
                let label = match (&account.kind, account.omp_login) {
                    (AccountKind::Default, _) => "Claude Code's own login",
                    (AccountKind::Missing, _) => "missing or unusable on this host",
                    (AccountKind::Native, false) => "native Claude login",
                    (AccountKind::Native, true) => "native Claude login and an omp login",
                    (AccountKind::Named, false) => "named account with a setup token",
                    (AccountKind::Named, true) => {
                        "named account with a setup token and an omp login"
                    }
                    (AccountKind::Omp, _) => "only an omp login, which no Claude Code role can use",
                };
                output::line(
                    out,
                    &format!(
                        "  account {} ({label}, {})",
                        account.name.as_str(),
                        account.status
                    ),
                )?;
            }
            for role in &project.roles {
                role.print(out)?;
            }
        }
        Ok(())
    }
}

impl RolePreview<'_> {
    fn print(&self, out: &mut impl Write) -> io::Result<()> {
        let role = self.role;
        let current = self
            .current_model
            .as_deref()
            .unwrap_or("Claude Code's choice");
        let proposed = match &self.candidate {
            Candidate::Interactive => {
                return output::line(out, "  main: interactive session; no managed route");
            }
            Candidate::Unconfigured => "unconfigured".to_owned(),
            Candidate::Unavailable { reason } => format!("unavailable: {reason}"),
            Candidate::Unverified { route } => {
                let mut text = format!(
                    "profile {} (unverified): runtime {}, provider {}, model {}, effort {}, connection {}, billing scope {}",
                    route.profile,
                    route.runtime,
                    route.provider,
                    route.model,
                    route.effort,
                    route.connection,
                    route.billing_scope,
                );
                if let Some(group) = route.account_group {
                    text.push_str(&format!(
                        "; manual group {group}, alternatives: {}",
                        route.alternatives.join(", ")
                    ));
                }
                text
            }
        };
        output::line(
            out,
            &format!("  {role}: current {current}; candidate {proposed}"),
        )
    }
}

use std::io::Write;
use std::path::{Path, PathBuf};

use clap::Args;
use fold_core::config::Runtime;
use fold_core::layout::SKILLS_DIR;
use fold_core::roles::{LaunchAdvisor, launch_advisor, launch_prompt, resolve_model};
use fold_core::{AreaName, ProjectConfig, ProjectPaths, Role};
use fold_daemon::mcp::loading::Seat;
use fold_daemon::mcp::{INSTRUCTIONS, ListedTool, listed_tools};
use fold_daemon::services::agents::claude::MIN_ADVISOR_VERSION;
use sqlx::Connection;

use super::DoctorError;
use crate::output;

/// Claude Code's tokenizers are not public, so a token count here is the byte count divided by this; it is an estimate, and the report says so.
const BYTES_PER_TOKEN: usize = 4;

/// The project rules Claude Code reads from the project folder, which holds the start folder of every worker.
const PROJECT_RULES: &str = "CLAUDE.md";

#[derive(Args, Debug)]
pub struct ContextArgs {
    /// The project directory or a directory inside it; defaults to the current directory
    #[arg(long, value_name = "DIR")]
    pub(super) project: Option<PathBuf>,
}

/// What one role reads at the start of a session, measured from the text fold writes for its launch.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RoleContext {
    role: Role,
    /// fold measures what a Claude Code session reads; an omp session reads other text.
    runtime: Runtime,
    prompt: usize,
    /// The prompt is the project's own role text with fold's shared rules.
    own_prompt: bool,
    /// The skill's `SKILL.md`; `None` when it is missing.
    skill: Option<usize>,
    loaded: (usize, usize),
    deferred: (usize, usize),
    model: Option<String>,
    advisor: String,
    effort: String,
    cache: String,
}

/// Prints what each supervised role of the project at or above `project` reads at the start of a session: sizes only, never the text.
pub(super) fn run(project: Option<&Path>, out: &mut impl Write) -> Result<(), DoctorError> {
    let paths = crate::commands::remote::project_paths(project).map_err(DoctorError::Project)?;
    let config = super::project_config(&paths).map_err(DoctorError::Project)?;
    let runtime = crate::serve::current_thread_runtime().map_err(DoctorError::Runtime)?;
    let areas = runtime.block_on(area_instructions(&paths.db()));
    let rules = std::fs::metadata(paths.root().join(PROJECT_RULES))
        .ok()
        .filter(std::fs::Metadata::is_file)
        .map(|meta| usize::try_from(meta.len()).unwrap_or(usize::MAX));
    let roles: Vec<RoleContext> = Role::ALL
        .into_iter()
        .filter(|role| *role != Role::Main || config.main.supervised)
        .map(|role| measure(&paths, &config, role))
        .collect::<Result<_, _>>()
        .map_err(DoctorError::Write)?;
    for line in lines(&roles, rules, areas.as_deref()) {
        output::line(out, &line)?;
    }
    Ok(())
}

/// The instructions of each area that has some, by area name; `None` when the database cannot be read.
async fn area_instructions(db: &Path) -> Option<Vec<(String, String)>> {
    let mut conn = super::connect_read_only(db).await.ok()?;
    let rows = sqlx::query_as(
        "SELECT name, instructions FROM areas WHERE instructions IS NOT NULL ORDER BY name",
    )
    .fetch_all(&mut conn)
    .await
    .ok();
    let _ = conn.close().await;
    rows
}

/// The bytes of the `SKILL.md` in `dir`, which Claude Code reads when the agent loads the skill; the skill's other files are read only when it names them. `None` when it is missing.
fn skill_bytes(dir: &Path) -> std::io::Result<Option<usize>> {
    match std::fs::metadata(dir.join("SKILL.md")) {
        Ok(meta) if meta.is_file() => Ok(Some(usize::try_from(meta.len()).unwrap_or(usize::MAX))),
        Ok(_) => Ok(None),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// The count and bytes of `tools`.
fn tool_sum<'a>(tools: impl Iterator<Item = &'a ListedTool>) -> (usize, usize) {
    tools.fold((0, 0), |(count, bytes), tool| {
        (count + 1, bytes.saturating_add(tool.bytes))
    })
}

fn measure(
    paths: &ProjectPaths,
    config: &ProjectConfig,
    role: Role,
) -> std::io::Result<RoleContext> {
    let own = match std::fs::read_to_string(paths.role_prompt(role)) {
        Ok(text) => Some(text),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    let prompt = launch_prompt(role, own.as_deref(), None).len();
    let skill = skill_bytes(&paths.root().join(SKILLS_DIR).join(role.skill()))?;
    let tools = listed_tools(Seat::Role(role));
    let settings = config.role(role);
    let model = resolve_model(role, None, None, None, &settings).map(str::to_owned);
    let (advisor, cache) = match settings.runtime {
        Runtime::Omp => ("none (omp)".to_owned(), "-".to_owned()),
        Runtime::Claude => (
            match launch_advisor(role, model.as_deref(), None, &settings) {
                LaunchAdvisor::Model(advisor) => advisor.to_owned(),
                LaunchAdvisor::Unset => "Claude Code's own".to_owned(),
                LaunchAdvisor::Off if !settings.advisor_enabled => "off (role)".to_owned(),
                LaunchAdvisor::Off => "off (own model)".to_owned(),
            },
            settings.cache_ttl.as_str().to_owned(),
        ),
    };
    Ok(RoleContext {
        role,
        runtime: settings.runtime,
        prompt,
        own_prompt: own.is_some(),
        skill,
        loaded: tool_sum(tools.iter().filter(|tool| tool.always_loaded)),
        deferred: tool_sum(tools.iter().filter(|tool| !tool.always_loaded)),
        model,
        advisor,
        effort: settings
            .effort
            .map_or_else(|| "default".to_owned(), |effort| effort.to_string()),
        cache,
    })
}

/// `980 B` or `12.3 kB`.
fn bytes_text(bytes: usize) -> String {
    if bytes < 1_000 {
        return format!("{bytes} B");
    }
    let tenths = (bytes + 50) / 100;
    format!("{}.{} kB", tenths / 10, tenths % 10)
}

/// `≈3.1k`: the estimated tokens of `bytes`.
fn tokens_estimate(bytes: usize) -> String {
    let tokens = bytes.div_ceil(BYTES_PER_TOKEN);
    if tokens < 1_000 {
        return format!("≈{tokens}");
    }
    let tenths = (tokens + 50) / 100;
    format!("≈{}.{}k", tenths / 10, tenths % 10)
}

/// Rows of cells, each column padded to its widest cell; columns after the first are aligned to the right.
fn table(rows: &[Vec<String>]) -> Vec<String> {
    let columns = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..columns)
        .map(|column| {
            rows.iter()
                .filter_map(|row| row.get(column))
                .map(|cell| cell.chars().count())
                .max()
                .unwrap_or(0)
        })
        .collect();
    rows.iter()
        .map(|row| {
            let cells: Vec<String> = row
                .iter()
                .enumerate()
                .map(|(column, cell)| {
                    let width = widths[column];
                    if column == 0 {
                        format!("{cell:<width$}")
                    } else {
                        format!("{cell:>width$}")
                    }
                })
                .collect();
            format!("  {}", cells.join("   ").trim_end())
        })
        .collect()
}

fn lines(
    roles: &[RoleContext],
    rules: Option<usize>,
    areas: Option<&[(String, String)]>,
) -> Vec<String> {
    let shared = INSTRUCTIONS.len().saturating_add(rules.unwrap_or(0));
    let mut out = vec![
        "What each supervised role reads at the start of a session, measured from the text fold writes for its launch. Tokens are estimates of 4 bytes a token; Claude Code's own system prompt and tools come on top.".to_owned(),
        String::new(),
        format!(
            "Every role: fold's server instructions {} · project rules ({PROJECT_RULES}) {}",
            bytes_text(INSTRUCTIONS.len()),
            rules.map_or_else(|| "none".to_owned(), bytes_text)
        ),
        String::new(),
    ];
    let mut rows = vec![
        [
            "ROLE",
            "PROMPT",
            "SKILL.MD",
            "TOOLS AT START",
            "DEFERRED TOOLS",
            "TOKENS AT START",
        ]
        .map(str::to_owned)
        .to_vec(),
    ];
    for role in roles {
        if role.runtime == Runtime::Omp {
            let mut row = vec![role.role.to_string()];
            row.extend(std::iter::repeat_n("-".to_owned(), 4));
            row.push("not measured (omp)".to_owned());
            rows.push(row);
            continue;
        }
        let at_start = role
            .prompt
            .saturating_add(role.skill.unwrap_or(0))
            .saturating_add(role.loaded.1)
            .saturating_add(shared);
        rows.push(vec![
            role.role.to_string(),
            format!(
                "{}{}",
                bytes_text(role.prompt),
                if role.own_prompt { " (own)" } else { "" }
            ),
            role.skill.map_or_else(|| "missing".to_owned(), bytes_text),
            format!("{} · {}", role.loaded.0, bytes_text(role.loaded.1)),
            format!("{} · {}", role.deferred.0, bytes_text(role.deferred.1)),
            tokens_estimate(at_start),
        ]);
    }
    out.extend(table(&rows));
    out.push("The role's prompt is appended to Claude Code's system prompt; its prompt tells it to load its skill at once, and the skill's other files load only when it names them. A deferred tool's schema costs context only once the agent looks the tool up. (own) is the project's own role text from .fold/roles with fold's shared rules. A role on omp reads other text, which fold does not measure here.".to_owned());
    out.push(String::new());
    let mut rows = vec![
        ["ROLE", "MODEL", "ADVISOR", "EFFORT", "CACHE"]
            .map(str::to_owned)
            .to_vec(),
    ];
    for role in roles {
        rows.push(vec![
            role.role.to_string(),
            role.model
                .as_deref()
                .map_or_else(|| "Claude Code's own".to_owned(), output::escape_control),
            output::escape_control(&role.advisor),
            role.effort.clone(),
            role.cache.clone(),
        ]);
    }
    out.extend(table(&rows));
    out.push(format!(
        "The settings of .fold/config.toml and fold's defaults, before a start, task or area names another model or advisor. Claude Code gets the advisor from {MIN_ADVISOR_VERSION}; an advisor that is the worker's own model is turned off. Effort default leaves Claude Code's own."
    ));
    out.push(String::new());
    match areas {
        None => out.push("AREAS  unavailable: the project database cannot be read".to_owned()),
        Some([]) => out.push("AREAS  no area adds instructions".to_owned()),
        Some(areas) => {
            out.push(
                "AREAS  what an area's instructions add to the prompt of its lead and task workers"
                    .to_owned(),
            );
            let rows: Vec<Vec<String>> = areas
                .iter()
                .map(|(name, instructions)| {
                    let added = AreaName::parse(name).map_or(instructions.len(), |area| {
                        let base = launch_prompt(Role::TaskWorker, None, None);
                        launch_prompt(Role::TaskWorker, None, Some((&area, instructions)))
                            .len()
                            .saturating_sub(base.len())
                    });
                    vec![
                        output::escape_control(name),
                        bytes_text(added),
                        tokens_estimate(added),
                    ]
                })
                .collect();
            out.extend(table(&rows));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(clap::Parser)]
    struct Doctor {
        #[command(flatten)]
        args: super::super::DoctorArgs,
    }

    #[test]
    fn the_project_can_be_named_before_or_after_context() {
        use clap::Parser;
        for argv in [
            ["fld", "--project", "/p", "context"],
            ["fld", "context", "--project", "/p"],
        ] {
            let args = Doctor::try_parse_from(argv).unwrap().args;
            assert_eq!(
                super::super::context_project(&args),
                Some(Some(Path::new("/p"))),
                "{argv:?}"
            );
        }
        let here = Doctor::try_parse_from(["fld", "context"]).unwrap().args;
        assert_eq!(super::super::context_project(&here), Some(None));
        let checks = Doctor::try_parse_from(["fld", "--project", "/p"])
            .unwrap()
            .args;
        assert_eq!(super::super::context_project(&checks), None);
    }

    #[test]
    fn sizes_read_as_bytes_and_estimated_tokens() {
        assert_eq!(bytes_text(0), "0 B");
        assert_eq!(bytes_text(999), "999 B");
        assert_eq!(bytes_text(1_000), "1.0 kB");
        assert_eq!(bytes_text(12_349), "12.3 kB");
        assert_eq!(bytes_text(12_350), "12.4 kB");
        assert_eq!(tokens_estimate(0), "≈0");
        assert_eq!(tokens_estimate(5), "≈2");
        assert_eq!(tokens_estimate(12_400), "≈3.1k");
    }

    fn project() -> (tempfile::TempDir, ProjectPaths) {
        let dir = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(dir.path().to_owned());
        std::fs::create_dir_all(paths.fold_dir()).unwrap();
        (dir, paths)
    }

    #[test]
    fn a_role_is_measured_from_the_text_its_launch_writes_and_its_settings() {
        let (_dir, paths) = project();
        let skill = paths.root().join(SKILLS_DIR).join(Role::Reviewer.skill());
        std::fs::create_dir_all(skill.join("deeper")).unwrap();
        std::fs::write(skill.join("SKILL.md"), "x".repeat(1_200)).unwrap();
        std::fs::write(skill.join("notes.md"), "y".repeat(300)).unwrap();
        std::fs::write(skill.join("deeper/ignored.md"), "z".repeat(50)).unwrap();
        let config = ProjectConfig::from_toml(
            "[roles.reviewer]\neffort = \"high\"\ncache_ttl = \"1h\"\n[roles.task_worker]\nadvisor_enabled = false\n",
        )
        .unwrap();
        let reviewer = measure(&paths, &config, Role::Reviewer).unwrap();
        assert_eq!(reviewer.prompt, Role::Reviewer.prompt().len());
        assert!(!reviewer.own_prompt);
        assert_eq!(reviewer.skill, Some(1_200), "the skill's SKILL.md alone");
        let tools = listed_tools(Seat::Role(Role::Reviewer));
        assert_eq!(reviewer.loaded.0 + reviewer.deferred.0, tools.len());
        assert_eq!(
            reviewer.loaded.0,
            fold_daemon::mcp::loading::always_loaded(Seat::Role(Role::Reviewer)).len()
        );
        assert_eq!(
            reviewer.loaded.1 + reviewer.deferred.1,
            tools.iter().map(|tool| tool.bytes).sum::<usize>()
        );
        assert_eq!(reviewer.model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(
            reviewer.advisor, "off (own model)",
            "an advisor of the reviewer's own model is off"
        );
        assert_eq!(
            (reviewer.effort.as_str(), reviewer.cache.as_str()),
            ("high", "1h")
        );

        let worker = measure(&paths, &config, Role::TaskWorker).unwrap();
        assert_eq!(worker.skill, None);
        assert_eq!(worker.advisor, "off (role)");
        assert_eq!(
            (worker.effort.as_str(), worker.cache.as_str()),
            ("default", "5m")
        );

        std::fs::create_dir_all(paths.role_prompt(Role::AreaLead).parent().unwrap()).unwrap();
        std::fs::write(paths.role_prompt(Role::AreaLead), "Lead the area.").unwrap();
        let sonnet =
            ProjectConfig::from_toml("[roles.area_lead]\nmodel = \"claude-sonnet-5-5\"\n").unwrap();
        let lead = measure(&paths, &sonnet, Role::AreaLead).unwrap();
        assert!(lead.own_prompt);
        assert_eq!(
            lead.prompt,
            Role::AreaLead.with_own_text("Lead the area.").len()
        );
        assert_eq!(lead.model.as_deref(), Some("claude-sonnet-5-5"));
        assert_eq!(lead.advisor, "claude-opus-5-5");
    }

    #[test]
    fn the_report_prints_sizes_settings_and_area_additions_never_text() {
        let role = RoleContext {
            role: Role::TaskWorker,
            runtime: Runtime::Claude,
            prompt: 12_000,
            own_prompt: false,
            skill: Some(4_000),
            loaded: (15, 20_000),
            deferred: (50, 60_000),
            model: Some("claude-sonnet-5-5".to_owned()),
            advisor: "claude-opus-5-5".to_owned(),
            effort: "default".to_owned(),
            cache: "5m".to_owned(),
        };
        let areas = vec![("web".to_owned(), "Use the design tokens.".to_owned())];
        let printed = lines(std::slice::from_ref(&role), Some(2_000), Some(&areas));
        let start = 12_000 + 4_000 + 20_000 + 2_000 + INSTRUCTIONS.len();
        assert!(
            printed.iter().any(|line| line.starts_with("  task_worker")
                && line.contains("12.0 kB")
                && line.contains("15 · 20.0 kB")
                && line.contains("50 · 60.0 kB")
                && line.ends_with(&tokens_estimate(start))),
            "{printed:#?}"
        );
        assert!(
            printed
                .iter()
                .any(|line| line.contains("project rules (CLAUDE.md) 2.0 kB"))
        );
        assert!(printed.iter().any(|line| line.starts_with("  task_worker")
            && line.contains("claude-sonnet-5-5")
            && line.contains("claude-opus-5-5")));
        let added = launch_prompt(
            Role::TaskWorker,
            None,
            Some((&AreaName::parse("web").unwrap(), "Use the design tokens.")),
        )
        .len()
            - Role::TaskWorker.prompt().len();
        assert_eq!(
            printed.last().unwrap(),
            &format!("  web   {}   {}", bytes_text(added), tokens_estimate(added))
        );
        assert!(
            printed
                .iter()
                .all(|line| !line.contains("Use the design tokens"))
        );

        let unread = lines(std::slice::from_ref(&role), None, None);
        assert!(
            unread
                .iter()
                .any(|line| line.contains("project rules (CLAUDE.md) none"))
        );
        assert_eq!(
            unread.last().unwrap(),
            "AREAS  unavailable: the project database cannot be read"
        );
        assert_eq!(
            lines(std::slice::from_ref(&role), None, Some(&[]))
                .last()
                .unwrap(),
            "AREAS  no area adds instructions"
        );
        let omp = RoleContext {
            role: Role::Reviewer,
            runtime: Runtime::Omp,
            ..role
        };
        let printed = lines(&[omp], None, Some(&[]));
        assert!(
            printed
                .iter()
                .any(|line| line.starts_with("  reviewer") && line.ends_with("not measured (omp)")),
            "{printed:#?}"
        );
    }
}

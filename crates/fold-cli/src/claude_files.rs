use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use fold_core::layout::{HOOKS, hook_group};
use fold_core::roles::{Role, session_fingerprint};
use fold_core::{FoldError, codes};
use serde_json::{Map, Value, json};
use thiserror::Error;

/// The project's MCP servers. fold keeps its own server in the user's Claude Code configuration, so a refresh removes the entry an earlier fold wrote here.
pub const MCP_FILE: &str = ".mcp.json";
pub use fold_core::layout::{
    AGENT_ENV, AGENT_TAGS_ENV, ALLOW_FOLD_TOOLS, MCP_SERVER_NAME, MCP_SERVERS_KEY,
};

/// Set by `fld claude --keep-others` on the `claude` it runs, whose `fld mcp` then asks the daemon to keep the main agent's other live sessions connected.
pub const KEEP_OTHERS_ENV: &str = "FOLD_KEEP_OTHERS";

/// The folders of Claude Code files that fold's files sit in. Each folder after `.claude/skills` is the folder of one skill: the `fold` skill and the skill of each role.
pub const FOLDERS: [&str; 8] = [
    ".claude",
    ".claude/skills",
    ".claude/skills/fold",
    ".claude/skills/fold-main",
    ".claude/skills/fold-area-lead",
    ".claude/skills/fold-review-lead",
    ".claude/skills/fold-task-worker",
    ".claude/skills/fold-reviewer",
];

/// The name of each of fold's skills, the last part of its folder in [`FOLDERS`].
pub const SKILL_NAMES: [&str; 6] = [
    "fold",
    "fold-main",
    "fold-area-lead",
    "fold-review-lead",
    "fold-task-worker",
    "fold-reviewer",
];
/// Claude Code's personal skill folder below `HOME`. A personal skill wins over a project skill of the same name, so fold never writes there, and a personal skill with the name of one of fold's skills hides the project's skill from every session on the machine.
pub const PERSONAL_SKILLS_DIR: &str = ".claude/skills";
/// `details.reason` of a refused write into [`PERSONAL_SKILLS_DIR`].
pub const PERSONAL_SKILLS_REASON: &str = "personal_skill_folder";

/// The project's Claude Code settings. A folder whose settings allow tools makes Claude Code warn when the folder is first trusted, so fold keeps its permission and hooks in the user's settings and a refresh removes the ones an earlier fold wrote here.
pub const SETTINGS_FILE: &str = ".claude/settings.json";
/// The `permissions.deny` rules an earlier fold wrote, which a refresh removes. An agent's edits are checked by the `PreToolUse` hook instead: Claude Code reads an `Edit` path as a gitignore pattern, a deny rule always wins over an allow rule, and a `!` carve-out never reopens a path below a folder a deny rule matches, so no rule denies the project folder but `.fold/ws/` (<https://code.claude.com/docs/en/permissions#read-and-edit>).
const OLD_DENY: [&str; 2] = ["Edit(/main/**)", "Write(/main/**)"];
/// A hook command that starts with this belongs to fold, and a refresh replaces it.
/// `fold hook` is what files written before the binary became `fld` hold; a refresh replaces those too.
const HOOK_PREFIXES: [&str; 2] = ["fld hook", "fold hook"];

pub const AGENTS_FILE: &str = "AGENTS.md";
pub const CLAUDE_FILE: &str = "CLAUDE.md";
/// fold's own text in the file from [`instructions_file`] sits between these lines.
pub const AGENTS_BEGIN: &str = "<!-- fold:begin -->";
pub const AGENTS_END: &str = "<!-- fold:end -->";

/// The `fold` skill: the index of the role skills, and the skill of a session opened by hand, which has no role.
pub const SKILL_FILE: &str = ".claude/skills/fold/SKILL.md";
/// The reference beside the skill: fold's file formats, the human's commands and the web app's screens, which a session reads when its task needs them instead of holding them in every context.
pub const REFERENCE_FILE: &str = ".claude/skills/fold/REFERENCE.md";
/// Each role has a skill of its own, so that one Skill call loads the steps of the role and nothing else.
pub const MAIN_SKILL_FILE: &str = ".claude/skills/fold-main/SKILL.md";
/// See [`MAIN_SKILL_FILE`].
pub const AREA_LEAD_SKILL_FILE: &str = ".claude/skills/fold-area-lead/SKILL.md";
/// See [`MAIN_SKILL_FILE`].
pub const REVIEW_LEAD_SKILL_FILE: &str = ".claude/skills/fold-review-lead/SKILL.md";
/// See [`MAIN_SKILL_FILE`].
pub const TASK_WORKER_SKILL_FILE: &str = ".claude/skills/fold-task-worker/SKILL.md";
/// See [`MAIN_SKILL_FILE`].
pub const REVIEWER_SKILL_FILE: &str = ".claude/skills/fold-reviewer/SKILL.md";
/// Every error code with what to do, which an agent reads only when a refusal's hint does not settle its next step.
pub const ERRORS_FILE: &str = ".claude/skills/fold/ERRORS.md";
/// The on-demand files beside the `fold` skill: the rarer procedures that a role skill names with the moment to read each, so that every session loads a short skill and reads a procedure only when its work comes up. They sit in the `fold` skill's folder because several roles share each one, and a worker's start folder gets a copy of every file there.
pub const ON_DEMAND_FILES: [&str; 16] = [
    ".claude/skills/fold/WORKERS.md",
    ".claude/skills/fold/DRAFTING.md",
    ".claude/skills/fold/KINDS.md",
    ".claude/skills/fold/BUILDING.md",
    ".claude/skills/fold/REVIEWING.md",
    ".claude/skills/fold/BATCHES.md",
    ".claude/skills/fold/INTEGRATION.md",
    ".claude/skills/fold/PROJECT_FOLDER.md",
    ".claude/skills/fold/SHARED.md",
    ".claude/skills/fold/DIRECT_CHANGE.md",
    ".claude/skills/fold/DRAFT_PLANS.md",
    ".claude/skills/fold/MAIN_SESSION.md",
    ".claude/skills/fold/SECURITY.md",
    ".claude/skills/fold/AUDIT.md",
    ".claude/skills/fold/FLOW_TEST.md",
    ".claude/skills/fold/KNOWLEDGE.md",
];
/// The files of fold's skills, which fold owns whole.
pub const SKILL_FILES: [&str; 24] = [
    SKILL_FILE,
    REFERENCE_FILE,
    MAIN_SKILL_FILE,
    AREA_LEAD_SKILL_FILE,
    REVIEW_LEAD_SKILL_FILE,
    TASK_WORKER_SKILL_FILE,
    REVIEWER_SKILL_FILE,
    ERRORS_FILE,
    ON_DEMAND_FILES[0],
    ON_DEMAND_FILES[1],
    ON_DEMAND_FILES[2],
    ON_DEMAND_FILES[3],
    ON_DEMAND_FILES[4],
    ON_DEMAND_FILES[5],
    ON_DEMAND_FILES[6],
    ON_DEMAND_FILES[7],
    ON_DEMAND_FILES[8],
    ON_DEMAND_FILES[9],
    ON_DEMAND_FILES[10],
    ON_DEMAND_FILES[11],
    ON_DEMAND_FILES[12],
    ON_DEMAND_FILES[13],
    ON_DEMAND_FILES[14],
    ON_DEMAND_FILES[15],
];

/// Not named `AGENTS.md`, so an agent working in the fold repository never loads it as rules.
const AGENTS_SECTION: &str = include_str!("../templates/agents_section.md");
const REFERENCE: &str = include_str!("../templates/REFERENCE.md");
const ERRORS: &str = include_str!("../templates/ERRORS.md");
/// The note that an omp worker's prompt holds between its role skill and the project's instructions: omp runs with none of Claude Code's tools or skills, so the note maps the Claude Code tools that the role texts name to the host tools and says where the skill's other files are.
pub const OMP_TOOL_NOTE: &str = include_str!("../templates/omp_tools.md");

/// Joins the sections of one skill, so that an agent loads one skill for its role while each section has one source that several skills share. The first section holds the skill's frontmatter, and the shared rules always come last.
macro_rules! skill {
    ($($section:literal),+) => {
        concat!(
            $(include_str!(concat!("../templates/parts/", $section, ".md")), "\n",)+
            include_str!("../templates/parts/shared.md")
        )
    };
}

/// Joins the sections of one on-demand file under its title. A section that a role skill holds and another role reads on demand has one source for both.
macro_rules! on_demand {
    ($title:literal, $($section:literal),+) => {
        concat!(
            "# fold: ", $title, "\n\n",
            "This file belongs to the skills that name it. Read it when your role skill says, and follow it as part of that skill.\n\n",
            $(include_str!(concat!("../templates/parts/", $section, ".md")), "\n",)+
        )
    };
}

const SKILL: &str = skill!("index", "identity");
/// The skill of each role: the steps of that role and the shared rules it needs every turn, so that a worker loads only what its role needs. The rarer procedures are in [`ON_DEMAND_TEXTS`].
const MAIN_SKILL: &str = skill!("main", "identity", "orchestrator", "template");
const AREA_LEAD_SKILL: &str = skill!("area_lead", "orchestrator", "template");
const REVIEW_LEAD_SKILL: &str = skill!("review_lead", "scope");
const TASK_WORKER_SKILL: &str = skill!("task_worker", "building");
const REVIEWER_SKILL: &str = skill!("reviewer", "reviewing", "scope");

/// The text fold writes into each of [`ON_DEMAND_FILES`], in the same order.
pub const ON_DEMAND_TEXTS: [&str; 16] = [
    on_demand!("worker agents", "workers", "stalls"),
    on_demand!("drafting requests", "drafting"),
    on_demand!("task kinds", "kinds"),
    on_demand!("building a task", "building"),
    on_demand!("reviewing", "reviewing", "scope"),
    on_demand!("review batches", "batch"),
    on_demand!("integration", "integration", "conflict_fix"),
    on_demand!("the project folder", "project_folder"),
    on_demand!("shared rules in full", "shared_full"),
    on_demand!("direct changes", "direct_change"),
    on_demand!("draft plans", "draft_plans"),
    on_demand!("the main session", "main_session"),
    on_demand!("security at a trust boundary", "security"),
    on_demand!("code reviews and audits", "audit"),
    on_demand!("flow tests", "flow_test"),
    on_demand!("knowledge", "knowledge"),
];

/// The text fold writes into each of [`SKILL_FILES`], in the same order.
pub const SKILL_TEXTS: [&str; 24] = [
    SKILL,
    REFERENCE,
    MAIN_SKILL,
    AREA_LEAD_SKILL,
    REVIEW_LEAD_SKILL,
    TASK_WORKER_SKILL,
    REVIEWER_SKILL,
    ERRORS,
    ON_DEMAND_TEXTS[0],
    ON_DEMAND_TEXTS[1],
    ON_DEMAND_TEXTS[2],
    ON_DEMAND_TEXTS[3],
    ON_DEMAND_TEXTS[4],
    ON_DEMAND_TEXTS[5],
    ON_DEMAND_TEXTS[6],
    ON_DEMAND_TEXTS[7],
    ON_DEMAND_TEXTS[8],
    ON_DEMAND_TEXTS[9],
    ON_DEMAND_TEXTS[10],
    ON_DEMAND_TEXTS[11],
    ON_DEMAND_TEXTS[12],
    ON_DEMAND_TEXTS[13],
    ON_DEMAND_TEXTS[14],
    ON_DEMAND_TEXTS[15],
];

/// The skill file that holds the steps of `role`. The supervised main loads the interactive main agent's skill.
pub fn role_skill_file(role: Role) -> &'static str {
    match role {
        Role::Main => MAIN_SKILL_FILE,
        Role::AreaLead => AREA_LEAD_SKILL_FILE,
        Role::ReviewLead => REVIEW_LEAD_SKILL_FILE,
        Role::TaskWorker => TASK_WORKER_SKILL_FILE,
        Role::Reviewer => REVIEWER_SKILL_FILE,
    }
}

/// The text of the skill that holds the steps of `role`, which [`role_skill_file`] names.
pub fn role_skill(role: Role) -> &'static str {
    match role {
        Role::Main => MAIN_SKILL,
        Role::AreaLead => AREA_LEAD_SKILL,
        Role::ReviewLead => REVIEW_LEAD_SKILL,
        Role::TaskWorker => TASK_WORKER_SKILL,
        Role::Reviewer => REVIEWER_SKILL,
    }
}

/// The fingerprint of the skill texts this fld writes for a session of each role (see [`role_fingerprint`]).
pub fn worker_fingerprints() -> BTreeMap<Role, String> {
    Role::ALL
        .into_iter()
        .map(|role| (role, role_fingerprint(role)))
        .collect()
}

/// The fingerprint of the skill texts a session of `role` reads: its role skill, whose sections include the shared rules, the shared `fold` skill, reference and error list, the on-demand files and the [`OMP_TOOL_NOTE`] of an omp worker's prompt, so a change of a rule in any of them sends the reload note. The daemon keeps one fingerprint for each role whatever its runtime, so a change of the note alone reloads Claude Code workers too. The main agent's own session that `fld claude` starts reads the skills of [`Role::Main`].
pub fn role_fingerprint(role: Role) -> String {
    let texts: Vec<&str> = [role_skill(role), SKILL, REFERENCE, ERRORS, OMP_TOOL_NOTE]
        .into_iter()
        .chain(ON_DEMAND_TEXTS)
        .collect();
    session_fingerprint(&texts)
}

/// `details.reason` of a Claude Code file that fold cannot merge into.
pub const MALFORMED_REASON: &str = "malformed_claude_file";

/// Each of these in the project root or a parent directory makes Claude Code skip `AGENTS.md`. The root `CLAUDE.md` is the exception when it gets fold's section or links to the root `AGENTS.md`.
pub const SHADOWING_FILES: [&str; 3] = [CLAUDE_FILE, ".claude/CLAUDE.md", "CLAUDE.local.md"];
/// The user's own instructions below `HOME`, which never shadow `AGENTS.md`.
const USER_FILE: &str = ".claude/CLAUDE.md";

#[derive(Debug, Error)]
pub enum ClaudeFileError {
    /// `invalid_request` with `details.reason` [`MALFORMED_REASON`]; the file is left as it is.
    #[error(transparent)]
    Malformed(FoldError),
    /// `invalid_path`: the instructions file is a symbolic link that does not lead to a regular file inside the project folder; every file is left as it is.
    #[error(transparent)]
    Link(FoldError),
    /// `invalid_request` with `details.reason` [`PERSONAL_SKILLS_REASON`]: the project's skill folder is the personal skill folder of `HOME`; no file is written.
    #[error(transparent)]
    PersonalSkills(FoldError),
    #[error("cannot write {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl ClaudeFileError {
    pub fn code(&self) -> Option<&'static str> {
        match self {
            Self::Malformed(error) | Self::Link(error) | Self::PersonalSkills(error) => {
                Some(error.code())
            }
            Self::Io { .. } => None,
        }
    }

    pub fn hint(&self) -> Option<&str> {
        match self {
            Self::Malformed(error) | Self::Link(error) | Self::PersonalSkills(error) => {
                error.hint()
            }
            Self::Io { .. } => None,
        }
    }
}

/// The root file that gets fold's marked section, which is the one Claude Code reads: `CLAUDE.md` when it is there and is no symbolic link, else `AGENTS.md`. Claude Code reads a `CLAUDE.md` file in place of `AGENTS.md`, and a `CLAUDE.md` link usually leads to `AGENTS.md`.
pub fn instructions_file(root: &Path) -> &'static str {
    match std::fs::symlink_metadata(root.join(CLAUDE_FILE)) {
        Ok(meta) if !meta.file_type().is_symlink() => CLAUDE_FILE,
        _ => AGENTS_FILE,
    }
}

/// The name and text of the root instructions file that Claude Code reads in the project at `root`, see [`instructions_file`], for a session that gets the project's instructions in its prompt instead. A link is read only when it leads to a regular file inside the project folder, as [`write`] requires; no file gives `None`. Blocking.
pub fn instructions_text(root: &Path) -> Result<Option<(&'static str, String)>, ClaudeFileError> {
    let project = std::fs::canonicalize(root).map_err(|source| ClaudeFileError::Io {
        path: root.to_owned(),
        source,
    })?;
    let name = instructions_file(root);
    let path = root.join(name);
    let end = in_project(&project, &path)?;
    Ok(read_text(&path, &end)?.map(|text| (name, text)))
}

/// The root instructions file that does not get the section.
fn other_instructions_file(name: &str) -> &'static str {
    if name == CLAUDE_FILE {
        AGENTS_FILE
    } else {
        CLAUDE_FILE
    }
}

/// Whether both paths lead to one existing file.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// The other root instructions file when a refresh would remove a fold section from it, such as `AGENTS.md` after a `CLAUDE.md` file was added. A file whose fold markers a refresh refuses counts too.
pub fn stale_section(root: &Path) -> Option<&'static str> {
    let project = std::fs::canonicalize(root).ok()?;
    let name = instructions_file(root);
    match without_stale_section(&project, root, name) {
        Ok(Some(_)) | Err(ClaudeFileError::Malformed(_)) => Some(other_instructions_file(name)),
        Ok(None) | Err(_) => None,
    }
}

/// Writes or refreshes fold's Claude Code files in the project root, keeping everything in them that fold does not own: the marked section in [`instructions_file`], the fold skill with its reference and the skill of each role. The other root instructions file loses a section an earlier write left there, so the project holds one, and [`MCP_FILE`] and [`SETTINGS_FILE`] lose the entries an earlier fold wrote; a file that held nothing else goes. Every file is checked and every symbolic link followed before the first file changes, so a refusal leaves all of them untouched. A file whose content would not change is not written, so its modification time stays.
/// `home` is the user's `HOME`: a project whose skill folder is the personal one of `home` is refused before any file changes.
pub fn write(root: &Path, home: Option<&Path>) -> Result<(), ClaudeFileError> {
    refuse_personal_skills(root, home)?;
    let project = std::fs::canonicalize(root).map_err(|source| ClaudeFileError::Io {
        path: root.to_owned(),
        source,
    })?;
    let mut changes = old_entries_removed(root)?;
    let name = instructions_file(root);
    let instructions_path = root.join(name);
    let instructions_end = in_project(&project, &instructions_path)?;
    let instructions = agents_md(
        read_text(&instructions_path, &instructions_end)?.as_deref(),
        AGENTS_SECTION,
    )
    .map_err(|problem| malformed(&instructions_path, problem))?;
    changes.push(Change::Write(instructions_end, instructions.into_bytes()));
    if let Some((end, text)) = without_stale_section(&project, root, name)? {
        changes.push(Change::Write(end, text));
    }
    changes.extend(skill_changes(root)?);
    for change in &changes {
        change.apply()?;
    }
    Ok(())
}

/// Writes the files of fold's skills, which fold owns whole, and nothing else: `fld claude` and the daemon call it on every start, so a project that an older fold set up gets the skills its prompts name without a refresh, while the files that hold the user's text change only through [`write`]. A file whose content would not change is not written, and a file the user added next to the skills stays.
/// A project whose skill folder is the personal one of `home` is refused, as in [`write`].
pub fn write_skills(root: &Path, home: Option<&Path>) -> Result<(), ClaudeFileError> {
    refuse_personal_skills(root, home)?;
    for change in skill_changes(root)? {
        change.apply()?;
    }
    Ok(())
}

/// Whether the skill folder of the project at `root` is the personal skill folder of `home`, compared by the paths their symbolic links lead to. Either path may be missing: its nearest existing folder is resolved and the rest appended, so a project that has no `.claude` yet is caught too.
pub fn is_personal_skill_folder(root: &Path, home: &Path) -> bool {
    resolved(&root.join(PERSONAL_SKILLS_DIR)) == resolved(&home.join(PERSONAL_SKILLS_DIR))
}

/// `path` with its longest existing ancestor made canonical and the missing rest appended.
fn resolved(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if let Ok(canonical) = std::fs::canonicalize(ancestor) {
            return match path.strip_prefix(ancestor) {
                Ok(rest) if !rest.as_os_str().is_empty() => canonical.join(rest),
                _ => canonical,
            };
        }
    }
    path.to_owned()
}

/// The refusal of a write into the personal skill folder of `home`; no `home` refuses nothing.
pub fn refuse_personal_skills(root: &Path, home: Option<&Path>) -> Result<(), ClaudeFileError> {
    let Some(home) = home else {
        return Ok(());
    };
    if !is_personal_skill_folder(root, home) {
        return Ok(());
    }
    let skills = home.join(PERSONAL_SKILLS_DIR);
    Err(ClaudeFileError::PersonalSkills(
        FoldError::new(
            codes::INVALID_REQUEST,
            format!(
                "{} is Claude Code's personal skill folder; fold skills written there would hide the skills of every project",
                skills.display()
            ),
        )
        .with_details([
            ("reason", json!(PERSONAL_SKILLS_REASON)),
            ("path", json!(skills.display().to_string())),
        ])
        .with_hint(format!(
            "use a project folder other than {}, such as a new folder below it",
            root.display()
        )),
    ))
}

/// The personal skills below `home` whose names are fold's skill names, each the folder (or link) to remove. fold never removes them.
pub fn personal_fold_skills(home: &Path) -> Vec<PathBuf> {
    SKILL_NAMES
        .into_iter()
        .map(|name| home.join(PERSONAL_SKILLS_DIR).join(name))
        .filter(|path| std::fs::symlink_metadata(path).is_ok())
        .collect()
}

/// The problem that [`personal_fold_skills`] found, for the warning of `fld claude` and `fld serve` and the failure of `fld doctor`.
pub fn personal_skills_problem(skills: &[PathBuf]) -> String {
    format!(
        "personal Claude Code skills hide fold's project skills from every session on this machine: {}",
        joined(skills)
    )
}

/// The fix of [`personal_skills_problem`].
pub fn personal_skills_fix(skills: &[PathBuf]) -> String {
    format!(
        "remove these folders; fold never deletes them: {}",
        joined(skills)
    )
}

/// The line `fld claude` and `fld serve` print at start when [`personal_fold_skills`] finds any.
pub fn personal_skills_warning(skills: &[PathBuf]) -> Option<String> {
    (!skills.is_empty()).then(|| {
        format!(
            "warning: {}; {}",
            personal_skills_problem(skills),
            personal_skills_fix(skills)
        )
    })
}

fn joined(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The writes of [`SKILL_FILES`], each to the end of any link at its path.
fn skill_changes(root: &Path) -> Result<Vec<Change>, ClaudeFileError> {
    SKILL_FILES
        .into_iter()
        .zip(SKILL_TEXTS)
        .map(|(relative, text)| {
            Ok(Change::Write(
                link_end_of(&root.join(relative))?,
                text.as_bytes().to_vec(),
            ))
        })
        .collect()
}

/// One file change of [`write`], decided before any file changes.
enum Change {
    /// The file at the end of any link gets these bytes.
    Write(PathBuf, Vec<u8>),
    /// The regular file goes.
    Remove(PathBuf),
}

impl Change {
    fn apply(&self) -> Result<(), ClaudeFileError> {
        match self {
            Self::Write(path, content) => replace(path, content),
            Self::Remove(path) => match std::fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(source) => Err(ClaudeFileError::Io {
                    path: path.clone(),
                    source,
                }),
            },
        }
    }
}

/// The project files that still hold entries an earlier fold wrote there: its server in [`MCP_FILE`], or its permission, hooks or deny rules in [`SETTINGS_FILE`]. A file fold cannot read counts as holding none.
pub fn old_entries(root: &Path) -> Vec<&'static str> {
    [
        (MCP_FILE, remove_fold_server as Removal),
        (SETTINGS_FILE, remove_fold_settings),
    ]
    .into_iter()
    .filter(|(relative, remove)| {
        let path = root.join(relative);
        matches!(without_fold(&path, *remove, PROJECT_HINT), Ok(Some(_)))
    })
    .map(|(relative, _)| relative)
    .collect()
}

/// The changes that take fold's old entries out of the project's MCP and settings files. A file that is absent stays absent.
fn old_entries_removed(root: &Path) -> Result<Vec<Change>, ClaudeFileError> {
    let mut changes = Vec::new();
    for (relative, remove) in [
        (MCP_FILE, remove_fold_server as Removal),
        (SETTINGS_FILE, remove_fold_settings),
    ] {
        let path = root.join(relative);
        let Some(object) = without_fold(&path, remove, PROJECT_HINT)? else {
            continue;
        };
        let regular =
            std::fs::symlink_metadata(&path).is_ok_and(|meta| !meta.file_type().is_symlink());
        changes.push(if object.is_empty() && regular {
            Change::Remove(path)
        } else {
            Change::Write(
                link_end_of(&path)?,
                json_bytes(&path, object, PROJECT_HINT)?,
            )
        });
    }
    Ok(changes)
}

/// Takes fold's entries out of a JSON object; `prune` also takes out each container that held only fold's entries.
type Removal = fn(&mut Map<String, Value>, bool) -> Result<(), &'static str>;

/// The JSON object of the file at `path` without fold's entries, or `None` when the file is absent or holds none of them.
fn without_fold(
    path: &Path,
    remove: Removal,
    hint: &str,
) -> Result<Option<Map<String, Value>>, ClaudeFileError> {
    let Some(mut object) = read_object(path, hint)? else {
        return Ok(None);
    };
    let before = object.clone();
    remove(&mut object, true).map_err(|problem| malformed_with(path, problem, hint))?;
    Ok((object != before).then_some(object))
}

/// The other root instructions file without fold's section, when it holds one and is a regular file inside the project folder other than the one that gets the section. A link that leads elsewhere is left as it is.
fn without_stale_section(
    project: &Path,
    root: &Path,
    name: &str,
) -> Result<Option<(PathBuf, Vec<u8>)>, ClaudeFileError> {
    let path = root.join(other_instructions_file(name));
    let Ok(end) = std::fs::canonicalize(&path) else {
        return Ok(None);
    };
    if !end.starts_with(project) || !end.is_file() || same_file(&end, &root.join(name)) {
        return Ok(None);
    }
    let Some(text) = read_text(&path, &end)? else {
        return Ok(None);
    };
    let stripped = without_section(&text).map_err(|problem| malformed(&path, problem))?;
    Ok(stripped.map(|text| (end, text.into_bytes())))
}

/// The file fold writes for the instructions file at `path`: `path` itself when it is no symbolic link, else the regular file inside the project folder (`project`, canonical) that the link leads to. A link that leads elsewhere is refused, so the section is part of the project's revisions and reaches every workspace.
fn in_project(project: &Path, path: &Path) -> Result<PathBuf, ClaudeFileError> {
    let io_error = |source| ClaudeFileError::Io {
        path: path.to_owned(),
        source,
    };
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {}
        Ok(_) => return Ok(path.to_owned()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(path.to_owned()),
        Err(source) => return Err(io_error(source)),
    }
    match std::fs::canonicalize(path) {
        Ok(end) if !end.starts_with(project) => {
            Err(link_refused(path, "leads outside the project folder"))
        }
        Ok(end) if end.is_file() => Ok(end),
        Ok(_) => Err(link_refused(path, "leads to no regular file")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            Err(link_refused(path, "leads to no file"))
        }
        Err(source) => Err(io_error(source)),
    }
}

fn link_refused(path: &Path, problem: &str) -> ClaudeFileError {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    ClaudeFileError::Link(
        FoldError::new(
            codes::INVALID_PATH,
            format!("{} is a symbolic link that {problem}", path.display()),
        )
        .with_details([("path", json!(path.display().to_string()))])
        .with_hint(format!(
            "point {name} at a file inside the project folder or replace the link with a file, then run the command again"
        )),
    )
}

/// The end of the links that start at `path`, which may lead anywhere and to a file that does not exist yet.
pub(crate) fn link_end_of(path: &Path) -> Result<PathBuf, ClaudeFileError> {
    link_end(path).map_err(|source| ClaudeFileError::Io {
        path: path.to_owned(),
        source,
    })
}

/// The text at `end`, the file `path` leads to; an error names `path`.
fn read_text(path: &Path, end: &Path) -> Result<Option<String>, ClaudeFileError> {
    match read(end)? {
        Some(bytes) => Ok(Some(
            String::from_utf8(bytes).map_err(|_| malformed(path, "is not UTF-8"))?,
        )),
        None => Ok(None),
    }
}

pub(crate) fn read(path: &Path) -> Result<Option<Vec<u8>>, ClaudeFileError> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(ClaudeFileError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

/// The hint of a malformed project file.
const PROJECT_HINT: &str = "correct or move the file, then run `fld init --refresh`";

fn malformed(path: &Path, problem: &str) -> ClaudeFileError {
    malformed_with(path, problem, PROJECT_HINT)
}

pub(crate) fn malformed_with(path: &Path, problem: &str, hint: &str) -> ClaudeFileError {
    ClaudeFileError::Malformed(
        FoldError::new(
            codes::INVALID_REQUEST,
            format!("{} {problem}", path.display()),
        )
        .with_details([
            ("reason", json!(MALFORMED_REASON)),
            ("path", json!(path.display().to_string())),
        ])
        .with_hint(hint),
    )
}

/// The JSON object the file at `path` holds, `None` when the file is absent.
pub(crate) fn read_object(
    path: &Path,
    hint: &str,
) -> Result<Option<Map<String, Value>>, ClaudeFileError> {
    read(path)?
        .map(|bytes| parse_object(path, &bytes, hint))
        .transpose()
}

/// The JSON object in `bytes`, the content of the file at `path`.
pub(crate) fn parse_object(
    path: &Path,
    bytes: &[u8],
    hint: &str,
) -> Result<Map<String, Value>, ClaudeFileError> {
    match serde_json::from_slice(bytes) {
        Ok(Value::Object(object)) => Ok(object),
        Ok(_) => Err(malformed_with(path, "does not hold a JSON object", hint)),
        Err(_) => Err(malformed_with(path, "is not valid JSON", hint)),
    }
}

/// The object pretty-printed with a final newline, as Claude Code writes its own files.
pub(crate) fn json_bytes(
    path: &Path,
    object: Map<String, Value>,
    hint: &str,
) -> Result<Vec<u8>, ClaudeFileError> {
    let mut bytes = serde_json::to_vec_pretty(&Value::Object(object))
        .map_err(|_| malformed_with(path, "cannot be written as JSON", hint))?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// The member `key` of `object` as an object, inserted empty when absent.
fn object_at<'a>(
    object: &'a mut Map<String, Value>,
    key: &str,
    problem: &'static str,
) -> Result<&'a mut Map<String, Value>, &'static str> {
    object
        .entry(key)
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
        .ok_or(problem)
}

/// The member `key` of `object` as an array, inserted empty when absent.
fn array_at<'a>(
    object: &'a mut Map<String, Value>,
    key: &str,
    problem: &'static str,
) -> Result<&'a mut Vec<Value>, &'static str> {
    object
        .entry(key)
        .or_insert_with(|| Value::Array(Vec::new()))
        .as_array_mut()
        .ok_or(problem)
}

/// The fold server entry of the user's configuration, as `claude mcp add --scope user` writes an entry for `fld mcp`. It sets no `FOLD_AGENT`: Claude Code starts the server with its own environment, which holds the agent name in a session that fold started, and an unset name is a session that registers by hand.
pub(crate) fn add_fold_server(object: &mut Map<String, Value>) -> Result<(), &'static str> {
    let servers = object_at(
        object,
        MCP_SERVERS_KEY,
        "has an mcpServers that is not an object",
    )?;
    servers.insert(
        MCP_SERVER_NAME.to_owned(),
        json!({"type": "stdio", "command": "fld", "args": [fold_core::layout::MCP_COMMAND], "env": {}}),
    );
    Ok(())
}

pub(crate) fn remove_fold_server(
    object: &mut Map<String, Value>,
    prune: bool,
) -> Result<(), &'static str> {
    let Some(servers) = object.get_mut(MCP_SERVERS_KEY) else {
        return Ok(());
    };
    let servers = servers
        .as_object_mut()
        .ok_or("has an mcpServers that is not an object")?;
    if servers.remove(MCP_SERVER_NAME).is_some() && prune && servers.is_empty() {
        object.remove(MCP_SERVERS_KEY);
    }
    Ok(())
}

/// fold's permission rule and hook commands are removed wherever they are and appended again, so a second add gives the same bytes and keeps every foreign entry in its place.
pub(crate) fn add_fold_settings(object: &mut Map<String, Value>) -> Result<(), &'static str> {
    remove_fold_settings(object, false)?;
    let permissions = object_at(
        object,
        "permissions",
        "has a permissions that is not an object",
    )?;
    array_at(
        permissions,
        "allow",
        "has a permissions.allow that is not an array",
    )?
    .push(json!(ALLOW_FOLD_TOOLS));
    let hooks = object_at(object, "hooks", "has a hooks that is not an object")?;
    for (event, command) in HOOKS {
        array_at(hooks, event, "has a hook event that is not an array")?
            .push(hook_group(event, command));
    }
    Ok(())
}

/// A list of `permissions`, the problem when it is no array, and whether a rule of it is fold's.
type PermissionRule = (&'static str, &'static str, fn(&str) -> bool);

/// Removes fold's permission rule, the deny rules an earlier fold wrote and fold's hook commands. A hook group that held only fold commands goes with them; a group that was empty already stays.
pub(crate) fn remove_fold_settings(
    object: &mut Map<String, Value>,
    prune: bool,
) -> Result<(), &'static str> {
    if let Some(permissions) = object.get_mut("permissions") {
        let permissions = permissions
            .as_object_mut()
            .ok_or("has a permissions that is not an object")?;
        let before = permissions.len();
        let rules: [PermissionRule; 2] = [
            (
                "allow",
                "has a permissions.allow that is not an array",
                |rule| rule == ALLOW_FOLD_TOOLS,
            ),
            (
                "deny",
                "has a permissions.deny that is not an array",
                |rule| OLD_DENY.contains(&rule),
            ),
        ];
        for (key, problem, is_fold) in rules {
            let Some(list) = permissions.get_mut(key) else {
                continue;
            };
            let list = list.as_array_mut().ok_or(problem)?;
            let count = list.len();
            list.retain(|rule| !rule.as_str().is_some_and(is_fold));
            if prune && list.is_empty() && count > 0 {
                permissions.remove(key);
            }
        }
        if prune && permissions.is_empty() && before > 0 {
            object.remove("permissions");
        }
    }
    if let Some(hooks) = object.get_mut("hooks") {
        let hooks = hooks
            .as_object_mut()
            .ok_or("has a hooks that is not an object")?;
        let before = hooks.len();
        let mut emptied = Vec::new();
        for (event, groups) in hooks.iter_mut() {
            let groups = groups
                .as_array_mut()
                .ok_or("has a hook event that is not an array")?;
            let count = groups.len();
            groups.retain_mut(|group| {
                let Some(commands) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                    return true;
                };
                let before = commands.len();
                commands.retain(|hook| !is_fold_hook(hook));
                before == commands.len() || !commands.is_empty()
            });
            if groups.is_empty() && count > 0 {
                emptied.push(event.clone());
            }
        }
        if prune {
            for event in emptied {
                hooks.remove(&event);
            }
            if hooks.is_empty() && before > 0 {
                object.remove("hooks");
            }
        }
    }
    Ok(())
}

fn is_fold_hook(hook: &Value) -> bool {
    hook.get("command")
        .and_then(Value::as_str)
        .is_some_and(|command| {
            let command = command.trim_start();
            HOOK_PREFIXES
                .iter()
                .any(|prefix| command.starts_with(prefix))
        })
}

/// Byte offsets of the one fold section in a text: the begin marker line starts at `begin` and ends at `inner_start`, the end marker line starts at `inner_end` and ends at `end`.
struct Section {
    begin: usize,
    inner_start: usize,
    inner_end: usize,
    end: usize,
}

/// The fold section of `text`, if it has one. Markers count only as whole lines. The error says what is wrong with the markers.
fn section(text: &str) -> Result<Option<Section>, &'static str> {
    let mut begins = Vec::new();
    let mut ends = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let content = line.trim_end_matches('\n').trim_end_matches('\r');
        if content == AGENTS_BEGIN {
            begins.push((offset, offset + line.len()));
        } else if content == AGENTS_END {
            ends.push((offset, offset + line.len()));
        }
        offset += line.len();
    }
    match (begins.as_slice(), ends.as_slice()) {
        ([], []) => Ok(None),
        ([(begin, inner_start)], [(inner_end, end)]) if inner_start <= inner_end => {
            Ok(Some(Section {
                begin: *begin,
                inner_start: *inner_start,
                inner_end: *inner_end,
                end: *end,
            }))
        }
        ([_], [_]) => Err("has the fold end marker before its begin marker"),
        ([], _) => Err("has a fold end marker without a begin marker"),
        (_, []) => Err("has a fold begin marker without an end marker"),
        _ => Err("has more than one fold section"),
    }
}

/// The text of the instructions file with `section` between the markers. A file without markers keeps its bytes as the prefix and gains the section after one blank line; a file with one pair keeps every byte outside it. Markers count only as whole lines. The error says what is wrong with the markers.
pub fn agents_md(existing: Option<&str>, section_text: &str) -> Result<String, &'static str> {
    let body = section_text.trim_end_matches('\n');
    let block = format!("{AGENTS_BEGIN}\n{body}\n{AGENTS_END}\n");
    let existing = match existing {
        None | Some("") => return Ok(block),
        Some(text) => text,
    };
    match section(existing)? {
        None => {
            let mut text = existing.to_owned();
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push('\n');
            text.push_str(&block);
            Ok(text)
        }
        Some(found) => {
            let before = existing.get(..found.inner_start).unwrap_or_default();
            let after = existing.get(found.inner_end..).unwrap_or_default();
            Ok(format!("{before}{body}\n{after}"))
        }
    }
}

/// The text without its fold section, both marker lines included, keeping every other byte; `None` when it has no section.
pub fn without_section(text: &str) -> Result<Option<String>, &'static str> {
    Ok(section(text)?.map(|found| {
        let before = text.get(..found.begin).unwrap_or_default();
        let after = text.get(found.end..).unwrap_or_default();
        format!("{before}{after}")
    }))
}

/// Atomic through `write_atomic`; an existing file keeps its permissions. `path` is the end of any symbolic link, so a link stays a link, also one whose file does not exist yet: the file it points to is the one that changes, because the user put the link there to keep the content elsewhere.
pub(crate) fn replace(path: &Path, content: &[u8]) -> Result<(), ClaudeFileError> {
    if read(path)?.as_deref() == Some(content) {
        return Ok(());
    }
    fold_vcs::atomic::write_atomic(path, content).map_err(|source| ClaudeFileError::Io {
        path: path.to_owned(),
        source,
    })
}

/// How many symbolic links [`link_end`] follows, as Linux does for one path.
const MAX_LINKS: usize = 40;

/// The path at the end of the chain of symbolic links that starts at `path`, or `path` itself when it is no link. The end need not exist.
fn link_end(path: &Path) -> io::Result<PathBuf> {
    let mut end = path.to_owned();
    for _ in 0..MAX_LINKS {
        match std::fs::symlink_metadata(&end) {
            Ok(meta) if meta.file_type().is_symlink() => {
                let target = std::fs::read_link(&end)?;
                end = match end.parent() {
                    Some(parent) => parent.join(target),
                    None => target,
                };
            }
            Ok(_) => return Ok(end),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(end),
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("too many levels of symbolic links"))
}

/// The files that make Claude Code skip `AGENTS.md`, from the project root upwards. `root` must be absolute, or the walk stops at the current directory. `home` is the canonical `HOME`, whose `.claude/CLAUDE.md` is the user's own and is skipped.
pub fn shadowing_files(root: &Path, home: Option<&Path>) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for dir in root.ancestors() {
        for relative in SHADOWING_FILES {
            let user_file = relative == USER_FILE && home == Some(dir);
            let path = dir.join(relative);
            let read_for_fold = dir == root && relative == CLAUDE_FILE && claude_md_is_read(root);
            if !user_file && !read_for_fold && path.is_file() {
                found.push(path);
            }
        }
    }
    found
}

/// Whether the root `CLAUDE.md` is the file that holds fold's section or a link to the root `AGENTS.md`, so the section is what Claude Code reads.
fn claude_md_is_read(root: &Path) -> bool {
    let claude = root.join(CLAUDE_FILE);
    match std::fs::symlink_metadata(&claude) {
        Ok(meta) if meta.file_type().is_symlink() => same_file(&claude, &root.join(AGENTS_FILE)),
        Ok(_) => true,
        Err(_) => false,
    }
}

/// The line `fld init` prints for one file from [`shadowing_files`].
pub fn shadowing_warning(path: &Path) -> String {
    format!(
        "warning: {} makes Claude Code skip AGENTS.md; move its text into AGENTS.md and delete it",
        path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_role_has_a_fingerprint_of_its_own_skill_and_the_shared_ones() {
        let fingerprints = worker_fingerprints();
        assert_eq!(fingerprints.len(), Role::ALL.len());
        for role in Role::ALL {
            let mut texts = vec![role_skill(role), SKILL, REFERENCE, ERRORS, OMP_TOOL_NOTE];
            texts.extend(ON_DEMAND_TEXTS);
            assert_eq!(fingerprints[&role], session_fingerprint(&texts), "{role}");
            assert_eq!(fingerprints[&role], role_fingerprint(role), "{role}");
        }
        assert_eq!(role_skill(Role::Main), MAIN_SKILL);
        assert_ne!(fingerprints[&Role::AreaLead], fingerprints[&Role::Reviewer]);
    }

    #[test]
    fn the_omp_tool_note_is_part_of_every_role_fingerprint() {
        for role in Role::ALL {
            let mut without_note = vec![role_skill(role), SKILL, REFERENCE, ERRORS];
            without_note.extend(ON_DEMAND_TEXTS);
            assert_ne!(
                role_fingerprint(role),
                session_fingerprint(&without_note),
                "{role}"
            );
        }
    }

    #[test]
    fn the_instructions_text_is_the_file_claude_code_reads() {
        let root = tempfile::tempdir().unwrap();
        assert!(instructions_text(root.path()).unwrap().is_none());
        std::fs::write(root.path().join(AGENTS_FILE), "agents rules\n").unwrap();
        assert_eq!(
            instructions_text(root.path()).unwrap(),
            Some((AGENTS_FILE, "agents rules\n".to_owned()))
        );
        std::fs::write(root.path().join(CLAUDE_FILE), "claude rules\n").unwrap();
        assert_eq!(
            instructions_text(root.path()).unwrap(),
            Some((CLAUDE_FILE, "claude rules\n".to_owned()))
        );
    }

    #[test]
    fn the_instructions_text_follows_a_link_only_inside_the_project() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        std::fs::create_dir_all(project.join("docs")).unwrap();
        std::fs::write(project.join("docs/rules.md"), "inside\n").unwrap();
        std::fs::write(root.path().join("secret.md"), "outside\n").unwrap();
        std::os::unix::fs::symlink(project.join("docs/rules.md"), project.join(AGENTS_FILE))
            .unwrap();
        assert_eq!(
            instructions_text(&project).unwrap(),
            Some((AGENTS_FILE, "inside\n".to_owned()))
        );
        std::fs::remove_file(project.join(AGENTS_FILE)).unwrap();
        std::os::unix::fs::symlink(root.path().join("secret.md"), project.join(AGENTS_FILE))
            .unwrap();
        let error = instructions_text(&project).unwrap_err();
        assert_eq!(error.code(), Some(codes::INVALID_PATH));
    }

    #[test]
    fn a_symlinked_file_stays_a_link_and_its_target_changes() {
        let root = tempfile::tempdir().unwrap();
        let elsewhere = root.path().join("shared");
        std::fs::create_dir(&elsewhere).unwrap();
        std::fs::write(elsewhere.join("rules.md"), "# mine\n").unwrap();
        let link = root.path().join(AGENTS_FILE);
        std::os::unix::fs::symlink(elsewhere.join("rules.md"), &link).unwrap();
        write(root.path(), None).unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let text = std::fs::read_to_string(elsewhere.join("rules.md")).unwrap();
        assert!(text.starts_with("# mine\n") && text.contains(AGENTS_BEGIN));
    }

    #[test]
    fn a_dangling_link_stays_a_link_and_its_file_is_created() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join(FOLDERS[2])).unwrap();
        let link = root.path().join(SKILL_FILE);
        std::os::unix::fs::symlink("../../../skill.md", &link).unwrap();
        write(root.path(), None).unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        let text = std::fs::read_to_string(root.path().join("skill.md")).unwrap();
        assert_eq!(text, SKILL);
    }

    #[test]
    fn a_link_loop_is_an_error_and_both_links_stay() {
        let root = tempfile::tempdir().unwrap();
        let link = root.path().join(AGENTS_FILE);
        std::os::unix::fs::symlink("other.md", &link).unwrap();
        std::os::unix::fs::symlink(AGENTS_FILE, root.path().join("other.md")).unwrap();
        assert!(link_end(&link).is_err());
        assert!(write(root.path(), None).is_err());
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn the_files_sit_in_the_folders() {
        let parent = |file: &str| Path::new(file).parent().map(Path::to_owned);
        assert_eq!(parent(SETTINGS_FILE), Some(PathBuf::from(FOLDERS[0])));
        for file in SKILL_FILES {
            let folder = parent(file).unwrap();
            assert!(FOLDERS[2..].contains(&folder.to_str().unwrap()), "{file}");
        }
        for folder in &FOLDERS[2..] {
            assert_eq!(parent(folder), Some(PathBuf::from(FOLDERS[1])), "{folder}");
        }
        assert_eq!(parent(FOLDERS[1]), Some(PathBuf::from(FOLDERS[0])));
        let names: Vec<&str> = FOLDERS[2..]
            .iter()
            .filter_map(|folder| folder.strip_prefix(".claude/skills/"))
            .collect();
        assert_eq!(names, SKILL_NAMES);
        assert_eq!(PERSONAL_SKILLS_DIR, FOLDERS[1]);
    }

    #[test]
    fn the_home_folder_and_a_link_to_it_are_the_personal_skill_folder() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        assert!(is_personal_skill_folder(&home, &home));
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        assert!(is_personal_skill_folder(&link, &home));
        assert!(is_personal_skill_folder(&home, &link));
        assert!(!is_personal_skill_folder(&home.join("app"), &home));
        assert!(!is_personal_skill_folder(dir.path(), &home));
        let error = write_skills(&link, Some(&home)).unwrap_err();
        assert_eq!(error.code(), Some(codes::INVALID_REQUEST));
        assert!(error.hint().unwrap().contains(&link.display().to_string()));
        assert!(!home.join(".claude").exists());
        write_skills(&home.join("app"), Some(&home)).unwrap();
        write_skills(&home, None).unwrap();
    }

    #[test]
    fn a_skill_folder_that_links_into_home_is_the_personal_one() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        let project = dir.path().join("project");
        std::fs::create_dir_all(home.join(".claude")).unwrap();
        std::fs::create_dir_all(&project).unwrap();
        std::os::unix::fs::symlink(home.join(".claude"), project.join(".claude")).unwrap();
        assert!(is_personal_skill_folder(&project, &home));
    }

    #[test]
    fn only_personal_skills_with_fold_names_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        assert!(personal_fold_skills(home).is_empty());
        assert_eq!(personal_skills_warning(&[]), None);
        let skills = home.join(PERSONAL_SKILLS_DIR);
        std::fs::create_dir_all(skills.join("fold-main")).unwrap();
        std::fs::create_dir_all(skills.join("folder")).unwrap();
        std::os::unix::fs::symlink(home.join("gone"), skills.join("fold")).unwrap();
        let found = personal_fold_skills(home);
        assert_eq!(found, vec![skills.join("fold"), skills.join("fold-main")]);
        let warning = personal_skills_warning(&found).unwrap();
        assert!(warning.starts_with("warning: "), "{warning}");
        assert!(warning.contains(&skills.join("fold-main").display().to_string()));
        assert!(
            !warning.contains(&skills.join("folder").display().to_string()),
            "{warning}"
        );
    }

    #[test]
    fn an_add_drops_the_old_deny_rules_and_hooks_the_file_tools() {
        let mut settings =
            json!({"permissions": {"deny": ["Read(.env)", "Edit(/main/**)", "Write(/main/**)"]}});
        let object = settings.as_object_mut().unwrap();
        add_fold_settings(object).unwrap();
        add_fold_settings(object).unwrap();
        assert_eq!(settings["permissions"]["deny"], json!(["Read(.env)"]));
        assert_eq!(settings["permissions"]["allow"], json!([ALLOW_FOLD_TOOLS]));
        assert_eq!(
            settings["hooks"]["PreToolUse"],
            json!([{"matcher": "Edit|Write|MultiEdit|NotebookEdit", "hooks": [{"type": "command", "command": "fld hook pre-tool-use"}]}])
        );
    }

    #[test]
    fn a_removal_prunes_only_the_containers_fold_emptied() {
        let mut settings = json!({
            "permissions": {"allow": ["mcp__fold"], "ask": []},
            "hooks": {"Stop": [{"hooks": [{"type": "command", "command": "fld hook stop"}]}, {"matcher": "kept"}], "Notification": []},
        });
        let object = settings.as_object_mut().unwrap();
        remove_fold_settings(object, true).unwrap();
        assert_eq!(
            settings,
            json!({"permissions": {"ask": []}, "hooks": {"Stop": [{"matcher": "kept"}], "Notification": []}})
        );
        let mut only_fold = json!({"mcpServers": {"fold": {}}});
        remove_fold_server(only_fold.as_object_mut().unwrap(), true).unwrap();
        assert_eq!(only_fold, json!({}));
        let mut kept = json!({"mcpServers": {"fold": {}}});
        remove_fold_server(kept.as_object_mut().unwrap(), false).unwrap();
        assert_eq!(kept, json!({"mcpServers": {}}));
    }
}

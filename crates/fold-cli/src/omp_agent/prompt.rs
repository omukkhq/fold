use std::io;
use std::path::{Path, PathBuf};

use fold_cli::claude_files::{self, ClaudeFileError, OMP_TOOL_NOTE};
use fold_core::layout::WS_DIR;
use fold_core::roles::Role;
use fold_core::{AgentName, ProjectPaths};

/// The file in the worker's folder that omp gets with `--append-system-prompt`.
const PROMPT_FILE: &str = "omp-prompt.md";
/// The prompt can hold the project's own instructions, so only the user reads it, as the Claude Code worker's prompt.
const PRIVATE_FILE_MODE: u32 = 0o600;

#[derive(Debug, thiserror::Error)]
pub(super) enum PromptError {
    #[error(transparent)]
    Instructions(#[from] ClaudeFileError),
    #[error(transparent)]
    Io(#[from] io::Error),
}

/// The system prompt of an omp worker of `role`. omp runs with `--no-skills` and `--no-context-files`, so the prompt carries what Claude Code would load by itself: first `launch`, the role's prompt with the area's instructions that the daemon composed for this launch as it does for a Claude Code worker; then the body of the role skill, which a Claude Code worker loads with its Skill tool; then [`OMP_TOOL_NOTE`]; then the absolute paths of the project folder `root` and the start folder `start`, which the supervised main has none of, since every path of the host tools is absolute; and last the project's root instructions file as `(name, text)`, which Claude Code reads from its folder.
pub(super) fn compose(
    launch: &str,
    role: Role,
    root: &Path,
    start: Option<&Path>,
    instructions: Option<(&str, &str)>,
) -> String {
    let mut prompt = launch.to_owned();
    push_part(&mut prompt, skill_body(claude_files::role_skill(role)));
    push_part(&mut prompt, OMP_TOOL_NOTE);
    push_part(&mut prompt, &folders(root, start));
    if let Some((name, text)) = instructions {
        push_part(
            &mut prompt,
            &format!("# {name} of the project folder\n\n{text}"),
        );
    }
    prompt
}

/// What every omp worker's prompt says about omp's own working directory: omp names its private session folder as the working directory, and a relative path or a path built from it reaches no project file.
pub(super) const SESSION_FOLDER_NOTE: &str = "The working directory that omp names for you is omp's private session folder, not a project folder: never build a path from it or give a relative path. Your shell and file tools work only with the absolute paths this part gives.";

/// The part that names the worker's folders by their absolute paths. The supervised main works in the project folder without a start folder, and writes only in its main workspace.
fn folders(root: &Path, start: Option<&Path>) -> String {
    let root = root.display();
    match start {
        Some(start) => format!(
            "# Your folders\n\nThe project folder, fold main, is `{root}`; you only read it. Your start folder is `{start}`. Your workspaces are below `{root}/{WS_DIR}/`: fold's results, such as those of create_workspace and get_workspace, give a workspace's path relative to the project folder, so the workspace `{WS_DIR}/t-12` is `{root}/{WS_DIR}/t-12`. Give every path of `read_file`, `glob`, `grep`, `write_file` and `edit_file`, and the `cwd` of `bash`, as an absolute path. {SESSION_FOLDER_NOTE}\n",
            start = start.display()
        ),
        None => format!(
            "# Your folders\n\nThe project folder, fold main, is `{root}`; your file tools only read it, and your shell runs there unless you give it another `cwd` below it. You write files only in your main workspace below `{root}/{WS_DIR}/`: open_main_workspace gives its path relative to the project folder, so the workspace `{WS_DIR}/main` is `{root}/{WS_DIR}/main`. Give every path of `read_file`, `glob`, `grep`, `write_file` and `edit_file`, and the `cwd` of `bash`, as an absolute path. {SESSION_FOLDER_NOTE}\n"
        ),
    }
}

fn push_part(prompt: &mut String, part: &str) {
    if !prompt.ends_with('\n') {
        prompt.push('\n');
    }
    prompt.push('\n');
    prompt.push_str(part);
}

/// `skill` without its frontmatter, which names and describes the skill for Claude Code's skill list and means nothing inside a prompt.
pub(crate) fn skill_body(skill: &str) -> &str {
    skill
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or(skill, |(_, body)| body.trim_start_matches('\n'))
}

/// [`compose`] with the root instructions file of the project folder that [`claude_files::instructions_text`] reads. Blocking.
pub(super) fn text(
    paths: &ProjectPaths,
    launch: &str,
    role: Role,
    start: Option<&Path>,
) -> Result<String, PromptError> {
    let instructions = claude_files::instructions_text(paths.root())?;
    Ok(compose(
        launch,
        role,
        paths.root(),
        start,
        instructions
            .as_ref()
            .map(|(name, text)| (*name, text.as_str())),
    ))
}

/// Writes the prompt of [`text`] into the folder of `agent`, as a new file a link planted there never takes, and returns its path. Blocking.
pub(super) fn write(
    paths: &ProjectPaths,
    agent: &AgentName,
    launch: &str,
    role: Role,
    start: Option<&Path>,
) -> Result<PathBuf, PromptError> {
    let prompt = text(paths, launch, role, start)?;
    let dir = paths.worker_dir(agent);
    fold_vcs::platform::real_dir_below(&paths.fold_dir(), &dir)?;
    let file = dir.join(PROMPT_FILE);
    fold_vcs::platform::write_new_file(&file, prompt.as_bytes(), PRIVATE_FILE_MODE)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use fold_core::AreaName;
    use fold_core::roles::launch_prompt;

    use super::*;

    const AREA_TEXT: &str = "Draw every screen in Pencil.";
    const RULES: &str = "# Repository rules\n\nRun the formatter.\n";
    const ROOT: &str = "/srv/app";
    const START: &str = "/srv/app/.fold/workers/builder/start";

    fn at(prompt: &str, part: &str) -> usize {
        prompt
            .find(part)
            .unwrap_or_else(|| panic!("missing: {part}"))
    }

    fn composed(launch: &str, role: Role, instructions: Option<(&str, &str)>) -> String {
        compose(
            launch,
            role,
            Path::new(ROOT),
            Some(Path::new(START)),
            instructions,
        )
    }

    #[test]
    fn each_role_prompt_holds_its_parts_in_order() {
        let area = AreaName::parse("frontend").unwrap();
        for role in Role::ALL {
            let launch = launch_prompt(role, None, Some((&area, AREA_TEXT)));
            let prompt = composed(&launch, role, Some(("AGENTS.md", RULES)));
            let skill = skill_body(claude_files::role_skill(role));
            let parts = [
                at(&prompt, role.prompt().trim_end()),
                at(&prompt, AREA_TEXT),
                at(&prompt, skill),
                at(&prompt, OMP_TOOL_NOTE),
                at(&prompt, "# Your folders"),
                at(
                    &prompt,
                    "# AGENTS.md of the project folder\n\n# Repository rules",
                ),
            ];
            assert_eq!(parts[0], 0, "{role}");
            assert!(parts.is_sorted(), "{role}: {parts:?}");
            assert!(prompt.ends_with(RULES), "{role}");
            assert!(
                !prompt.contains(&format!("name: {}", role.skill())),
                "{role}: the skill's frontmatter stays out"
            );
            assert_eq!(prompt.matches(skill).count(), 1, "{role}");
        }
    }

    #[test]
    fn the_skill_body_drops_only_the_frontmatter() {
        for role in Role::ALL {
            let skill = claude_files::role_skill(role);
            let body = skill_body(skill);
            assert!(skill.starts_with("---\n"), "{role}");
            assert!(skill.ends_with(body), "{role}");
            assert!(body.starts_with('#'), "{role}");
        }
        assert_eq!(skill_body("# no frontmatter\n"), "# no frontmatter\n");
    }

    #[test]
    fn the_launch_prompt_comes_first_and_the_folders_end_a_prompt_without_instructions() {
        let launch = Role::Reviewer.with_own_text("# Our reviewer\n\nReview the diff only.\n");
        let prompt = composed(&launch, Role::Reviewer, None);
        assert!(prompt.starts_with(&launch));
        assert!(
            at(
                &prompt,
                skill_body(claude_files::role_skill(Role::Reviewer))
            ) < at(&prompt, OMP_TOOL_NOTE)
        );
        assert!(prompt.ends_with(&folders(Path::new(ROOT), Some(Path::new(START)))));
    }

    #[test]
    fn every_seat_hears_that_omps_working_directory_is_no_project_folder() {
        for start in [Some(Path::new(START)), None] {
            let part = folders(Path::new(ROOT), start);
            assert!(part.contains(SESSION_FOLDER_NOTE), "{part}");
        }
        assert!(SESSION_FOLDER_NOTE.contains("not a project folder"));
    }

    #[test]
    fn the_prompt_gives_the_folders_as_absolute_paths() {
        let prompt = composed("# Task worker\n", Role::TaskWorker, None);
        for path in [
            format!("`{ROOT}`"),
            format!("`{START}`"),
            format!("`{ROOT}/.fold/ws/`"),
            format!("`{ROOT}/.fold/ws/t-12`"),
        ] {
            assert!(prompt.contains(&path), "{path}");
        }
        assert!(prompt.contains("as an absolute path"));
    }

    #[test]
    fn the_supervised_mains_prompt_names_the_project_folder_and_its_main_workspace() {
        let launch = launch_prompt(Role::Main, None, None);
        let prompt = compose(&launch, Role::Main, Path::new(ROOT), None, None);
        assert!(prompt.starts_with(&launch));
        assert!(prompt.ends_with(&folders(Path::new(ROOT), None)));
        for part in [
            format!("The project folder, fold main, is `{ROOT}`"),
            format!("`{ROOT}/.fold/ws/main`"),
            "open_main_workspace".to_owned(),
            "as an absolute path".to_owned(),
        ] {
            assert!(prompt.contains(&part), "{part}");
        }
        assert!(!prompt.contains("Your start folder is"));
    }

    #[test]
    fn the_note_names_the_host_tools_and_the_start_folder_copies() {
        for tool in [
            "read_file",
            "glob",
            "grep",
            "write_file",
            "edit_file",
            "bash",
        ] {
            assert!(OMP_TOOL_NOTE.contains(&format!("`{tool}`")), "{tool}");
        }
        for file in ["KINDS.md", "SECURITY.md", "SHARED.md"] {
            assert!(OMP_TOOL_NOTE.contains(&format!("`{file}`")), "{file}");
        }
        assert!(OMP_TOOL_NOTE.contains("`.claude/skills/fold/` below your start folder"));
        assert!(
            OMP_TOOL_NOTE.contains("the part after this one gives both folders as absolute paths")
        );
        assert!(!OMP_TOOL_NOTE.contains(".fold/workers/<your name>"));
    }

    #[test]
    fn the_written_prompt_starts_with_the_launch_prompt_and_reads_the_instructions() {
        let root = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(root.path());
        std::fs::create_dir_all(paths.fold_dir()).unwrap();
        std::fs::write(root.path().join("CLAUDE.md"), RULES).unwrap();
        let agent = AgentName::parse("builder").unwrap();
        let start = paths.worker_start_dir(&agent);
        let launch = "# Our task worker\n";
        let file = write(&paths, &agent, launch, Role::TaskWorker, Some(&start)).unwrap();
        assert_eq!(file, paths.worker_dir(&agent).join(PROMPT_FILE));
        let written = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            written,
            compose(
                launch,
                Role::TaskWorker,
                paths.root(),
                Some(&start),
                Some(("CLAUDE.md", RULES))
            )
        );
        // A second launch writes it again.
        write(&paths, &agent, launch, Role::TaskWorker, Some(&start)).unwrap();
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }
}

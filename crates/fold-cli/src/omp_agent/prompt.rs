use std::io;
use std::path::PathBuf;

use fold_cli::claude_files::{self, ClaudeFileError, OMP_TOOL_NOTE};
use fold_core::roles::{Role, launch_prompt};
use fold_core::{AgentName, AreaName, ProjectPaths};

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

/// The system prompt of an omp worker of `role`. omp runs with `--no-skills` and `--no-context-files`, so the prompt carries what Claude Code would load by itself: the role's prompt, or the project's own role text `own_text`, then the area's instructions, as [`launch_prompt`] builds them for a Claude Code worker; then the body of the role skill, which a Claude Code worker loads with its Skill tool; then [`OMP_TOOL_NOTE`]; and last the project's root instructions file as `(name, text)`, which Claude Code reads from its folder.
pub(super) fn compose(
    role: Role,
    own_text: Option<&str>,
    area: Option<(&AreaName, &str)>,
    instructions: Option<(&str, &str)>,
) -> String {
    let mut prompt = launch_prompt(role, own_text, area);
    push_part(&mut prompt, skill_body(claude_files::role_skill(role)));
    push_part(&mut prompt, OMP_TOOL_NOTE);
    if let Some((name, text)) = instructions {
        push_part(
            &mut prompt,
            &format!("# {name} of the project folder\n\n{text}"),
        );
    }
    prompt
}

fn push_part(prompt: &mut String, part: &str) {
    if !prompt.ends_with('\n') {
        prompt.push('\n');
    }
    prompt.push('\n');
    prompt.push_str(part);
}

/// `skill` without its frontmatter, which names and describes the skill for Claude Code's skill list and means nothing inside a prompt.
fn skill_body(skill: &str) -> &str {
    skill
        .strip_prefix("---\n")
        .and_then(|rest| rest.split_once("\n---\n"))
        .map_or(skill, |(_, body)| body.trim_start_matches('\n'))
}

/// [`compose`] with the project's own role text from `.fold/roles/<role>.md` when the project has one, and the root instructions file of the project folder that [`claude_files::instructions_text`] reads. Blocking.
pub(super) fn text(
    paths: &ProjectPaths,
    role: Role,
    area: Option<(&AreaName, &str)>,
) -> Result<String, PromptError> {
    let own = paths.role_prompt(role);
    let own_text = if own.is_file() {
        Some(std::fs::read_to_string(&own)?)
    } else {
        None
    };
    let instructions = claude_files::instructions_text(paths.root())?;
    Ok(compose(
        role,
        own_text.as_deref(),
        area,
        instructions
            .as_ref()
            .map(|(name, text)| (*name, text.as_str())),
    ))
}

/// Writes the prompt of [`text`] into the folder of `agent`, as a new file a link planted there never takes, and returns its path. Blocking.
pub(super) fn write(
    paths: &ProjectPaths,
    agent: &AgentName,
    role: Role,
    area: Option<(&AreaName, &str)>,
) -> Result<PathBuf, PromptError> {
    let prompt = text(paths, role, area)?;
    let dir = paths.worker_dir(agent);
    fold_vcs::platform::real_dir_below(&paths.fold_dir(), &dir)?;
    let file = dir.join(PROMPT_FILE);
    fold_vcs::platform::write_new_file(&file, prompt.as_bytes(), PRIVATE_FILE_MODE)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA_TEXT: &str = "Draw every screen in Pencil.";
    const RULES: &str = "# Repository rules\n\nRun the formatter.\n";

    fn at(prompt: &str, part: &str) -> usize {
        prompt
            .find(part)
            .unwrap_or_else(|| panic!("missing: {part}"))
    }

    #[test]
    fn each_role_prompt_holds_its_parts_in_order() {
        let area = AreaName::parse("frontend").unwrap();
        for role in Role::ALL {
            let prompt = compose(
                role,
                None,
                Some((&area, AREA_TEXT)),
                Some(("AGENTS.md", RULES)),
            );
            let skill = skill_body(claude_files::role_skill(role));
            let parts = [
                at(&prompt, role.prompt().trim_end()),
                at(&prompt, AREA_TEXT),
                at(&prompt, skill),
                at(&prompt, OMP_TOOL_NOTE),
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
    fn a_project_role_text_replaces_the_shipped_one_and_the_rest_stays() {
        let own = "# Our reviewer\n\nReview the diff only.\n";
        let prompt = compose(Role::Reviewer, Some(own), None, None);
        assert!(prompt.starts_with(&Role::Reviewer.with_own_text(own)));
        assert!(!prompt.contains(Role::Reviewer.prompt().trim_end()));
        assert!(
            at(
                &prompt,
                skill_body(claude_files::role_skill(Role::Reviewer))
            ) < at(&prompt, OMP_TOOL_NOTE)
        );
        assert!(
            prompt.ends_with(OMP_TOOL_NOTE),
            "no instructions file ends with the note"
        );
    }

    #[test]
    fn the_note_names_the_host_tools_and_the_start_folder_copies() {
        for tool in [
            "read_file",
            "glob",
            "search",
            "write_file",
            "edit_file",
            "bash",
        ] {
            assert!(OMP_TOOL_NOTE.contains(&format!("`{tool}`")), "{tool}");
        }
        for file in ["KINDS.md", "SECURITY.md", "SHARED.md"] {
            assert!(OMP_TOOL_NOTE.contains(&format!("`{file}`")), "{file}");
        }
        assert!(OMP_TOOL_NOTE.contains(
            "`.claude/skills/fold/` below your start folder `.fold/workers/<your name>/start`"
        ));
    }

    #[test]
    fn the_written_prompt_reads_the_project_override_and_instructions() {
        let root = tempfile::tempdir().unwrap();
        let paths = ProjectPaths::new(root.path());
        std::fs::create_dir_all(paths.fold_dir().join("roles")).unwrap();
        let own = "# Our task worker\n";
        std::fs::write(paths.role_prompt(Role::TaskWorker), own).unwrap();
        std::fs::write(root.path().join("CLAUDE.md"), RULES).unwrap();
        let agent = AgentName::parse("builder").unwrap();
        let file = write(&paths, &agent, Role::TaskWorker, None).unwrap();
        assert_eq!(file, paths.worker_dir(&agent).join(PROMPT_FILE));
        let written = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            written,
            compose(
                Role::TaskWorker,
                Some(own),
                None,
                Some(("CLAUDE.md", RULES))
            )
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
    }
}

# Your tools in omp

fold runs this session in omp, not in Claude Code. Your tools are the fold tools and the host tools of your role, from these: `read_file`, `glob`, `search`, `write_file`, `edit_file` and `bash`. Your tool list shows which of them you have, and their schemas give their arguments and limits. Where your role text or skill names a Claude Code tool, use the host tool that does the same work: `read_file` for Read, `glob` for Glob, `search` for Grep, `write_file` and `edit_file` for Write and Edit, and `bash` for Bash.

Your role skill is part of this prompt, after your role text, so it is loaded already: where a text says to load your role skill, or to load it again, read that part of this prompt again. The other files of the `fold` skill, such as `KINDS.md`, `SECURITY.md` and `SHARED.md`, are in `.claude/skills/fold/` below your start folder, or below the project folder for the supervised main agent; the part after this one gives both folders as absolute paths. Read one with `read_file` and its absolute path when your skill says to read it.

This session has no subagents and no advisor: do each step yourself. When the project folder has an `AGENTS.md` or `CLAUDE.md`, that file ends this prompt. The copy in your workspace or review checkout can be newer, so read that copy before you change code.

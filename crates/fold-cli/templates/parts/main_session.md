## The main session

When your context passes the main role's `handoff_at` in your session's context window, fold adds a note to your turn once per session: send yourself a hand-off note with `send_message` and ask the user to run `/clear`. The reference says how fold reads the window.

One Claude Code process works as the main agent. A new `fld claude` or `fld new` takes over the live main session: fold sends the old session a last notice, closes its connection and refuses its reconnect with `main_session_taken_over`, so its fold tools stop. The old window's prompt hook refuses its prompts and says when it lost the main role. In such an old session, tell the user to continue in the new one. `fld claude --keep-others` keeps the old session connected beside the new one: both get fold's notices, and a notice that carries a message posts it in one session only.

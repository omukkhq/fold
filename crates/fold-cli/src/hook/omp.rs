use std::ffi::OsString;
use std::io::Read;
use std::path::Path;

use fold_core::layout::START_DIR_ENV;
use fold_core::{AgentName, ProjectPaths, codes};
use serde_json::{Value, json};

use fold_core::roles::{MAIN_HANDOFF_NOTE, handoff_due};

use super::{
    ANSWER_TIMEOUT, HookOptions, MAX_INPUT, SESSION_START_HOOK, START_TIMEOUT, ask_main_role,
    compaction_note, cwd, exchange, input, interactive_main, lost_role_block, main_handoff_at,
    main_role_lost_at, messaging, report_failure, socket, stored_note, unreachable_context,
    with_line,
};
use crate::guard::{self, Operation, Request, checkout_answer, other_owner, owner_line};
use crate::init::project_root_at_or_above;
use crate::mcp::{OMP_INBOX_ENV, OMP_INBOX_KEY_ENV};
use crate::serve::{self, Dirs};
use crate::{claude, omp_main, output, shared_project, since_note};
use fold_cli::claude_files;
use fold_cli::daemon_client::ClientConfig;

/// The daemon route through which an omp main window takes the main role at its start.
pub(crate) const MAIN_WINDOW_ROUTE: &str = "/api/v1/hooks/main-window";

/// The omp tools that write the files their input names: `edit` and `write` name one file in `path`, `ast_edit` several in `paths`. The extension sends each call's `path` and `paths` as omp derives them for policy checks.
const WRITE_TOOLS: [&str; 3] = ["edit", "write", "ast_edit"];

/// The session record of the omp window's hook: the project's paths, the agent and the session id of the input, for an agent that `fld omp` started in this project. A supervised main's project counts as none, as for [`super::main_record`].
fn window_record(input: &Value, agent: &str) -> Option<(ProjectPaths, AgentName, String)> {
    let id = input["session_id"].as_str()?;
    let cwd = std::fs::canonicalize(input["cwd"].as_str()?).ok()?;
    let agent = AgentName::parse(agent).ok()?;
    let paths = ProjectPaths::new(&project_root_at_or_above(&cwd)?);
    if std::env::var_os(START_DIR_ENV).is_some()
        || std::env::var_os(claude::INTERACTIVE_ROOT_ENV).as_deref()
            != Some(paths.root().as_os_str())
        || !interactive_main(&paths)
    {
        return None;
    }
    omp_main::recorded(&paths, &agent)?;
    Some((paths, agent, id.to_owned()))
}

/// The session start of the omp main window: `{"context": …, "lost": …}` for the extension, which gives the context to the session's next turn and refuses every later prompt and tool call once `lost` is true.
pub(super) fn session_start(options: &HookOptions, agent: &str) -> Result<Option<Value>, String> {
    let keep_others =
        std::env::var_os(claude_files::KEEP_OTHERS_ENV).is_some_and(|value| value == "1");
    let starting = |path: &str, body: &Value| {
        let dirs = Dirs::from_env();
        let config = ClientConfig {
            socket: socket(options, &dirs)?,
            runtime_dir: serve::runtime_dir(&dirs).ok(),
            fold_exe: std::env::current_exe().ok(),
        };
        exchange(config, START_TIMEOUT, path, body)
    };
    window_start(
        &input()?,
        agent,
        shared_project::caller_uid(),
        messaging(OMP_INBOX_ENV).zip(messaging(OMP_INBOX_KEY_ENV)),
        keep_others,
        |body| starting(MAIN_WINDOW_ROUTE, body),
        |body| starting("/api/v1/hooks/session-start", body),
    )
}

/// [`session_start`] for the user `caller_uid` in the window whose inbox socket and key are `inbox`. `enter` posts the takeover of [`MAIN_WINDOW_ROUTE`] and `send` the session-start body; in a project that another user owns neither is called. Only the window's first session start, of source `startup`, takes over the agent's other windows unless `keep_others`; a `/new`, `/resume` or `/clear` in the window enters it again beside them, so a window kept beside it stays. After a `/clear`, which keeps omp's session id, the session can get the hand-off note again. A window that lost the main role before takes nothing over, and the daemon's context then says so. When the daemon is not reachable, a window with a session record gets the stored hand-off note. When the start of `fld new omp` replaced an earlier omp session, the since-the-note file names that session and lists the fold changes after the note; omp's transcripts give it no messages.
fn window_start(
    input: &Value,
    agent: &str,
    caller_uid: u32,
    inbox: Option<(String, String)>,
    keep_others: bool,
    enter: impl FnOnce(&Value) -> Result<Value, String>,
    send: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<Option<Value>, String> {
    let cwd = cwd(input)?;
    if let Some(owner) = other_owner(shared_project::locate_as(Path::new(&cwd), caller_uid)) {
        return Ok(Some(answer(&owner_line(&owner), false)));
    }
    let unreachable = |code: String| {
        let note = window_record(input, agent).and_then(|(paths, ..)| stored_note(&paths));
        match note {
            Some(note)
                if code == codes::DAEMON_UNREACHABLE || code == codes::RUNTIME_DIR_MISSING =>
            {
                let _ = report_failure(SESSION_START_HOOK, &code);
                Ok(Some(answer(&unreachable_context(&note), false)))
            }
            _ => Err(code),
        }
    };
    let source = input["source"].as_str();
    if source == Some("clear")
        && let Some((paths, agent, _)) = window_record(input, agent)
    {
        let _ = std::fs::remove_file(omp_main::handoff_marker(&paths, &agent));
    }
    let mut body = json!({"cwd": cwd, "agent": agent});
    let mut lost = false;
    if let Some((socket, token)) = &inbox {
        let entered = match enter(&json!({
            "cwd": cwd,
            "agent": agent,
            "socket": socket,
            "keep_others": keep_others || source != Some("startup"),
        })) {
            Ok(entered) => entered,
            Err(code) => return unreachable(code),
        };
        lost = entered["lost"].as_bool().ok_or(codes::INTERNAL_ERROR)?;
        body["socket"] = json!(socket);
        body["token"] = json!(token);
    }
    let started = match send(&body) {
        Ok(started) => started,
        Err(code) => return unreachable(code),
    };
    let context = started["context"].as_str().ok_or(codes::INTERNAL_ERROR)?;
    let line = window_record(input, agent)
        .filter(|_| !lost && source == Some("startup"))
        .and_then(|(paths, agent, id)| {
            let previous = omp_main::take_replaced(&paths, &agent, &id)?;
            since_note::write_since_note(&paths, &previous, &started, |_| None::<OsString>)
                .unwrap_or_else(|code| {
                    let _ = report_failure(SESSION_START_HOOK, code);
                    None
                })
        });
    Ok(Some(answer(&with_line(context, line.as_deref()), lost)))
}

fn answer(context: &str, lost: bool) -> Value {
    json!({"context": context, "lost": lost})
}

/// The prompt of the omp main window: `{"decision": "block", "reason": …}` for a window that lost the main role, which the extension drops with the reason. Every other prompt moves the window's session record to the prompt's session, as a `/new` or `/resume` in the window changes it, and goes on, with `{"context": …}`, the hand-off note, once the session's context passed the main role's `handoff_at` (see [`handoff_note_due`]).
pub(super) fn user_prompt_submit(
    options: &HookOptions,
    agent: &str,
) -> Result<Option<Value>, String> {
    let input = input()?;
    let inbox = messaging(OMP_INBOX_ENV);
    match lost_role_block(
        &input,
        agent,
        shared_project::caller_uid(),
        inbox.as_deref(),
        |body| ask_main_role(options, body),
    ) {
        Ok(Some(block)) => return Ok(Some(block)),
        Ok(None) => {}
        Err(code) => {
            let _ = report_failure(super::PROMPT_HOOK, &code);
        }
    }
    let Some((paths, agent, id)) = window_record(&input, agent) else {
        return Ok(None);
    };
    omp_main::follow(&paths, &agent, &id);
    Ok(
        handoff_note_due(&input, &paths, &agent, &id)
            .then(|| json!({"context": MAIN_HANDOFF_NOTE})),
    )
}

/// Whether the session `id` of the window gets the hand-off note with this prompt: the extension sends omp's own count of the session's context, `context_tokens`, and its model's `context_window`, and the context has reached the main role's `handoff_at`. The note comes once per session: it is marked first, and a marker that cannot be written gives no note. A missing count gives none.
fn handoff_note_due(input: &Value, paths: &ProjectPaths, agent: &AgentName, id: &str) -> bool {
    let marker = omp_main::handoff_marker(paths, agent);
    if std::fs::read_to_string(&marker).is_ok_and(|text| text.trim() == id) {
        return false;
    }
    let (Some(context), Some(at)) = (
        input["context_tokens"].as_u64(),
        main_handoff_at(paths.root()),
    ) else {
        return false;
    };
    let window = input["context_window"].as_u64().unwrap_or_default();
    handoff_due(context, window, at) && std::fs::write(&marker, id).is_ok()
}

/// One tool call of the omp main window: `{"block": true, "reason": …}` when fold refuses it. A window that lost the main role may call no tool. A file tool of [`WRITE_TOOLS`] is judged by each path it writes with the reason the Claude Code main's edit guard gives; one whose input names no path is refused, since fold cannot tell where it writes. The shell tools are not judged, as for the Claude Code main.
pub(super) fn pre_tool_use(options: &HookOptions, agent: &str) -> Result<Option<Value>, String> {
    let mut bytes = Vec::new();
    std::io::stdin()
        .lock()
        .take(MAX_INPUT)
        .read_to_end(&mut bytes)
        .map_err(|_| codes::INVALID_REQUEST)?;
    let input: Value = serde_json::from_slice(&bytes).map_err(|_| codes::INVALID_REQUEST)?;
    let uid = shared_project::caller_uid();
    tool_decision(
        &input,
        agent,
        uid,
        messaging(OMP_INBOX_ENV).as_deref(),
        |body| ask_main_role(options, body),
        |root, workspace| {
            checkout_answer(root, workspace, agent, uid, |body| {
                let config = ClientConfig::running(socket(options, &Dirs::from_env())?);
                exchange(config, ANSWER_TIMEOUT, guard::EDIT_ROUTE, body)
            })
        },
    )
}

/// [`pre_tool_use`] for the user `caller_uid`: `role` asks whether the window with the inbox `inbox` lost the main role, and `ask` gives the daemon's answer for a review checkout. A role question that gets no answer lets the call through, as a prompt goes through; fold's tools refuse a lost window themselves.
fn tool_decision(
    input: &Value,
    agent: &str,
    caller_uid: u32,
    inbox: Option<&str>,
    role: impl FnOnce(&Value) -> Result<Value, String>,
    ask: impl Fn(&Path, &str) -> Result<Option<String>, String>,
) -> Result<Option<Value>, String> {
    let cwd = cwd(input)?;
    match main_role_lost_at(input, agent, caller_uid, inbox, role) {
        Ok(Some(at)) => {
            return Ok(Some(block(&format!(
                "This window lost the main role at {}; close it and continue in the new session",
                output::utc_clock_time(at)
            ))));
        }
        Ok(None) => {}
        Err(code) => {
            let _ = report_failure("pre-tool-use", &code);
        }
    }
    let tool = input["tool_name"].as_str().unwrap_or_default();
    if !WRITE_TOOLS.contains(&tool) {
        return Ok(None);
    }
    let paths: Vec<&str> = input["path"]
        .as_str()
        .into_iter()
        .chain(
            input["paths"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str),
        )
        .collect();
    if paths.is_empty() {
        return Ok(Some(block(
            "fold cannot see which file this edit writes; name each file by its path inside your main workspace under .fold/ws/",
        )));
    }
    for path in paths {
        let request = Request {
            cwd: Path::new(&cwd),
            start: None,
            operation: Operation::Write(Path::new(path)),
        };
        if let Some(reason) = guard::decide(&request, &ask) {
            return Ok(Some(block(&reason)));
        }
    }
    Ok(None)
}

fn block(reason: &str) -> Value {
    json!({"block": true, "reason": reason})
}

/// The stop of the omp main window for the user `caller_uid`: nothing for a window that lost the main role, whose fold tools refuse every call, so the agent's unread messages neither keep the lost window going nor count as delivered to it, and stay with the new main session. `role` asks whether the window with the inbox `inbox` lost the role; a question that gets no answer lets the stop go on. Every other stop is the Stop hook's [`super::stop_answer`] with `send`.
pub(super) fn stop_answer(
    input: &Value,
    agent: &str,
    caller_uid: u32,
    inbox: Option<&str>,
    role: impl FnOnce(&Value) -> Result<Value, String>,
    send: impl FnOnce(&Value) -> Result<Value, String>,
) -> Result<(Option<Value>, Option<Value>), String> {
    match main_role_lost_at(input, agent, caller_uid, inbox, role) {
        Ok(Some(_)) => return Ok((None, None)),
        Ok(None) => {}
        Err(code) => {
            let _ = report_failure("stop", &code);
        }
    }
    super::stop_answer(input, agent, caller_uid, send)
}

/// The compaction of the omp main window: `{"context": …}`, the newest main hand-off note with the instruction to keep its decisions, which the extension gives the summary and the session's next turn; nothing for a window without a session record or without a note.
pub(super) fn pre_compact(options: &HookOptions, agent: &str) -> Result<Option<Value>, String> {
    let input = input()?;
    let Some((paths, ..)) = window_record(&input, agent) else {
        return Ok(None);
    };
    let text = compaction_note(
        &input,
        &paths,
        agent,
        shared_project::caller_uid(),
        |body| {
            let running = ClientConfig::running(socket(options, &Dirs::from_env())?);
            exchange(
                running,
                ANSWER_TIMEOUT,
                "/api/v1/hooks/main-handoff-text",
                body,
            )
        },
    )?;
    Ok(text.map(|text| json!({"context": text})))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "11111111-1111-4111-8111-111111111111";

    fn project() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join(".fold/ws/main/src")).unwrap();
        std::fs::write(root.join(".fold/fold.db"), "").unwrap();
        (dir, root)
    }

    fn not_lost(_: &Value) -> Result<Value, String> {
        Ok(json!({"lost": false, "lost_at": null}))
    }

    fn no_checkout(_: &Path, _: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    #[test]
    fn a_write_tool_is_judged_by_each_path_and_other_tools_go_through() {
        let (_dir, root) = project();
        let call = |tool: &str, extra: Value| {
            let mut input = json!({"cwd": root, "session_id": ID, "tool_name": tool});
            if let (Value::Object(input), Value::Object(extra)) = (&mut input, extra) {
                input.extend(extra);
            }
            tool_decision(
                &input,
                "main",
                shared_project::caller_uid(),
                Some("/run/inbox.sock"),
                not_lost,
                no_checkout,
            )
            .unwrap()
        };
        assert_eq!(call("read", json!({"path": "README.md"})), None);
        assert_eq!(
            call("bash", json!({})),
            None,
            "the main's shell is not judged"
        );
        assert_eq!(
            call("write", json!({"path": ".fold/ws/main/src/lib.rs"})),
            None
        );
        let main = call("edit", json!({"path": "src/lib.rs"})).unwrap();
        assert_eq!(main["block"], true);
        let reason = main["reason"].as_str().unwrap();
        let direct = guard::decide(
            &Request {
                cwd: &root,
                start: None,
                operation: Operation::Write(Path::new("src/lib.rs")),
            },
            no_checkout,
        )
        .unwrap();
        assert_eq!(
            reason, direct,
            "the same reason as the Claude Code main's guard"
        );
        let several = call(
            "ast_edit",
            json!({"paths": [".fold/ws/main/src/a.rs", "src/b.rs"]}),
        )
        .unwrap();
        assert_eq!(several["block"], true);
        let unknown = call("write", json!({})).unwrap();
        assert!(
            unknown["reason"]
                .as_str()
                .unwrap()
                .contains("cannot see which file"),
            "{unknown}"
        );
    }

    #[test]
    fn a_window_that_lost_the_role_calls_no_tool_and_an_unanswered_question_lets_the_call_through()
    {
        let (_dir, root) = project();
        let input =
            json!({"cwd": root, "session_id": ID, "tool_name": "read", "path": "README.md"});
        let lost = tool_decision(
            &input,
            "main",
            shared_project::caller_uid(),
            Some("/run/inbox.sock"),
            |_| Ok(json!({"lost": true, "lost_at": 1_790_000_000_000_i64})),
            no_checkout,
        )
        .unwrap()
        .unwrap();
        assert_eq!(lost["block"], true);
        assert!(
            lost["reason"]
                .as_str()
                .unwrap()
                .starts_with("This window lost the main role at "),
            "{lost}"
        );
        let unanswered = tool_decision(
            &input,
            "main",
            shared_project::caller_uid(),
            Some("/run/inbox.sock"),
            |_| Err(codes::DAEMON_UNREACHABLE.to_owned()),
            no_checkout,
        )
        .unwrap();
        assert_eq!(unanswered, None);
    }

    #[test]
    fn a_window_that_lost_the_role_takes_no_unread_message_at_its_stop() {
        let (_dir, root) = project();
        let input = json!({"cwd": root, "stop_hook_active": false});
        let unread =
            |_: &Value| Ok(json!({"unread": 1, "reason": "1 unread", "messages": ["m-3"]}));
        let uid = shared_project::caller_uid();
        let lost = stop_answer(
            &input,
            "main",
            uid,
            Some("/run/inbox.sock"),
            |_| Ok(json!({"lost": true, "lost_at": 1_790_000_000_000_i64})),
            |_| panic!("a lost window never asks for the unread messages"),
        )
        .unwrap();
        assert_eq!(lost, (None, None));
        for role in [not_lost as fn(&Value) -> Result<Value, String>, |_| {
            Err(codes::DAEMON_UNREACHABLE.to_owned())
        }] {
            let (decision, delivered) =
                stop_answer(&input, "main", uid, Some("/run/inbox.sock"), role, unread).unwrap();
            assert_eq!(
                decision,
                Some(json!({"decision": "block", "reason": "1 unread"}))
            );
            assert_eq!(delivered.unwrap()["messages"], json!(["m-3"]));
        }
    }

    #[test]
    fn the_hand_off_note_comes_once_per_session_when_omps_count_passes_handoff_at() {
        let (_dir, root) = project();
        std::fs::create_dir_all(root.join(".fold/sessions")).unwrap();
        let paths = ProjectPaths::new(&root);
        let main = AgentName::parse("main").unwrap();
        let other = "22222222-2222-4222-8222-222222222222";
        let count = |tokens: u64| json!({"context_tokens": tokens, "context_window": 200_000});
        assert!(!handoff_note_due(&count(100_000), &paths, &main, ID));
        assert!(
            !handoff_note_due(&json!({"context_window": 200_000}), &paths, &main, ID),
            "no count, no note"
        );
        assert!(handoff_note_due(&count(190_000), &paths, &main, ID));
        assert!(
            !handoff_note_due(&count(195_000), &paths, &main, ID),
            "once per session"
        );
        assert!(handoff_note_due(&count(190_000), &paths, &main, other));
    }

    #[test]
    fn only_the_windows_first_session_start_takes_the_others_over() {
        let (_dir, root) = project();
        let keeps = |source: &str| {
            let input = json!({"cwd": root, "session_id": ID, "source": source});
            let kept = std::cell::Cell::new(None);
            window_start(
                &input,
                "main",
                shared_project::caller_uid(),
                Some(("/run/inbox.sock".to_owned(), "key".to_owned())),
                false,
                |body| {
                    kept.set(body["keep_others"].as_bool());
                    Ok(json!({"lost": false, "lost_at": null, "taken_over": 0}))
                },
                |_| Ok(json!({"context": "fold project app"})),
            )
            .unwrap();
            kept.get().unwrap()
        };
        assert!(!keeps("startup"));
        for source in ["new", "resume", "fork", "clear"] {
            assert!(keeps(source), "{source}");
        }
    }

    #[test]
    fn a_window_start_enters_the_main_role_before_the_session_start() {
        let (_dir, root) = project();
        let input = json!({"cwd": root, "session_id": ID, "source": "startup"});
        let order = std::cell::RefCell::new(Vec::new());
        let started = window_start(
            &input,
            "main",
            shared_project::caller_uid(),
            Some(("/run/inbox.sock".to_owned(), "key".to_owned())),
            true,
            |body| {
                order.borrow_mut().push(("enter", body.clone()));
                Ok(json!({"lost": false, "lost_at": null, "taken_over": 1}))
            },
            |body| {
                order.borrow_mut().push(("start", body.clone()));
                Ok(json!({"context": "fold project app"}))
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            started,
            json!({"context": "fold project app", "lost": false})
        );
        let order = order.into_inner();
        assert_eq!(order.len(), 2);
        assert_eq!(order[0].0, "enter");
        assert_eq!(order[0].1["socket"], "/run/inbox.sock");
        assert_eq!(order[0].1["keep_others"], true);
        assert!(
            order[0].1.get("token").is_none(),
            "the takeover needs no key"
        );
        assert_eq!(order[1].0, "start");
        assert_eq!(order[1].1["token"], "key");

        let lost = window_start(
            &input,
            "main",
            shared_project::caller_uid(),
            Some(("/run/inbox.sock".to_owned(), "key".to_owned())),
            false,
            |_| Ok(json!({"lost": true, "lost_at": 1, "taken_over": 0})),
            |_| Ok(json!({"context": "taken over"})),
        )
        .unwrap()
        .unwrap();
        assert_eq!(lost, json!({"context": "taken over", "lost": true}));

        let refused = window_start(
            &input,
            "main",
            shared_project::caller_uid(),
            Some(("/run/inbox.sock".to_owned(), "key".to_owned())),
            false,
            |_| Err(codes::MAIN_SUPERVISED.to_owned()),
            |_| unreachable!("a refused takeover sends no session start"),
        );
        assert_eq!(refused, Err(codes::MAIN_SUPERVISED.to_owned()));
    }
}

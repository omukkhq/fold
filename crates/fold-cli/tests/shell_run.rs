#![cfg(test)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use fold_cli::shell_run::{self, Ended, RUN_TAG_ENV, ShellOutcome, ShellRun};
use tempfile::TempDir;

const WAIT: Duration = Duration::from_secs(10);

struct Dirs {
    _root: TempDir,
    work: PathBuf,
    outside: PathBuf,
    tmp: PathBuf,
}

fn dirs() -> Dirs {
    let root = TempDir::new().unwrap();
    let base = root.path().canonicalize().unwrap();
    let work = base.join("work");
    let outside = base.join("outside");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    Dirs {
        _root: root,
        work,
        outside,
        tmp: base.join("tmp"),
    }
}

fn spec(command: impl Into<String>, dirs: &Dirs) -> ShellRun {
    let mut run = ShellRun::new(command, &dirs.work, &dirs.tmp, "t-1-1");
    run.env = vec![("PATH".into(), std::env::var_os("PATH").unwrap())];
    run.timeout = Duration::from_secs(60);
    run
}

async fn run(spec: ShellRun) -> ShellOutcome {
    shell_run::run(spec, std::future::pending()).await.unwrap()
}

/// A reaped process is gone from `/proc`.
fn present(pid: i32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Running, which a zombie is not: a process that came back to another subreaper may wait there unreaped.
fn running(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|stat| {
        stat.rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().next())
            .is_some_and(|state| state != "Z")
    })
}

fn pid_in(path: &Path) -> i32 {
    std::fs::read_to_string(path)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

async fn file_appears(path: &Path) {
    let deadline = Instant::now() + WAIT;
    while !path.exists() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// A build step that writes a file in one folder and renames it into another, as cargo and rustc do, works: `rename(2)` itself, not the copy that `mv` falls back to.
#[tokio::test]
async fn a_command_renames_a_file_into_another_folder() {
    let d = dirs();
    let (w, o) = (d.work.display(), d.outside.display());
    let command = format!(
        "mkdir -p '{w}/deps' && echo built > '{w}/deps/lib.tmp' && python3 -c \"import os; os.rename('{w}/deps/lib.tmp', '{o}/lib.rlib')\""
    );
    let outcome = run(spec(command, &d)).await;
    assert_eq!(outcome.ended, Ended::Exited(0), "{}", outcome.output.text());
    assert!(!d.work.join("deps/lib.tmp").exists());
    assert_eq!(
        std::fs::read_to_string(d.outside.join("lib.rlib")).unwrap(),
        "built\n"
    );
}

#[tokio::test]
async fn the_command_gets_its_run_tag_tmpdir_cwd_and_only_the_given_environment() {
    let d = dirs();
    let outcome = run(spec(
        "printf '%s|%s|%s|%s' \"$FOLD_WORKER_RUN\" \"$TMPDIR\" \"$PWD\" \"${HOME-unset}\"; exit 7",
        &d,
    ))
    .await;
    assert_eq!(outcome.ended, Ended::Exited(7));
    assert_eq!(
        outcome.output.text(),
        format!("t-1-1|{}|{}|unset", d.tmp.display(), d.work.display())
    );
    assert_eq!(outcome.output.tail, None);
    assert!(outcome.output.file.starts_with(&d.tmp));
}

#[tokio::test]
async fn a_timeout_kills_the_whole_group() {
    let d = dirs();
    let pid_file = d.work.join("bg.pid");
    let mut spec = spec(
        format!("sleep 300 & echo $! > '{}'; sleep 300", pid_file.display()),
        &d,
    );
    spec.timeout = Duration::from_secs(1);
    let started = Instant::now();
    let outcome = run(spec).await;
    assert_eq!(outcome.ended, Ended::TimedOut);
    assert!(started.elapsed() < WAIT, "{:?}", started.elapsed());
    let pid = pid_in(&pid_file);
    assert!(!present(pid), "the background sleep {pid} is left");
}

#[tokio::test]
async fn a_detached_late_writer_is_killed_at_abort() {
    let d = dirs();
    let pid_file = d.work.join("late.pid");
    let late = d.work.join("late.txt");
    let command = format!(
        "(setsid sh -c 'echo $$ > \"{}\"; sleep 3; echo late > \"{}\"' &); sleep 300",
        pid_file.display(),
        late.display()
    );
    let outcome = shell_run::run(spec(command, &d), file_appears(&pid_file))
        .await
        .unwrap();
    assert_eq!(outcome.ended, Ended::Aborted);
    let pid = pid_in(&pid_file);
    assert!(!present(pid), "the late writer {pid} is left");
    assert!(!late.exists());
}

#[tokio::test]
async fn a_detached_process_is_killed_when_its_command_ends() {
    let d = dirs();
    let pid_file = d.work.join("left.pid");
    let command = format!(
        "setsid sh -c 'echo $$ > \"{p}\"; exec sleep 300' > /dev/null 2>&1 &
while [ ! -s '{p}' ]; do sleep 0.05; done",
        p = pid_file.display()
    );
    let outcome = run(spec(command, &d)).await;
    assert_eq!(outcome.ended, Ended::Exited(0));
    let pid = pid_in(&pid_file);
    assert!(!present(pid), "the detached sleep {pid} is left");
}

#[test]
fn kill_run_stops_every_process_of_its_run_tag() {
    let tag = format!("kill-run-{}", std::process::id());
    let out = std::process::Command::new("sh")
        .arg("-c")
        .arg("setsid sleep 300 > /dev/null 2>&1 & echo $!")
        .env(RUN_TAG_ENV, &tag)
        .output()
        .unwrap();
    let pid: i32 = String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    assert!(running(pid));
    shell_run::kill_run(&tag);
    let deadline = Instant::now() + WAIT;
    while running(pid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!running(pid), "{pid} still runs");
}

/// The runner never writes the output of the next command through a link that a command left in the private temporary folder under that output's name.
#[tokio::test]
async fn a_link_at_the_next_output_file_never_takes_the_runners_write() {
    let d = dirs();
    let target = d.outside.join("target.txt");
    std::fs::write(&target, "keep").unwrap();
    let plant = format!(
        "call=$FOLD_SHELL_CALL; pid=${{call%-*}}; n=${{call##*-}}
for i in $(seq $((n + 1)) $((n + 20))); do ln -s '{}' \"$TMPDIR/shell-$pid-$i.out\"; done",
        target.display()
    );
    let planted = run(spec(plant, &d)).await;
    assert_eq!(planted.ended, Ended::Exited(0), "{}", planted.output.text());
    let next = run(spec("echo pwned", &d)).await;
    assert_eq!(next.output.text(), "pwned\n");
    assert_eq!(std::fs::read_to_string(&target).unwrap(), "keep");
    assert!(!next.output.file.is_symlink());
}

/// The sweep of a dropped command runs beside the runner, so it never takes a child that the runner started after the drop, such as the next command's shell.
#[tokio::test]
async fn the_sweep_of_a_dropped_command_spares_a_child_started_after_it() {
    let d = dirs();
    let started = d.work.join("started");
    let running = run(spec(format!("touch '{}'; sleep 30", started.display()), &d));
    tokio::select! {
        _ = running => panic!("the command ended"),
        () = file_appears(&started) => {}
    }
    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    // Long enough for the sweep of the dropped command to read the processes many times.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(child.try_wait().unwrap(), None);
    child.kill().unwrap();
    child.wait().unwrap();
}

#[tokio::test]
async fn a_long_output_keeps_its_head_and_tail_and_the_whole_file() {
    let d = dirs();
    let mut spec = spec("seq 1 20000", &d);
    spec.output_limit = 1000;
    let outcome = run(spec).await;
    let output = outcome.output;
    let whole: String = (1..=20_000).map(|n| format!("{n}\n")).collect();
    assert_eq!(std::fs::read_to_string(&output.file).unwrap(), whole);
    assert!(output.head.starts_with("1\n2\n3\n"));
    let tail = output.tail.clone().unwrap();
    assert!(tail.ends_with("19999\n20000\n"));
    assert_eq!((output.head.len(), tail.len()), (500, 500));
    assert_eq!(output.omitted_bytes, whole.len() as u64 - 1000);
    assert!(output.text().contains(&format!(
        "[{} bytes left out; read the whole output with the shell, such as sed -n '1,400p' {}]",
        output.omitted_bytes,
        output.file.display()
    )));
}

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use rustix::process::{Pid, Signal, kill_process_group};
use tokio::io::BufReader;
use tokio::process::{Child, Command};
use tokio::time::timeout;

use super::{Error, Packet, Review, inspect};

struct Sandbox(Child);

impl Sandbox {
    fn stop(&self) {
        // Child::id is None after wait. Never signal a process group after its leader was reaped.
        if let Some(pid) = self.0.id().and_then(|id| Pid::from_raw(id as i32)) {
            let _ = kill_process_group(pid, Signal::KILL);
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The probe is host code, not a path from the project or RPC peer. Its private mount, network and PID namespaces contain the scripted provider and its children.
pub async fn isolated(
    probe: &Path,
    read: impl Future<Output = Result<Packet, Error>>,
) -> Result<Review, Error> {
    let mut sandbox = Sandbox(
        Command::new("/usr/bin/python3")
            .arg("-I")
            .arg(probe)
            .arg("--review-stdio")
            .env_clear()
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()?,
    );
    let input = sandbox.0.stdin.take().ok_or(Error::Incomplete)?;
    let output = sandbox.0.stdout.take().ok_or(Error::Incomplete)?;
    let run = async {
        let answer = inspect(
            BufReader::new(output),
            input,
            read,
            "fold-probe",
            "scripted",
        )
        .await?;
        if !sandbox.0.wait().await?.success() {
            return Err(Error::Incomplete);
        }
        Ok(answer)
    };
    let outcome = timeout(Duration::from_secs(12), run)
        .await
        .unwrap_or(Err(Error::Incomplete));
    if outcome.is_err() && sandbox.0.id().is_some() {
        sandbox.stop();
        sandbox.0.wait().await?;
    }
    outcome
}

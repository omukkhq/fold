use std::io::{self, Read, Write};
use std::process::Stdio;
use std::time::Duration;

use fold_daemon::services::agents::claude::{ClaudeMessage, ResultSubtype};
use fold_daemon::services::agents::omp::{self, Assessment, Error, Packet, Review, Tokens};
use rustix::process::{Pid, Signal, kill_process_group};
use serde_json::json;
use tokio::io::BufReader;
use tokio::process::Command;
use tokio::time::timeout;

// A scripted control exercises the other decoder without credentials or a live model.
fn control(packet: &Packet) -> Result<Review, Error> {
    let answer = if packet.patch.contains("Method::GET, \"/proposals\", None") {
        json!({"verdict":"request_changes", "findings":["first-page-only"]})
    } else {
        json!({"verdict":"approve", "findings":[]})
    };
    let line = json!({"type":"result", "subtype":"success", "is_error":false,
        "session_id":"scripted-control", "result":answer.to_string(),
        "usage":{"input_tokens":11,"output_tokens":3,"cache_creation_input_tokens":1,"cache_read_input_tokens":2}
    });
    let ClaudeMessage::Result(result) =
        ClaudeMessage::parse(&line.to_string()).map_err(|_| Error::Protocol)?
    else {
        return Err(Error::Protocol);
    };
    if result.is_error || result.subtype != ResultSubtype::Success {
        return Err(Error::Incomplete);
    }
    Ok(Review {
        assessment: Assessment::parse(result.result.as_deref().ok_or(Error::Incomplete)?)?,
        usage: Tokens {
            input: result.usage.input_tokens,
            output: result.usage.output_tokens,
            cache_read: result.usage.cache_read_input_tokens,
            cache_write: result.usage.cache_creation_input_tokens,
        },
    })
}

async fn isolated(packet: &Packet) -> Result<Review, Error> {
    let mut child = Command::new("/usr/bin/python3")
        .args(["-I", "scripts/omp_probe.py", "--review-stdio"])
        .env_clear()
        .env("PATH", std::env::var_os("PATH").ok_or(Error::Protocol)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    let group = child
        .id()
        .and_then(|id| Pid::from_raw(id as i32))
        .ok_or(Error::Incomplete)?;
    let input = child.stdin.take().ok_or(Error::Incomplete)?;
    let output = child.stdout.take().ok_or(Error::Incomplete)?;
    let run = async {
        let answer = omp::inspect(
            BufReader::new(output),
            input,
            packet,
            "fold-probe",
            "scripted",
        )
        .await?;
        if !child.wait().await?.success() {
            return Err(Error::Incomplete);
        }
        Ok(answer)
    };
    let outcome = timeout(Duration::from_secs(12), run)
        .await
        .unwrap_or(Err(Error::Incomplete));
    if outcome.is_err() && child.id().is_some() {
        let _ = kill_process_group(group, Signal::KILL);
        child.wait().await?;
    }
    outcome
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let mut args = std::env::args_os().skip(1);
    let control_only = match args.next() {
        None => false,
        Some(flag) if flag == "--control" && args.next().is_none() => true,
        _ => return Err(Error::Protocol),
    };
    let mut bytes = Vec::new();
    const MAX: u64 = 128 * 1024;
    io::stdin().lock().take(MAX + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX {
        return Err(Error::Frame);
    }
    let packet: Packet = serde_json::from_slice(&bytes).map_err(|_| Error::Frame)?;
    let review = if control_only {
        control(&packet)?
    } else {
        isolated(&packet).await?
    };
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &review).map_err(|_| Error::Frame)?;
    writeln!(out)?;
    Ok(())
}

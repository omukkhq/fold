use std::io::{self, Read, Write};
use std::path::Path;

use fold_daemon::services::agents::claude::{ClaudeMessage, ResultSubtype};
use fold_daemon::services::agents::omp::{self, Assessment, Error, Packet, Review, Tokens};
use serde_json::json;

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
        omp::isolated(Path::new("scripts/omp_probe.py"), async { Ok(packet) }).await?
    };
    let mut out = io::stdout().lock();
    serde_json::to_writer(&mut out, &review).map_err(|_| Error::Frame)?;
    writeln!(out)?;
    Ok(())
}

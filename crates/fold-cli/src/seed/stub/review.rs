use std::fmt::Write;
use std::time::Duration;

use fold_core::ProposalId;
use fold_daemon::services::agents::omp::{self, Error, Packet, Review};
use serde_json::{Value, json};

use super::{StepError, Tools};

const MAX_PATCH: usize = 128 * 1024;

/// The private MCP client is a descendant of the assigned process. Its identity and review claim are checked again on every read. The sandbox cannot access this connection.
struct Assignment<'a> {
    tools: &'a Tools,
    session: &'a str,
    id: ProposalId,
    version: u32,
}

impl Assignment<'_> {
    async fn read(&self, path: Option<&str>) -> Result<Value, Error> {
        let mut args = json!({"id":self.id,"version":self.version,"reviewer_session":self.session});
        let tool = if let Some(path) = path {
            args["path"] = json!(path);
            "get_proposal_diff"
        } else {
            args["detail"] = json!("full");
            "get_proposal"
        };
        let Value::Object(args) = args else {
            return Err(Error::Protocol);
        };
        let (failed, body) = self
            .tools
            .call(tool, args)
            .await
            .map_err(|_| Error::Incomplete)?;
        // A daemon that does not know reviewer_session can accept the other fields as an ordinary read.
        if failed || body["reviewer_bound"] != true {
            return Err(Error::Permission);
        }
        if body["version"] != format!("v{}", self.version) {
            return Err(Error::Route);
        }
        match path {
            None if body["id"] != self.id.to_string()
                || body["current_version"] != body["version"] =>
            {
                Err(Error::Route)
            }
            Some(path) if body["path"] != path => Err(Error::Route),
            _ => Ok(body),
        }
    }

    async fn packet(&self) -> Result<Packet, Error> {
        let proposal = self.read(None).await?;
        let mut patch = String::new();
        let files = proposal["files"].as_array().ok_or(Error::Protocol)?;
        if files.is_empty() || files.len() > 64 {
            return Err(Error::Frame);
        }
        for file in files {
            let path = file["path"].as_str().ok_or(Error::Protocol)?;
            let diff = self.read(Some(path)).await?;
            add_diff(&mut patch, &diff)?;
        }
        let summary = self.read(None).await?;
        if summary["changeset"] != proposal["changeset"] || summary["task"] != proposal["task"] {
            return Err(Error::Route);
        }
        packet_from(&summary, self.id, self.version, patch)
    }
}

fn add_diff(patch: &mut String, diff: &Value) -> Result<(), Error> {
    if diff["binary"] != false || diff["too_large"] == true {
        return Err(Error::Frame);
    }
    let path = diff["path"].as_str().ok_or(Error::Protocol)?;
    let change = diff["change"].as_str().ok_or(Error::Protocol)?;
    if let Some(old) = diff["old_path"].as_str() {
        writeln!(patch, "{change} {old} -> {path}").map_err(|_| Error::Frame)?;
    } else {
        writeln!(patch, "{change} {path}").map_err(|_| Error::Frame)?;
    }
    for hunk in diff["hunks"].as_array().ok_or(Error::Protocol)? {
        writeln!(patch, "{}", hunk["header"].as_str().ok_or(Error::Protocol)?)
            .map_err(|_| Error::Frame)?;
        for line in hunk["lines"].as_array().ok_or(Error::Protocol)? {
            let line = line.as_str().ok_or(Error::Protocol)?;
            if patch.len() + line.len() > MAX_PATCH {
                return Err(Error::Frame);
            }
            patch.push_str(line);
            if !line.ends_with('\n') {
                patch.push('\n');
            }
        }
    }
    if patch.len() > MAX_PATCH {
        return Err(Error::Frame);
    }
    Ok(())
}

fn packet_from(
    summary: &Value,
    id: ProposalId,
    version: u32,
    patch: String,
) -> Result<Packet, Error> {
    let text = |v: &Value| v.as_str().map(str::to_owned).ok_or(Error::Protocol);
    let checks = summary["checks"]
        .as_array()
        .ok_or(Error::Protocol)?
        .iter()
        .map(|run| {
            Ok(format!(
                "{} {} {}",
                text(&run["run"])?,
                text(&run["stage"])?,
                text(&run["state"])?
            ))
        })
        .collect::<Result<_, Error>>()?;
    Ok(Packet {
        proposal: id.to_string(),
        version,
        revision: text(&summary["base"])?,
        requirements: vec![
            text(&summary["task"]["title"])?,
            text(&summary["task"]["description"])?,
        ],
        checks,
        patch,
    })
}

pub(super) async fn run(
    tools: &Tools,
    session: &str,
    id: ProposalId,
    version: u32,
) -> Result<Review, StepError> {
    let assignment = Assignment {
        tools,
        session,
        id,
        version,
    };
    let run = async {
        // A cached tool list is not proof of registration. Check the bound session before starting omp and again before accepting its answer.
        assignment.read(None).await?;
        let dir = tokio::task::spawn_blocking(|| {
            let dir = tempfile::tempdir_in("/tmp")?;
            std::fs::write(
                dir.path().join("omp_probe.py"),
                include_bytes!("../../../../../scripts/omp_probe.py"),
            )?;
            std::fs::write(
                dir.path().join("omp_probe.js"),
                include_bytes!("../../../../../scripts/omp_probe.js"),
            )?;
            Ok::<_, std::io::Error>(dir)
        })
        .await
        .map_err(|_| Error::Incomplete)??;
        let result = omp::isolated(&dir.path().join("omp_probe.py"), assignment.packet()).await;
        tokio::task::spawn_blocking(move || dir.close())
            .await
            .map_err(|_| Error::Incomplete)??;
        let review = result?;
        assignment.read(None).await?;
        Ok::<_, Error>(review)
    };
    tokio::time::timeout(Duration::from_secs(20), run)
        .await
        .unwrap_or(Err(Error::Incomplete))
        .map_err(|err| StepError::Failed(format!("offline review of {id} v{version}: {err}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn previous_verdicts_tokens_commands_and_contact_details_stay_out_of_the_packet() {
        let summary = json!({"base":"r9","task":{"title":"Count","description":"Include all pages","owner":"private"},
            "reviews":[{"verdict":"private"}],"checks":[{"run":"cr-3","stage":"proposal","state":"passed","log":"private"}],
            "author":"private", "evidence":"private", "claim":{"holder":"private"}});
        let packet = packet_from(&summary, "P-3".parse().unwrap(), 1, "+1 line".into()).unwrap();
        assert_eq!(packet.requirements, ["Count", "Include all pages"]);
        assert_eq!(packet.checks, ["cr-3 proposal passed"]);
        assert!(!serde_json::to_string(&packet).unwrap().contains("private"));
    }

    #[test]
    fn rename_sources_and_unterminated_lines_remain_distinct() {
        let diff = json!({"old_path":"before","path":"after","change":"renamed","binary":false,
            "hunks":[{"header":"@@", "lines":["-1 old","\\ No newline at end of file","+1 new"]}]});
        let mut patch = String::new();
        add_diff(&mut patch, &diff).unwrap();
        assert_eq!(
            patch,
            "renamed before -> after\n@@\n-1 old\n\\ No newline at end of file\n+1 new\n"
        );
    }

    #[test]
    fn a_partial_patch_is_not_reviewable() {
        let mut diff = json!({"path":"file","change":"added","binary":false,"hunks":[{"header":"@@", "lines":["+1 page\n"]}]});
        let mut patch = String::new();
        add_diff(&mut patch, &diff).unwrap();
        assert_eq!(patch, "added file\n@@\n+1 page\n");
        for key in ["binary", "too_large"] {
            diff[key] = json!(true);
            assert!(matches!(
                add_diff(&mut String::new(), &diff),
                Err(Error::Frame)
            ));
            diff[key] = json!(false);
        }
        diff["hunks"][0]["lines"][0] = json!("x".repeat(MAX_PATCH));
        assert!(matches!(
            add_diff(&mut String::new(), &diff),
            Err(Error::Frame)
        ));
    }
}

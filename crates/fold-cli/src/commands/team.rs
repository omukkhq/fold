use std::io::Write;
use std::path::Path;

use clap::{Args, ValueEnum};
use hyper::Method;
use serde::Deserialize;
use serde_json::json;

use super::goals::Options;
use super::remote::RemoteError;
use crate::output;

#[derive(ValueEnum, Clone, Copy, Debug)]
enum ModeArg {
    Standard,
    Compact,
}

#[derive(ValueEnum, Clone, Copy, Debug)]
enum SwitchArg {
    On,
    Off,
}

#[derive(Args, Debug)]
pub struct TeamModeArgs {
    /// standard: only an area lead starts a task worker. compact: the main agent also starts the task worker of a task whose area has no lead. Without it, show the mode
    #[arg(value_enum)]
    mode: Option<ModeArg>,
    #[command(flatten)]
    options: Options,
}

#[derive(Args, Debug)]
pub struct KnowledgeArgs {
    /// on lets the agents search and record knowledge; off stops them, and the entries stay. Without it, show the setting
    #[arg(value_enum)]
    switch: Option<SwitchArg>,
    #[command(flatten)]
    options: Options,
}

/// A setting as the daemon answers it: who chose it, null for a project that never chose.
#[derive(Deserialize)]
struct Choice {
    set_by: Option<String>,
}

#[derive(Deserialize)]
struct TeamMode {
    mode: String,
    #[serde(flatten)]
    choice: Choice,
}

#[derive(Deserialize)]
struct KnowledgeSwitch {
    enabled: bool,
    #[serde(flatten)]
    choice: Choice,
}

#[derive(Deserialize)]
struct Settings {
    team: TeamMode,
    knowledge: KnowledgeSwitch,
}

/// `, chosen by @ana`, or ` (the default)` for a project whose people never chose.
fn chosen(choice: &Choice) -> String {
    choice.set_by.as_deref().map_or_else(
        || " (the default)".to_owned(),
        |by| format!(", chosen by {}", output::person(by)),
    )
}

fn team_line(team: &TeamMode) -> Result<String, RemoteError> {
    let words = match team.mode.as_str() {
        "standard" => "the team is standard: only an area lead starts a task worker",
        "compact" => {
            "the team is compact: the main agent also starts the task worker of a task whose area has no lead, and a reviewer still reviews every proposal"
        }
        _ => return Err(RemoteError::Answer),
    };
    Ok(format!("{words}{}", chosen(&team.choice)))
}

fn knowledge_line(switch: &KnowledgeSwitch) -> String {
    let words = if switch.enabled {
        "knowledge is on: the agents search and record knowledge, and a person decides each entry in Requests → Knowledge"
    } else {
        "knowledge is off: the agents neither search nor record knowledge, and the entries stay"
    };
    format!("{words}{}", chosen(&switch.choice))
}

impl TeamModeArgs {
    pub(crate) fn project(&self) -> Option<&Path> {
        self.options.project.as_deref()
    }

    /// Shows the project's team mode, or has the daemon choose `mode` for the human of the environment.
    pub(crate) fn run(&self, out: &mut impl Write) -> Result<(), RemoteError> {
        match self.mode {
            None => self
                .options
                .request("workers", None, out, |settings: Settings| {
                    Ok(vec![team_line(&settings.team)?])
                }),
            Some(mode) => {
                let mode = match mode {
                    ModeArg::Standard => "standard",
                    ModeArg::Compact => "compact",
                };
                self.options.request_with(
                    Method::PUT,
                    "team-mode",
                    Some(&json!({"mode": mode})),
                    out,
                    |team: TeamMode| Ok(vec![team_line(&team)?]),
                )
            }
        }
    }
}

impl KnowledgeArgs {
    pub(crate) fn project(&self) -> Option<&Path> {
        self.options.project.as_deref()
    }

    /// Shows whether the project has knowledge on, or has the daemon turn it on or off for the human of the environment.
    pub(crate) fn run(&self, out: &mut impl Write) -> Result<(), RemoteError> {
        match self.switch {
            None => self
                .options
                .request("workers", None, out, |settings: Settings| {
                    Ok(vec![knowledge_line(&settings.knowledge)])
                }),
            Some(switch) => self.options.request_with(
                Method::PUT,
                "knowledge-switch",
                Some(&json!({"enabled": matches!(switch, SwitchArg::On)})),
                out,
                |switch: KnowledgeSwitch| Ok(vec![knowledge_line(&switch)]),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(value: serde_json::Value) -> Settings {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn each_mode_and_switch_names_who_chose_it_or_the_default() {
        let read = settings(json!({
            "team": {"mode": "compact", "set_by": "human:ana", "set_at": 1},
            "knowledge": {"enabled": false, "set_by": null, "set_at": null},
            "workers": [],
        }));
        assert_eq!(
            team_line(&read.team).unwrap(),
            "the team is compact: the main agent also starts the task worker of a task whose area has no lead, and a reviewer still reviews every proposal, chosen by @ana"
        );
        assert_eq!(
            knowledge_line(&read.knowledge),
            "knowledge is off: the agents neither search nor record knowledge, and the entries stay (the default)"
        );
        let standard: TeamMode =
            serde_json::from_value(json!({"mode": "standard", "set_by": null, "set_at": null}))
                .unwrap();
        assert_eq!(
            team_line(&standard).unwrap(),
            "the team is standard: only an area lead starts a task worker (the default)"
        );
        let on: KnowledgeSwitch =
            serde_json::from_value(json!({"enabled": true, "set_by": "human:bo", "set_at": 2}))
                .unwrap();
        assert!(knowledge_line(&on).starts_with("knowledge is on"));
        assert!(knowledge_line(&on).ends_with(", chosen by @bo"));
        let unknown: TeamMode =
            serde_json::from_value(json!({"mode": "solo", "set_by": null})).unwrap();
        assert!(team_line(&unknown).is_err());
    }
}

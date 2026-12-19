use std::io::Write;
use std::path::Path;

use clap::{Args, Subcommand};
use fold_core::{FoldError, codes};
use hyper::Method;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::goals::Options;
use super::remote::RemoteError;

/// The most characters of an area's instructions that `fld area show` prints of each area; the web app and `--json` give them whole.
const INSTRUCTIONS_SHOWN: usize = 80;

#[derive(Args, Debug)]
pub struct AreaArgs {
    #[command(subcommand)]
    command: AreaCommand,
    #[command(flatten)]
    options: Options,
}

#[derive(Subcommand, Debug)]
enum AreaCommand {
    /// Show every area, or the area NAME: its lead, model, advisor, MCP servers and the start of its instructions
    Show {
        /// The area's name; without it, every area
        name: Option<String>,
    },
    /// Change the model, the MCP servers or the advisor of the area NAME; a running worker gets the change at its next start, restart or resume
    Set(SetArgs),
}

#[derive(Args, Debug)]
struct SetArgs {
    /// The area's name
    name: String,
    /// The model of the area's lead and task workers, such as opus or openai-codex/gpt-5
    #[arg(long, conflicts_with = "clear_model")]
    model: Option<String>,
    /// Let the role's model apply again
    #[arg(long)]
    clear_model: bool,
    /// The MCP servers of the area's lead and task workers, separated by commas, such as fold,pencil
    #[arg(long, value_delimiter = ',', num_args = 1.., conflicts_with = "clear_mcp")]
    mcp: Option<Vec<String>>,
    /// Let the role's MCP servers apply again
    #[arg(long)]
    clear_mcp: bool,
    /// The advisor model of the area's lead and task workers
    #[arg(long, conflicts_with = "clear_advisor")]
    advisor: Option<String>,
    /// Let the role's advisor apply again
    #[arg(long)]
    clear_advisor: bool,
}

/// An area as the daemon answers it.
#[derive(Deserialize)]
struct Area {
    name: String,
    label: String,
    lead: Option<String>,
    instructions: Option<String>,
    model: Option<String>,
    #[serde(default)]
    advisor: Option<String>,
    mcp: Option<Vec<String>>,
}

#[derive(Deserialize)]
struct Areas {
    areas: Vec<Area>,
}

impl SetArgs {
    /// The body of the area's update route; `invalid_request` when it changes nothing.
    fn body(&self) -> Result<Value, RemoteError> {
        let mut body = Map::new();
        if let Some(model) = &self.model {
            body.insert("model".to_owned(), json!(model));
        }
        if let Some(mcp) = &self.mcp {
            body.insert("mcp".to_owned(), json!(mcp));
        }
        if let Some(advisor) = &self.advisor {
            body.insert("advisor".to_owned(), json!(advisor));
        }
        for (field, clear) in [
            ("clear_model", self.clear_model),
            ("clear_mcp", self.clear_mcp),
            ("clear_advisor", self.clear_advisor),
        ] {
            if clear {
                body.insert(field.to_owned(), json!(true));
            }
        }
        if body.is_empty() {
            return Err(FoldError::new(
                codes::INVALID_REQUEST,
                "fld area set changes nothing without a field",
            )
            .with_hint(
                "pass --model, --mcp or --advisor, or --clear-model, --clear-mcp or --clear-advisor",
            )
            .into());
        }
        Ok(Value::Object(body))
    }
}

/// The lines of one area: its name, label and lead, then its model, advisor, servers and the start of its instructions, each with what applies when the area sets none.
fn area_lines(area: &Area) -> Vec<String> {
    let lead = area.lead.as_deref().unwrap_or("no lead yet");
    let mut lines = vec![format!("{} (label {}, {lead})", area.name, area.label)];
    lines.push(format!(
        "  model: {}",
        area.model.as_deref().unwrap_or("the role's model")
    ));
    lines.push(format!(
        "  advisor: {}",
        area.advisor.as_deref().unwrap_or("the role's advisor")
    ));
    lines.push(format!(
        "  mcp: {}",
        area.mcp
            .as_ref()
            .map_or_else(|| "the role's servers".to_owned(), |mcp| mcp.join(", "))
    ));
    lines.push(format!(
        "  instructions: {}",
        area.instructions
            .as_deref()
            .map_or_else(|| "none".to_owned(), summary)
    ));
    lines
}

/// The first line of `text`, cut to [`INSTRUCTIONS_SHOWN`] characters with `…` when it is longer or has more lines.
fn summary(text: &str) -> String {
    let first = text.lines().next().unwrap_or_default();
    let cut: String = first.chars().take(INSTRUCTIONS_SHOWN).collect();
    if cut.len() < text.trim_end().len() {
        format!("{cut}…")
    } else {
        cut
    }
}

fn shown(areas: Areas, name: Option<&str>) -> Result<Vec<String>, RemoteError> {
    let chosen: Vec<&Area> = areas
        .areas
        .iter()
        .filter(|area| name.is_none_or(|name| area.name == name))
        .collect();
    if let Some(name) = name
        && chosen.is_empty()
    {
        return Err(FoldError::new(
            codes::AREA_NOT_FOUND,
            format!("the project has no area {name}"),
        )
        .with_hint("run fld area show to list the areas")
        .into());
    }
    if chosen.is_empty() {
        return Ok(vec!["the project has no areas".to_owned()]);
    }
    Ok(chosen.into_iter().flat_map(area_lines).collect())
}

impl AreaArgs {
    pub(crate) fn project(&self) -> Option<&Path> {
        self.options.project.as_deref()
    }

    /// Shows the project's areas, or has the daemon change one for the human of the environment.
    pub(crate) fn run(&self, out: &mut impl Write) -> Result<(), RemoteError> {
        match &self.command {
            AreaCommand::Show { name } => {
                self.options.request("workers", None, out, |areas: Areas| {
                    shown(areas, name.as_deref())
                })
            }
            AreaCommand::Set(set) => self.options.request_with(
                Method::PATCH,
                &format!("areas/{}", set.name),
                Some(&set.body()?),
                out,
                |area: Area| Ok(area_lines(&area)),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn areas(value: Value) -> Areas {
        serde_json::from_value(value).unwrap()
    }

    fn set(args: &[&str]) -> SetArgs {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            set: SetArgs,
        }
        let mut argv = vec!["set"];
        argv.extend_from_slice(args);
        <Cli as clap::Parser>::try_parse_from(argv).unwrap().set
    }

    #[test]
    fn an_area_shows_what_applies_where_it_sets_nothing() {
        let read = areas(json!({"areas": [
            {"name": "web", "label": "frontend", "lead": "web-lead", "instructions": format!("{}\nmore", "x".repeat(90)),
             "model": "opus", "advisor": "fable", "mcp": ["fold", "pencil"], "deny_commands": null},
            {"name": "api", "label": "backend", "lead": null, "instructions": null,
             "model": null, "mcp": null, "deny_commands": null},
        ]}));
        let lines = shown(read, None).unwrap();
        assert_eq!(lines[0], "web (label frontend, web-lead)");
        assert_eq!(lines[1], "  model: opus");
        assert_eq!(lines[2], "  advisor: fable");
        assert_eq!(lines[3], "  mcp: fold, pencil");
        assert_eq!(lines[4], format!("  instructions: {}…", "x".repeat(80)));
        assert_eq!(
            &lines[5..],
            [
                "api (label backend, no lead yet)",
                "  model: the role's model",
                "  advisor: the role's advisor",
                "  mcp: the role's servers",
                "  instructions: none",
            ]
        );
        assert_eq!(summary("Own web/."), "Own web/.");
    }

    #[test]
    fn show_names_one_area_or_refuses_an_unknown_one() {
        let read = || {
            areas(json!({"areas": [
                {"name": "web", "label": "frontend", "lead": null, "instructions": null, "model": null, "mcp": null},
                {"name": "api", "label": "backend", "lead": null, "instructions": null, "model": null, "mcp": null},
            ]}))
        };
        assert_eq!(shown(read(), Some("api")).unwrap().len(), 5);
        let error = shown(read(), Some("docs")).unwrap_err();
        assert_eq!(error.code(), Some(codes::AREA_NOT_FOUND));
        assert_eq!(
            shown(areas(json!({"areas": []})), None).unwrap(),
            ["the project has no areas"]
        );
    }

    #[test]
    fn set_sends_only_the_fields_it_names() {
        assert_eq!(
            set(&["web", "--model", "opus", "--mcp", "fold,pencil"])
                .body()
                .unwrap(),
            json!({"model": "opus", "mcp": ["fold", "pencil"]})
        );
        assert_eq!(
            set(&["web", "--clear-model", "--clear-mcp", "--advisor", "fable"])
                .body()
                .unwrap(),
            json!({"advisor": "fable", "clear_model": true, "clear_mcp": true})
        );
        assert_eq!(
            set(&["web", "--clear-advisor"]).body().unwrap(),
            json!({"clear_advisor": true})
        );
        let error = set(&["web"]).body().unwrap_err();
        assert_eq!(error.code(), Some(codes::INVALID_REQUEST));
    }
}

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::effort::Effort;
use super::roles::Role;

const PROJECT_PREFIX: &str = "project_";

/// Bind a preview to the host registration, not a slug or project-controlled file. The registration time separates projects that reuse a root. The prefix keeps fingerprints outside the slug namespace.
pub fn project_fingerprint(registered_root: &str, registered_at: i64) -> String {
    let mut hash = blake3::Hasher::new_derive_key("fold host profile grant v1");
    hash.update(&registered_at.to_le_bytes());
    hash.update(registered_root.as_bytes());
    format!("{PROJECT_PREFIX}{}", hash.finalize().to_hex())
}

fn is_fingerprint(key: &str) -> bool {
    key.strip_prefix(PROJECT_PREFIX).is_some_and(|digest| {
        digest.len() == 64
            && digest
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

/// A TOML diagnostic can quote the offending input, including a credential pasted in the wrong field. No refusal carries input text or a parser error.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ProfileError {
    #[error(
        "check the host profile TOML, required fields and role names; give each granted role a single profile in an array"
    )]
    Format,
    #[error(
        "use short lower-case identifiers for connections, owners, authentication sources, billing scopes, groups and profiles, not paths or credentials"
    )]
    Label,
    #[error("use a distinct named authentication source for each connection to a provider")]
    DuplicateSource,
    #[error("use manual switching, list distinct connections and select one of them as initial")]
    Group,
    #[error(
        "keep every member of an account group under the same owner, provider and billing scope"
    )]
    Boundary,
    #[error("name exactly one existing connection or account group per profile")]
    Selection,
    #[error("use an explicit model and effort for the selected runtime and provider")]
    Model,
    #[error(
        "use the project fingerprint from the host inventory and grant at least one role an existing profile"
    )]
    Grant,
    #[error(
        "the model override is not approved by the granted profile; remove the override or ask the host operator to change the grant"
    )]
    ModelOverride,
}

/// Only a checked host inventory can produce a preview. Neither the file nor its references to native credentials are part of the output.
pub struct Inventory(HostFile);

impl fmt::Debug for Inventory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Inventory").finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostFile {
    connections: BTreeMap<String, Connection>,
    #[serde(default)]
    account_groups: BTreeMap<String, AccountGroup>,
    profiles: BTreeMap<String, Profile>,
    // There is no project-side selector for a preview. More than one profile would make the choice ambiguous.
    grants: BTreeMap<String, BTreeMap<Role, [String; 1]>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Connection {
    owner: String,
    provider: String,
    auth_source: String,
    billing_scope: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountGroup {
    connections: Vec<String>,
    initial: String,
    switch: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    runtime: String,
    model: String,
    effort: String,
    connection: Option<String>,
    account_group: Option<String>,
}

/// An initial assignment, not a launch decision or a report of current sign-in. Alternatives are manual choices in host order, not a fallback chain.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct PlannedRoute<'a> {
    pub profile: &'a str,
    pub runtime: &'a str,
    pub model: &'a str,
    pub effort: &'a str,
    pub connection: &'a str,
    pub provider: &'a str,
    pub billing_scope: &'a str,
    pub account_group: Option<&'a str>,
    pub alternatives: Vec<&'a str>,
    pub verified: bool,
}

impl Inventory {
    pub fn parse(toml: &str) -> Result<Self, ProfileError> {
        let file = HostFile::parse(toml)?;
        file.check_connections()?;
        for (name, group) in &file.account_groups {
            check_label(name)?;
            group.check(&file.connections)?;
        }
        for (name, profile) in &file.profiles {
            check_label(name)?;
            let (_, connection, _) = file.selection(profile)?;
            profile.check_model(&connection.provider)?;
        }
        for (project, roles) in &file.grants {
            if !is_fingerprint(project)
                || roles.is_empty()
                || roles
                    .values()
                    .any(|[name]| !file.profiles.contains_key(name))
            {
                return Err(ProfileError::Grant);
            }
        }
        Ok(Self(file))
    }

    pub fn profile_names(&self) -> impl Iterator<Item = &str> {
        self.0.profiles.keys().map(String::as_str)
    }

    pub fn grant_fingerprints(&self) -> impl Iterator<Item = &str> {
        self.0.grants.keys().map(String::as_str)
    }

    /// None means unconfigured. A role never inherits another role's grant. An explicit override can only preserve the exact approved model, including its provider qualification.
    pub fn route(
        &self,
        fingerprint: &str,
        role: Role,
        model_override: Option<&str>,
    ) -> Result<Option<PlannedRoute<'_>>, ProfileError> {
        let file = &self.0;
        let Some([name]) = file
            .grants
            .get(fingerprint)
            .and_then(|roles| roles.get(&role))
        else {
            return Ok(None);
        };
        let profile = file.profiles.get(name).ok_or(ProfileError::Grant)?;
        if model_override.is_some_and(|model| model != profile.model) {
            return Err(ProfileError::ModelOverride);
        }
        let (selected, connection, group) = file.selection(profile)?;
        let alternatives = group
            .into_iter()
            .flat_map(|group| &group.connections)
            .map(String::as_str)
            .filter(|&id| id != selected)
            .collect();
        Ok(Some(PlannedRoute {
            profile: name,
            runtime: &profile.runtime,
            model: &profile.model,
            effort: &profile.effort,
            connection: selected,
            provider: &connection.provider,
            billing_scope: &connection.billing_scope,
            account_group: profile.account_group.as_deref(),
            alternatives,
            verified: false,
        }))
    }
}

impl HostFile {
    fn parse(toml: &str) -> Result<Self, ProfileError> {
        // Serde structs also accept positional arrays, and a tuple visitor can stop at its expected length. Require named records and exactly one grant before visiting the parsed tree.
        let root = toml::de::DeTable::parse(toml).map_err(|_| ProfileError::Format)?;
        for (section, rows) in root.get_ref() {
            let toml::de::DeValue::Table(rows) = rows.get_ref() else {
                return Err(ProfileError::Format);
            };
            for row in rows.values() {
                let toml::de::DeValue::Table(fields) = row.get_ref() else {
                    return Err(ProfileError::Format);
                };
                if section.get_ref().as_ref() == "grants" && fields.values().any(|field| {
                    !matches!(field.get_ref(), toml::de::DeValue::Array(items) if items.len() == 1)
                }) {
                    return Err(ProfileError::Format);
                }
            }
        }
        Self::deserialize(toml::de::Deserializer::from(root)).map_err(|_| ProfileError::Format)
    }

    fn check_connections(&self) -> Result<(), ProfileError> {
        let mut sources = BTreeSet::new();
        for (name, connection) in &self.connections {
            check_label(name)?;
            if let Some((kind, owner)) = connection.owner.split_once(':') {
                check_label(kind)?;
                check_label(owner)?;
            } else {
                check_label(&connection.owner)?;
            }
            check_label(&connection.auth_source)?;
            check_label(&connection.billing_scope)?;
            if !crate::config::is_provider(&connection.provider) {
                return Err(ProfileError::Model);
            }
            if !sources.insert((&connection.provider, &connection.auth_source)) {
                return Err(ProfileError::DuplicateSource);
            }
        }
        Ok(())
    }

    fn selection<'a>(
        &'a self,
        profile: &'a Profile,
    ) -> Result<(&'a str, &'a Connection, Option<&'a AccountGroup>), ProfileError> {
        let (id, group) = match (&profile.connection, &profile.account_group) {
            (Some(id), None) => (id, None),
            (None, Some(name)) => {
                let group = self
                    .account_groups
                    .get(name)
                    .ok_or(ProfileError::Selection)?;
                (&group.initial, Some(group))
            }
            _ => return Err(ProfileError::Selection),
        };
        let connection = self.connections.get(id).ok_or(ProfileError::Selection)?;
        Ok((id, connection, group))
    }
}

impl AccountGroup {
    fn check(&self, connections: &BTreeMap<String, Connection>) -> Result<(), ProfileError> {
        if self.switch != "manual" || !self.connections.contains(&self.initial) {
            return Err(ProfileError::Group);
        }
        let selected = connections.get(&self.initial).ok_or(ProfileError::Group)?;
        let mut seen = BTreeSet::new();
        for id in &self.connections {
            if !seen.insert(id) {
                return Err(ProfileError::Group);
            }
            let member = connections.get(id).ok_or(ProfileError::Group)?;
            if member.provider != selected.provider
                || member.billing_scope != selected.billing_scope
                || member.owner != selected.owner
            {
                return Err(ProfileError::Boundary);
            }
        }
        Ok(())
    }
}

impl Profile {
    fn check_model(&self, provider: &str) -> Result<(), ProfileError> {
        let runtime = crate::config::Runtime::parse(&self.runtime);
        let effort = Effort::parse(&self.effort);
        let compatible = match runtime {
            Some(crate::config::Runtime::Claude) => {
                provider == crate::config::ANTHROPIC
                    && !self.model.contains('/')
                    && explicit_model(&self.model)
            }
            Some(crate::config::Runtime::Omp) => {
                crate::config::omp_provider(&self.model) == Some(provider)
            }
            None => false,
        } && runtime
            .zip(effort)
            .is_some_and(|(runtime, effort)| effort.accepted(runtime));
        if compatible {
            Ok(())
        } else {
            Err(ProfileError::Model)
        }
    }
}

fn check_label(text: &str) -> Result<(), ProfileError> {
    let valid = text.len() <= 32
        && text
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        && !looks_like_credential(text);
    if valid {
        Ok(())
    } else {
        Err(ProfileError::Label)
    }
}

/// Slug generation lowercases names and replaces underscores with hyphens. Recognize token prefixes in both the original and the resulting label before displaying either.
pub fn looks_like_credential(label: &str) -> bool {
    let Some((prefix, rest)) = label.split_once(['-', '_']) else {
        return false;
    };
    if prefix.eq_ignore_ascii_case("github") {
        return rest
            .split_once(['-', '_'])
            .is_some_and(|(kind, _)| kind.eq_ignore_ascii_case("pat"));
    }
    [
        "sk", "ghp", "gho", "ghu", "ghs", "ghr", "glpat", "xoxb", "xoxp", "xoxa", "xoxr", "xoxs",
        "xapp",
    ]
    .iter()
    .any(|token| prefix.eq_ignore_ascii_case(token))
}

/// An old role setting can be any command word. Only show known aliases, Claude model identifiers and omp `provider/id` models, never arbitrary strings from the project; an omp model with a part that looks like a credential is not shown either.
pub fn safe_model_label(model: &str) -> bool {
    matches!(
        model,
        "default" | "opus" | "sonnet" | "haiku" | "opusplan" | "best"
    ) || explicit_model(model)
        || (crate::config::omp_provider(model).is_some()
            && !model
                .char_indices()
                .filter(|(at, _)| *at == 0 || !model.as_bytes()[at - 1].is_ascii_alphanumeric())
                .any(|(at, _)| looks_like_credential(&model[at..])))
}

/// A Claude model, by its family. This does not claim that a particular version is available.
fn explicit_model(model: &str) -> bool {
    static MODEL: LazyLock<Result<Regex, regex::Error>> = LazyLock::new(|| {
        Regex::new(
            r"(?x)\A(?:anthropic/)?claude-(?:(?:opus|sonnet|haiku|fable)-[1-9][0-9]?(?:-[0-9]{1,2})?|[1-9][0-9]?(?:-[0-9]{1,2})?-(?:opus|sonnet|haiku))(?:-[0-9]{8})?\z",
        )
    });
    MODEL.as_ref().is_ok_and(|pattern| pattern.is_match(model))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: &str = r#"
[connections.first]
owner = "team:engineering"
provider = "anthropic"
auth_source = "native-first"
billing_scope = "build"

[connections.second]
owner = "team:engineering"
provider = "anthropic"
auth_source = "native-second"
billing_scope = "build"

[connections.third]
owner = "team:engineering"
provider = "anthropic"
auth_source = "native-third"
billing_scope = "build"

[connections.analysis]
owner = "team:engineering"
provider = "openai"
auth_source = "native-analysis"
billing_scope = "review"

[account_groups.build]
connections = ["third", "second", "first"]
initial = "second"
switch = "manual"

[profiles.opus]
runtime = "claude"
model = "claude-opus-5-5"
effort = "high"
account_group = "build"

[profiles.builder]
runtime = "claude"
model = "claude-sonnet-5-5"
effort = "medium"
account_group = "build"

[profiles.astra]
runtime = "omp"
model = "openai/gpt-6.3-astra"
effort = "high"
connection = "analysis"

[grants.PROJECT]
area_lead = ["opus"]
task_worker = ["builder"]
reviewer = ["astra"]

[grants.OTHER]
area_lead = ["astra"]
task_worker = ["builder"]
"#;

    fn host() -> String {
        HOST.replace("PROJECT", &project_fingerprint("/one", 10))
            .replace("OTHER", &project_fingerprint("/two", 10))
    }

    #[test]
    fn projects_grant_independent_roles_with_no_inheritance_or_implicit_main() {
        let inventory = Inventory::parse(&host()).unwrap();
        let first = project_fingerprint("/one", 10);
        let second = project_fingerprint("/two", 10);
        let profiles: Vec<_> = inventory.profile_names().collect();
        assert_eq!(profiles, ["astra", "builder", "opus"]);
        let mut keys = [first.as_str(), second.as_str()];
        keys.sort();
        assert_eq!(inventory.grant_fingerprints().collect::<Vec<_>>(), keys);

        for (project, lead) in [
            (&first, "claude-opus-5-5"),
            (&second, "openai/gpt-6.3-astra"),
        ] {
            let route = |role| inventory.route(project, role, None).unwrap();
            assert_eq!(route(Role::AreaLead).unwrap().model, lead);
            assert_eq!(route(Role::TaskWorker).unwrap().model, "claude-sonnet-5-5");
            assert_eq!(route(Role::ReviewLead), None);
            assert_eq!(route(Role::Main), None);
        }
        assert_eq!(inventory.route(&second, Role::Reviewer, None), Ok(None));
        for unknown in ["one", &project_fingerprint("/one", 11)] {
            assert_eq!(inventory.route(unknown, Role::AreaLead, None), Ok(None));
        }
    }

    #[test]
    fn group_selection_is_explicit_and_never_appears_verified() {
        let inventory = Inventory::parse(&host()).unwrap();
        let project = project_fingerprint("/one", 10);
        let route = inventory
            .route(&project, Role::TaskWorker, None)
            .unwrap()
            .unwrap();
        assert_eq!(route.connection, "second");
        assert_eq!(route.account_group, Some("build"));
        assert_eq!(route.alternatives, ["third", "first"]);
        assert_eq!(route.billing_scope, "build");
        assert!(!route.verified);
        let review = inventory
            .route(&project, Role::Reviewer, None)
            .unwrap()
            .unwrap();
        assert_eq!(review.account_group, None);
        assert!(review.alternatives.is_empty());
        assert_eq!(review.connection, "analysis");
        assert_eq!(review.provider, "openai");
        assert_eq!(review.billing_scope, "review");
        assert!(!review.verified);
        let output = format!(
            "{inventory:?} {route:?} {}",
            serde_json::to_string(&route).unwrap()
        );
        for private in ["native-", "team:engineering", "auth_source", "analysis"] {
            assert!(!output.contains(private));
        }
    }

    #[test]
    fn single_connection_needs_no_group_and_cannot_be_replaced_by_an_api_route() {
        let project = project_fingerprint("/personal", 20);
        let inventory = Inventory::parse(&format!(
            r#"
[connections.private]
owner = "alice"
provider = "openai-codex"
auth_source = "native-alice"
billing_scope = "personal"

[profiles.main]
runtime = "omp"
model = "openai-codex/gpt-6.3-astra"
effort = "high"
connection = "private"

[grants.{project}]
main = ["main"]
"#
        ))
        .unwrap();
        let route = |model| inventory.route(&project, Role::Main, Some(model));
        let planned = route("openai-codex/gpt-6.3-astra").unwrap().unwrap();
        assert_eq!(planned.connection, "private");
        for model in [
            "openai/gpt-6.3-astra",
            "openai-codex/gpt-5.4",
            "claude-opus-5-5",
            "@slow",
        ] {
            assert_eq!(route(model), Err(ProfileError::ModelOverride));
        }
    }

    #[test]
    fn rejects_invalid_and_ambiguous_grants_even_for_other_projects() {
        let text = host();
        let key = project_fingerprint("/two", 10);
        for bad in [
            "issue-tracker",
            "project_abc",
            &key.to_ascii_uppercase(),
            &project_fingerprint("/one", 10),
        ] {
            assert!(Inventory::parse(&text.replace(&key, bad)).is_err());
        }
        let (before, _) = text.rsplit_once("area_lead =").unwrap();
        for roles in [
            "",
            "unknown = [\"opus\"]",
            "reviewer = []",
            "reviewer = [\"unknown\"]",
            "reviewer = [\"opus\", \"opus\"]",
            "reviewer = [\"astra\", \"opus\"]",
            "reviewer = [\"astra\"]\nreviewer = [\"opus\"]",
            "reviewer = \"astra\"",
        ] {
            assert!(
                Inventory::parse(&format!("{before}{roles}")).is_err(),
                "{roles}"
            );
        }
    }

    #[test]
    fn refuses_incomplete_or_automatic_selection_and_aliases() {
        let text = host();
        for (from, to) in [
            ("account_group = \"build\"", ""),
            ("account_group = \"build\"", "account_group = \"missing\""),
            (
                "account_group = \"build\"",
                "account_group = \"build\"\nconnection = \"first\"",
            ),
            ("connection = \"analysis\"", "connection = \"missing\""),
            ("\"third\", \"second\", \"first\"", ""),
            ("\"third\", \"second\", \"first\"", "\"first\""),
            ("\"third\"", "\"first\""),
            ("\"third\"", "\"unknown\""),
            ("initial = \"second\"", ""),
            ("switch = \"manual\"", ""),
            ("manual", "auto"),
            ("native-first", "native-third"),
        ] {
            assert!(
                Inventory::parse(&text.replacen(from, to, 1)).is_err(),
                "{from} -> {to}"
            );
        }
    }

    #[test]
    fn alternatives_must_preserve_the_owner_provider_and_payer() {
        let text = host();
        for (from, to) in [
            ("team:engineering", "team:other"),
            ("anthropic", "openai"),
            ("billing_scope = \"build\"", "billing_scope = \"personal\""),
        ] {
            let err = Inventory::parse(&text.replacen(from, to, 1)).unwrap_err();
            assert_eq!(err, ProfileError::Boundary);
        }
    }

    #[test]
    fn requires_an_explicit_provider_compatible_model_and_effort() {
        let text = host();
        for (from, to) in [
            ("openai/gpt-6.3-astra", "openai-codex/gpt-6.3-astra"),
            ("openai/gpt-6.3-astra", "anthropic/claude-opus-5-5"),
            ("openai/gpt-6.3-astra", "gpt-6.3-astra"),
            ("openai/gpt-6.3-astra", "@slow"),
            (
                "openai/gpt-6.3-astra",
                "openai/gpt-6.3-astra,anthropic/claude-opus-5-5",
            ),
            ("claude-opus-5-5", "opus"),
            ("claude-opus-5-5", "openai/gpt-6.3-astra"),
            ("claude-opus-5-5", "anthropic/claude-opus-5-5"),
            ("runtime = \"omp\"", "runtime = \"shell\""),
            ("effort = \"high\"", "effort = \"auto\""),
            ("effort = \"high\"", "effort = \"minimal\""),
            ("effort = \"high\"", ""),
            ("provider = \"openai\"", "provider = \"Open AI\""),
            ("provider = \"openai\"", "provider = \"\""),
        ] {
            assert!(
                Inventory::parse(&text.replacen(from, to, 1)).is_err(),
                "{to}"
            );
        }
    }

    #[test]
    fn an_omp_profile_takes_every_effort_omp_takes() {
        let text = host();
        for effort in ["minimal", "max"] {
            let changed = text.replacen(
                "model = \"openai/gpt-6.3-astra\"\neffort = \"high\"",
                &format!("model = \"openai/gpt-6.3-astra\"\neffort = \"{effort}\""),
                1,
            );
            assert_ne!(changed, text);
            assert!(Inventory::parse(&changed).is_ok(), "{effort}");
        }
    }

    #[test]
    fn an_omp_profile_follows_any_provider_omp_names() {
        let text = host();
        for (provider, model) in [
            ("google", "google/gemini-3-pro"),
            ("together", "together/meta-llama/Llama-4"),
            ("anthropic", "anthropic/claude-opus-5-5"),
        ] {
            let changed = text
                .replacen(
                    "provider = \"openai\"",
                    &format!("provider = \"{provider}\""),
                    1,
                )
                .replacen("openai/gpt-6.3-astra", model, 1);
            let inventory = Inventory::parse(&changed).unwrap();
            assert!(
                inventory.profile_names().any(|name| name == "astra"),
                "{model}"
            );
        }
    }

    #[test]
    fn refuses_extra_fields_and_never_quotes_input_in_errors() {
        let text = host();
        let positional =
            r#"connections.extra = ["alice", "anthropic", "native", "work", "hidden"]"#;
        assert_eq!(
            Inventory::parse(&format!("{positional}\n{text}")).unwrap_err(),
            ProfileError::Format
        );
        for replacement in [
            "token = \"sk-ant-hidden\"",
            "fallback = \"sk-ant-hidden\"",
            "auth_source = \"sk-ant-hidden",
            "auth_source = \"sk-ant-hidden\"",
            "auth_source = \"/home/hidden/key\"",
            "auth_source = \"run hidden\"",
            "auth_source = \"native\"\npassword = \"hidden\"",
        ] {
            let err =
                Inventory::parse(&text.replace("auth_source = \"native-first\"", replacement))
                    .unwrap_err();
            assert!(!format!("{err:?} {err}").contains("hidden"));
            assert!(std::error::Error::source(&err).is_none());
        }
        for label in ["build", "builder", "first", "engineering"] {
            let err = Inventory::parse(&text.replace(label, "sk-ant-hidden")).unwrap_err();
            assert!(!format!("{err:?} {err}").contains("hidden"));
        }
    }

    #[test]
    fn credential_prefixes_are_unsafe_before_and_after_slug_generation() {
        for original in [
            "SK-ant-private",
            "sk_private",
            "Ghp_private",
            "GitHub_PAT_private",
            "xOxB-private",
            "glpat-private",
        ] {
            let slug = crate::slugify(original);
            assert!(looks_like_credential(original));
            assert!(looks_like_credential(&slug));
            assert_eq!(check_label(&slug), Err(ProfileError::Label));
        }
        for label in [
            "sketch",
            "task-worker",
            "github-project",
            "github-patch-set",
        ] {
            assert!(!looks_like_credential(label));
        }
    }

    #[test]
    fn legacy_display_recognizes_known_aliases_but_not_arbitrary_command_words() {
        for safe in [
            "opus",
            "claude-3-5-sonnet-20241022",
            "claude-fable-5-2",
            "anthropic/claude-sonnet-5-5",
            "openai/gpt-4o-mini",
            "google/gemini-3-pro",
            "together/meta-llama/Llama-4",
            "openai/sketch-model",
        ] {
            assert!(safe_model_label(safe), "{safe}");
        }
        for unsafe_value in [
            "sk-ant-hidden",
            "openai/sk-hidden",
            "claude-opus-5-5\n",
            "claude-sk-ant-hidden",
            "openai/gpt-5-sk-hidden",
            "google/github_pat_hidden",
            "sk-proj/gpt-5",
            "openai/model:xoxb-hidden",
            "https://example.test",
            "--help",
        ] {
            assert!(!safe_model_label(unsafe_value));
        }
    }
}

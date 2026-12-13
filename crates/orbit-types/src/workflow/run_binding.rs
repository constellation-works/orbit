//! Owner-issued run bindings: a named set of opaque strings the owner's
//! global config declares, an authorized dispatcher binds to one run, and a
//! plugin of the binding's own namespace receives as `context.binding`.
//!
//! Orbit interprets none of the strings. It validates their shape, digests
//! the declaration together with the role definition it names into a
//! revision, and refuses a bound run's call once the binding expired, its
//! revision changed, its definition disappeared or its run ended.

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::fmt;

use crate::identity::sha256_hex;
use crate::plugin::is_valid_namespace;

/// The job input key a routine's or a parent job's input names a binding
/// with. Admission removes it before the run is stored.
pub const RUN_BINDING_INPUT_KEY: &str = "binding";

/// Longest binding id, in bytes.
const MAX_RUN_BINDING_ID_BYTES: usize = 64;

/// Longest opaque binding string (`subject`, `role`, `mandate`), in bytes.
const MAX_RUN_BINDING_VALUE_BYTES: usize = 256;

/// Version of the canonical form the revision digests. Bumping it changes
/// every revision, which refuses every bound run's calls until it is reissued.
const RUN_BINDING_REVISION_SCHEMA: u32 = 1;

/// Who may issue a binding: the operator on this host, a named routine, or
/// a parent run of a named job that dispatches a child.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RunBindingDispatcher {
    /// The operator's own `orbit run job --binding <id>`.
    Operator,
    /// A run a routine of this name fires with `binding` in its job input.
    Routine(String),
    /// A child a parent run of this job dispatches with `binding` in its input.
    Job(String),
}

impl RunBindingDispatcher {
    /// Parse a configured token: `operator`, `routine:<name>` or `job:<name>`.
    pub fn parse(raw: &str) -> Result<Self, String> {
        let token = raw.trim();
        if token == "operator" {
            return Ok(Self::Operator);
        }
        let (kind, name) = token.split_once(':').ok_or_else(|| {
            format!("dispatcher '{raw}' must be 'operator', 'routine:<name>' or 'job:<name>'")
        })?;
        let name = name.trim();
        if name.is_empty() || name.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
            return Err(format!(
                "dispatcher '{raw}' names an empty or malformed {kind}"
            ));
        }
        match kind {
            "routine" => Ok(Self::Routine(name.to_string())),
            "job" => Ok(Self::Job(name.to_string())),
            _ => Err(format!(
                "dispatcher '{raw}' must be 'operator', 'routine:<name>' or 'job:<name>'"
            )),
        }
    }
}

impl fmt::Display for RunBindingDispatcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Operator => f.write_str("operator"),
            Self::Routine(name) => write!(f, "routine:{name}"),
            Self::Job(name) => write!(f, "job:{name}"),
        }
    }
}

/// Refuse a binding id that is not 1–64 ASCII letters, digits, `-`, `_` or
/// `.` starting with a letter or digit.
pub fn validate_run_binding_id(id: &str) -> Result<(), String> {
    let valid = !id.is_empty()
        && id.len() <= MAX_RUN_BINDING_ID_BYTES
        && id.as_bytes()[0].is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'));
    if valid {
        Ok(())
    } else {
        Err(format!(
            "run binding id '{id}' must be 1-{MAX_RUN_BINDING_ID_BYTES} ASCII letters, digits, \
             '-', '_' or '.', starting with a letter or digit"
        ))
    }
}

/// Refuse an opaque binding string that is empty, padded, longer than 256
/// bytes or carries a control character. Orbit reads nothing else into it.
pub fn validate_run_binding_value(field: &str, value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.trim() != value
        || value.len() > MAX_RUN_BINDING_VALUE_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(format!(
            "{field} must be a non-empty string of at most {MAX_RUN_BINDING_VALUE_BYTES} bytes \
             without surrounding whitespace or control characters"
        ));
    }
    Ok(())
}

/// The owner-declared fields of one binding, before its revision is computed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunBindingDeclaration {
    /// The binding's name in `[run_bindings.<id>]`.
    pub id: String,
    /// The workspace id the binding may be issued in.
    pub workspace: String,
    /// The single plugin namespace whose calls receive the binding.
    pub plugin: String,
    /// Opaque subject, such as an office address.
    pub subject: String,
    /// Opaque role id; its definition lives in the plugin's owner config.
    pub role: String,
    /// Opaque mandate.
    pub mandate: String,
    /// How long an issued binding lasts.
    pub ttl_seconds: u64,
    /// Who may issue it.
    pub dispatchers: Vec<RunBindingDispatcher>,
}

/// One resolved `[run_bindings.<id>]` definition and its revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunBindingDefinition {
    declaration: RunBindingDeclaration,
    revision: String,
    snapshot: RoleSnapshot,
}

/// Canonical owner role bytes for the intended plugin only.
#[derive(Clone, PartialEq, Eq)]
pub struct RoleSnapshot {
    /// Compact, recursively sorted JSON.
    pub role_json: String,
    /// SHA-256 of the exact UTF-8 payload.
    pub role_revision: String,
}

impl fmt::Debug for RoleSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RoleSnapshot")
            .field("role_revision", &self.role_revision)
            .finish_non_exhaustive()
    }
}

impl RunBindingDefinition {
    /// Snapshot that contributed to this revision.
    pub fn snapshot(&self) -> &RoleSnapshot {
        &self.snapshot
    }

    /// Validate `declaration` and compute its revision over the canonical
    /// declaration and `role_definition`, the role's owner-side definition.
    pub fn new(
        mut declaration: RunBindingDeclaration,
        role_definition: &Value,
    ) -> Result<Self, String> {
        validate_run_binding_id(&declaration.id)?;
        let id = declaration.id.clone();
        let field = |name: &str| format!("run_bindings.{id}.{name}");
        validate_run_binding_value(&field("workspace"), &declaration.workspace)?;
        if !is_valid_namespace(&declaration.plugin) {
            return Err(format!(
                "{} '{}' is not a plugin namespace",
                field("plugin"),
                declaration.plugin
            ));
        }
        validate_run_binding_value(&field("subject"), &declaration.subject)?;
        validate_run_binding_value(&field("role"), &declaration.role)?;
        validate_run_binding_value(&field("mandate"), &declaration.mandate)?;
        if declaration.ttl_seconds == 0 || ttl_duration(declaration.ttl_seconds).is_none() {
            return Err(format!("{} must be a positive duration", field("ttl")));
        }
        if declaration.dispatchers.is_empty() {
            return Err(format!(
                "{} must name at least one dispatcher",
                field("dispatchers")
            ));
        }
        declaration.dispatchers.sort();
        declaration.dispatchers.dedup();
        let role_json = sorted(role_definition).to_string();
        let role_revision = sha256_hex(role_json.as_bytes());
        let revision = revision_of(&declaration, &role_revision);
        let snapshot = RoleSnapshot {
            role_json,
            role_revision,
        };
        Ok(Self {
            declaration,
            revision,
            snapshot,
        })
    }

    /// The owner-declared fields.
    pub fn declaration(&self) -> &RunBindingDeclaration {
        &self.declaration
    }

    /// `sha256:<hex>` of the canonical declaration and role definition.
    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// Whether `dispatcher` may issue this binding.
    pub fn admits(&self, dispatcher: &RunBindingDispatcher) -> bool {
        self.declaration.dispatchers.contains(dispatcher)
    }

    /// The record a run issued this binding at `issued_at` stores. The actor
    /// is stamped once the run's crew is resolved.
    pub fn issue(&self, issued_at: DateTime<Utc>) -> RunBinding {
        let declaration = &self.declaration;
        let ttl = ttl_duration(declaration.ttl_seconds).unwrap_or(Duration::MAX);
        RunBinding {
            id: declaration.id.clone(),
            revision: self.revision.clone(),
            actor: None,
            workspace: declaration.workspace.clone(),
            plugin: declaration.plugin.clone(),
            subject: declaration.subject.clone(),
            role: declaration.role.clone(),
            mandate: declaration.mandate.clone(),
            issued_at,
            expires_at: issued_at
                .checked_add_signed(ttl)
                .unwrap_or(DateTime::<Utc>::MAX_UTC),
        }
    }
}

/// The crew, model and provider of the run's resolved crew.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunBindingActor {
    /// The resolved crew's name.
    pub crew: String,
    /// The crew's model.
    pub model: String,
    /// The crew's provider.
    pub provider: String,
}

/// The binding a run was issued, as its run record stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunBinding {
    /// The binding's id in the owner config.
    pub id: String,
    /// The revision it was issued at.
    pub revision: String,
    /// The run's resolved crew; `None` until resolved, and for a run that
    /// dispatches no agent.
    #[serde(default)]
    pub actor: Option<RunBindingActor>,
    /// The workspace id it was issued in.
    pub workspace: String,
    /// The plugin namespace whose calls receive it.
    pub plugin: String,
    /// Opaque subject.
    pub subject: String,
    /// Opaque role id.
    pub role: String,
    /// Opaque mandate.
    pub mandate: String,
    /// When it was issued.
    pub issued_at: DateTime<Utc>,
    /// When it stops admitting calls.
    pub expires_at: DateTime<Utc>,
}

/// Whether a stored binding still admits its plugin's calls, and if not, why.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunBindingState {
    /// The binding admits its plugin's calls.
    Active,
    /// `expires_at` has passed.
    Expired,
    /// The definition or its role definition changed since issue.
    RevisionChanged,
    /// The definition, or the role definition it names, is no longer declared.
    Missing,
    /// The run has ended.
    RunEnded,
}

impl RunBindingState {
    /// The stable name `orbit run show` reports.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Expired => "expired",
            Self::RevisionChanged => "revision_changed",
            Self::Missing => "missing",
            Self::RunEnded => "run_ended",
        }
    }
}

impl fmt::Display for RunBindingState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl RunBinding {
    /// Evaluate this record against `current`, the owner definition of the
    /// same id now (`None` once it is no longer declared or its role
    /// definition is gone), whether the run is still live, and `now`.
    ///
    /// A changed workspace or plugin changes the revision, so a definition
    /// moved to another workspace or plugin reads as `revision_changed`.
    pub fn state(
        &self,
        current: Option<&RunBindingDefinition>,
        run_live: bool,
        now: DateTime<Utc>,
    ) -> RunBindingState {
        if !run_live {
            return RunBindingState::RunEnded;
        }
        let Some(current) = current else {
            return RunBindingState::Missing;
        };
        if current.declaration.id != self.id || current.revision != self.revision {
            return RunBindingState::RevisionChanged;
        }
        if now >= self.expires_at {
            return RunBindingState::Expired;
        }
        RunBindingState::Active
    }

    /// The id and revision a plugin call's audit row records.
    pub fn audit(&self) -> PluginCallBinding {
        PluginCallBinding {
            id: self.id.clone(),
            revision: self.revision.clone(),
        }
    }
}

/// The binding id and revision a plugin call's audit row records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginCallBinding {
    /// The binding's id.
    pub id: String,
    /// The revision the run was issued.
    pub revision: String,
}

/// `seconds` as a duration, when chrono can represent it.
fn ttl_duration(seconds: u64) -> Option<Duration> {
    i64::try_from(seconds).ok().and_then(Duration::try_seconds)
}

/// `sha256:<hex>` over the canonical JSON of the declaration and role
/// definition: keys sorted at every depth, dispatchers sorted.
fn revision_of(declaration: &RunBindingDeclaration, role_revision: &str) -> String {
    let canonical = json!({
        "schema": RUN_BINDING_REVISION_SCHEMA,
        "id": declaration.id,
        "workspace": declaration.workspace,
        "plugin": declaration.plugin,
        "subject": declaration.subject,
        "role": declaration.role,
        "mandate": declaration.mandate,
        "ttl_seconds": declaration.ttl_seconds,
        "dispatchers": declaration
            .dispatchers
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>(),
        "role_revision": role_revision,
    });
    format!("sha256:{}", sha256_hex(sorted(&canonical).to_string()))
}

/// `value` with every object's keys in sorted order, so the digest does not
/// depend on how the TOML was written or on map insertion order.
fn sorted(value: &Value) -> Value {
    match value {
        Value::Object(fields) => {
            let mut keys: Vec<&String> = fields.keys().collect();
            keys.sort();
            let mut ordered = Map::with_capacity(fields.len());
            for key in keys {
                ordered.insert(key.clone(), sorted(&fields[key]));
            }
            Value::Object(ordered)
        }
        Value::Array(items) => Value::Array(items.iter().map(sorted).collect()),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_bytes_and_digests_match_shared_vectors() {
        let role = definition(
            json!({"limits":{"notes":3,"archive":false},"capabilities":["read","append"]}),
        );
        assert_eq!(
            role.snapshot().role_json.as_bytes(),
            include_bytes!("../../../../docs/design/plugins/fixtures/role.json")
        );
        assert_eq!(
            role.snapshot().role_revision,
            "520b0ee7767811bf81fa87cae9405d2918f1206a5a1cacf695a90817f7f7f861"
        );
        let bytes = include_bytes!("../../../../docs/design/plugins/fixtures/advisory.json");
        let advisory = definition(serde_json::from_slice(bytes).unwrap());
        assert_eq!(advisory.snapshot().role_json.as_bytes(), bytes);
        assert_eq!(
            advisory.snapshot().role_revision,
            "ab0ef915eb8e0268fd7e69ed2a8d2de38553cc4851a481dac06b5cf479586110"
        );
        let mut reordered: Value = serde_json::from_slice(bytes).unwrap();
        reordered["grants"].as_array_mut().unwrap().reverse();
        assert_ne!(definition(reordered).snapshot(), advisory.snapshot());
    }

    fn declaration() -> RunBindingDeclaration {
        RunBindingDeclaration {
            id: "governor".into(),
            workspace: "ws_orbit".into(),
            plugin: "policy".into(),
            subject: "ws_orbit/governor".into(),
            role: "governor".into(),
            mandate: "steward".into(),
            ttl_seconds: 3600,
            dispatchers: vec![
                RunBindingDispatcher::Routine("policy-cycle".into()),
                RunBindingDispatcher::Operator,
            ],
        }
    }

    fn definition(role: Value) -> RunBindingDefinition {
        RunBindingDefinition::new(declaration(), &role).unwrap()
    }

    #[test]
    fn revision_ignores_key_and_dispatcher_order_but_not_role_content() {
        let first = definition(json!({"may": ["vote"], "seats": 1}));
        let mut reordered = declaration();
        reordered.dispatchers.reverse();
        let second =
            RunBindingDefinition::new(reordered, &json!({"seats": 1, "may": ["vote"]})).unwrap();
        assert_eq!(first.revision(), second.revision());
        assert!(first.revision().starts_with("sha256:"));
        let changed = definition(json!({"may": ["vote", "veto"], "seats": 1}));
        assert_ne!(first.revision(), changed.revision());
        let mut mandate = declaration();
        mandate.mandate = "caretaker".into();
        assert_ne!(
            first.revision(),
            RunBindingDefinition::new(mandate, &json!({"may": ["vote"], "seats": 1}))
                .unwrap()
                .revision()
        );
    }

    #[test]
    fn state_refuses_expired_changed_missing_and_ended() {
        let issued_at = DateTime::from_timestamp(1_800_000_000, 0).unwrap();
        let current = definition(json!({"seats": 1}));
        let binding = current.issue(issued_at);
        assert_eq!(binding.expires_at - binding.issued_at, Duration::hours(1));
        let before = issued_at + Duration::minutes(59);
        assert_eq!(
            binding.state(Some(&current), true, before),
            RunBindingState::Active
        );
        assert_eq!(
            binding.state(Some(&current), true, binding.expires_at),
            RunBindingState::Expired
        );
        let changed = definition(json!({"seats": 2}));
        assert_eq!(
            binding.state(Some(&changed), true, before),
            RunBindingState::RevisionChanged
        );
        assert_eq!(binding.state(None, true, before), RunBindingState::Missing);
        assert_eq!(
            binding.state(Some(&current), false, before),
            RunBindingState::RunEnded
        );
    }

    #[test]
    fn declarations_and_dispatchers_are_validated() {
        let mut bad = declaration();
        bad.subject = " padded".into();
        assert!(RunBindingDefinition::new(bad, &Value::Null).is_err());
        let mut bad = declaration();
        bad.plugin = "Not_A_Namespace".into();
        assert!(RunBindingDefinition::new(bad, &Value::Null).is_err());
        let mut bad = declaration();
        bad.dispatchers.clear();
        assert!(RunBindingDefinition::new(bad, &Value::Null).is_err());
        let mut bad = declaration();
        bad.ttl_seconds = 0;
        assert!(RunBindingDefinition::new(bad, &Value::Null).is_err());
        assert!(validate_run_binding_id("governor.v2").is_ok());
        assert!(validate_run_binding_id("-lead").is_err());
        assert_eq!(
            RunBindingDispatcher::parse("routine:policy-cycle").unwrap(),
            RunBindingDispatcher::Routine("policy-cycle".into())
        );
        assert_eq!(
            RunBindingDispatcher::parse("operator").unwrap(),
            RunBindingDispatcher::Operator
        );
        assert!(RunBindingDispatcher::parse("agent").is_err());
        assert!(RunBindingDispatcher::parse("job:").is_err());
    }
}

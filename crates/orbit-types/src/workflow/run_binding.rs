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
    /// Optional hard ceiling. An explicit empty list permits nothing.
    pub tools: Option<Vec<String>>,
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

/// One resolved `[run_bindings.<id>]` definition and its revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunBindingDefinition {
    declaration: RunBindingDeclaration,
    revision: String,
    snapshot: RoleSnapshot,
}

impl RunBindingDefinition {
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
        if let Some(tools) = &mut declaration.tools {
            for tool in tools.iter() {
                let plugin_tool = tool.split_once('.').is_some_and(|(namespace, verb)| {
                    namespace == declaration.plugin && crate::plugin::is_valid_verb(verb)
                });
                let orbit_tool = tool.starts_with("orbit.")
                    && !tool.contains('*')
                    && !tool.chars().any(char::is_whitespace)
                    && !tool.ends_with('.')
                    && crate::tool::tool_family(tool).is_none()
                    && !crate::tool::is_tool_family_operation(tool)
                    && (!tool.contains(':') || crate::tool::tool_family_action(tool).is_some());
                if !plugin_tool && !orbit_tool {
                    return Err(format!(
                        "{} must list exact tools or family actions",
                        field("tools")
                    ));
                }
            }
            tools.sort();
            tools.dedup();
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

    /// Snapshot that contributed to this revision.
    pub fn snapshot(&self) -> &RoleSnapshot {
        &self.snapshot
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
            tools: declaration.tools.clone(),
            checkout_none: false,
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

/// The binding a run was issued, as its run record stores it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunBinding {
    /// The tool ceiling captured at issuance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<String>>,
    /// The submitted job requires an isolated scratch directory.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub checkout_none: bool,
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

/// Current verdict returned by a bound plugin's pre-commit recheck callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunBindingRecheckVerdict {
    /// The original bound invocation remains authorized on its issuing owner.
    Allow,
    /// The original bound invocation must not commit its staged external effect.
    Refuse,
}

impl RunBindingRecheckVerdict {
    /// Stable wire spelling of this verdict.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Refuse => "refuse",
        }
    }
}

impl fmt::Display for RunBindingRecheckVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Typed reason paired with a [`RunBindingRecheckVerdict`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunBindingRecheckReason {
    /// All bound attributes remain current and live on the issuing owner.
    Current,
    /// The invocation, actor, workspace, plugin, binding, role or manifest
    /// changed since tool entry.
    Changed,
    /// The binding's `expires_at` has passed.
    Expired,
    /// The binding, role, plugin grant, enablement or operation permission was
    /// revoked, or the host is not the issuing owner.
    Revoked,
    /// This invocation's single-use pre-commit recheck was already consumed or
    /// a prior invocation was replayed.
    Replayed,
    /// The run or invocation has ended.
    Ended,
    /// The issuing owner, its stores/config or the authenticated host route
    /// could not be reached.
    Unreachable,
}

impl RunBindingRecheckReason {
    /// Stable wire spelling of this reason.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Changed => "changed",
            Self::Expired => "expired",
            Self::Revoked => "revoked",
            Self::Replayed => "replayed",
            Self::Ended => "ended",
            Self::Unreachable => "unreachable",
        }
    }
}

impl fmt::Display for RunBindingRecheckReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Narrow wire payload returned by a bound plugin's pre-commit recheck:
/// only the current verdict and typed reason, nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunBindingRecheckDecision {
    /// Whether the staged external commit may proceed (`allow` or `refuse`).
    pub verdict: RunBindingRecheckVerdict,
    /// Typed reason for [`Self::verdict`].
    pub reason: RunBindingRecheckReason,
}

impl RunBindingRecheckDecision {
    /// Construct the single allowing decision (`allow` / `current`).
    pub fn allow() -> Self {
        Self {
            verdict: RunBindingRecheckVerdict::Allow,
            reason: RunBindingRecheckReason::Current,
        }
    }

    /// Construct a refusal carrying `reason`.
    pub fn refuse(reason: RunBindingRecheckReason) -> Self {
        Self {
            verdict: RunBindingRecheckVerdict::Refuse,
            reason,
        }
    }

    /// Whether this decision permits the staged external commit to proceed.
    pub fn is_allowed(&self) -> bool {
        self.verdict == RunBindingRecheckVerdict::Allow
            && self.reason == RunBindingRecheckReason::Current
    }
}

/// Host-attested binding captured at tool entry for one bound plugin invocation.
///
/// The host binds the plugin's pre-commit recheck callback to this exact record
/// rather than accepting any caller-supplied run, binding or operation IDs.
#[derive(Clone, PartialEq, Eq)]
pub struct BoundRunInvocation {
    /// Fresh host-minted unique token identifying this single tool invocation.
    pub invocation_id: String,
    /// Host-attested job run id.
    pub run_id: String,
    /// Intended plugin namespace.
    pub plugin: String,
    /// Manifest digest of the plugin loaded at tool entry.
    pub plugin_manifest_digest: String,
    /// Exact tool operation originally invoked (`<ns>.<verb>` or `orbit.<ns>.<verb>`).
    pub operation: String,
    /// Issuing owner's logical workspace id at tool entry.
    pub workspace: String,
    /// Issued run binding record (including actor, revision, role, tools, expiry).
    pub binding: RunBinding,
    /// Canonical role snapshot digest captured at tool entry.
    pub role_revision: String,
}

impl fmt::Debug for BoundRunInvocation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoundRunInvocation")
            .field("run_id", &self.run_id)
            .field("plugin", &self.plugin)
            .field("operation", &self.operation)
            .field("workspace", &self.workspace)
            .field("binding_id", &self.binding.id)
            .field("role_revision", &self.role_revision)
            .finish_non_exhaustive()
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
    let mut canonical = canonical;
    if let Some(tools) = &declaration.tools {
        canonical["tools"] = json!(tools);
    }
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

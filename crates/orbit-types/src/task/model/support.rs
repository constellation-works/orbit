use super::*;
use crate::workflow::{ConventionTemplate, DEFAULT_BRANCH_PREFIX};

/// Largest task artifact payload Orbit will carry inline through a tool call.
///
/// One limit governs both directions: `orbit.task.artifact.put` refuses to
/// read a larger source, and `orbit.task.artifact.get` refuses to return a
/// larger stored payload. The dashboard's streaming download route has no such
/// bound, so an oversize artifact is still reachable — just not inline.
pub const MAX_TASK_ARTIFACT_CONTENT_BYTES: u64 = 1_048_576;

pub const GITHUB_PR_EXTERNAL_REF_SYSTEM: &str = "github-pr";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskComment {
    pub actor: Option<Box<crate::identity::RecordActor>>,
    pub at: DateTime<Utc>,
    pub by: String,
    pub message: String,
    /// Idempotency key of the task mutation that wrote this comment; read it
    /// through [`TaskComment::receipt`].
    pub operation_id: Option<String>,
}

impl serde::Serialize for TaskComment {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        let mut actor = self.actor.clone();
        let (surface, caller) = self.actor.as_deref().map_or((None, None), |actor| {
            (actor.write_surface, actor.write_caller.as_deref())
        });
        if let Some(actor) = actor.as_deref_mut() {
            actor.write_surface = None;
            actor.write_caller = None;
        }

        let field_count = 3
            + usize::from(actor.is_some())
            + usize::from(self.operation_id.is_some())
            + usize::from(surface.is_some())
            + usize::from(caller.is_some());
        let mut state = serializer.serialize_struct("TaskComment", field_count)?;
        if let Some(actor) = actor {
            serde::ser::SerializeStruct::serialize_field(&mut state, "actor", &actor)?;
        }
        serde::ser::SerializeStruct::serialize_field(&mut state, "at", &self.at)?;
        serde::ser::SerializeStruct::serialize_field(&mut state, "by", &self.by)?;
        serde::ser::SerializeStruct::serialize_field(&mut state, "message", &self.message)?;
        if let Some(operation_id) = &self.operation_id {
            serde::ser::SerializeStruct::serialize_field(&mut state, "operation_id", operation_id)?;
        }
        if let Some(surface) = surface {
            serde::ser::SerializeStruct::serialize_field(&mut state, "surface", &surface)?;
        }
        if let Some(caller) = caller {
            serde::ser::SerializeStruct::serialize_field(&mut state, "caller", caller)?;
        }
        serde::ser::SerializeStruct::end(state)
    }
}

impl<'de> serde::Deserialize<'de> for TaskComment {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct TaskCommentWire {
            actor: Option<Box<crate::identity::RecordActor>>,
            at: DateTime<Utc>,
            by: String,
            message: String,
            operation_id: Option<String>,
            #[serde(default)]
            surface: Option<TaskWriteSurface>,
            #[serde(default)]
            caller: Option<String>,
        }

        let mut wire = <TaskCommentWire as serde::Deserialize>::deserialize(deserializer)?;
        if let Some(actor) = wire.actor.as_deref_mut() {
            actor.write_surface = wire.surface.or(actor.write_surface);
            actor.write_caller = wire.caller.or_else(|| actor.write_caller.clone());
        }
        Ok(Self {
            actor: wire.actor,
            at: wire.at,
            by: wire.by,
            message: wire.message,
            operation_id: wire.operation_id,
        })
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum TaskWriteSurface {
    Cli,
    Mcp,
    Web,
}

impl TaskWriteSurface {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Cli => "cli",
            Self::Mcp => "mcp",
            Self::Web => "web",
        }
    }
}

impl Display for TaskWriteSurface {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TaskWriteSurface {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw.trim() {
            "cli" => Ok(Self::Cli),
            "mcp" => Ok(Self::Mcp),
            "web" => Ok(Self::Web),
            other => Err(format!(
                "invalid task write surface `{other}` (expected cli, mcp or web)"
            )),
        }
    }
}

/// Write attribution resolved at the calling boundary. History carries the
/// structured actor alongside the existing surface and caller fields.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskWriteProvenance {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Box<crate::identity::RecordActor>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<TaskWriteSurface>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<String>,
}

impl TaskWriteProvenance {
    pub fn new(surface: Option<TaskWriteSurface>, caller: Option<String>) -> Self {
        Self {
            actor: None,
            surface,
            caller: caller
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToOwned::to_owned),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskHistoryEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Box<crate::identity::RecordActor>>,
    pub at: DateTime<Utc>,
    pub by: String,
    pub event: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_status: Option<TaskStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_status: Option<TaskStatus>,
    /// Idempotency key of the task mutation that wrote this event; read it
    /// through [`TaskHistoryEntry::receipt`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    /// The decision this event records, for the automation that acts on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<TaskDecision>,
    /// Surface through which the write arrived (`cli`, `mcp`, `web`), recorded
    /// for a person's event and for one under a bare fallback label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<TaskWriteSurface>,
    /// Session or client caller identifier when the write surface has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<String>,
}

impl TaskHistoryEntry {
    pub fn new(at: DateTime<Utc>, by: impl Into<String>, event: impl Into<String>) -> Self {
        Self {
            actor: None,
            at,
            by: by.into(),
            event: event.into(),
            note: None,
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
        }
    }

    #[must_use]
    pub fn with_note(mut self, note: Option<String>) -> Self {
        self.note = note;
        self
    }

    #[must_use]
    pub fn with_status_change(
        mut self,
        from_status: Option<TaskStatus>,
        to_status: Option<TaskStatus>,
    ) -> Self {
        self.from_status = from_status;
        self.to_status = to_status;
        self
    }

    #[must_use]
    pub fn with_operation_id(mut self, operation_id: Option<String>) -> Self {
        self.operation_id = operation_id;
        self
    }

    #[must_use]
    pub fn with_decision(mut self, decision: Option<TaskDecision>) -> Self {
        self.decision = decision;
        self
    }

    #[must_use]
    pub fn with_provenance(
        mut self,
        surface: Option<TaskWriteSurface>,
        caller: Option<String>,
    ) -> Self {
        self.surface = surface;
        self.caller = caller
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TaskArtifact {
    pub path: String,
    #[serde(default)]
    pub content: Vec<u8>,
    #[serde(default = "default_task_artifact_media_type")]
    pub media_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
}

impl TaskArtifact {
    pub fn from_text(path: impl Into<String>, content: impl Into<String>) -> Self {
        Self::from_bytes(path, content.into().into_bytes())
    }

    pub fn from_bytes(path: impl Into<String>, content: impl Into<Vec<u8>>) -> Self {
        let path = path.into();
        let media_type = media_type_for_artifact_path(&path).to_string();
        Self {
            path,
            content: content.into(),
            media_type,
            created_by: None,
        }
    }

    /// Refuse oversized inline evidence rather than returning partial bytes.
    pub fn validate_inline_size(&self, task_id: &str) -> Result<(), TaskError> {
        let size = self.content.len();
        if size as u64 > MAX_TASK_ARTIFACT_CONTENT_BYTES {
            return Err(TaskError::Invalid(format!(
                "artifact '{}' on task '{task_id}' is {size} bytes, over the \
                 {MAX_TASK_ARTIFACT_CONTENT_BYTES} byte inline read limit; download it from \
                 /api/tasks/{task_id}/artifacts/{} instead",
                self.path, self.path
            )));
        }
        Ok(())
    }

    pub fn text_content(&self) -> Option<&str> {
        std::str::from_utf8(&self.content).ok()
    }
}

/// How a stored artifact may be handed to a viewer.
///
/// This is a *rendering* decision, not an access decision: every artifact
/// remains downloadable byte-for-byte. `Opaque` only means "do not let a
/// renderer interpret these bytes", which is what keeps active content such as
/// SVG and HTML from executing in the dashboard or in an MCP client.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactPresentation {
    /// UTF-8 text safe to show inline.
    Text,
    /// Raster image safe to show inline; carries no active content.
    Image,
    /// Anything else — offered as a download, never interpreted.
    Opaque,
}

impl ArtifactPresentation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Image => "image",
            Self::Opaque => "opaque",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResolvedTaskDependency {
    pub id: OrbitId,
    pub status: String,
}

impl ResolvedTaskDependency {
    pub fn label(&self) -> String {
        format!("{} [{}]", self.id, self.status)
    }
}

/// Read projection of a typed relation. Persisted relations remain only the
/// relation type and target; verification is derived from the local status
/// projection so a foreign target can become locally verifiable later.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct ResolvedTaskRelation {
    /// Canonical typed edge kind.
    #[serde(rename = "type")]
    pub relation_type: TaskRelationType,
    /// Referenced task or artifact ID.
    pub target: OrbitId,
    /// Nature and escape of a classified `regression_from` link.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regression: Option<RegressionClassification>,
    /// Local verification limitation, present only for a foreign task prefix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<String>,
}

/// Why a `blocked_by` edge can never close on its own.
///
/// Distinct from "unmet": an unmet dependency may simply be unfinished, and
/// waiting is the correct response. A dead end will still be unmet after any
/// amount of waiting.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DependencyDeadEnd {
    /// The dependency ID resolves to no task in this workspace.
    Missing,
    /// Soft-deleted without having completed. Restorable via
    /// `orbit task restore`, not by waiting. A task archived after it reached
    /// `done` satisfies the edge instead (see
    /// `archived_task_completed_before_archive`).
    Archived,
    /// Declined. Re-openable to backlog/in-progress, not by waiting.
    Rejected,
}

impl DependencyDeadEnd {
    /// Operator-facing explanation of why the edge is a dead end, phrased so
    /// the remedy is obvious from the failure message alone.
    pub fn explanation(self) -> &'static str {
        match self {
            DependencyDeadEnd::Missing => {
                "no such task in this workspace (dangling dependency; drop the blocked_by edge or restore the task)"
            }
            DependencyDeadEnd::Archived => {
                "archived (soft-deleted; restore it or drop the blocked_by edge)"
            }
            DependencyDeadEnd::Rejected => {
                "rejected (re-open it to backlog or drop the blocked_by edge)"
            }
        }
    }
}

/// A dependency edge that dispatch must refuse rather than wait on.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct UnsatisfiableTaskDependency {
    /// The task that declares the edge.
    pub task_id: OrbitId,
    /// The `blocked_by` target that can never satisfy it.
    pub dependency_id: OrbitId,
    /// The dependency's current status, or `missing` when it does not resolve.
    pub status: String,
    pub reason: DependencyDeadEnd,
}

impl UnsatisfiableTaskDependency {
    pub fn label(&self) -> String {
        format!(
            "{} blocked_by {} [{}]: {}",
            self.task_id,
            self.dependency_id,
            self.status,
            self.reason.explanation()
        )
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ExternalRef {
    pub system: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl ExternalRef {
    pub fn try_new(system: String, id: String, url: Option<String>) -> Result<Self, TaskError> {
        let system = Self::validate_system(&system)?;

        let id = id.trim();
        if id.is_empty() {
            return Err(TaskError::Invalid(
                "external ref id must not be empty".to_string(),
            ));
        }

        let url = url
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .map(|value| {
                Url::parse(&value).map_err(|error| {
                    TaskError::Invalid(format!(
                        "external ref url '{value}' must be a valid URL: {error}"
                    ))
                })?;
                Ok::<String, TaskError>(value)
            })
            .transpose()?;

        Ok(Self {
            system,
            id: id.to_string(),
            url,
        })
    }

    pub fn is_valid_system(system: &str) -> bool {
        // ^[a-z][a-z0-9-]*$
        let mut chars = system.trim().chars();
        chars.next().is_some_and(|first| first.is_ascii_lowercase())
            && chars.all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
    }

    pub fn validate_system(system: &str) -> Result<String, TaskError> {
        let system = system.trim();
        if !Self::is_valid_system(system) {
            return Err(TaskError::Invalid(format!(
                "external ref system '{system}' must match ^[a-z][a-z0-9-]*$"
            )));
        }
        Ok(system.to_string())
    }

    pub fn parse_key(raw: &str) -> Result<Self, TaskError> {
        let (system, id) = raw.split_once(':').ok_or_else(|| {
            TaskError::Invalid(
                "external ref must use <system>:<id> form, for example jira:ENG-1234".to_string(),
            )
        })?;
        Self::try_new(system.to_string(), id.to_string(), None)
    }

    pub fn github_pr(id: impl Into<String>) -> Result<Self, TaskError> {
        Self::try_new(GITHUB_PR_EXTERNAL_REF_SYSTEM.to_string(), id.into(), None)
    }

    /// A `github-pr` ref carrying the pull request's page when the provider
    /// reported one. Only an https URL is kept: anything else would be dropped
    /// by the dashboard anyway, and an unusable URL must not fail the delivery
    /// step that records the number.
    pub fn github_pr_with_url(id: impl Into<String>, url: Option<&str>) -> Result<Self, TaskError> {
        let mut external_ref = Self::github_pr(id)?;
        external_ref.url = url
            .map(str::trim)
            .filter(|value| Url::parse(value).is_ok_and(|parsed| parsed.scheme() == "https"))
            .map(ToOwned::to_owned);
        Ok(external_ref)
    }

    pub fn has_key(&self, system: &str, id: &str) -> bool {
        self.system == system && self.id == id
    }
}

// An external reference names its target by key (`system` + `id`); the `url`
// is display metadata a later writer may complete. Key-only and
// with-URL forms of the same pull request compare equal so a handoff that
// records its link still satisfies a key-only membership check.
impl PartialEq for ExternalRef {
    fn eq(&self, other: &Self) -> bool {
        self.system == other.system && self.id == other.id
    }
}

impl Eq for ExternalRef {}

impl<'de> Deserialize<'de> for ExternalRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct RawExternalRef {
            system: String,
            id: String,
            #[serde(default)]
            url: Option<String>,
        }

        let raw = RawExternalRef::deserialize(deserializer)?;
        ExternalRef::try_new(raw.system, raw.id, raw.url).map_err(serde::de::Error::custom)
    }
}

/// Whether `actor` names a human/operator writer rather than Orbit automation
/// (including shared non-human aliases such as `admin`, `system`, and `hook`,
/// agent families, model prefixes, and model shorthands such as `haiku`), an
/// unattributed caller (`unidentified`, `unknown`, `unverified`, `anonymous`,
/// `agent`, `program`, bare `program:`, or bare `human:`), a bare fallback
/// (`workflow`), a precedent/model decision actor, or a reserved `application`
/// label. Matching trims surrounding whitespace and folds ASCII case. The
/// `application` label belongs to the removed application-consent feature; the
/// exclusion stays so no caller can claim human attribution under it.
pub fn is_human_attributed_task_actor(actor: &str) -> bool {
    let actor = actor.trim();
    let lowered = actor.to_ascii_lowercase();
    !actor.is_empty()
        && !is_bare_fallback_actor(actor)
        && !crate::identity::is_automation_actor(actor)
        && !crate::identity::is_unattributed_actor(actor)
        && lowered != crate::task::PRECEDENT_ACTOR
        && lowered != "application"
        && !lowered.starts_with("application:")
}

/// Whether `actor` is one of the bare labels that name nobody: the `agent` and
/// `workflow` fallbacks a non-person caller is written under, and `human:` with
/// nothing after it. Surrounding whitespace and ASCII case are ignored.
pub fn is_bare_fallback_actor(actor: &str) -> bool {
    let trimmed = actor.trim();
    trimmed.eq_ignore_ascii_case("agent")
        || trimmed.eq_ignore_ascii_case("workflow")
        || trimmed.eq_ignore_ascii_case("human:")
}

fn default_task_artifact_media_type() -> String {
    "application/octet-stream".to_string()
}

pub fn media_type_for_artifact_path(path: &str) -> &'static str {
    match Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("md" | "markdown") => "text/markdown",
        Some("txt" | "log") => "text/plain",
        Some("json") => "application/json",
        Some("yaml" | "yml") => "application/yaml",
        Some("toml") => "application/toml",
        Some("html" | "htm") => "text/html",
        Some("csv") => "text/csv",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    }
}

/// Strip media-type parameters and case so `image/PNG; charset=x` and
/// `image/png` compare equal. Returns `None` for a blank media type.
pub fn normalized_artifact_media_type(media_type: &str) -> Option<String> {
    let base = media_type
        .split_once(';')
        .map_or(media_type, |(base, _params)| base)
        .trim();
    if base.is_empty() {
        return None;
    }
    Some(base.to_ascii_lowercase())
}

/// The canonical media type the HTTP artifact route will serve *inline*, or
/// `None` for a type the browser must be told to download.
///
/// This answers one narrow question: may a browser render these bytes from an
/// artifact URL? The allowlist is therefore deliberately closed —
/// `image/svg+xml` and `text/html` are an image and text respectively but are
/// also script hosts, so they are absent and fall through to the download path.
///
/// It is *not* the question [`artifact_presentation`] answers. Handing a
/// caller `text/markdown` as a UTF-8 string renders nothing and is safe even
/// though serving it inline from a URL is not.
pub fn inline_safe_artifact_media_type(media_type: &str) -> Option<&'static str> {
    match normalized_artifact_media_type(media_type).as_deref() {
        Some("application/json") => Some("application/json"),
        Some("application/toml") => Some("application/toml"),
        Some("application/yaml") => Some("application/yaml"),
        Some("image/gif") => Some("image/gif"),
        Some("image/jpeg") => Some("image/jpeg"),
        Some("image/png") => Some("image/png"),
        Some("image/webp") => Some("image/webp"),
        Some("text/csv") => Some("text/csv"),
        Some("text/plain") => Some("text/plain"),
        _ => None,
    }
}

/// Whether this media type names a raster image Orbit will render inline.
pub fn is_inline_image_media_type(media_type: &str) -> bool {
    inline_safe_artifact_media_type(media_type)
        .is_some_and(|media_type| media_type.starts_with("image/"))
}

/// Whether `content` actually begins with the signature of its declared image
/// media type.
///
/// A stored artifact's media type is derived from its file extension, so a
/// caller can attach arbitrary bytes as `diagram.png`. Checking the signature
/// before presenting an image keeps a mislabeled — possibly active — payload
/// from reaching a renderer that would trust the declared type. Bytes that do
/// not match are still retrievable; they are just classified [`Opaque`].
///
/// [`Opaque`]: ArtifactPresentation::Opaque
pub fn image_bytes_match_media_type(media_type: &str, content: &[u8]) -> bool {
    match normalized_artifact_media_type(media_type).as_deref() {
        Some("image/png") => content.starts_with(b"\x89PNG\r\n\x1a\n"),
        Some("image/jpeg") => content.starts_with(&[0xFF, 0xD8, 0xFF]),
        Some("image/gif") => content.starts_with(b"GIF87a") || content.starts_with(b"GIF89a"),
        // RIFF container with a `WEBP` form type at offset 8.
        Some("image/webp") => {
            content.len() >= 12 && content.starts_with(b"RIFF") && &content[8..12] == b"WEBP"
        }
        _ => false,
    }
}

/// Whether this media type names content a caller can be handed as a UTF-8
/// string rather than as opaque bytes.
///
/// Broader than the inline-HTTP allowlist, because returning text in a string
/// field is not rendering it — `text/markdown` is the most common artifact
/// there is, and base64-encoding it would help nobody. Active content is still
/// excluded: anything ending in `+xml` (which covers `image/svg+xml`) and
/// `text/html` stay opaque, so no surface downstream can mistake a script host
/// for prose it may safely display.
pub fn is_textual_artifact_media_type(media_type: &str) -> bool {
    let Some(base) = normalized_artifact_media_type(media_type) else {
        return false;
    };
    if base == "text/html" || base.ends_with("+xml") {
        return false;
    }
    base.starts_with("text/")
        || matches!(
            base.as_str(),
            "application/json" | "application/toml" | "application/yaml" | "application/x-yaml"
        )
        || base.ends_with("+json")
        || base.ends_with("+yaml")
}

/// Classify one stored artifact for retrieval and display.
///
/// Both non-opaque outcomes are byte-checked rather than assumed: a declared
/// image must carry a matching signature, and declared text must hold valid
/// UTF-8. Anything that fails its own claim falls back to [`Opaque`], so a
/// caller never receives lossily-decoded content or a mislabeled payload
/// dressed up as something a renderer may trust. `Opaque` still carries the
/// complete bytes — it withholds interpretation, not access.
///
/// [`Opaque`]: ArtifactPresentation::Opaque
pub fn artifact_presentation(media_type: &str, content: &[u8]) -> ArtifactPresentation {
    if is_inline_image_media_type(media_type) {
        return if image_bytes_match_media_type(media_type, content) {
            ArtifactPresentation::Image
        } else {
            ArtifactPresentation::Opaque
        };
    }
    if is_textual_artifact_media_type(media_type) && std::str::from_utf8(content).is_ok() {
        return ArtifactPresentation::Text;
    }
    ArtifactPresentation::Opaque
}

/// Whether a pull request is shaped like one Orbit published for `task_id`:
/// its head branch is one `branch_template` names for the task under the
/// default `orbit` prefix (`orbit/<TASK-ID>-…` by default), and its body
/// names the task as a whole token, so `ORB-1` never matches `ORB-10`'s pull
/// requests. Who authored it is the caller's to check.
pub fn names_task_delivery_pull_request(
    branch_template: &ConventionTemplate,
    head_branch: &str,
    body: &str,
    task_id: &str,
) -> bool {
    if !branch_template.branch_names_task(head_branch, DEFAULT_BRANCH_PREFIX, task_id) {
        return false;
    }
    let is_id_char = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    body.match_indices(task_id).any(|(start, _)| {
        let before = body[..start].chars().next_back();
        let after = body[start + task_id.len()..].chars().next();
        !before.is_some_and(is_id_char) && !after.is_some_and(is_id_char)
    })
}

/// Add `external_ref` unless a ref with its key is already recorded. A
/// recorded ref without a URL takes the new one's, so a later writer that
/// knows the link completes an earlier key-only ref.
pub fn push_external_ref_if_missing(refs: &mut Vec<ExternalRef>, external_ref: ExternalRef) {
    match refs
        .iter_mut()
        .find(|candidate| candidate.has_key(&external_ref.system, &external_ref.id))
    {
        Some(existing) => {
            if existing.url.is_none() {
                existing.url = external_ref.url;
            }
        }
        None => refs.push(external_ref),
    }
}

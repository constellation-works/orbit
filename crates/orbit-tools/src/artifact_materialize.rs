//! Local task-artifact materialization shared by the spoke connector and the
//! `orbit.task.artifact.put` builtin.
//!
//! Reads a caller-local file into the bounded, path-free payload a spoke
//! connector sends to its hub.

use orbit_common::OrbitError;
use orbit_common::fs::physical::resolve_symlinks;
use orbit_common::governance::operation::OperationVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_common::protocol::tool_input::{TOOL_INPUT_IDENTITY_KEYS, reject_unknown_tool_fields};
use orbit_common::tracing;
use orbit_types::policy::FsOperation;
use orbit_types::task::{MAX_TASK_ARTIFACT_CONTENT_BYTES, TaskArtifact, canonical_artifact_path};
use orbit_types::workflow::{REVIEW_REPORT_ARTIFACT, ReviewReport};
use serde_json::{Map, Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::ToolContext;

/// How to supply an artifact's bytes, for a put that omits `source_path`.
pub(crate) const SOURCE_PATH_REMEDY: &str = "`path` is the artifact name, and `source_path` is the local file to attach under `.orbit/tmp/` (`$ORBIT_SCRATCH_DIR`)";

/// A source file `confine_source_path` resolved and admitted: `path` is the
/// resolved path, which lies under `root`, the canonical workspace root.
struct ConfinedSource {
    root: PathBuf,
    path: PathBuf,
}

/// Keep the shipped source-file remedy on incomplete calls. Unknown fields
/// are refused by the operation spec before a source is materialized.
pub(crate) fn source_presence_error(input: &Value) -> Option<OrbitError> {
    let spec = TaskVerb::ArtifactPut.spec();
    let source = spec
        .wire_params()
        .find(|param| param.name == "source_path")?;
    if std::iter::once(source.name)
        .chain(source.aliases.iter().copied())
        .any(|key| input.get(key).is_some())
    {
        return None;
    }
    // `model` is an unadvertised identity key (CLI / session), not a wire
    // param, so an incomplete call that still sends it must keep the
    // missing-source_path remedy instead of failing as an unknown field.
    let mut allowed = spec
        .wire_params()
        .flat_map(|param| std::iter::once(param.name).chain(param.aliases.iter().copied()))
        .collect::<Vec<_>>();
    allowed.extend(TOOL_INPUT_IDENTITY_KEYS.iter().copied());
    let result = (|| {
        reject_unknown_tool_fields(input, &allowed)?;
        orbit_common::governance::task::resolve_task_id_alias(input)?;
        Err::<(), _>(OrbitError::InvalidInput(format!(
            "missing `source_path`; {SOURCE_PATH_REMEDY}"
        )))
    })();
    result.err()
}

/// Materialize a task artifact before a spoke sends the coordination request
/// to its hub. The returned value contains artifact bytes but no source path.
///
/// `source_path` is resolved against `cwd` and must land inside
/// `workspace_root` after symlink resolution. The hub never sees the path.
/// `transport` comes from the trusted caller context, never the payload:
/// MCP trims the source string; CLI and deterministic attachments (`None`)
/// select the exact filesystem name.
pub fn prepare_remote_task_artifact_put(
    input: Value,
    cwd: Option<&Path>,
    workspace_root: Option<&Path>,
    transport: Option<orbit_types::tool::McpTransport>,
) -> Result<Value, OrbitError> {
    let ctx = ToolContext {
        cwd: cwd.map(|path| path.to_string_lossy().into_owned()),
        session_context: orbit_types::tool::ToolSessionContext {
            transport,
            ..Default::default()
        },
        workspace_root: workspace_root.map(PathBuf::from),
        ..ToolContext::default()
    };
    prepare_remote_payload(input, &ctx)
}

/// Read a caller-local task artifact into the bounded, path-free payload used
/// by the spoke connector. The source path is consumed locally and never
/// appears in the returned coordination frame.
pub(crate) fn prepare_remote_payload(input: Value, ctx: &ToolContext) -> Result<Value, OrbitError> {
    // This helper also runs on the worker before the private spoke payload is
    // sent, so validate here rather than relying on the local execute path.
    if let Some(error) = source_presence_error(&input) {
        return Err(error);
    }
    let input = TaskVerb::ArtifactPut.spec().parse_input(input)?;
    let id = input.required_string("id")?;
    let normalized_source_path = input.required_string("source_path")?;
    // Local CLI calls select an exact filesystem name; MCP retains its
    // shipped string normalization. Neither changes artifact-name handling.
    let source_path = if ctx.session_context.transport.is_none() {
        input
            .optional_raw_string("source_path")?
            .unwrap_or(normalized_source_path)
    } else {
        normalized_source_path
    };
    let artifact_path = input.optional_string("path")?;
    let resolved = resolve_source_path(ctx.cwd.as_deref().map(Path::new), &source_path);
    if let Some(error) = checkout_root_source_hint(ctx, &source_path, &resolved) {
        return Err(error);
    }
    let source = confine_source_path(ctx, &resolved)?;
    let artifact = read_bounded_artifact(
        &source,
        artifact_path.as_deref(),
        ctx.brokered_caller.is_some(),
    )?;
    validate_review_report(&artifact)?;

    // Build the attachment input from attachment and transport fields only.
    // Future task update fields cannot silently widen artifact.put authority.
    let mut update_input = Map::new();
    update_input.insert("id".to_string(), Value::String(id));
    for key in ["model", "workspace", "_meta"] {
        if let Some(value) = input.as_value().get(key) {
            update_input.insert(key.to_string(), value.clone());
        }
    }
    update_input.insert(
        "artifacts".to_string(),
        json!([{
            "path": artifact.path,
            "media_type": artifact.media_type,
            "content": artifact.content,
        }]),
    );
    Ok(Value::Object(update_input))
}

/// A before-PR reviewer's report is validated on attach, so the reviewer
/// learns of a contract mismatch while it can still fix the file rather than
/// at settlement, where it would make the review incomplete.
fn validate_review_report(artifact: &TaskArtifact) -> Result<(), OrbitError> {
    let path = canonical_artifact_path(&artifact.path)?;
    if path != REVIEW_REPORT_ARTIFACT {
        return Ok(());
    }
    ReviewReport::parse_attachment(&artifact.content).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "{REVIEW_REPORT_ARTIFACT} does not match the review report contract: {error}"
        ))
    })?;
    Ok(())
}

/// Open the admitted source for reading. On Unix the resolved path is walked
/// down from the workspace root one component at a time and no link is
/// followed, so the file opened is the one at the admitted path inside the
/// workspace, whatever the caller changed there since it was checked.
fn open_confined_source(source: &ConfinedSource) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        let relative = source.path.strip_prefix(&source.root).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "'{}' is not under '{}'",
                    source.path.display(),
                    source.root.display()
                ),
            )
        })?;
        orbit_common::fs::io::open_read_only_beneath(&source.root, relative)
    }
    #[cfg(not(unix))]
    {
        orbit_common::fs::open_read_only_no_follow(&source.path)
    }
}

/// Read the admitted source into an artifact. Only a regular file is read, so
/// a FIFO or device cannot block or stream without end, and at most the
/// content limit plus one byte is read. A brokered call runs on the host for
/// a caller that can edit its workspace, so it reads only a file with a single
/// hard link: the bytes attached are then those of a file in that workspace.
fn read_bounded_artifact(
    source: &ConfinedSource,
    artifact_path: Option<&str>,
    brokered: bool,
) -> Result<TaskArtifact, OrbitError> {
    let source_path = source.path.as_path();
    let mut file = open_confined_source(source).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            // A missing file is the caller's input error, not an I/O fault:
            // name the recovery, because the caller skipped the scratch write.
            OrbitError::InvalidInput(format!(
                "artifact source '{}' does not exist; write the file under `.orbit/tmp/` \
                 (`$ORBIT_SCRATCH_DIR`) first, then attach it",
                source_path.display()
            ))
        } else {
            OrbitError::Io(format!(
                "read artifact source '{}': {error}",
                source_path.display()
            ))
        }
    })?;
    let metadata = file.metadata().map_err(|error| {
        OrbitError::Io(format!(
            "read artifact source '{}': {error}",
            source_path.display()
        ))
    })?;
    if !metadata.is_file() {
        return Err(OrbitError::Io(format!(
            "read artifact source '{}': not a regular file",
            source_path.display()
        )));
    }
    #[cfg(unix)]
    if brokered && std::os::unix::fs::MetadataExt::nlink(&metadata) > 1 {
        return Err(OrbitError::InvalidInput(format!(
            "artifact source '{}' has more than one hard link; a call through the plugin \
             broker attaches only a file with a single link, so copy it under `.orbit/tmp/` \
             (`$ORBIT_SCRATCH_DIR`) and attach the copy",
            source_path.display()
        )));
    }
    #[cfg(not(unix))]
    let _ = brokered;
    let mut content = Vec::new();
    file.by_ref()
        .take(MAX_TASK_ARTIFACT_CONTENT_BYTES + 1)
        .read_to_end(&mut content)
        .map_err(|error| {
            OrbitError::Io(format!(
                "read artifact source '{}': {error}",
                source_path.display()
            ))
        })?;
    if content.len() as u64 > MAX_TASK_ARTIFACT_CONTENT_BYTES {
        return Err(OrbitError::InvalidInput(format!(
            "artifact source '{}' exceeds the {} byte content limit; attach a digest or a \
             bounded, gzipped excerpt instead",
            source_path.display(),
            MAX_TASK_ARTIFACT_CONTENT_BYTES
        )));
    }

    let path = artifact_path
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            source_path
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "artifact source '{}' has no file name; provide `path`",
                source_path.display()
            ))
        })?;
    Ok(TaskArtifact {
        media_type: orbit_types::task::media_type_for_artifact_path(&path).to_string(),
        path,
        content,
        created_by: None,
    })
}

fn resolve_source_path(cwd: Option<&Path>, source_path: &str) -> PathBuf {
    let path = PathBuf::from(source_path);
    if path.is_absolute() {
        return path;
    }
    cwd.map(|cwd| cwd.join(&path)).unwrap_or(path)
}

/// A relative `source_path` is read from the caller's current directory. An
/// agent working in a scratch folder often repeats the checkout-relative
/// prefix, which doubles the path and misses the file. When the same relative
/// path names a confined regular file at the checkout root, refuse and name
/// that file's absolute path. Nothing is attached, and filename semantics stay
/// exact. Missing at both locations keeps the ordinary read error.
fn checkout_root_source_hint(
    ctx: &ToolContext,
    source_path: &str,
    resolved: &Path,
) -> Option<OrbitError> {
    if Path::new(source_path).is_absolute() || resolved.exists() {
        return None;
    }
    let workspace_root = ctx.workspace_root.as_deref()?.canonicalize().ok()?;
    let candidate = confine_source_path(ctx, &workspace_root.join(source_path))
        .ok()?
        .path;
    if !candidate.is_file() {
        return None;
    }
    Some(OrbitError::InvalidInput(format!(
        "source_path '{source_path}' does not exist under the current directory '{}', but the same relative path names a file at the checkout root; pass the absolute source_path '{}' instead",
        ctx.cwd.as_deref().unwrap_or("."),
        candidate.display()
    )))
}

/// Symlink-safe workspace containment for a caller-local artifact source.
///
/// Absolute paths, relative `..` traversal, and in-workspace symlinks that
/// resolve outside `ctx.workspace_root` are rejected as `invalid_input` so a
/// remote `agent` session cannot attach host secrets such as
/// `~/.ssh/id_ed25519`. When a filesystem profile is present,
/// `check_resolved` additionally applies deny-read rules to the real path.
fn confine_source_path(
    ctx: &ToolContext,
    source_path: &Path,
) -> Result<ConfinedSource, OrbitError> {
    let workspace_root = ctx.workspace_root.as_deref().ok_or_else(|| {
        OrbitError::InvalidInput("workspace_root is required to attach a source file".to_string())
    })?;
    let canonical_workspace = workspace_root.canonicalize().map_err(|error| {
        OrbitError::InvalidInput(format!(
            "failed to canonicalize workspace_root '{}': {error}",
            workspace_root.display()
        ))
    })?;
    let resolved = resolve_symlinks(source_path)?;
    if !resolved.starts_with(&canonical_workspace) {
        return Err(OrbitError::InvalidInput(format!(
            "source_path '{}' is outside workspace_root '{}'; write evidence under `.orbit/tmp/` (`$ORBIT_SCRATCH_DIR`)",
            resolved.display(),
            canonical_workspace.display()
        )));
    }

    if let (Some(policy), Some(profile)) = (ctx.policy_engine.as_ref(), ctx.fs_profile.as_deref()) {
        let evaluation =
            policy.check_resolved(&canonical_workspace, profile, FsOperation::Read, &resolved)?;
        if !evaluation.allowed {
            tracing::warn!(
                target: "orbit.policy.deny",
                tool = "orbit.task.artifact.put",
                path = evaluation.path.as_str(),
                profile = evaluation.profile.as_str(),
                matched_rule = evaluation.matched_rule.as_str(),
            );
            return Err(OrbitError::PolicyDenied(format!(
                "orbit.task.artifact put path '{}' is denied by fsProfile '{}' (matched rule: {})",
                evaluation.path, evaluation.profile, evaluation.matched_rule
            )));
        }
    }

    Ok(ConfinedSource {
        root: canonical_workspace,
        path: resolved,
    })
}

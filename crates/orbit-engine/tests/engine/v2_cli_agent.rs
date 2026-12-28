#![allow(missing_docs)]
// Integration fixtures exercise public behavior and unwrap setup invariants.
#![allow(
    clippy::expect_used,
    clippy::print_stderr,
    clippy::print_stdout,
    clippy::unwrap_used
)]

//! v2 CLI agent-dispatch integration coverage — T20260419-0104.
//!
//! Exercises the agent dispatch path, the §7.6 envelope events, the §6
//! harness-delegated allowlist advisory, the [ORB-10801] retired-declaration
//! rejections, argv redaction, and wall-clock timeout, plus the load-time
//! tool-policy refusals for crafted workspace activity assets.
//!
//! The smoke substitutes the real `claude` CLI with tempdir shell scripts
//! named `claude` so `AgentConfig::from_cli_config` resolves them to the
//! retained `ClaudeRuntime` (§10.1 keep/delete table). This is what the task
//! AC #11 means by "substitutable" CLI.
//!
//! Runs under `cargo nextest run -p orbit-engine --test engine -E 'test(/^v2_cli_agent::/)'`.

#[cfg(unix)]
mod build_budget;
#[cfg(unix)]
#[cfg(unix)]
#[cfg(unix)]
mod contract_correction;
#[cfg(unix)]
mod declared_blocker;
#[cfg(unix)]
mod fleet_notices;
#[cfg(unix)]
mod incomplete_continuation;
#[cfg(unix)]
mod no_diff;
#[cfg(unix)]
mod response_correction;
#[cfg(unix)]
mod reviewer_evidence_hold;
#[cfg(unix)]
mod stderr_failure;
#[cfg(unix)]
mod tag_instructions;
#[cfg(unix)]
mod task_identity;
#[cfg(unix)]
mod truncated_envelope;
#[cfg(unix)]
mod unmet_criteria;

use orbit_common::security::child_env::MCP_MANAGED_BINDING_ENV_VARS;
use orbit_engine::activity_job::{
    AssetLoadError, CatalogError, V2ActivityCatalog, load_activity_asset, load_job_asset,
};
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{
    DispatchError, ResolvedCliExecutor, V2AuditWriter, V2DispatchInput, dispatch_v2_activity,
    execute_job_with_resume, resolve_job_catalog_refs_for_execution,
};
use orbit_store::{Store, V2AuditEventFilter};
use orbit_types::workflow::activity_job::{
    ActivityV2, ActivityV2Spec, AgentLoopSpec, DeterministicSpec, JobV2StepBody, Provider,
    ToolAllowlistError, V2AuditEvent,
};
use serde_json::Value;
use std::fs;
use std::io::Write;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tempfile::TempDir;

const CLAUDE_REVOKED_TOKEN: &str = r#"{"is_error":true,"api_error_status":401,"result":"Failed to authenticate: OAuth token revoked. Please log in again or contact your administrator."}"#;

#[cfg(unix)]
const CANARY_MISS_SCRIPT: &str = "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' \
 '{\"schemaVersion\":1,\"status\":\"success\",\"result\":{\"canary\":\"KT2NJ4\"},\"error\":null}'\n";

/// A child that declares the host-owned canary code itself, without the host
/// having verified a miss.
#[cfg(unix)]
const CANARY_DECLARED_SCRIPT: &str = "#!/bin/sh\ncat >/dev/null\nprintf '%s\\n' \
 '{\"schemaVersion\":1,\"status\":\"failed\",\"result\":{},\"error\":{\"code\":\"image_not_seen\",\"message\":\"no image\"}}'\n";

/// Read the staged PNG the way the provider receives it (`--image`) and return
/// the code it draws. The script fails closed if it cannot read the file.
#[cfg(unix)]
const CANARY_READER_SCRIPT: &str = r#"#!/bin/sh
cat >/dev/null
exec /usr/bin/python3 - "$@" <<'PY'
import struct, sys, zlib
path = None
args = sys.argv[1:]
for index, arg in enumerate(args):
    if arg == "--image" and index + 1 < len(args):
        path = args[index + 1]
if not path:
    sys.stderr.write("canary reader: no --image argument\n")
    sys.exit(2)
data = open(path, "rb").read()
if not data.startswith(b"\x89PNG\r\n\x1a\n"):
    sys.stderr.write("canary reader: not a png\n")
    sys.exit(2)
pos, width, height, idat = 8, None, None, b""
while pos + 8 <= len(data):
    length = struct.unpack(">I", data[pos:pos + 4])[0]
    kind = data[pos + 4:pos + 8]
    chunk = data[pos + 8:pos + 8 + length]
    if kind == b"IHDR":
        width, height = struct.unpack(">II", chunk[:8])
    elif kind == b"IDAT":
        idat += chunk
    elif kind == b"IEND":
        break
    pos += 12 + length
raw = zlib.decompress(idat)
scale, margin, glyph_width, glyph_height = 12, 3, 5, 7
glyphs = {
    "A": [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
    "C": [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
    "E": [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
    "F": [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
    "H": [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
    "J": [0x07, 0x02, 0x02, 0x02, 0x02, 0x12, 0x0C],
    "K": [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
    "M": [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
    "N": [0x11, 0x11, 0x19, 0x15, 0x13, 0x11, 0x11],
    "P": [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
    "Q": [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
    "R": [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
    "T": [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
    "U": [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
    "V": [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
    "W": [0x11, 0x11, 0x11, 0x15, 0x15, 0x15, 0x0A],
    "X": [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
    "Y": [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
    "3": [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
    "4": [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
    "7": [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
    "9": [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
}
def ink(column, row):
    x = column * scale + scale // 2
    y = row * scale + scale // 2
    return raw[y * (width + 1) + 1 + x] == 0
code = []
for index in range(6):
    bits = []
    for row in range(glyph_height):
        byte = 0
        for offset in range(glyph_width):
            if ink(margin + index * (glyph_width + 1) + offset, margin + row):
                byte |= 0x10 >> offset
        bits.append(byte)
    match = [char for char, glyph in glyphs.items() if glyph == bits]
    if len(match) != 1:
        sys.stderr.write("canary reader: unreadable glyph %s\n" % bits)
        sys.exit(2)
    code.append(match[0])
sys.stdout.write('{"schemaVersion":1,"status":"success","result":{"canary":"%s"},"error":null}\n' % "".join(code))
PY
"#;

#[cfg(unix)]
struct CanaryDispatch {
    success: bool,
    message: Option<String>,
    returned: Option<String>,
    canary_seen: Option<bool>,
    audit_seen: Option<bool>,
    failure_code: Option<orbit_types::workflow::StepFailureCode>,
}

/// Outcome of one threaded image-input dispatch: `error_display` is `None`
/// when dispatch returned `Ok` and names the error otherwise.
#[cfg(unix)]
struct ThreadedImageReport {
    error_display: Option<String>,
    outcome_message: Option<String>,
    marker_spawned: bool,
    invocation_started: bool,
    elapsed: Duration,
}

/// Write a shell-script "fake CLI" into a tempdir using the chosen basename
/// so `AgentConfig::from_cli_config` resolves it to the matching factory.
/// The struct retains ownership of the `TempDir` so the file lives for the
/// whole scenario.
#[cfg(unix)]
pub(super) struct FakeCli {
    _tempdir: TempDir,
    path: PathBuf,
}

#[cfg(unix)]
impl FakeCli {
    pub(super) fn cli_path(&self) -> &Path {
        &self.path
    }
}

// Hosts --------------------------------------------------------------------

struct ScriptHost {
    scratch: bool,
    command: String,
    args: Vec<String>,
    /// Behave as a macOS host: Claude must bring its own credential.
    requires_claude_credential: bool,
    /// Variables the host's allowlist admits, beyond the baseline.
    admitted_env: Vec<(String, String)>,
    /// Credentials the workspace's config file drops.
    dropped_credentials: Option<orbit_common::security::child_env::DroppedPassCredentials>,
    image_input: Option<orbit_types::workflow::ExecutorImageInput>,
}

impl ScriptHost {
    fn new(path: &Path) -> Self {
        Self::new_with_args(path, Vec::new())
    }

    fn new_with_args(path: &Path, args: Vec<String>) -> Self {
        Self {
            scratch: false,
            command: path.to_string_lossy().into_owned(),
            args,
            requires_claude_credential: false,
            admitted_env: Vec::new(),
            dropped_credentials: None,
            image_input: None,
        }
    }

    fn with_image_input(mut self, declaration: orbit_types::workflow::ExecutorImageInput) -> Self {
        self.image_input = Some(declaration);
        self
    }

    fn requiring_claude_credential(mut self, admitted_env: &[(&str, &str)]) -> Self {
        self.requires_claude_credential = true;
        self.admitted_env = admitted_env
            .iter()
            .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
            .collect();
        self
    }
}

impl_test_host! {
    impl Dispatch for ScriptHost {
        fn checkout_none(&self, _: &str) -> Result<bool, DispatchError> {
            Ok(self.scratch)
        }

        fn run_deterministic(
            &self,
            _action: &str,
            _config: &Value,
            _input: &Value,
            _tool_context: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            Err(DispatchError::DeterministicActionNotRegistered(
                "unused".to_string(),
            ))
        }

        fn resolve_cli_executor(
            &self,
            _provider: &str,
        ) -> Result<ResolvedCliExecutor, DispatchError> {
            Ok(ResolvedCliExecutor {
                command: self.command.clone(),
                args: self.args.clone(),
                inspection_args: None,
                image_input: self.image_input.clone(),
            })
        }
    }
}

impl_test_host! {
    impl HostEnvironment for ScriptHost {
        fn agent_subprocess_environment(
            &self,
            required_env_vars: &[&str],
        ) -> Vec<(String, String)> {
            let mut env = orbit_common::security::child_env::allowlisted_child_env(
                &orbit_common::Env::capture(),
                &[],
                required_env_vars,
            );
            env.extend(self.admitted_env.iter().cloned());
            env
        }
    }
}

impl_test_host! {
    impl RuntimeHostRunSettings for ScriptHost {
        fn run_settings(&self) -> std::sync::Arc<orbit_engine::RunSettings> {
            std::sync::Arc::new(orbit_engine::RunSettings {
                execution: orbit_engine::ExecutionSettings::resolve(&orbit_common::Env::capture()),
                requires_claude_worker_credential: self.requires_claude_credential,
                dropped_credentials: self.dropped_credentials.clone(),
                ..orbit_engine::RunSettings::default()
            })
        }
    }
}

impl_test_host! { impl RunLifecycle for ScriptHost {} }

impl_test_host! {
    impl Recovery for ScriptHost {
        fn tool_context_for_activity(
            &self,
            _run_id: Option<&str>,
            _fs_profile: Option<&str>,
            _fs_audit: Option<std::sync::Arc<dyn orbit_tools::FsAuditLogger>>,
            _proc_allowed_programs: Option<&[String]>,
        ) -> orbit_tools::ToolContext {
            orbit_tools::ToolContext::default()
        }
    }
}

impl_test_host! { impl ReviewGate for ScriptHost {} }

/// Provider failures are control-plane evidence; transcripts and Orbit work
/// failures must never exclude a crew. Recorded Claude payload: ORB-13965.
#[cfg(unix)]
#[test]
fn provider_authentication_results_are_typed_without_reading_transcripts() {
    let cases = [
        (Provider::Claude, "claude", CLAUDE_REVOKED_TOKEN, true),
        (
            Provider::Claude,
            "claude",
            r#"{"is_error":true,"api_error_status":403,"result":"Access denied"}"#,
            true,
        ),
        (
            Provider::Claude,
            "claude",
            r#"{"type":"result","is_error":true,"api_error_status":400,"result":"API Error: 400 This API key is not scoped to a workspace, so this request must include the anthropic-workspace-id header with the ID of the workspace to use. Add the header, or use an API key that is scoped to a workspace."}"#,
            true,
        ),
        (
            Provider::Claude,
            "claude",
            r#"{"type":"result","is_error":true,"api_error_status":400,"result":"API Error: 400 tools.0.custom.input_schema: schema rejected"}"#,
            false,
        ),
        (
            Provider::Claude,
            "claude",
            r#"{"type":"result","is_error":true,"result":"Failed to authenticate"}"#,
            true,
        ),
        (
            Provider::Codex,
            "codex",
            r#"{"type":"turn.failed","error":{"message":"unexpected status 401 Unauthorized"}}"#,
            true,
        ),
        (
            Provider::Codex,
            "codex",
            r#"{"type":"error","status_code":403,"message":"Access denied"}"#,
            true,
        ),
        (
            Provider::Grok,
            "grok",
            r#"{"error":{"status":401,"message":"Access denied"}}"#,
            true,
        ),
        (
            Provider::Grok,
            "grok",
            r#"{"error":"Invalid API key"}"#,
            true,
        ),
        (
            Provider::Grok,
            "grok",
            r#"{"status_code":"403","error":"Forbidden"}"#,
            true,
        ),
        (
            Provider::Gemini,
            "gemini",
            r#"{"error":{"code":403,"message":"Access denied"}}"#,
            true,
        ),
        (
            Provider::Gemini,
            "gemini",
            r#"{"type":"error","error":{"type":"authentication_error","message":"Sign in"}}"#,
            true,
        ),
        (
            Provider::Claude,
            "claude",
            r#"{"type":"result","is_error":true,"api_error_status":500,"result":"Server error"}"#,
            false,
        ),
        (
            Provider::Claude,
            "claude",
            r#"{"type":"result","is_error":false,"result":"Failed to authenticate to a tool"}"#,
            false,
        ),
        (
            Provider::Claude,
            "claude",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_result","is_error":true,"api_error_status":401,"content":"Failed to authenticate"}]}}"#,
            false,
        ),
        (
            Provider::Codex,
            "codex",
            r#"{"type":"item.completed","item":{"type":"command_execution","output":"401 Unauthorized"}}"#,
            false,
        ),
        (
            Provider::Grok,
            "grok",
            r#"{"text":"Failed to authenticate","stopReason":"end_turn"}"#,
            false,
        ),
        (
            Provider::Gemini,
            "gemini",
            r#"{"type":"tool_result","error":{"code":401,"message":"Failed to authenticate"}}"#,
            false,
        ),
        (
            Provider::Gemini,
            "gemini",
            r#"{"schemaVersion":1,"status":"failed","result":{},"error":{"code":401,"message":"Failed to authenticate to a tool"}}"#,
            false,
        ),
    ];
    for (index, (provider, binary, payload, unavailable)) in cases.into_iter().enumerate() {
        // Test both CLI conventions: nonzero failure and an exit-0 wrapper.
        for exit_code in [0, 1] {
            let run = format!("auth-{index}-{exit_code}");
            // This matrix observes typed provider results, not audit storage.
            // Durable blobs and envelope readback stay covered by the adjacent
            // revoked-token and no-diff dispatch fixtures.
            let writer = Arc::new(V2AuditWriter::new(
                &run,
                "smoke",
                Arc::new(orbit_agent::loop_engine::audit::NullSink),
            ));
            let fake = fake_cli(binary, &format!("#!/bin/sh\ncat > /dev/null\ncat <<'PAYLOAD'\n{payload}\nPAYLOAD\nexit {exit_code}\n")).unwrap();
            let mut spec = cli_agent_loop_spec(Some(provider));
            spec.model = None;
            spec.require_completion_envelope = false;
            let host = ScriptHost::new(fake.cli_path());
            let outcome = dispatch_v2_activity(V2DispatchInput {
                activity_name: "auth_fixture",
                spec: &ActivityV2Spec::AgentLoop(spec),
                fs_profile: None,
                input: serde_json::json!({"prompt":"test"}),
                audit: writer,
                run_id: &run,
                host: Some(&host),
            })
            .unwrap();
            assert_eq!(
                orbit_types::workflow::is_provider_unavailable(None, outcome.message.as_deref()),
                unavailable,
                "{binary} exit {exit_code}: {payload}: {outcome:?}"
            );
            if payload.contains("not scoped to a workspace") {
                assert!(
                    outcome.message.as_deref().is_some_and(|message| {
                        message.contains("API key is not scoped to a workspace")
                    }),
                    "provider-unavailable diagnostics must name the workspace-scoped credential rejection: {outcome:?}"
                );
            }
            if payload.contains("input_schema") && exit_code != 0 {
                assert!(
                    outcome.message.as_deref().is_some_and(|message| {
                        message.contains(
                            "the provider rejected Orbit's response-envelope schema passed via",
                        )
                    }),
                    "an unrelated input_schema rejection must retain its schema diagnostic: {outcome:?}"
                );
            }
            if unavailable {
                assert!(
                    !outcome.success,
                    "a provider auth failure cannot complete the step"
                );
            }
        }
    }
}

/// Where the workspace's config file drops a credential the global config
/// passes, an authentication failure names that cause; a crew that maps its
/// own credential and an unrelated provider's drop do not.
#[cfg(unix)]
#[test]
fn an_authentication_failure_names_the_credential_the_workspace_file_drops() {
    // The crew's own credential, read from an owner-only file.
    let secrets = tempfile::tempdir().unwrap();
    let key_file = secrets.path().join("key");
    std::fs::write(&key_file, "fixture-api-key").unwrap();
    std::fs::set_permissions(
        &key_file,
        <std::fs::Permissions as std::os::unix::fs::PermissionsExt>::from_mode(0o600),
    )
    .unwrap();
    let own_credential = vec![
        orbit_types::identity::CrewEnvVar::parse(&format!(
            "ANTHROPIC_API_KEY=file:{}",
            key_file.display()
        ))
        .expect("crew env entry"),
    ];
    let cases = [
        ("CLAUDE_CODE_OAUTH_TOKEN", Vec::new(), true),
        ("CODEX_API_KEY", Vec::new(), false),
        ("CLAUDE_CODE_OAUTH_TOKEN", own_credential, false),
    ];
    for (index, (name, crew_env, names_cause)) in cases.into_iter().enumerate() {
        // A provider result frame, and the same words on a failed exit's stderr.
        for script in [
            format!("#!/bin/sh\ncat > /dev/null\necho '{CLAUDE_REVOKED_TOKEN}'\n"),
            "#!/bin/sh\ncat > /dev/null\necho 'Failed to authenticate' >&2\nexit 1\n".to_string(),
        ] {
            let run = format!("dropped-credential-{index}");
            let writer = Arc::new(V2AuditWriter::new(
                &run,
                "smoke",
                Arc::new(orbit_agent::loop_engine::audit::NullSink),
            ));
            let fake = fake_cli("claude", &script).unwrap();
            let mut host = ScriptHost::new(fake.cli_path());
            host.dropped_credentials =
                Some(orbit_common::security::child_env::DroppedPassCredentials {
                    workspace_config: "~/repo/.orbit/config.toml".to_string(),
                    names: vec![name.to_string()],
                });
            let mut spec = cli_agent_loop_spec(Some(Provider::Claude));
            spec.model = None;
            spec.require_completion_envelope = false;
            spec.crew_env = crew_env.clone();
            let message = dispatch_v2_activity(V2DispatchInput {
                activity_name: "auth_fixture",
                spec: &ActivityV2Spec::AgentLoop(spec),
                fs_profile: None,
                input: serde_json::json!({"prompt":"test"}),
                audit: writer,
                run_id: &run,
                host: Some(&host),
            })
            .unwrap()
            .message
            .expect("an authentication failure has a message");

            assert!(orbit_types::workflow::is_provider_unavailable(
                None,
                Some(&message)
            ));
            assert_eq!(
                message.contains("~/repo/.orbit/config.toml") && message.contains(name),
                names_cause,
                "{message}"
            );
        }
    }
}

/// On a host that would otherwise let `claude` start on the Claude Desktop
/// app's shared login, an activity without a worker credential is refused
/// before the provider launches; one that carries a credential runs
/// [ORB-15154].
#[cfg(unix)]
#[test]
fn claude_without_a_worker_credential_is_refused_before_launch_on_a_desktop_login_host() {
    let cases: [(&[(&str, &str)], bool); 4] = [
        (&[], false),
        (&[("CLAUDE_CODE_OAUTH_TOKEN", "")], false),
        (&[("CLAUDE_CODE_OAUTH_TOKEN", "fixture-worker-token")], true),
        (&[("ANTHROPIC_API_KEY", "fixture-api-key")], true),
    ];
    for (index, (admitted, launches)) in cases.into_iter().enumerate() {
        let run = format!("worker-credential-{index}");
        let audit = tempfile::tempdir().unwrap();
        let (writer, _) = build_writer(audit.path(), &run).unwrap();
        let marker = audit.path().join("launched");
        let fake = fake_cli(
            "claude",
            &format!(
                "#!/bin/sh\ncat > /dev/null\ntouch '{}'\necho '{{\"type\":\"result\",\"is_error\":false,\"result\":\"ok\"}}'\n",
                marker.display()
            ),
        )
        .unwrap();
        let host = ScriptHost::new(fake.cli_path()).requiring_claude_credential(admitted);
        let mut spec = cli_agent_loop_spec(Some(Provider::Claude));
        spec.model = None;
        spec.require_completion_envelope = false;
        let outcome = dispatch_v2_activity(V2DispatchInput {
            activity_name: "worker_credential_fixture",
            spec: &ActivityV2Spec::AgentLoop(spec),
            fs_profile: None,
            input: serde_json::json!({"prompt":"test"}),
            audit: writer,
            run_id: &run,
            host: Some(&host),
        });
        assert_eq!(marker.exists(), launches, "{admitted:?}: launched");
        if launches {
            assert!(outcome.is_ok(), "{admitted:?}: {outcome:?}");
            continue;
        }
        let Err(DispatchError::CliInvocationPermanent(message)) = outcome else {
            panic!("{admitted:?}: expected a permanent refusal, got {outcome:?}");
        };
        assert!(
            message.contains("CLAUDE_CODE_OAUTH_TOKEN") && message.contains("~/.zprofile"),
            "the refusal names the variable and where to set it: {message}"
        );
    }
}

#[cfg(unix)]
#[test]
fn claude_revoked_token_preserves_the_release_marker_without_step_recovery() {
    let audit = tempfile::tempdir().unwrap();
    let (writer, store) = build_writer(audit.path(), "auth-no-recovery").unwrap();
    let fake = fake_cli(
        "claude",
        &format!(
            "#!/bin/sh\ncat > /dev/null\ncat <<'PAYLOAD'\n{CLAUDE_REVOKED_TOKEN}\nPAYLOAD\nexit 1\n"
        ),
    )
    .unwrap();
    let host = ScriptHost::new(fake.cli_path());
    let mut job = load_job_asset(
        &serde_json::json!({
            "schemaVersion":2, "kind":"Job", "metadata":{"name":"auth_fixture"},
            "spec":{"state":"enabled", "kind":"workflow", "steps":[{
                "id":"implement_one", "spec":ActivityV2Spec::AgentLoop(cli_agent_loop_spec(None)),
                "recovery_activity":"auth_recovery"
            }]}
        })
        .to_string(),
    )
    .unwrap()
    .spec;
    let mut catalog = V2ActivityCatalog::new();
    catalog.insert(
        "auth_recovery",
        ActivityV2 {
            description: String::new(),
            input_schema_json: Value::Null,
            output_schema_json: Value::Null,
            fs_profile: None,
            spec: ActivityV2Spec::Deterministic(DeterministicSpec {
                action: "unexpected_recovery".into(),
                config: Value::Null,
            }),
        },
    );
    resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
    let outcome = execute_job_with_resume(
        &job,
        serde_json::json!({"prompt":"test"}),
        "auth-no-recovery",
        writer.clone(),
        &host,
        None,
    )
    .unwrap();
    assert!(!outcome.success);
    assert!(
        orbit_types::workflow::is_provider_unavailable(None, outcome.message.as_deref()),
        "{outcome:?}"
    );
    let events = events_snapshot(&store, "auth-no-recovery").unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event.envelope.event_type == "cli.invocation.started")
            .count(),
        1,
        "revoked credentials consume only one provider invocation"
    );
    assert!(
        !writer
            .events_snapshot()
            .unwrap()
            .iter()
            .any(|event| matches!(
                event.kind,
                orbit_types::workflow::activity_job::V2AuditEventKind::StepRecoveryAttempted { .. }
            )),
        "provider_unavailable must bypass recovery admission and dispatch"
    );
}

/// [ORB-24803] Claude Code's credit exhaustion ends the turn as
/// provider-unavailable on either exit convention, read from the provider's
/// own `result` frame. A timed usage limit named in the same turn keeps its
/// limit classification and reset instead.
#[cfg(unix)]
#[test]
fn claude_credit_balance_results_are_provider_unavailable_unless_a_limit_is_named() {
    const CREDIT: &str = r#"{"type":"result","is_error":true,"terminal_reason":"api_error","result":"Credit balance is too low"}"#;
    const CREDIT_AND_LIMIT: &str = r#"{"type":"result","is_error":true,"terminal_reason":"api_error","result":"Credit balance is too low\nUsage limit reached. Please retry in 34s."}"#;
    for (index, (payload, limited)) in [(CREDIT, false), (CREDIT_AND_LIMIT, true)]
        .into_iter()
        .enumerate()
    {
        for exit_code in [0, 1] {
            let run = format!("claude-credit-{index}-{exit_code}");
            let writer = Arc::new(V2AuditWriter::new(
                &run,
                "smoke",
                Arc::new(orbit_agent::loop_engine::audit::NullSink),
            ));
            let fake = fake_cli(
                "claude",
                &format!(
                    "#!/bin/sh\ncat > /dev/null\ncat <<'PAYLOAD'\n{payload}\nPAYLOAD\nexit {exit_code}\n"
                ),
            )
            .unwrap();
            let mut spec = cli_agent_loop_spec(Some(Provider::Claude));
            spec.model = None;
            spec.require_completion_envelope = false;
            let host = ScriptHost::new(fake.cli_path());
            let outcome = dispatch_v2_activity(V2DispatchInput {
                activity_name: "credit_fixture",
                spec: &ActivityV2Spec::AgentLoop(spec),
                fs_profile: None,
                input: serde_json::json!({"prompt":"test"}),
                audit: writer,
                run_id: &run,
                host: Some(&host),
            })
            .unwrap();
            assert!(!outcome.success, "exit {exit_code}: {outcome:?}");
            let message = outcome.message.as_deref().unwrap_or_default();
            if limited {
                assert_eq!(
                    orbit_types::workflow::ProviderFailureClass::of(None, Some(message)),
                    Some(orbit_types::workflow::ProviderFailureClass::Limit),
                    "exit {exit_code}: a named usage limit keeps its classification: {message}"
                );
                assert!(
                    orbit_types::workflow::ProviderLimitFailure::from_text(message)
                        .is_some_and(|limit| limit.resets_at.is_some()),
                    "exit {exit_code}: the usage limit keeps its reset: {message}"
                );
            } else {
                assert!(
                    orbit_types::workflow::is_provider_unavailable(None, Some(message)),
                    "exit {exit_code}: credit exhaustion is provider-unavailable: {message}"
                );
                assert!(
                    message.contains("provider quota exceeded")
                        && message.contains("Credit balance is too low"),
                    "exit {exit_code}: the quota text is recorded: {message}"
                );
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn cli_agent_dispatch_regressions() -> Result<(), Box<dyn std::error::Error>> {
    scenario_a_cli_dispatch_emits_envelope_events()?;
    scenario_b_argv_redaction()?;
    scenario_c_wall_clock_timeout()?;
    scenario_e_loader_rejection_retired_backend_value()?;
    scenario_j_cli_executor_static_args_are_audited()?;

    Ok(())
}

/// A: `backend: cli` against a fake `claude` binary produces
/// `tool_allowlist.harness_delegated`, `cli.invocation.started`, and
/// `cli.invocation.finished` envelope events.
#[cfg(unix)]
fn scenario_a_cli_dispatch_emits_envelope_events() -> Result<(), Box<dyn std::error::Error>> {
    println!("  A) cli dispatch emits §6 + §7.6 envelope events");
    let tmp_audit = tempfile::tempdir()?;
    let (writer, store) = build_writer(tmp_audit.path(), "smoke-cli-a")?;

    // `claude` that ignores stdin and prints a canned reply. [ORB-10449] The
    // reply is a real Orbit response envelope: exiting 0 without one is now a
    // step-completion protocol violation, so a bare `{"status":"ok"}` would
    // fail the step for a reason this scenario is not about.
    let fake = fake_cli(
        "claude",
        "#!/bin/sh\ncat > /dev/null\necho '{\"schemaVersion\":1,\"status\":\"success\",\"result\":{},\"error\":null}'\n",
    )?;

    let spec = cli_agent_loop_spec(None);
    let host = ScriptHost::new(fake.cli_path());
    let outcome = dispatch_v2_activity(V2DispatchInput {
        activity_name: "cli_smoke_a",
        spec: &ActivityV2Spec::AgentLoop(spec),
        fs_profile: None,
        input: serde_json::json!({ "prompt": "hello" }),
        audit: writer.clone(),
        run_id: "smoke-cli-a",
        host: Some(&host),
    })?;

    assert!(outcome.success, "fake claude should exit 0");

    let events = events_snapshot(&store, "smoke-cli-a")?;
    let types: Vec<&str> = events
        .iter()
        .map(|e| e.envelope.event_type.as_str())
        .collect();
    must_contain(&types, "tool_allowlist.harness_delegated");
    must_contain(&types, "cli.invocation.started");
    must_contain(&types, "cli.invocation.finished");
    println!("    events: {:?}", types);
    Ok(())
}

/// [ORB-20572] A provider stream that outgrows the bounded capture keeps only
/// its final lines, so the calls recorded from it are a suffix numbered from 1.
/// The invocation says so instead of passing that suffix off as the whole
/// trace, while the completion envelope and usage stay read from the tail.
#[cfg(unix)]
#[test]
fn oversized_provider_stream_marks_its_surviving_tool_calls_incomplete() {
    crate::git_fixture::isolated(
        module_path!(),
        "oversized_provider_stream_marks_its_surviving_tool_calls_incomplete",
        || {
            const CAPTURE_LIMIT_ENV: &str = "ORBIT_CLI_RUNNER_OUTPUT_CAPTURE_LIMIT_BYTES";
            let tool_use = |id: &str, name: &str| {
                serde_json::json!({"type":"assistant","message":{"role":"assistant","content":[
                    {"type":"tool_use","id":id,"name":name,"input":{}}]}})
            };
            let tool_result = |id: &str| {
                serde_json::json!({"type":"user","message":{"role":"user","content":[
                    {"type":"tool_result","tool_use_id":id,"content":"ok"}]}})
            };
            let padding = serde_json::json!({"type":"assistant","message":{"role":"assistant",
                "content":[{"type":"text","text":"padding ".repeat(32)}]}});
            let envelope = r#"{"schemaVersion":1,"status":"success","result":{},"error":null}"#;
            let mut frames = vec![
                tool_use("t1", "mcp__orbit__orbit_agent_invoke"),
                tool_result("t1"),
                tool_use("t2", "Read"),
                tool_result("t2"),
            ];
            frames.extend(std::iter::repeat_n(padding, 64));
            frames.extend([
                tool_use("t3", "Edit"),
                tool_result("t3"),
                serde_json::json!({"type":"result","subtype":"success","is_error":false,
                    "result":envelope,
                    "usage":{"input_tokens":11,"output_tokens":22,
                        "cache_read_input_tokens":3,"cache_creation_input_tokens":4}}),
            ]);
            let stream = frames
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            let limit = 4_096;
            assert!(
                stream.len() > 4 * limit,
                "the stream must outgrow the capture"
            );

            let data = tempfile::tempdir().unwrap();
            let stream_path = data.path().join("stream.jsonl");
            fs::write(&stream_path, format!("{stream}\n")).unwrap();
            let fake = fake_cli(
                "claude",
                &format!(
                    "#!/bin/sh\ncat > /dev/null\ncat '{}'\n",
                    stream_path.display()
                ),
            )
            .unwrap();
            let dispatch = |capture_limit: usize, run_id: &str| {
                // SAFETY: this test runs alone in its own nextest process (.config/nextest.toml);
                // the variable is set here and removed below, once dispatch has returned.
                unsafe { std::env::set_var(CAPTURE_LIMIT_ENV, capture_limit.to_string()) };
                let tmp_audit = tempfile::tempdir().unwrap();
                let (writer, _store) = build_writer(tmp_audit.path(), run_id).unwrap();
                let host = ScriptHost::new(fake.cli_path());
                let outcome = dispatch_v2_activity(V2DispatchInput {
                    activity_name: "cli_oversized_tool_trace",
                    spec: &ActivityV2Spec::AgentLoop(cli_agent_loop_spec(None)),
                    fs_profile: None,
                    input: serde_json::json!({ "prompt": "implement" }),
                    audit: writer,
                    run_id,
                    host: Some(&host),
                })
                .unwrap();
                // SAFETY: same single-test process as the set_var above; dispatch has returned.
                unsafe { std::env::remove_var(CAPTURE_LIMIT_ENV) };
                outcome
            };
            let names = |outcome: &orbit_engine::DispatchOutcome| -> Vec<String> {
                outcome
                    .invocation
                    .as_ref()
                    .unwrap()
                    .trace
                    .tool_calls
                    .iter()
                    .map(|call| call.tool_name.clone())
                    .collect()
            };

            let whole = dispatch(stream.len() * 2, "oversized-whole");
            assert!(whole.success, "{:?}", whole.message);
            let whole_trace = &whole.invocation.as_ref().unwrap().trace;
            assert!(!whole_trace.tool_calls_incomplete);
            assert_eq!(
                names(&whole),
                ["mcp__orbit__orbit_agent_invoke", "Read", "Edit"]
            );

            let cut = dispatch(limit, "oversized-cut");
            assert_eq!(cut.output["stdout_capture_truncated"], true);
            assert!(cut.success, "{:?}", cut.message);
            let cut_trace = &cut.invocation.as_ref().unwrap().trace;
            assert!(
                cut_trace.tool_calls_incomplete,
                "the lost early calls must be recorded as lost"
            );
            assert_eq!(
                names(&cut),
                ["Edit"],
                "only the late editor survives, renumbered from 1"
            );
            assert_eq!(cut.output["completion_envelope_satisfied"], true);
            assert_eq!(cut_trace.usage, whole_trace.usage);
            assert_eq!(cut_trace.usage.input, 11);
            assert_eq!(cut_trace.usage.output, 22);
        },
    );
}

/// A worker's environment carries the browser kit's locators exactly when the
/// kit under its HOME passed `verify` at the installed version, and never the
/// kit's libraries on `LD_LIBRARY_PATH`.
#[cfg(unix)]
#[test]
fn cli_dispatch_hands_workers_only_a_verified_browser_kit() -> Result<(), Box<dyn std::error::Error>>
{
    use orbit_exec::browser_kit::{KitLayout, PLAYWRIGHT_VERSION};

    let observe = |home: &Path, run_id: &str| -> Result<String, Box<dyn std::error::Error>> {
        let tmp_audit = tempfile::tempdir()?;
        let (writer, _store) = build_writer(tmp_audit.path(), run_id)?;
        let observed = home.join("observed-env");
        let fake = fake_cli(
            "claude",
            &format!(
                "#!/bin/sh\ncat > /dev/null\nprintf 'PLAYWRIGHT_BROWSERS_PATH=%s\\nPLAYWRIGHT_MODULE=%s\\nORBIT_BROWSER_KIT_ENV=%s\\nLD_LIBRARY_PATH=%s\\n' \"$PLAYWRIGHT_BROWSERS_PATH\" \"$PLAYWRIGHT_MODULE\" \"$ORBIT_BROWSER_KIT_ENV\" \"$LD_LIBRARY_PATH\" > '{}'\necho '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{}},\"error\":null}}'\n",
                observed.display()
            ),
        )?;
        let mut host = ScriptHost::new(fake.cli_path());
        host.admitted_env = vec![("HOME".to_string(), home.display().to_string())];
        let outcome = dispatch_v2_activity(V2DispatchInput {
            activity_name: "cli_browser_kit",
            spec: &ActivityV2Spec::AgentLoop(cli_agent_loop_spec(None)),
            fs_profile: None,
            input: serde_json::json!({ "prompt": "hello" }),
            audit: writer,
            run_id,
            host: Some(&host),
        })?;
        assert!(outcome.success, "fake claude should exit 0");
        Ok(fs::read_to_string(&observed)?)
    };

    let home = tempfile::tempdir()?;
    let layout = KitLayout::for_home(home.path());
    let root = layout.root();
    let package = root.join("kit/node_modules/playwright");
    fs::create_dir_all(&package)?;
    fs::write(
        package.join("package.json"),
        format!("{{\"version\":\"{PLAYWRIGHT_VERSION}\"}}"),
    )?;
    fs::write(package.join("index.mjs"), "")?;
    let core = root.join("kit/node_modules/playwright-core");
    fs::create_dir_all(&core)?;
    fs::write(
        core.join("browsers.json"),
        r#"{"browsers":[{"name":"chromium-headless-shell","revision":"1248"}]}"#,
    )?;
    let shell = root.join("browsers/chromium_headless_shell-1248");
    fs::create_dir_all(&shell)?;
    fs::write(shell.join("INSTALLATION_COMPLETE"), "")?;
    // The installer leaves the shell executable; a worker launches it.
    let executable = shell.join("chrome-headless-shell");
    fs::write(&executable, "fixture")?;
    let set_mode = |mode: u32| {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&executable, fs::Permissions::from_mode(mode))
    };
    set_mode(0o755)?;
    fs::create_dir_all(root.join("root/usr/lib/x86_64-linux-gnu"))?;
    fs::write(root.join("env.sh"), "export LD_LIBRARY_PATH=/kit/libs\n")?;

    let unverified = observe(home.path(), "browser-kit-unverified")?;
    assert_eq!(
        unverified,
        "PLAYWRIGHT_BROWSERS_PATH=\nPLAYWRIGHT_MODULE=\nORBIT_BROWSER_KIT_ENV=\nLD_LIBRARY_PATH=\n",
        "a kit that never passed verify reaches no worker"
    );

    fs::write(
        root.join("orbit-kit.json"),
        format!(
            "{{\"schema_version\":1,\"playwright_version\":\"{PLAYWRIGHT_VERSION}\",\"chromium_revision\":\"1248\",\"browser_version\":\"156.0.8078.4\",\"verified_at\":\"2026-10-18T00:00:00Z\"}}"
        ),
    )?;
    let verified = observe(home.path(), "browser-kit-verified")?;
    assert_eq!(
        verified,
        format!(
            "PLAYWRIGHT_BROWSERS_PATH={}\nPLAYWRIGHT_MODULE={}\nORBIT_BROWSER_KIT_ENV={}\nLD_LIBRARY_PATH=\n",
            layout.browsers().display(),
            layout.module().display(),
            layout.env_script().display()
        ),
        "a verified kit reaches workers through its locators alone"
    );

    // Losing the execute bits after the recorded verify withdraws the kit.
    // Root may execute a file with any execute bit.
    // SAFETY: geteuid has no preconditions and cannot fail.
    let denied_mode = if unsafe { libc::geteuid() } == 0 {
        0o000
    } else {
        0o001
    };
    set_mode(denied_mode)?;
    let non_executable = observe(home.path(), "browser-kit-non-executable")?;
    assert_eq!(
        non_executable, unverified,
        "a shell workers cannot launch reaches no worker"
    );
    set_mode(0o755)?;
    assert_eq!(
        observe(home.path(), "browser-kit-restored")?,
        verified,
        "a healthy kit still reaches workers"
    );
    Ok(())
}

/// B: argv carrying an `sk-...` token (via the `--model` flag set by
/// `claude_cli.rs`) is redacted in the persisted envelope event.
#[cfg(unix)]
fn scenario_b_argv_redaction() -> Result<(), Box<dyn std::error::Error>> {
    println!("  B) argv redaction scrubs sk-... from --model arg");
    let tmp_audit = tempfile::tempdir()?;
    let (writer, store) = build_writer(tmp_audit.path(), "smoke-cli-b")?;

    let fake = fake_cli("claude", "#!/bin/sh\ncat > /dev/null\necho ok\n")?;

    // Plant the token in the spec's `model` field. ClaudeCliTransport passes
    // it on argv as `--model <value>` — the redactor sees it there.
    let mut spec = cli_agent_loop_spec(None);
    spec.model = Some("sk-ant-LEAKEDKEY99999".to_string());
    let host = ScriptHost::new(fake.cli_path());

    let _ = dispatch_v2_activity(V2DispatchInput {
        activity_name: "cli_smoke_b",
        spec: &ActivityV2Spec::AgentLoop(spec),
        fs_profile: None,
        input: serde_json::json!({ "prompt": "redact me" }),
        audit: writer.clone(),
        run_id: "smoke-cli-b",
        host: Some(&host),
    })?;

    let events = events_snapshot(&store, "smoke-cli-b")?;
    let started = events
        .iter()
        .find(|e| e.envelope.event_type == "cli.invocation.started")
        .ok_or("missing cli.invocation.started")?;
    let serialized = serde_json::to_string(started)?;
    assert!(
        !serialized.contains("sk-ant-LEAKEDKEY"),
        "sk- token leaked into envelope: {}",
        serialized
    );
    assert!(
        serialized.contains("[REDACTED_API_KEY]"),
        "expected [REDACTED_API_KEY] marker in {}",
        serialized
    );
    println!("    envelope redacted sk- token");
    Ok(())
}

/// C: 2s timeout against a 10s `sleep` — finishes within 5s with
/// `timed_out: true`.
#[cfg(unix)]
fn scenario_c_wall_clock_timeout() -> Result<(), Box<dyn std::error::Error>> {
    println!("  C) wall_clock_timeout kills long-running subprocess");
    let tmp_audit = tempfile::tempdir()?;
    let (writer, store) = build_writer(tmp_audit.path(), "smoke-cli-c")?;

    let fake = fake_cli("claude", "#!/bin/sh\ncat > /dev/null\nexec sleep 10\n")?;

    let mut spec = cli_agent_loop_spec(None);
    spec.wall_clock_timeout_seconds = 2;
    let host = ScriptHost::new(fake.cli_path());
    let started = Instant::now();
    let _ = dispatch_v2_activity(V2DispatchInput {
        activity_name: "cli_smoke_c",
        spec: &ActivityV2Spec::AgentLoop(spec),
        fs_profile: None,
        input: serde_json::json!({ "prompt": "ignored" }),
        audit: writer.clone(),
        run_id: "smoke-cli-c",
        host: Some(&host),
    })?;
    let elapsed = started.elapsed();
    // 5s, matching this scenario's documented contract above. The point of the
    // bound is that the 2s timeout kills the `sleep 10` rather than waiting it
    // out, so anything well under 10s proves it. The previous 3s left only ~1s
    // of slack for subprocess teardown and flaked on loaded CI runners.
    assert!(
        elapsed < Duration::from_secs(5),
        "AC #7: timeout did not kill subprocess within 5s (elapsed {:?})",
        elapsed
    );

    let events = events_snapshot(&store, "smoke-cli-c")?;
    let finished = events
        .iter()
        .find(|e| e.envelope.event_type == "cli.invocation.finished")
        .ok_or("missing cli.invocation.finished")?;
    let body = serde_json::to_value(&finished.kind)?;
    assert_eq!(
        body.get("timed_out"),
        Some(&Value::Bool(true)),
        "expected timed_out=true, got {body:?}"
    );
    println!("    timed_out=true (elapsed {:?})", elapsed);
    Ok(())
}

/// E: [ORB-10801] the removed `backend:` values are refused at parse time, and
/// never quietly remapped onto the surviving CLI agent path.
fn scenario_e_loader_rejection_retired_backend_value() -> Result<(), Box<dyn std::error::Error>> {
    println!("  E) parser rejects retired backend values");
    for removed in ["http", "auto"] {
        let yaml = format!(
            "schemaVersion: 2\nkind: Activity\nmetadata:\n  name: retired\nspec:\n  type: agent_loop\n  description: retired\n  instruction: hi\n  backend: {removed}\n"
        );
        let err = load_activity_asset(&yaml).expect_err("removed backend must fail closed");
        assert!(
            err.to_string()
                .contains(&format!("`backend: {removed}` is no longer supported")),
            "unexpected message: {err}"
        );
    }
    // `cli` named the surviving path, so it stays accepted and inert.
    let yaml = "schemaVersion: 2\nkind: Activity\nmetadata:\n  name: retained\nspec:\n  type: agent_loop\n  description: retained\n  instruction: hi\n  backend: cli\n";
    load_activity_asset(yaml).expect("`backend: cli` must keep loading");
    Ok(())
}

/// J: static args from the resolved executor are prepended before per-provider
/// runtime args and appear in the persisted invocation argv.
#[cfg(unix)]
fn scenario_j_cli_executor_static_args_are_audited() -> Result<(), Box<dyn std::error::Error>> {
    println!("  J) cli executor static args are included in audited argv");
    let tmp_audit = tempfile::tempdir()?;
    let (writer, store) = build_writer(tmp_audit.path(), "smoke-cli-j")?;

    // [ORB-10449] Terminate with a real envelope; this scenario is about argv,
    // not about the step-completion protocol.
    let fake = fake_cli(
        "codex",
        r##"#!/bin/sh
case "$3" in
    *original-tail) ;;
    *) exit 1 ;;
esac
cat >/dev/null
echo '{"schemaVersion":1,"status":"success","result":{},"error":null}'
"##,
    )?;

    let mut spec = cli_agent_loop_spec(Some(Provider::Codex));
    spec.model = None;
    let long_arg = format!("{}original-tail", "界".repeat(1000));
    let host = ScriptHost::new_with_args(
        fake.cli_path(),
        vec!["exec".into(), "--json".into(), long_arg.clone()],
    );

    let outcome = dispatch_v2_activity(V2DispatchInput {
        activity_name: "cli_smoke_j",
        spec: &ActivityV2Spec::AgentLoop(spec),
        fs_profile: None,
        input: serde_json::json!({ "prompt": "hello" }),
        audit: writer.clone(),
        run_id: "smoke-cli-j",
        host: Some(&host),
    })?;

    assert!(outcome.success, "fake codex should exit 0");
    assert_eq!(outcome.output["argv_redacted"][3], long_arg);

    let events = events_snapshot(&store, "smoke-cli-j")?;
    let argv = events
        .iter()
        .find_map(|event| match &event.kind {
            orbit_types::workflow::activity_job::V2AuditEventKind::CliInvocationStarted {
                argv_redacted,
                ..
            } => Some(argv_redacted),
            _ => None,
        })
        .expect("cli.invocation.started event");

    let managed_env_vars = serde_json::to_string(MCP_MANAGED_BINDING_ENV_VARS)?;
    let injected_defaults = [
        "--config".to_string(),
        "mcp_servers.orbit.command=\"orbit\"".to_string(),
        "--config".to_string(),
        "mcp_servers.orbit.args=[\"mcp\",\"serve\"]".to_string(),
        "--config".to_string(),
        "mcp_servers.orbit.enabled=true".to_string(),
        "--config".to_string(),
        format!("mcp_servers.orbit.env_vars={managed_env_vars}"),
    ];
    assert_eq!(
        &argv[..3],
        &[
            fake.cli_path().display().to_string(),
            "exec".to_string(),
            "--json".to_string(),
        ],
        "executor static args must remain present in the audited argv"
    );
    let preview = &argv[3];
    assert!(preview.len() <= 1024);
    let prefix = preview.strip_suffix(" [truncated]").expect("argv preview");
    assert!(long_arg.starts_with(prefix) && !prefix.is_empty());
    assert_eq!(
        &argv[4..4 + injected_defaults.len()],
        injected_defaults,
        "the audited argv must retain every injected managed MCP default"
    );
    let forwarded: Vec<String> = serde_json::from_str(
        argv[4 + 7]
            .strip_prefix("mcp_servers.orbit.env_vars=")
            .expect("env_vars override"),
    )?;
    assert!(
        forwarded.iter().any(|name| name == "ORBIT_PLUGIN_BROKER"),
        "Codex must forward the plugin broker locator to its orbit MCP server; without it a \
         Codex reviewer cannot reach the claimed review bridge (on-call 2026-10-06)"
    );

    let command_overrides = argv
        .windows(2)
        .enumerate()
        .filter(|(_, pair)| pair[0] == "--config")
        .filter_map(|(index, pair)| {
            pair[1]
                .strip_prefix("mcp_servers.orbit.command=")
                .map(|value| (index + 1, value))
        })
        .collect::<Vec<_>>();
    assert_eq!(
        command_overrides.len(),
        2,
        "Codex transport default and selected managed binary override must both be audited"
    );
    let selected_binary: String = serde_json::from_str(command_overrides[1].1)?;
    assert!(
        !selected_binary.is_empty(),
        "the later managed command override must name the selected Orbit binary"
    );
    assert!(
        command_overrides[0].0 < command_overrides[1].0,
        "the managed binary override must follow the injected MCP default so the later Codex config wins"
    );
    Ok(())
}

/// [ORB-20151] A FIFO image source must not block host preparation before
/// provider supervision starts. The dispatch runs on a thread with no writer
/// on the FIFO and no live provider: the fake CLI touches a marker file only
/// when it spawns, so a missing marker plus a refusal that names the image
/// path within a bounded wait proves no child started. A regression here
/// hangs instead of failing, which is why the test fails on timeout.
#[cfg(unix)]
#[test]
fn image_input_fifo_is_refused_without_blocking_or_spawning()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::ffi::OsStrExt;

    let fixture = TempDir::new()?;
    let fifo = fixture.path().join("pipe.png");
    let cpath = std::ffi::CString::new(fifo.as_os_str().as_bytes())?;
    // SAFETY: `cpath` is a NUL-terminated path in a test-owned tempdir.
    let created = unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) };
    assert_eq!(created, 0, "mkfifo must succeed for the FIFO fixture");
    let marker = fixture.path().join("spawned-marker");

    let report = run_image_dispatch_on_thread(
        vec![fifo.display().to_string()],
        "cli-image-fifo".to_string(),
        "cli_image_fifo".to_string(),
        marker.clone(),
    )?;
    let display = report.error_display.expect("a FIFO image must be refused");
    assert!(
        report.outcome_message.is_none(),
        "a refused FIFO stage must error, not return an outcome"
    );
    assert!(
        display.contains("stage image") && display.contains("pipe.png"),
        "the refusal must name the image path, got: {display}"
    );
    assert!(
        display.contains("not a regular file"),
        "the refusal must say the source is not a regular file, got: {display}"
    );
    assert!(
        !report.marker_spawned,
        "the provider must not spawn for a refused FIFO image"
    );
    assert!(
        !report.invocation_started,
        "no cli.invocation.started event may precede a refused FIFO stage"
    );
    assert!(
        report.elapsed < Duration::from_secs(10),
        "FIFO preparation must stay bounded without a writer (elapsed {:?})",
        report.elapsed
    );
    assert!(!marker.exists(), "the spawn marker must stay absent");
    Ok(())
}

/// [ORB-20151] A symlink to a FIFO is the same defect through a link: the
/// link carries a supported `.png` extension past admission, so staging must
/// follow it and refuse the FIFO target without a blocking open or a spawn.
#[cfg(unix)]
#[test]
fn image_input_symlink_to_fifo_is_refused_without_spawning()
-> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::ffi::OsStrExt;

    let fixture = TempDir::new()?;
    let target = fixture.path().join("real-fifo");
    let cpath = std::ffi::CString::new(target.as_os_str().as_bytes())?;
    // SAFETY: `cpath` is a NUL-terminated path in a test-owned tempdir.
    let created = unsafe { libc::mkfifo(cpath.as_ptr(), 0o600) };
    assert_eq!(created, 0, "mkfifo must succeed for the FIFO target");
    let link = fixture.path().join("link.png");
    std::os::unix::fs::symlink(&target, &link)?;
    let marker = fixture.path().join("spawned-marker");

    let report = run_image_dispatch_on_thread(
        vec![link.display().to_string()],
        "cli-image-symlink-fifo".to_string(),
        "cli_image_symlink_fifo".to_string(),
        marker.clone(),
    )?;
    let display = report
        .error_display
        .expect("a symlink-to-FIFO image must be refused");
    assert!(
        report.outcome_message.is_none(),
        "a refused symlink stage must error, not return an outcome"
    );
    assert!(
        display.contains("stage image") && display.contains("link.png"),
        "the refusal must name the symlink image path, got: {display}"
    );
    assert!(
        display.contains("not a regular file"),
        "the refusal must say the source is not a regular file, got: {display}"
    );
    assert!(
        !report.marker_spawned,
        "the provider must not spawn for a refused symlink-to-FIFO image"
    );
    assert!(
        !report.invocation_started,
        "no cli.invocation.started event may precede a refused symlink stage"
    );
    assert!(!marker.exists(), "the spawn marker must stay absent");
    Ok(())
}

/// [ORB-20151] Supported inputs keep working: a regular image stages and the
/// provider runs (its canned reply misses the fresh canary, which is the
/// expected `[image_not_seen]` outcome, not a staging error), and a
/// canary-only request behaves the same way.
#[cfg(unix)]
#[test]
fn image_input_regular_and_canary_only_stage_and_reach_provider()
-> Result<(), Box<dyn std::error::Error>> {
    for name in ["regular", "canary-only"] {
        let fixture = TempDir::new()?;
        let marker = fixture.path().join(format!("spawned-marker-{name}"));
        let image_paths: Vec<String> = if name == "regular" {
            let photo = fixture.path().join("photo.png");
            // Staging copies bytes verbatim; a PNG signature keeps the
            // fixture faithful without needing a real picture.
            let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
            bytes.extend_from_slice(b"fixture-image-bytes");
            fs::write(&photo, bytes)?;
            vec![photo.display().to_string()]
        } else {
            Vec::new()
        };

        let tmp_audit = tempfile::tempdir()?;
        let (writer, _store) = build_writer(tmp_audit.path(), "cli-image-ok")?;
        let fake = fake_cli(
            "claude",
            &format!(
                "#!/bin/sh\ntouch '{}'\ncat > /dev/null\necho '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{}},\"error\":null}}'\n",
                marker.display()
            ),
        )?;
        let spec = cli_agent_loop_spec(None);
        let host = ScriptHost::new(fake.cli_path()).with_image_input(image_test_declaration());
        let outcome = dispatch_v2_activity(V2DispatchInput {
            activity_name: "cli_image_ok",
            spec: &ActivityV2Spec::AgentLoop(spec),
            fs_profile: None,
            input: serde_json::json!({
                "prompt": "hello",
                "crew": "test-crew",
                "image_input": { "images": image_paths },
            }),
            audit: writer,
            run_id: "cli-image-ok",
            host: Some(&host),
        })?;
        assert!(
            marker.exists(),
            "{name}: the provider must spawn for a supported image input"
        );
        assert!(
            !outcome.success,
            "{name}: the canned reply misses the fresh canary, so the run fails closed"
        );
        let message = outcome.message.unwrap_or_default();
        assert!(
            message.contains("[image_not_seen]"),
            "{name}: expected a canary miss, not a staging error, got: {message}"
        );
    }
    Ok(())
}

/// [ORB-24053] A malformed `image_input` request is refused before staging or
/// provider launch instead of being shortened: a string `images`, a list with
/// a non-string entry, a non-object request and an unknown field each used to
/// drop the requested image and run canary-only.
#[cfg(unix)]
#[test]
fn image_input_malformed_request_is_refused_before_launch() -> Result<(), Box<dyn std::error::Error>>
{
    let cases = [
        (
            "string-images",
            serde_json::json!({ "images": "diagram.png" }),
        ),
        (
            "non-string-entry",
            serde_json::json!({ "images": ["diagram.png", 42] }),
        ),
        ("non-object", serde_json::json!(true)),
        (
            "unknown-field",
            serde_json::json!({ "images": ["diagram.png"], "image": "extra.png" }),
        ),
    ];
    for (name, request) in cases {
        let fixture = TempDir::new()?;
        let marker = fixture.path().join("spawned-marker");
        let tmp_audit = tempfile::tempdir()?;
        let run_id = format!("cli-image-malformed-{name}");
        let (writer, store) = build_writer(tmp_audit.path(), &run_id)?;
        let fake = fake_cli(
            "claude",
            &format!(
                "#!/bin/sh\ntouch '{}'\ncat > /dev/null\necho '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{}},\"error\":null}}'\n",
                marker.display()
            ),
        )?;
        let spec = cli_agent_loop_spec(None);
        let host = ScriptHost::new(fake.cli_path()).with_image_input(image_test_declaration());
        let dispatched = dispatch_v2_activity(V2DispatchInput {
            activity_name: "cli_image_malformed",
            spec: &ActivityV2Spec::AgentLoop(spec),
            fs_profile: None,
            input: serde_json::json!({
                "prompt": "hello",
                "crew": "test-crew",
                "image_input": request,
            }),
            audit: writer,
            run_id: &run_id,
            host: Some(&host),
        });
        let display = match dispatched {
            Ok(outcome) => {
                return Err(format!(
                    "{name}: a malformed image_input must be refused, got outcome {:?}",
                    outcome.message
                )
                .into());
            }
            Err(error) => error.to_string(),
        };
        assert!(
            display.contains("image_input_unavailable")
                && display.contains("invalid `image_input`"),
            "{name}: the refusal must say the request is invalid, got: {display}"
        );
        assert!(
            !marker.exists(),
            "{name}: the provider must not spawn for a malformed image_input"
        );
        let events = events_snapshot(&store, &run_id)?;
        assert!(
            !events
                .iter()
                .any(|event| event.envelope.event_type == "cli.invocation.started"),
            "{name}: no invocation may start for a malformed image_input"
        );
    }
    Ok(())
}

/// [ORB-39196] A well-formed image request on an executor that declares no
/// `spec.image_input` is refused before launch with `image_input_unavailable`
/// and an available next step, never advice to wait for a retired probe.
#[cfg(unix)]
#[test]
fn image_input_without_declaration_is_refused_with_a_next_step()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = TempDir::new()?;
    let marker = fixture.path().join("spawned-marker");
    let tmp_audit = tempfile::tempdir()?;
    let run_id = "cli-image-undeclared";
    let (writer, store) = build_writer(tmp_audit.path(), run_id)?;
    let fake = fake_cli(
        "claude",
        &format!(
            "#!/bin/sh\ntouch '{}'\ncat > /dev/null\necho '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{}},\"error\":null}}'\n",
            marker.display()
        ),
    )?;
    let spec = cli_agent_loop_spec(None);
    let host = ScriptHost::new(fake.cli_path());
    let dispatched = dispatch_v2_activity(V2DispatchInput {
        activity_name: "cli_image_undeclared",
        spec: &ActivityV2Spec::AgentLoop(spec),
        fs_profile: None,
        input: serde_json::json!({
            "prompt": "hello",
            "crew": "test-crew",
            "image_input": { "images": ["diagram.png"] },
        }),
        audit: writer,
        run_id,
        host: Some(&host),
    });
    let display = match dispatched {
        Ok(outcome) => {
            return Err(format!(
                "an undeclared image_input must be refused, got outcome {:?}",
                outcome.message
            )
            .into());
        }
        Err(error) => error.to_string(),
    };
    assert!(
        display.contains("image_input_unavailable")
            && display.contains("declares no `spec.image_input`")
            && display.contains("select another crew")
            && !display.contains("probe"),
        "the refusal must keep its code and offer an available next step, got: {display}"
    );
    assert!(
        !marker.exists(),
        "the provider must not spawn for an undeclared image_input"
    );
    let events = events_snapshot(&store, run_id)?;
    assert!(
        !events
            .iter()
            .any(|event| event.envelope.event_type == "cli.invocation.started"),
        "no invocation may start for an undeclared image_input"
    );
    Ok(())
}

/// A run under the legacy probe name that returns the staged code succeeds,
/// a run under that name that returns a different code fails as
/// `image_not_seen`, and an ordinary delivery that returns a different code
/// also fails. The audit records the canary result either way.
#[cfg(unix)]
#[test]
fn canary_miss_fails_regardless_of_activity_name() -> Result<(), Box<dyn std::error::Error>> {
    let seen = dispatch_canary(
        "image_input_probe",
        "probe-seen",
        "reader",
        CANARY_READER_SCRIPT,
    )?;
    assert!(
        seen.success,
        "a run that returns the staged code succeeds under the legacy name: {:?}",
        seen.message
    );
    assert_eq!(seen.canary_seen, Some(true), "returned code is seen");
    let code = seen.returned.unwrap_or_default();
    assert!(
        code.len() == 6
            && code
                .bytes()
                .all(|byte| b"ACEFHJKMNPQRTUVWXY3479".contains(&byte)),
        "the returned code should be the staged canary, got {code:?}"
    );
    assert_eq!(seen.audit_seen, Some(true));
    assert_eq!(seen.failure_code, None);

    let miss = dispatch_canary(
        "image_input_probe",
        "probe-miss",
        "misser",
        CANARY_MISS_SCRIPT,
    )?;
    assert!(
        !miss.success,
        "a miss under the legacy name fails closed regardless of activity name: {:?}",
        miss.message
    );
    assert_eq!(miss.canary_seen, Some(false));
    assert_eq!(miss.returned.as_deref(), Some("KT2NJ4"));
    let message = miss.message.clone().unwrap_or_default();
    assert!(
        message.contains("[image_not_seen]"),
        "legacy-name miss stays [image_not_seen], got: {message}"
    );
    assert_eq!(miss.audit_seen, Some(false));
    assert_eq!(
        miss.failure_code,
        Some(orbit_types::workflow::StepFailureCode::ImageNotSeen),
        "a legacy-name miss carries the typed image_not_seen code"
    );

    let delivery = dispatch_canary(
        "image_delivery",
        "delivery-miss",
        "misser",
        CANARY_MISS_SCRIPT,
    )?;
    assert!(
        !delivery.success,
        "a delivery that does not return the code still fails closed"
    );
    let message = delivery.message.unwrap_or_default();
    assert!(
        message.contains("[image_not_seen]"),
        "delivery miss stays [image_not_seen], got: {message}"
    );
    assert_eq!(delivery.canary_seen, Some(false));
    assert_eq!(delivery.audit_seen, Some(false));
    assert_eq!(
        delivery.failure_code,
        Some(orbit_types::workflow::StepFailureCode::ImageNotSeen),
        "the host-verified delivery miss carries the typed code"
    );

    let declared = dispatch_canary(
        "image_delivery",
        "delivery-declared",
        "declarer",
        CANARY_DECLARED_SCRIPT,
    )?;
    assert!(!declared.success, "a declared failure still fails");
    assert_eq!(
        declared.audit_seen, None,
        "a failed turn is not canary-checked"
    );
    assert_eq!(
        declared.failure_code, None,
        "a child's own `image_not_seen` declaration is not a verified miss"
    );
    Ok(())
}

#[cfg(unix)]
fn dispatch_canary(
    activity_name: &str,
    run_id: &str,
    crew: &str,
    script: &str,
) -> Result<CanaryDispatch, Box<dyn std::error::Error>> {
    let tmp_audit = tempfile::tempdir()?;
    let (writer, store) = build_writer(tmp_audit.path(), run_id)?;
    let fake = fake_cli("claude", script)?;
    let spec = cli_agent_loop_spec(None);
    let host = ScriptHost::new(fake.cli_path()).with_image_input(attach_image_declaration());
    let outcome = dispatch_v2_activity(V2DispatchInput {
        activity_name,
        spec: &ActivityV2Spec::AgentLoop(spec),
        fs_profile: None,
        input: serde_json::json!({
            "prompt": "read the canary",
            "crew": crew,
            "image_input": { "images": [] },
        }),
        audit: writer,
        run_id,
        host: Some(&host),
    })?;
    let events = events_snapshot(&store, run_id)?;
    let audit_seen = events.iter().find_map(|event| match &event.kind {
        orbit_types::workflow::activity_job::V2AuditEventKind::ImageCanaryChecked {
            seen,
            activity_name: audited,
            ..
        } => {
            assert_eq!(audited, activity_name);
            Some(*seen)
        }
        _ => None,
    });
    Ok(CanaryDispatch {
        success: outcome.success,
        message: outcome.message,
        returned: outcome
            .output
            .get("canary")
            .and_then(Value::as_str)
            .map(str::to_string),
        canary_seen: outcome
            .output
            .get("image_canary")
            .and_then(|canary| canary.get("seen"))
            .and_then(Value::as_bool),
        audit_seen,
        failure_code: outcome.failure_code,
    })
}

/// `attach_args` lane, the route codex and muse use for the canary.
#[cfg(unix)]
fn attach_image_declaration() -> orbit_types::workflow::ExecutorImageInput {
    orbit_types::workflow::ExecutorImageInput {
        mode: orbit_types::workflow::ImageInputMode::AttachArgs,
        formats: vec![orbit_types::workflow::ImageFormat::Png],
        max_images: 5,
        attach_args: Some(vec!["--image".to_string(), "{path}".to_string()]),
    }
}

/// Image-input declaration shared by the staging regression tests: canary
/// plus one image on a `native_read` lane.
#[cfg(unix)]
fn image_test_declaration() -> orbit_types::workflow::ExecutorImageInput {
    orbit_types::workflow::ExecutorImageInput {
        mode: orbit_types::workflow::ImageInputMode::NativeRead,
        formats: vec![
            orbit_types::workflow::ImageFormat::Png,
            orbit_types::workflow::ImageFormat::Jpeg,
        ],
        max_images: 5,
        attach_args: None,
    }
}

/// Run one image-input dispatch on a worker thread and wait at most 20
/// seconds. Everything the dispatch borrows is built inside the thread, so
/// only owned paths cross into it; a regression that blocks on the FIFO
/// surfaces here as a timeout failure instead of hanging the harness. No
/// synthetic load is generated: at most one dispatch runs per test.
#[cfg(unix)]
fn run_image_dispatch_on_thread(
    image_paths: Vec<String>,
    run_id: String,
    activity_name: String,
    marker: PathBuf,
) -> Result<ThreadedImageReport, Box<dyn std::error::Error>> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<ThreadedImageReport, String>>();
    std::thread::spawn(move || {
        let started = Instant::now();
        let tmp_audit = tempfile::tempdir().expect("audit tempdir");
        let (writer, store) = build_writer(tmp_audit.path(), &run_id).expect("audit writer");
        let fake = fake_cli(
            "claude",
            &format!(
                "#!/bin/sh\ntouch '{}'\ncat > /dev/null\necho '{{\"schemaVersion\":1,\"status\":\"success\",\"result\":{{}},\"error\":null}}'\n",
                marker.display()
            ),
        )
        .expect("fake cli");
        let spec = cli_agent_loop_spec(None);
        let host = ScriptHost::new(fake.cli_path()).with_image_input(image_test_declaration());
        let dispatched = dispatch_v2_activity(V2DispatchInput {
            activity_name: &activity_name,
            spec: &ActivityV2Spec::AgentLoop(spec),
            fs_profile: None,
            input: serde_json::json!({
                "prompt": "hello",
                "crew": "test-crew",
                "image_input": { "images": image_paths },
            }),
            audit: writer,
            run_id: &run_id,
            host: Some(&host),
        });
        let elapsed = started.elapsed();
        // A failed audit read must not read as "no invocation started": the
        // FIFO tests assert that none did.
        let events = match events_snapshot(&store, &run_id) {
            Ok(events) => events,
            Err(error) => {
                let _ = tx.send(Err(format!("audit snapshot for {run_id} failed: {error}")));
                return;
            }
        };
        let invocation_started = events
            .iter()
            .any(|event| event.envelope.event_type == "cli.invocation.started");
        let (error_display, outcome_message) = match dispatched {
            Ok(outcome) => (None, outcome.message.clone()),
            Err(error) => (Some(error.to_string()), None),
        };
        let _ = tx.send(Ok(ThreadedImageReport {
            error_display,
            outcome_message,
            marker_spawned: marker.exists(),
            invocation_started,
            elapsed,
        }));
    });
    match rx.recv_timeout(Duration::from_secs(20)) {
        Ok(report) => report.map_err(Into::into),
        Err(_) => Err(
            "image-input staging blocked: no dispatch outcome within 20s (a FIFO must be \
             refused without waiting for a writer)"
                .into(),
        ),
    }
}

/// A crafted workspace activity whose tool policy breaks a load-time rule is
/// refused by the catalog loader Core uses for workspace activity
/// directories, and the refusal names the offending asset. Each refused shape
/// is paired with the nearest permitted shape so the test shows the loader
/// draws the line at the rule, not at the YAML around it.
#[test]
fn workspace_catalog_refuses_crafted_tool_policy_violations() {
    struct Case {
        name: &'static str,
        policy: &'static str,
        expected: Option<&'static str>,
    }
    let cases = [
        Case {
            name: "root_wildcard",
            policy: "  tools:\n    - orbit.*\n",
            expected: Some("wildcard_root_not_permitted"),
        },
        Case {
            name: "task_wildcard",
            policy: "  tools:\n    - orbit.task.*\n",
            expected: None,
        },
        Case {
            name: "root_wildcard_disallow",
            policy: "  tool_disallow_list:\n    - orbit.*\n  proc_allowed_programs: []\n",
            expected: Some("disallow_list"),
        },
        Case {
            name: "both_tool_lists",
            policy: "  tools:\n    - orbit.task.show\n  tool_disallow_list:\n    - orbit.search\n",
            expected: Some("tools_and_disallow_list_both_set"),
        },
        Case {
            name: "spawn_without_program_policy",
            policy: "  tools:\n    - proc.spawn\n",
            expected: Some("proc_spawn_without_program_allowlist"),
        },
        Case {
            name: "spawn_deny_all_programs",
            policy: "  tools:\n    - proc.spawn\n  proc_allowed_programs: []\n",
            expected: None,
        },
        Case {
            name: "disallow_leaves_spawn_unbounded",
            policy: "  tool_disallow_list:\n    - orbit.search\n",
            expected: Some("proc_spawn_not_disallowed_without_program_allowlist"),
        },
        Case {
            name: "disallow_includes_spawn",
            policy: "  tool_disallow_list:\n    - proc.*\n",
            expected: None,
        },
        Case {
            name: "both_program_lists",
            policy: "  tools:\n    - proc.spawn\n  proc_allowed_programs: []\n  proc_disallowed_programs: []\n",
            expected: Some("both_program_lists_set"),
        },
        Case {
            name: "agent_implement",
            policy: "  trustedHostExecution: true\n  tools:\n    - orbit.task.show\n",
            expected: Some("trusted_host_activity"),
        },
        Case {
            name: "agent_invoke",
            policy: "  trustedHostExecution: true\n  tools:\n    - orbit.task.show\n",
            expected: Some("trusted_host_activity"),
        },
    ];

    for case in cases {
        let dir = TempDir::new().expect("activity dir");
        let path = dir.path().join(format!("{}.yaml", case.name));
        fs::write(
            &path,
            format!(
                "schemaVersion: 2\nkind: Activity\nmetadata:\n  name: {}\nspec:\n  type: agent_loop\n  description: Crafted policy fixture.\n  instruction: Test.\n{}",
                case.name, case.policy
            ),
        )
        .expect("write crafted activity");

        let mut catalog = V2ActivityCatalog::new();
        let loaded = catalog.load_dir_skipping_retired_prefer_existing(dir.path());

        match (case.expected, loaded) {
            (None, Ok(_)) => assert!(
                catalog.get(case.name).is_some(),
                "{}: permitted shape must reach the catalog",
                case.name
            ),
            (None, Err(error)) => panic!("{}: permitted shape refused: {error}", case.name),
            (Some(expected), Ok(_)) => panic!(
                "{}: expected a {expected} refusal, but the asset loaded",
                case.name
            ),
            (Some(expected), Err(error)) => {
                let CatalogError::Parse {
                    path: refused,
                    source,
                } = &error
                else {
                    panic!("{}: expected an asset refusal, got {error:?}", case.name);
                };
                assert_eq!(refused, &path, "{}: refusal names the file", case.name);
                let (activity, refusal) = policy_refusal(source);
                assert_eq!(refusal, expected, "{}: {error}", case.name);
                assert_eq!(activity, case.name, "refusal names the activity: {error}");
                assert!(
                    catalog.get(case.name).is_none(),
                    "{}: refused asset must not reach the catalog",
                    case.name
                );
            }
        }
    }
}

/// The activity a load refusal names, and which tool-policy rule refused it.
fn policy_refusal(error: &AssetLoadError) -> (&str, &'static str) {
    match error {
        AssetLoadError::ToolAllowlist { activity, source } => {
            let rule = match source {
                ToolAllowlistError::WildcardRootNotPermitted { .. } => {
                    "wildcard_root_not_permitted"
                }
                ToolAllowlistError::DisallowList { .. } => "disallow_list",
                ToolAllowlistError::ToolsAndDisallowListBothSet => {
                    "tools_and_disallow_list_both_set"
                }
                ToolAllowlistError::ProcSpawnWithoutProgramAllowlist { .. } => {
                    "proc_spawn_without_program_allowlist"
                }
                ToolAllowlistError::ProcSpawnNotDisallowedWithoutProgramAllowlist => {
                    "proc_spawn_not_disallowed_without_program_allowlist"
                }
                ToolAllowlistError::BothProgramListsSet => "both_program_lists_set",
                other => panic!("unexpected allowlist refusal: {other:?}"),
            };
            (activity, rule)
        }
        AssetLoadError::TrustedHostActivity(refusal) => {
            (&refusal.activity, "trusted_host_activity")
        }
        other => panic!("expected a tool-policy refusal, got {other:?}"),
    }
}

/// The real CLI supervisor must keep high-volume stdout/stderr out of the
/// operational feed. A child owns the global subscriber and disposable state.
#[cfg(unix)]
#[test]
fn agent_relay_uses_an_independent_persistent_feed() {
    use orbit_common::observability::logging;
    use orbit_common::test_env;
    const NAME: &str = "v2_cli_agent::agent_relay_uses_an_independent_persistent_feed";
    if std::env::var("ORBIT_RELAY_TEST_CHILD").as_deref() != Ok(NAME) {
        let home = tempfile::tempdir().unwrap();
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .args(["--exact", NAME, "--nocapture"])
            .env("ORBIT_RELAY_TEST_CHILD", NAME)
            .env("HOME", home.path())
            .env("USERPROFILE", home.path())
            .env_remove("RUST_LOG");
        let output = orbit_common::process::run_bounded_capped(
            &mut command,
            Duration::from_secs(45),
            64 * 1024,
        )
        .unwrap();
        test_env::assert_child_test_passed(NAME, output.status, &output.stdout, &output.stderr);
        return;
    }
    logging::init_subscriber_with_file_filter(&orbit_common::Env::capture(), "warn", "info");
    let audit = tempfile::tempdir().unwrap();
    let (writer, _) = build_writer(audit.path(), "relay-volume").unwrap();
    let payload = "x".repeat(256);
    let fake = fake_cli("claude", &format!(
        "#!/bin/sh\ncat > /dev/null\ni=0\nwhile [ \"$i\" -lt 5000 ]; do\nprintf '%s\\n' '{payload}'\nprintf '%s\\n' '{payload}' >&2\ni=$((i + 1))\ndone\nprintf '%s\\n' '{{\"type\":\"result\",\"is_error\":false,\"result\":\"{{\\\"schemaVersion\\\":1,\\\"status\\\":\\\"success\\\",\\\"result\\\":{{}},\\\"error\\\":null}}\"}}'\n"
    )).unwrap();
    let host = ScriptHost::new(fake.cli_path());
    let outcome = dispatch_v2_activity(V2DispatchInput {
        activity_name: "relay_volume",
        spec: &ActivityV2Spec::AgentLoop(cli_agent_loop_spec(None)),
        fs_profile: None,
        input: serde_json::json!({"prompt":"test"}),
        audit: writer,
        run_id: "relay-volume",
        host: Some(&host),
    })
    .unwrap();
    assert!(outcome.success, "fake agent must complete: {outcome:?}");
    logging::shutdown_jsonl_writer();
    let operational = logging::global_jsonl_log_path(&orbit_common::Env::capture()).unwrap();
    let agent = logging::agent_jsonl_log_path(&operational).unwrap();
    let bytes = fs::read_to_string(agent).unwrap();
    let records: Vec<Value> = bytes
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        records.len(),
        10_001,
        "all fake agent lines must remain readable"
    );
    assert_eq!(
        records
            .iter()
            .filter(|event| event["fields"]["stream"] == "stderr")
            .count(),
        5000
    );
    assert!(
        fs::metadata(operational).unwrap().len() * 100 < (10_000 * (payload.len() + 1)) as u64,
        "operational overhead must stay below 1% of agent bytes"
    );
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(super) fn cli_agent_loop_spec(provider: Option<Provider>) -> AgentLoopSpec {
    AgentLoopSpec {
        tools: vec!["orbit.task.show".to_string(), "proc.spawn".to_string()],
        model: Some(orbit_common::model_defaults::CLAUDE_DEFAULT_STRONG.to_string()),
        ..AgentLoopSpec::for_provider(
            "cli smoke".to_string(),
            provider.unwrap_or(Provider::Claude),
            30,
        )
    }
}

fn must_contain(types: &[&str], needle: &str) {
    assert!(
        types.contains(&needle),
        "expected `{}` in event types, got {:?}",
        needle,
        types
    );
}

pub(super) fn build_writer(
    root: &Path,
    run_id: &str,
) -> Result<(Arc<V2AuditWriter>, Arc<Store>), Box<dyn std::error::Error>> {
    let audit_root = root.join("audit");
    fs::create_dir_all(&audit_root)?;
    let store = Arc::new(Store::open_in_memory()?);
    let writer = V2AuditWriter::with_disk_sinks(
        &audit_root,
        (*store).clone(),
        "ws_smoke",
        run_id,
        "smoke".to_string(),
        None,
    )?;
    Ok((writer, store))
}

pub(super) fn events_snapshot(
    store: &Store,
    run_id: &str,
) -> Result<Vec<V2AuditEvent>, Box<dyn std::error::Error>> {
    store
        .read()?
        .v2_audit()
        .list(&V2AuditEventFilter {
            workspace_id: "ws_smoke".to_string(),
            run_id: Some(run_id.to_string()),
            source: Some("v2_envelope".to_string()),
            ..Default::default()
        })?
        .into_iter()
        .map(|row| serde_json::from_str(&row.payload_json).map_err(Into::into))
        .collect()
}

#[cfg(unix)]
pub(super) fn fake_cli(basename: &str, body: &str) -> Result<FakeCli, Box<dyn std::error::Error>> {
    let tempdir = tempfile::tempdir()?;
    let path = tempdir.path().join(basename);
    {
        let mut f = fs::File::create(&path)?;
        f.write_all(body.as_bytes())?;
    }
    let mut perms = fs::metadata(&path)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms)?;
    Ok(FakeCli {
        _tempdir: tempdir,
        path,
    })
}

#[cfg(unix)]
#[test]
fn binding_checkout_none_starts_in_empty_scratch_without_forge_variables() {
    let run = "bound-scratch";
    let writer = Arc::new(V2AuditWriter::new(
        run,
        "smoke",
        Arc::new(orbit_agent::loop_engine::audit::NullSink),
    ));
    let output = tempfile::tempdir().unwrap();
    let proof = output.path().join("proof");
    let fake = fake_cli(
        "codex",
        &format!(
            r#"#!/bin/sh
cat >/dev/null
test -z "$(ls -A)" || exit 1
test -z "$GH_TOKEN$SSH_AUTH_SOCK$GIT_CONFIG_COUNT" || exit 2
pwd > '{}'
echo '{{"type":"turn.completed"}}'
"#,
            proof.display()
        ),
    )
    .unwrap();
    let mut host = ScriptHost::new(fake.cli_path());
    host.scratch = true;
    host.admitted_env = ["GH_TOKEN", "SSH_AUTH_SOCK", "GIT_CONFIG_COUNT"]
        .into_iter()
        .map(|name| (name.into(), "fixture".into()))
        .collect();
    let mut spec = cli_agent_loop_spec(Some(Provider::Codex));
    spec.require_completion_envelope = false;
    spec.model = None;
    let result = dispatch_v2_activity(V2DispatchInput {
        activity_name: "scratch",
        spec: &ActivityV2Spec::AgentLoop(spec),
        fs_profile: None,
        input: serde_json::json!({"prompt":"test","cwd":output.path()}),
        audit: writer,
        run_id: run,
        host: Some(&host),
    })
    .unwrap();
    assert!(proof.exists(), "{result:?}");
    let cwd = std::fs::read_to_string(proof).unwrap();
    assert_ne!(Path::new(cwd.trim()), output.path());
    assert!(!Path::new(cwd.trim()).exists());
}

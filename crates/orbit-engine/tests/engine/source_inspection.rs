//! Provider-harness boundary coverage for the pilot's native read surface.
//! Fake providers exercise emitted capabilities and real read/git/rg in the
//! pinned checkout without starting a model session or modifying Orbit state.

use orbit_engine::activity_job::load_activity_asset;
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{
    DispatchError, ResolvedCliExecutor, V2AuditWriter, V2DispatchInput, dispatch_v2_activity,
};
use orbit_store::Store;
use orbit_types::workflow::activity_job::{ActivityV2Spec, Provider, V2AuditEventKind};
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const NATIVE_PROVIDER: &str = r#"#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys
args = sys.argv[1:]
provider = pathlib.Path(sys.argv[0]).name
if provider == 'codex':
    config = dict(arg.split('=', 1) for i, arg in enumerate(args) if i and args[i-1] in ('--config', '-c'))
    assert config['features.shell_tool'] == 'true'
    assert config['features.unified_exec'] == 'true'
elif provider == 'claude':
    assert args[args.index('--tools') + 1] == 'default'
else:
    assert '--native-inspection' in args
prompt = pathlib.Path(args[args.index('--prompt-file') + 1]).read_text() if '--prompt-file' in args else sys.stdin.read()
envelope = json.loads(prompt.split('Execution envelope:\n', 1)[1])
assert 'proc.spawn' not in envelope['tools']
root = pathlib.Path(envelope['input']['workspace_path']).resolve()
assert root == pathlib.Path.cwd().resolve()
assert envelope['input']['repo_root'] == str(root)
content = pathlib.Path('candidate.rs').read_text()
head = subprocess.check_output(['git', 'rev-parse', 'HEAD'], text=True).strip()
matches = subprocess.check_output(['rg', '-n', 'pinned', 'candidate.rs'], text=True).strip()
assert head == envelope['input']['source_revision']
answer = json.dumps({'schemaVersion': 1, 'status': 'success', 'result': {'content': content, 'head': head, 'matches': matches, 'root': str(root)}, 'error': None})
if provider == 'muse':
    # Muse answers in its JSONL stream: only the terminal record's text counts.
    print(json.dumps({'payload_type': 'run.terminal.completed', 'payload': {'terminal': 'completed', 'text': answer}}))
else:
    print(answer)
"#;

struct InspectionHost {
    command: PathBuf,
    args: Vec<String>,
    inspection_args: Option<Vec<String>>,
}

impl_test_host! {
    impl Dispatch for InspectionHost {
        fn resolve_cli_executor(
            &self,
            _provider: &str,
        ) -> Result<ResolvedCliExecutor, DispatchError> {
            Ok(ResolvedCliExecutor {
                command: self.command.display().to_string(),
                args: self.args.clone(),
                inspection_args: self.inspection_args.clone(),
                image_input: None,
            })
        }

        fn run_deterministic(
            &self,
            action: &str,
            _config: &Value,
            _input: &Value,
            _ctx: orbit_tools::ToolContext,
        ) -> Result<Value, DispatchError> {
            Err(DispatchError::DeterministicActionNotRegistered(
                action.into(),
            ))
        }
    }
}

impl_test_host! { impl HostEnvironment for InspectionHost {} }

impl_test_host! { impl RuntimeHostRunSettings for InspectionHost {} }

impl_test_host! { impl RunLifecycle for InspectionHost {} }

impl_test_host! {
    impl Recovery for InspectionHost {
        fn tool_context_for_activity(
            &self,
            _run: Option<&str>,
            _profile: Option<&str>,
            _audit: Option<Arc<dyn orbit_tools::FsAuditLogger>>,
            _programs: Option<&[String]>,
        ) -> orbit_tools::ToolContext {
            orbit_tools::ToolContext::default()
        }
    }
}

impl_test_host! { impl ReviewGate for InspectionHost {} }

#[test]
fn pilots_of_any_provider_inspect_the_pinned_checkout_with_native_tools() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    fs::write(repo.join("candidate.rs"), "pinned candidate\n").unwrap();
    git(&repo, &["add", "candidate.rs"]);
    git(&repo, &["commit", "--quiet", "-m", "source"]);
    let revision = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("candidate.rs"), "later candidate\n").unwrap();

    let codex_inspection = [
        "--config",
        "features.shell_tool=true",
        "--config",
        "features.unified_exec=true",
    ];
    for (provider, name, args, inspection_args) in [
        (
            Provider::Codex,
            "codex",
            vec!["exec", "--json"],
            codex_inspection.to_vec(),
        ),
        (
            Provider::Claude,
            "claude",
            vec!["-p", "--tools", "default"],
            vec![],
        ),
        // Any provider whose executor declares `inspection_args` inspects
        // with its own CLI's native tools: the declared arguments reach its
        // argv, with the one generic instruction.
        (
            Provider::Gemini,
            "gemini",
            vec![],
            vec!["--native-inspection"],
        ),
        (Provider::Grok, "grok", vec![], vec!["--native-inspection"]),
        (Provider::Muse, "muse", vec![], vec!["--native-inspection"]),
    ] {
        let cli = temp.path().join(name);
        executable(&cli, NATIVE_PROVIDER);
        let host = InspectionHost {
            command: cli,
            args: args.into_iter().map(str::to_string).collect(),
            inspection_args: Some(inspection_args.into_iter().map(str::to_string).collect()),
        };
        let mut asset = pilot(provider);
        let ActivityV2Spec::AgentLoop(spec) = &mut asset else {
            panic!("agent loop")
        };
        // No proc.spawn grant is needed for provider-native inspection.
        spec.tool_disallow_list = None;
        spec.tools = vec!["orbit.task.show".into(), "orbit.search".into()];
        let audit = writer(temp.path());
        let outcome = dispatch_v2_activity(V2DispatchInput {
            activity_name: "pilot",
            spec: &asset,
            fs_profile: Some("reviewer"),
            input: json!({
                "task_ids": ["fixture-task"], "partition_index": 0,
                "workspace_path": repo, "base_branch": "agent-main",
                "inspection_revision": revision, "source_revision": revision,
            }),
            audit,
            run_id: "inspection-fixture",
            host: Some(&host),
        })
        .unwrap_or_else(|error| panic!("{name}: {error:?}"));
        assert!(outcome.success, "{name}: {:?}", outcome.message);
        assert_eq!(outcome.output["content"], "pinned candidate\n");
        assert_eq!(outcome.output["head"], revision);
        assert_eq!(outcome.output["matches"], "1:pinned candidate");
        let inspected = PathBuf::from(outcome.output["root"].as_str().unwrap());
        assert_ne!(
            inspected, repo,
            "inspection must use its private pinned checkout"
        );
        assert!(
            !inspected.exists(),
            "the invocation lease cleans its checkout"
        );
        assert_eq!(
            fs::read_to_string(repo.join("candidate.rs")).unwrap(),
            "later candidate\n"
        );
    }
}

#[test]
fn unavailable_inspection_surface_is_a_typed_non_retryable_dispatch_error() {
    let temp = tempfile::tempdir().unwrap();
    let calls = temp.path().join("calls");
    let cases = [
        // No CLI runtime exists for this provider, so no session can start.
        (
            Provider::OpenaiCompat,
            "openai_compat",
            None,
            Some("reviewer"),
        ),
        // An executor that declares no `inspection_args` never launches,
        // whatever its provider.
        (Provider::Gemini, "gemini", None, Some("reviewer")),
        (Provider::Claude, "claude", None, Some("reviewer")),
        (Provider::Codex, "codex", Some(vec![]), Some("implementer")),
    ];
    for (provider, name, inspection_args, profile) in cases {
        let cli = temp.path().join(name);
        executable(&cli, &format!("#!/bin/sh\ntouch '{}'\n", calls.display()));
        let host = InspectionHost {
            command: cli,
            args: Vec::new(),
            inspection_args,
        };
        let audit = writer(temp.path());
        let error = dispatch_v2_activity(V2DispatchInput {
            activity_name: "pilot",
            spec: &pilot(provider),
            fs_profile: profile,
            // Even non-Git pilots need a read surface.
            input: json!({"inspection_revision": null, "partition_index": 0}),
            audit: audit.clone(),
            run_id: "inspection-fixture",
            host: Some(&host),
        })
        .unwrap_err();
        assert!(
            matches!(&error, DispatchError::InspectionToolsUnavailable { provider, reason } if provider == name && !reason.is_empty()),
            "{error:?}"
        );
        assert!(
            error.is_non_retryable(),
            "configuration failures must not spend retries"
        );
        assert!(
            !error.allows_recovery(),
            "configuration needs correction before dispatch"
        );
        assert!(
            !calls.exists(),
            "a refused inspection configuration must never start a provider"
        );
        assert!(
            audit
                .events_snapshot()
                .unwrap()
                .iter()
                .all(|event| !matches!(event.kind, V2AuditEventKind::CliInvocationStarted { .. }))
        );
    }
}

// The inspection copy fetches from the source's object store with lazy
// fetching disabled in the uploader, so a blobless source whose promisor is
// reachable still cannot hand over a missing blob. Reading the object in the
// source first (what a direct object read does) hydrates it, after which the
// identical dispatch succeeds.
#[test]
fn blobless_source_inspection_needs_hydrated_objects_even_with_a_reachable_promisor() {
    let temp = tempfile::tempdir().unwrap();
    let upstream = temp.path().join("upstream");
    fs::create_dir(&upstream).unwrap();
    git(&upstream, &["init", "--quiet"]);
    git(&upstream, &["config", "uploadpack.allowFilter", "true"]);
    git(
        &upstream,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
    );
    fs::write(upstream.join("candidate.rs"), "pinned candidate\n").unwrap();
    git(&upstream, &["add", "candidate.rs"]);
    git(&upstream, &["commit", "--quiet", "-m", "source"]);
    let revision = git(&upstream, &["rev-parse", "HEAD"]);

    let repo = temp.path().join("repo");
    git(
        temp.path(),
        &[
            "-c",
            "protocol.file.allow=always",
            "clone",
            "--quiet",
            "--filter=blob:none",
            "--no-checkout",
            "--origin=upstream",
            &format!("file://{}", upstream.display()),
            "repo",
        ],
    );
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), revision);
    // The blob is absent locally while the promisor stays reachable.
    let absent = crate::git_test_support::command()
        .env("GIT_NO_LAZY_FETCH", "1")
        .current_dir(&repo)
        .args(["cat-file", "-e", &format!("{revision}:candidate.rs")])
        .status()
        .unwrap();
    assert!(
        !absent.success(),
        "the blob must be absent before hydration"
    );

    let cli = temp.path().join("claude");
    executable(&cli, NATIVE_PROVIDER);
    let host = InspectionHost {
        command: cli,
        args: ["-p", "--tools", "default"].map(str::to_string).to_vec(),
        inspection_args: Some(Vec::new()),
    };
    let mut asset = pilot(Provider::Claude);
    let ActivityV2Spec::AgentLoop(spec) = &mut asset else {
        panic!("agent loop")
    };
    spec.tool_disallow_list = None;
    spec.tools = vec!["orbit.task.show".into(), "orbit.search".into()];
    let dispatch = || {
        dispatch_v2_activity(V2DispatchInput {
            activity_name: "pilot",
            spec: &asset,
            fs_profile: Some("reviewer"),
            input: json!({
                "task_ids": ["fixture-task"], "partition_index": 0,
                "workspace_path": repo, "base_branch": "agent-main",
                "inspection_revision": revision, "source_revision": revision,
            }),
            audit: writer(temp.path()),
            run_id: "inspection-fixture",
            host: Some(&host),
        })
    };

    let error = dispatch().unwrap_err();
    assert!(
        !error.is_non_retryable(),
        "a missing object in the source stays retryable: {error:?}"
    );

    // A direct object read in the source lazily fetches from the promisor.
    assert_eq!(
        git(&repo, &["show", &format!("{revision}:candidate.rs")]),
        "pinned candidate"
    );
    let outcome = dispatch().unwrap();
    assert!(outcome.success, "{:?}", outcome.message);
    assert_eq!(outcome.output["content"], "pinned candidate\n");
    assert_eq!(outcome.output["head"], revision);
}

fn pilot(provider: Provider) -> ActivityV2Spec {
    let asset = load_activity_asset(include_str!(
        "../../../orbit-core/assets/activities/task_pilot.yaml"
    ))
    .unwrap();
    let ActivityV2Spec::AgentLoop(mut spec) = asset.spec.spec else {
        panic!("agent loop")
    };
    spec.provider = provider;
    spec.model = None;
    ActivityV2Spec::AgentLoop(spec)
}

fn writer(root: &Path) -> Arc<V2AuditWriter> {
    V2AuditWriter::with_disk_sinks(
        &root.join("audit"),
        Store::open_in_memory().unwrap(),
        "fixture",
        "inspection-fixture",
        "pilot",
        None,
    )
    .unwrap()
}

fn executable(path: &Path, body: &str) {
    fs::write(path, body).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

fn git(root: &Path, args: &[&str]) -> String {
    let mut command = crate::git_test_support::command();
    let output = command
        .current_dir(root)
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.test",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().into()
}

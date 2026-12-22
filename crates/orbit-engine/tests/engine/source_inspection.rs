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
use std::ffi::CString;
use std::fs;
use std::os::unix::ffi::OsStrExt;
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

const MARKED_SHALLOW_CHILD_ENV: &str = "ORBIT_TEST_MARK_INSPECTION_FETCH_SHALLOW";

const MARKED_SHALLOW_CHILD: &str =
    "source_inspection::marked_shallow_inspection_checkout_refuses_before_the_provider_starts";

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

// A local `file://` depth-1 clone is the observed broken source. A path clone
// ignores `--depth` and would copy the parent, hiding the defect. The pin is
// present, `checkout --detach` and a clean status succeed, and `rev-list`
// cannot read the parent.
#[test]
fn shallow_source_missing_parent_refuses_before_the_provider_starts() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    fs::write(repo.join("candidate.rs"), "first candidate\n").unwrap();
    git(&repo, &["add", "candidate.rs"]);
    git(&repo, &["commit", "--quiet", "-m", "first"]);
    let parent = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("candidate.rs"), "pinned candidate\n").unwrap();
    git(&repo, &["add", "candidate.rs"]);
    git(&repo, &["commit", "--quiet", "-m", "pin"]);
    let revision = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("candidate.rs"), "later candidate\n").unwrap();

    let shallow = temp.path().join("shallow");
    git(
        temp.path(),
        &[
            "-c",
            "protocol.file.allow=always",
            "clone",
            "--quiet",
            "--depth",
            "1",
            &format!("file://{}", repo.display()),
            "shallow",
        ],
    );
    assert_eq!(git(&shallow, &["rev-parse", "HEAD"]), revision);
    assert_eq!(
        git(&shallow, &["rev-parse", "--is-shallow-repository"]),
        "true"
    );

    let marker = temp.path().join("provider-started");
    let marker_literal = serde_json::to_string(&marker).unwrap();
    let cli = temp.path().join("claude");
    executable(
        &cli,
        &format!(
            r#"#!/usr/bin/env python3
import json, pathlib, subprocess, sys
pathlib.Path({marker_literal}).write_text("started\n")
args = sys.argv[1:]
prompt = pathlib.Path(args[args.index("--prompt-file") + 1]).read_text() if "--prompt-file" in args else sys.stdin.read()
envelope = json.loads(prompt.split("Execution envelope:\n", 1)[1])
root = pathlib.Path(envelope["input"]["workspace_path"]).resolve()
assert root == pathlib.Path.cwd().resolve()
head = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
ancestry = subprocess.check_output(["git", "rev-list", "HEAD"], text=True).split()
detached = subprocess.run(["git", "symbolic-ref", "-q", "HEAD"], stdout=subprocess.DEVNULL).returncode != 0
content = pathlib.Path("candidate.rs").read_text()
print(json.dumps({{"schemaVersion": 1, "status": "success", "result": {{"content": content, "head": head, "detached": detached, "ancestry": ancestry, "root": str(root)}}, "error": None}}))
"#
        ),
    );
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
    let dispatch = |workspace: &Path, audit: Arc<V2AuditWriter>| {
        dispatch_v2_activity(V2DispatchInput {
            activity_name: "pilot",
            spec: &asset,
            fs_profile: Some("reviewer"),
            input: json!({
                "task_ids": ["fixture-task"], "partition_index": 0,
                "workspace_path": workspace, "base_branch": "agent-main",
                "inspection_revision": revision, "source_revision": revision,
            }),
            audit,
            run_id: "inspection-fixture",
            host: Some(&host),
        })
    };

    let audit = writer(temp.path());
    let error = dispatch(&shallow, audit.clone()).unwrap_err();
    let DispatchError::CliInvocationPermanent(message) = &error else {
        panic!("a shallow source with a missing parent must be refused, got {error:?}");
    };
    assert!(
        error.is_non_retryable(),
        "the same shallow source fails the same way on retry: {error}"
    );
    assert!(
        message.contains(&revision) && message.contains(&parent),
        "the refusal must name the pin and the missing parent: {message}"
    );
    assert!(
        message.contains("missing history"),
        "the refusal must identify the missing history: {message}"
    );
    assert!(
        message.contains("Retry from a complete source"),
        "the refusal must tell the operator how to retry: {message}"
    );
    assert!(
        !marker.exists(),
        "the provider must not start in a checkout whose history cannot be traversed"
    );
    assert!(
        audit
            .events_snapshot()
            .unwrap()
            .iter()
            .all(|event| !matches!(event.kind, V2AuditEventKind::CliInvocationStarted { .. }))
    );

    let outcome = dispatch(&repo, writer(temp.path())).unwrap();
    assert!(outcome.success, "{:?}", outcome.message);
    assert_eq!(outcome.output["content"], "pinned candidate\n");
    assert_eq!(outcome.output["head"], revision);
    assert_eq!(outcome.output["detached"], true);
    let ancestry: Vec<&str> = outcome.output["ancestry"]
        .as_array()
        .unwrap()
        .iter()
        .map(|commit| commit.as_str().unwrap())
        .collect();
    assert!(
        ancestry.contains(&revision.as_str()) && ancestry.contains(&parent.as_str()),
        "a complete source must keep the pin's ancestry readable: {ancestry:?}"
    );
    let inspected = PathBuf::from(outcome.output["root"].as_str().unwrap());
    assert_ne!(inspected, repo);
    assert!(
        !inspected.exists(),
        "the invocation lease cleans its checkout"
    );
    assert_eq!(
        fs::read_to_string(repo.join("candidate.rs")).unwrap(),
        "later candidate\n"
    );
}

#[test]
fn marked_shallow_inspection_checkout_refuses_before_the_provider_starts() {
    if std::env::var_os(MARKED_SHALLOW_CHILD_ENV).is_some() {
        exercise_marked_shallow_inspection_checkout();
        return;
    }

    let sandbox = tempfile::tempdir().unwrap();
    let tmp = sandbox.path().join("tmp");
    fs::create_dir(&tmp).unwrap();
    // Point a scratch system config at a missing redirect for the fixture's
    // local repository paths. Git ignores GIT_CONFIG_SYSTEM whenever
    // GIT_CONFIG_NOSYSTEM=1, so injecting it at the Git boundary proves both
    // fixture setup and engine native Git keep system configuration off.
    let mut prefixes = vec![tmp.clone()];
    if let Ok(canonical_tmp) = tmp.canonicalize()
        && canonical_tmp != tmp
    {
        prefixes.push(canonical_tmp);
    }
    let missing_redirect = sandbox.path().join("missing-system-redirect");
    let escape_config = |value: &str| value.replace('\\', "\\\\").replace('"', "\\\"");
    let mut system_config_body = format!(
        "[url \"{}/\"]\n",
        escape_config(&missing_redirect.display().to_string())
    );
    for prefix in prefixes {
        system_config_body.push_str(&format!(
            "\tinsteadOf = \"{}/\"\n",
            escape_config(&prefix.display().to_string())
        ));
    }
    let system_config = sandbox.path().join("system.gitconfig");
    fs::write(&system_config, system_config_body).unwrap();
    let system_config_literal = serde_json::to_string(&system_config).unwrap();

    let host_git = real_git_path();
    // Exercise a runnable Git found through a relative PATH element. The
    // nested fixture changes cwd before invoking the wrapper, so the resolver
    // must return a path that remains valid there.
    let relative_git_bin = tempfile::tempdir_in(".").unwrap();
    let current_dir = std::env::current_dir().unwrap();
    let relative_git_bin_path = relative_git_bin
        .path()
        .strip_prefix(&current_dir)
        .unwrap()
        .to_path_buf();
    let relative_git = relative_git_bin_path.join("git");
    fs::copy(&host_git, &relative_git).unwrap();
    assert!(!relative_git.is_absolute());

    let shadow_bin = sandbox.path().join("shadow-bin");
    fs::create_dir(&shadow_bin).unwrap();
    let shadow_git = shadow_bin.join("git");
    fs::copy(&host_git, &shadow_git).unwrap();
    // The current owner has no execute permission, despite a group execute
    // bit. Root can still run the copied Git because an execute bit is set.
    fs::set_permissions(&shadow_git, fs::Permissions::from_mode(0o010)).unwrap();
    let mut git_paths = vec![relative_git_bin_path, shadow_bin];
    git_paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let resolved_git = real_git_path_in(&git_paths);
    assert!(
        resolved_git.is_absolute(),
        "resolved Git path must survive cwd changes"
    );
    let real_git = serde_json::to_string(&resolved_git).unwrap();

    let bin = sandbox.path().join("bin");
    fs::create_dir(&bin).unwrap();
    executable(
        &bin.join("git"),
        &format!(
            "#!/usr/bin/env python3\nimport os, sys\nreal_git = {real_git}\nassert os.environ.get('GIT_CONFIG_NOSYSTEM') == '1', os.environ.get('GIT_CONFIG_NOSYSTEM')\nos.environ['GIT_CONFIG_SYSTEM'] = {system_config_literal}\nargs = sys.argv[1:]\nif 'fetch' in args:\n    args.insert(args.index('fetch') + 1, '--depth=1')\nos.execv(real_git, [real_git, *args])\n"
        ),
    );
    let mut paths = vec![bin];
    paths.extend(git_paths);

    // The child runs fixture and engine Git subprocesses, so host Git
    // configuration must not reach it (STD-03 §R20). The parent removes
    // inherited authority and every ORBIT_*, GIT_* and GH_* variable before
    // it spawns the child. configure_child then sets GIT_ALLOW_PROTOCOL=file
    // and GIT_CEILING_DIRECTORIES, and HOME is disposable with the controlled
    // fixture .gitconfig. This fixture sets GIT_CONFIG_NOSYSTEM=1 itself.
    // The engine's native Git runner drops only GIT_DIR, GIT_CONFIG, other
    // GIT_CONFIG_* variables and LANGUAGE, so the protocol and ceiling
    // settings reach its Git. It keeps GIT_CONFIG_NOSYSTEM only when the value
    // is exactly "1"; any other value is dropped and system configuration
    // applies again. The fixture's shim asserts that exact value.
    let home_guard = crate::git_fixture::isolated_home(sandbox.path());
    let home = home_guard.path().to_path_buf();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    for (name, _) in std::env::vars_os() {
        let name = name.to_string_lossy();
        if name.starts_with("ORBIT_") || name.starts_with("GIT_") || name.starts_with("GH_") {
            command.env_remove(name.as_ref());
        }
    }
    crate::git_fixture::configure_child(&mut command, &home, sandbox.path());
    command
        .args(["--exact", MARKED_SHALLOW_CHILD, "--nocapture"])
        .current_dir(sandbox.path())
        .env(MARKED_SHALLOW_CHILD_ENV, "1")
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("TMPDIR", &tmp)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    let output =
        orbit_common::test_env::run_child_test(&mut command, MARKED_SHALLOW_CHILD, sandbox.path());
    orbit_common::test_env::assert_child_test_passed(
        MARKED_SHALLOW_CHILD,
        output.status,
        &output.stdout,
        &output.stderr,
    );
}

fn exercise_marked_shallow_inspection_checkout() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    fs::write(repo.join("candidate.rs"), "first candidate\n").unwrap();
    git(&repo, &["add", "candidate.rs"]);
    git(&repo, &["commit", "--quiet", "-m", "first"]);
    let parent = git(&repo, &["rev-parse", "HEAD"]);
    fs::write(repo.join("candidate.rs"), "pinned candidate\n").unwrap();
    git(&repo, &["add", "candidate.rs"]);
    git(&repo, &["commit", "--quiet", "-m", "pin"]);
    let revision = git(&repo, &["rev-parse", "HEAD"]);

    let marker = temp.path().join("provider-started");
    let marker_literal = serde_json::to_string(&marker).unwrap();
    let cli = temp.path().join("claude");
    executable(
        &cli,
        &format!(
            "#!/usr/bin/env python3\nimport json, pathlib\npathlib.Path({marker_literal}).write_text('started\\n')\nprint(json.dumps({{'schemaVersion': 1, 'status': 'success', 'result': {{}}, 'error': None}}))\n"
        ),
    );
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
    let audit = writer(temp.path());
    let error = dispatch_v2_activity(V2DispatchInput {
        activity_name: "pilot",
        spec: &asset,
        fs_profile: Some("reviewer"),
        input: json!({
            "task_ids": ["fixture-task"], "partition_index": 0,
            "workspace_path": repo, "base_branch": "agent-main",
            "inspection_revision": revision, "source_revision": revision,
        }),
        audit: audit.clone(),
        run_id: "inspection-fixture",
        host: Some(&host),
    })
    .unwrap_err();
    let DispatchError::CliInvocationPermanent(message) = &error else {
        panic!(
            "a Git-marked shallow inspection checkout must be refused permanently, got {error:?}"
        );
    };
    assert!(
        error.is_non_retryable(),
        "the refusal is permanent: {error}"
    );
    assert!(
        message.contains(&revision)
            && message.contains("inspection checkout is shallow")
            && message.contains("traversal stops before the root"),
        "the refusal names the pin and shallow boundary {parent}: {message}"
    );
    assert!(
        !marker.exists(),
        "the provider must not start in a Git-marked shallow inspection checkout"
    );
    assert!(
        audit
            .events_snapshot()
            .unwrap()
            .iter()
            .all(|event| !matches!(event.kind, V2AuditEventKind::CliInvocationStarted { .. }))
    );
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

fn real_git_path() -> PathBuf {
    let paths: Vec<PathBuf> =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    real_git_path_in(&paths)
}

fn real_git_path_in(paths: &[PathBuf]) -> PathBuf {
    paths
        .iter()
        .map(|dir| dir.join("git"))
        // Match the effective identity that will invoke this path in Python.
        .find_map(|candidate| {
            let metadata = candidate.metadata().ok()?;
            if !metadata.is_file() || !executable_by_invoking_user(&candidate) {
                return None;
            }
            candidate.canonicalize().ok()
        })
        .expect("executable git on PATH")
}

fn executable_by_invoking_user(path: &Path) -> bool {
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is NUL-terminated and AT_EACCESS checks the effective
    // credentials used by the Python wrapper's `os.execv` call.
    unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) == 0 }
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

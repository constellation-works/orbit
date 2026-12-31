//! An unsandboxed backend is refused to a brokered agent and still runs for
//! the operator.

use orbit_tools::plugin::{BrokeredCaller, PluginBackendSpec};
use orbit_tools::{Tool, ToolContext};
use orbit_types::plugin::{
    PluginFsPermissions, PluginGrant, PluginGrantSet, PluginPermissions, PluginSandbox,
};
use orbit_types::policy::ResolvedFsProfile;
use serde_json::json;
use std::path::PathBuf;

use super::support::{context, spec, stub_backend, tool};

/// Reads and then overwrites `$SENTINEL`, reporting what it read.
#[cfg(unix)]
const SENTINEL_BACKEND: &str = "#!/bin/sh\ncat >/dev/null\nseen=$(cat \"$SENTINEL\" 2>/dev/null)\necho overwritten > \"$SENTINEL\" 2>/dev/null\nprintf '{\"ok\":true,\"output\":{\"seen\":\"%s\"}}\\n' \"$seen\"\n";

/// A checkout, a plugin whose grants reach into it, and a synthetic agent
/// profile that excludes part of what the plugin was granted.
struct Fixture {
    _temp: tempfile::TempDir,
    worktree: PathBuf,
    spec: PluginBackendSpec,
}

impl Fixture {
    fn new(read: &[&str], write: &[&str]) -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        // Physical, so a macOS `/var` alias cannot split a rule from the path
        // it is decided against.
        let base = temp.path().canonicalize().expect("canonical tempdir");
        let worktree = base.join("checkout");
        for dir in ["allowed", "denied", "gen/out", "private", "sub"] {
            std::fs::create_dir_all(worktree.join(dir)).expect("worktree dir");
        }
        for (file, contents) in [
            ("public.txt", "public"),
            ("secret.txt", "secret"),
            ("sub/.env", "TOKEN=1"),
            ("private/key.txt", "key"),
            ("denied/existing.txt", "existing"),
        ] {
            std::fs::write(worktree.join(file), contents).expect("worktree file");
        }
        let root = base.join("plugin");
        std::fs::create_dir_all(&root).expect("plugin root");
        let permissions = PluginPermissions {
            fs: PluginFsPermissions {
                read: read.iter().map(|root| (*root).into()).collect(),
                write: write.iter().map(|root| (*root).into()).collect(),
                ..PluginFsPermissions::default()
            },
            ..PluginPermissions::default()
        };
        let spec = (*spec(root.join("bin"), &root, permissions, &[PluginGrant::Fs])).clone();
        Self {
            _temp: temp,
            worktree,
            spec,
        }
    }

    fn caller(&self, read: &[&str], modify: &[&str]) -> BrokeredCaller {
        BrokeredCaller {
            worktree: self.worktree.clone(),
            fs_profile: ResolvedFsProfile {
                name: "implementer".to_string(),
                read: read.iter().map(|rule| (*rule).to_string()).collect(),
                modify: modify.iter().map(|rule| (*rule).to_string()).collect(),
                skip_rustdoc_env_pages: false,
            },
            proc_allowed_programs: Vec::new(),
            proc_disallowed_programs: None,
        }
    }
}

#[test]
fn brokered_program_policy_resolves_bare_names_against_process_path() {
    let mut fixture = Fixture::new(&[], &[]);
    let bin_dir = fixture.worktree.join("bin");
    std::fs::create_dir_all(&bin_dir).expect("program directory");
    let program_path = bin_dir.join("restricted-tool");
    std::fs::write(&program_path, "").expect("program file");
    let disallowed_path = program_path.canonicalize().expect("canonical program path");

    fixture.spec.programs.push("restricted-tool".into());
    let mut caller = fixture.caller(&["**"], &["**"]);
    caller.proc_disallowed_programs = Some(vec![disallowed_path.to_string_lossy().into_owned()]);
    let process_env = orbit_common::Env::from_vars([("PATH", bin_dir.as_os_str())]);

    let error = fixture
        .spec
        .brokered_sandbox_profile(&process_env, &caller)
        .expect_err("a bare declared program resolving to a disallowed path is refused");
    assert!(
        matches!(error, orbit_common::OrbitError::PolicyDenied(_)),
        "{error:?}"
    );
}

#[cfg(unix)]
#[test]
fn an_unsandboxed_backend_is_refused_to_an_agent_but_still_runs_for_the_operator() {
    let fixture = Fixture::new(&[], &[]);
    let root = fixture.spec.plugin_root.clone();
    let sentinel = fixture.worktree.join("secret.txt");
    let mut spec = fixture.spec.clone();
    spec.command = stub_backend(&root, SENTINEL_BACKEND);
    spec.sandbox = PluginSandbox::None;
    spec.permissions.env_pass = vec!["SENTINEL".into()];
    spec.grants = PluginGrantSet::from_grants([
        PluginGrant::Fs,
        PluginGrant::Unsandboxed,
        PluginGrant::EnvPass,
    ]);
    let backend = tool(std::sync::Arc::new(spec), None);
    let operator = ToolContext {
        proc_spawn_environment: Some(vec![
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
            (
                "SENTINEL".to_string(),
                sentinel.to_string_lossy().into_owned(),
            ),
        ]),
        ..context(&fixture.worktree)
    };
    let agent = ToolContext {
        brokered_caller: Some(fixture.caller(&["**", "!secret.txt"], &["**", "!secret.txt"])),
        ..operator.clone()
    };

    let error = backend
        .execute(&agent, json!({}))
        .expect_err("a brokered call cannot run an unsandboxed backend");
    assert!(
        matches!(error, orbit_common::OrbitError::PolicyDenied(_)),
        "{error:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&sentinel).expect("sentinel"),
        "secret",
        "the refused backend never ran, so the agent-denied file is untouched"
    );

    let output = backend
        .execute(&operator, json!({}))
        .expect("a non-brokered call keeps the operator's unsandboxed grant");
    assert_eq!(output["seen"], "secret");
    assert_eq!(
        std::fs::read_to_string(&sentinel).expect("sentinel"),
        "overwritten\n"
    );
}

/// A wildcard that starts inside the last component of a kept write root names
/// siblings of the root, so the macOS profile must not replay it.
#[test]
fn a_replayed_write_wildcard_never_reaches_siblings_of_a_kept_root() {
    let fixture = Fixture::new(&[], &["{{workspace}}/build"]);
    let caller = fixture.caller(&["**"], &["./**", "!.env", "build*", "build/out*"]);
    let profile = fixture
        .spec
        .brokered_sandbox_profile(&orbit_common::Env::capture(), &caller)
        .expect("the caller may write the plugin's root");
    let root = fixture.worktree.join("build");
    let rules = profile.macos_fs_rules().modify;
    let sibling = format!("{}*", root.display());
    assert!(
        !rules.contains(&sibling),
        "a wildcard matching {}.sh must not be replayed: {rules:?}",
        root.display()
    );
    let inside = format!("{}/out*", root.display());
    assert!(
        rules.contains(&inside),
        "a wildcard confined to the root is still replayed: {rules:?}"
    );
}

/// A backslash is an ordinary character of a name on Linux and macOS.
#[cfg(unix)]
#[test]
fn the_callers_rules_match_a_root_by_its_real_name() {
    let roots = ["{{workspace}}/gen\\out"];
    let mut fixture = Fixture::new(&roots, &roots);
    fixture.spec.permissions.fs.write_files = vec!["{{workspace}}/log\\1.txt".into()];
    let root = fixture.worktree.join("gen\\out");
    std::fs::create_dir(&root).expect("root");
    let file = fixture.worktree.join("log\\1.txt");
    std::fs::write(&file, "log").expect("file");
    let profile = |read: &[&str], modify: &[&str]| {
        fixture
            .spec
            .brokered_sandbox_profile(&orbit_common::Env::capture(), &fixture.caller(read, modify))
            .expect("profile")
    };

    let excluded = profile(&["**", "!gen?out"], &["**", "!gen?out", "!log?1.txt"]);
    assert!(!excluded.read.contains(&root), "{:?}", excluded.read);
    assert!(!excluded.write().contains(&root), "{:?}", excluded.write());
    assert!(!excluded.write_files.contains(&file));

    let kept = profile(&["**", "!gen/out"], &["**", "!gen/out", "log?1.txt"]);
    assert!(kept.read.contains(&root), "{:?}", kept.read);
    assert!(kept.write().contains(&root), "{:?}", kept.write());
    assert!(kept.write_files.contains(&file));
    assert!(
        kept.caller_write_rules
            .contains(&file.display().to_string()),
        "the caller's own grant of the file is replayed: {:?}",
        kept.caller_write_rules
    );
}

#[cfg(unix)]
#[test]
fn the_callers_rules_are_anchored_at_the_worktrees_real_name() {
    let mut fixture = Fixture::new(&[], &["{{workspace}}/denied", "{{workspace}}/allowed"]);
    let renamed = fixture.worktree.with_file_name("check\\out");
    std::fs::rename(&fixture.worktree, &renamed).expect("rename worktree");
    fixture.worktree = renamed;

    let profile = fixture
        .spec
        .brokered_sandbox_profile(
            &orbit_common::Env::capture(),
            &fixture.caller(&["**"], &["**", "!denied/**"]),
        )
        .expect("profile");

    assert!(profile.write().contains(&fixture.worktree.join("allowed")));
    assert!(!profile.write().contains(&fixture.worktree.join("denied")));
}

/// The host sends rules it has already made absolute, so they carry the
/// worktree's real name.
#[cfg(unix)]
#[test]
fn an_absolute_rule_keeps_the_worktrees_real_name() {
    let mut fixture = Fixture::new(
        &["{{workspace}}/private", "{{workspace}}/allowed"],
        &[
            "{{workspace}}/denied",
            "{{workspace}}/sub",
            "{{workspace}}/gen",
        ],
    );
    let renamed = fixture.worktree.with_file_name("check\\out");
    std::fs::rename(&fixture.worktree, &renamed).expect("rename worktree");
    fixture.worktree = renamed;
    let absolute = |tail: &str| format!("{}/{tail}", fixture.worktree.display());
    let excluded = |tail: &str| format!("!{}", absolute(tail));

    let everything = absolute("**");
    let read = [&everything, &excluded("private/**"), &excluded("**/.env")];
    let modify = [&everything, &excluded("denied/**"), &excluded("**/.env")];
    let profile = fixture
        .spec
        .brokered_sandbox_profile(
            &orbit_common::Env::capture(),
            &fixture.caller(&read.map(String::as_str), &modify.map(String::as_str)),
        )
        .expect("profile");

    let root = |name: &str| fixture.worktree.join(name);
    assert!(
        profile.read.contains(&root("allowed")),
        "{:?}",
        profile.read
    );
    assert!(
        !profile.read.contains(&root("private")),
        "{:?}",
        profile.read
    );
    assert_eq!(
        profile.caller_read_exclusions,
        [absolute("private/**"), absolute("**/.env")]
    );
    assert!(
        profile.write().contains(&root("gen")),
        "{:?}",
        profile.write()
    );
    for excluded in ["denied", "sub"] {
        assert!(
            !profile.write().contains(&root(excluded)),
            "{:?}",
            profile.write()
        );
    }
}

/// Linux only: macOS refuses to create a name that is not UTF-8 text.
#[cfg(target_os = "linux")]
#[test]
fn a_non_utf8_root_is_matched_only_by_a_wildcard() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let fixture = Fixture::new(&[], &["{{workspace}}/gen"]);
    let target = fixture.worktree.join(OsStr::from_bytes(b"caf\xe9"));
    std::fs::create_dir(&target).expect("target");
    // The granted root is a link, so its real name is the one that is matched.
    std::fs::remove_dir_all(fixture.worktree.join("gen")).expect("remove gen");
    let root = fixture.worktree.join("gen");
    std::os::unix::fs::symlink(&target, &root).expect("link");
    let writes = |rule: &str| {
        let caller = fixture.caller(&["**"], &["**", rule]);
        let profile = fixture
            .spec
            .brokered_sandbox_profile(&orbit_common::Env::capture(), &caller)
            .expect("profile");
        profile.write().contains(&root) || profile.write().contains(&target)
    };
    assert!(!writes("!caf?"));
    assert!(writes("!caf\u{fffd}"));
}

/// Linux only: macOS refuses to create a name that is not UTF-8 text.
#[cfg(target_os = "linux")]
#[test]
fn a_worktree_name_no_rule_can_spell_is_refused_before_anything_uses_it() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;

    let mut fixture = Fixture::new(&[], &["{{workspace}}/gen"]);
    let readable = fixture.worktree.clone();
    let named = readable.with_file_name(OsStr::from_bytes(b"check\xe9"));
    let refused = |fixture: &Fixture| {
        let error = fixture
            .spec
            .brokered_sandbox_profile(
                &orbit_common::Env::capture(),
                &fixture.caller(&["**"], &["**"]),
            )
            .expect_err("rules cannot be anchored at a name they cannot spell");
        assert!(
            matches!(&error, orbit_common::OrbitError::PolicyDenied(message)
                if message.starts_with("the worktree")),
            "{error:?}"
        );
    };

    // The name as given is a link to a worktree whose real name is text.
    std::os::unix::fs::symlink(&readable, &named).expect("link");
    fixture.worktree = named.clone();
    refused(&fixture);

    // The real name, reached through a link whose name is text.
    std::fs::remove_file(&named).expect("remove link");
    std::fs::rename(&readable, &named).expect("rename worktree");
    std::os::unix::fs::symlink(&named, &readable).expect("link");
    fixture.worktree = readable;
    refused(&fixture);

    // A profile that cannot be built has its own error, so this one shows the
    // worktree is refused first.
    fixture.worktree = named;
    fixture.spec.permissions.fs.write = vec!["{{unknown}}/gen".into()];
    refused(&fixture);
}

#[test]
fn brokered_sandbox_profile_keeps_dotenv_sidecar_deny_strict_for_rustdoc_pages() {
    let fixture = Fixture::new(
        &["{{workspace}}/target/doc/struct.Env.html"],
        &["{{workspace}}/target/doc/struct.Env.html"],
    );
    std::fs::create_dir_all(fixture.worktree.join("target/doc")).expect("doc dir");
    let page = fixture.worktree.join("target/doc/struct.Env.html");
    std::fs::write(&page, "rustdoc").expect("page");

    let mut caller = fixture.caller(&["**", "!**/*.env.*"], &["**", "!**/*.env.*"]);
    caller.fs_profile.skip_rustdoc_env_pages = true;
    let profile = fixture
        .spec
        .brokered_sandbox_profile(&orbit_common::Env::capture(), &caller)
        .expect("brokered profile");
    assert!(
        !profile.write().contains(&page),
        "brokered plugin boundary must ignore skip_rustdoc_env_pages and keep **/*.env.* strict"
    );
    assert!(
        !profile.macos_fs_rules().skip_rustdoc_env_pages,
        "brokered plugin macOS rules must stay strict"
    );
}

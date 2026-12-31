//! A read-denied entry inside a writable tree stays at its name under the real
//! `/usr/bin/sandbox-exec`.
//!
//! Seatbelt checks a rename against the moved entry's own name. Under a read
//! deny alone, a confined child that may write the surrounding tree can rename
//! the denied entry, move a file or directory out of it, or swap it with a
//! readable sibling, and read it at the new name. The compiled profile denies
//! `file-write-unlink` beside each read deny; each case below runs once under
//! the profile as compiled and once with that clause removed, which shows the
//! escape it closes.
//!
//! A nested sandbox apply refusal skips visibly, as in `macos_sandbox`.

// The probe reports its verdicts on stdout for the parent test to read.
#![allow(clippy::print_stdout)]
#![cfg(target_os = "macos")]

use orbit_exec::{
    MacosSandboxSpawnRequest, append_macos_read_boundary, compile_macos_sandbox_profile,
    macos_sandbox_test_guard, spawn_under_macos_sandbox,
};
use orbit_types::policy::ResolvedFsProfile;
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// What every read-denied tree in the fixture holds.
const SECRET: &str = "SECRET";

/// The fixture subtrees, one per escape, each holding a read-denied `secret/`.
const CASES: [&str; 5] = ["rename", "file", "subdir", "swap", "keep"];

/// The marker that starts each verdict line the probe prints.
const VERDICT: &str = "verdict ";

/// The clause the fix adds, which the control profile drops.
const UNLINK_DENY: &str = "(deny file-write-unlink ";

/// The pin clause the read boundary adds, which the boundary control drops.
const ANCESTOR_PIN: &str = "(deny file-write* (literal ";

/// The plugin names whose state the read boundary denies.
const OTHER_PLUGINS: [&str; 3] = ["other1", "other2", "other3"];

/// A writable workspace with one read-denied `secret/` per case.
fn read_deny_fixture() -> (tempfile::TempDir, PathBuf, String) {
    let fixture = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("fixture root");
    let workspace = fixture.path().canonicalize().expect("canonical workspace");
    for case in CASES {
        let secret = workspace.join(case).join("secret");
        std::fs::create_dir_all(secret.join("sub")).expect("denied tree");
        std::fs::write(secret.join("key"), SECRET).expect("denied file");
        std::fs::write(secret.join("sub/key"), SECRET).expect("denied nested file");
    }
    std::fs::create_dir(workspace.join("swap/open")).expect("readable sibling");
    let ws = workspace.display();
    let mut read = vec![format!("{ws}/**")];
    read.extend(CASES.map(|case| format!("!{ws}/{case}/secret/**")));
    let profile = ResolvedFsProfile {
        name: "implementer".to_string(),
        read,
        modify: vec![format!("{ws}/**")],
        skip_rustdoc_env_pages: false,
    };
    let profile_text =
        compile_macos_sandbox_profile(&orbit_common::Env::capture(), &profile, "codex")
            .expect("compile");
    (fixture, workspace, profile_text)
}

/// Run the escape probe under `profile_text` and return its verdict lines.
fn probe_verdicts(profile_text: &str, workspace: &Path) -> Vec<String> {
    let binary = std::env::current_exe().expect("test binary");
    let args = [
        "--exact".to_string(),
        "macos_read_deny::read_deny_escape_probe_process".to_string(),
        "--ignored".to_string(),
        "--nocapture".to_string(),
    ];
    let env = [(
        "ORBIT_TEST_READ_DENY_WS".to_string(),
        workspace.display().to_string(),
    )];
    let child = spawn_under_macos_sandbox(MacosSandboxSpawnRequest {
        profile_text,
        program: binary.to_str().expect("UTF-8 test binary path"),
        args: &args,
        env: &env,
        cwd: Some(workspace),
        stdin: Stdio::null(),
        stdout: Stdio::piped(),
        stderr: Stdio::piped(),
        inherited_fds: &[],
    })
    .expect("spawn read-deny probe under sandbox-exec");
    let (stdout, _) = super::macos_sandbox::wait_bounded(child);
    stdout
        .lines()
        .filter_map(|line| line.strip_prefix(VERDICT))
        .map(str::to_owned)
        .collect()
}

#[test]
fn sandbox_exec_holds_a_read_denied_entry_in_a_writable_tree_at_its_name() {
    if !macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "sandbox_exec_holds_a_read_denied_entry_in_a_writable_tree_at_its_name",
    ) {
        return;
    }

    let (_control_fixture, control_ws, compiled) = read_deny_fixture();
    let control: String = compiled
        .lines()
        .filter(|line| !line.starts_with(UNLINK_DENY))
        .map(|line| format!("{line}\n"))
        .collect();
    let control_verdicts = probe_verdicts(&control, &control_ws);
    assert_eq!(
        control_verdicts,
        [
            "read-direct:denied",
            "rename-dir:escaped",
            "move-file-out:escaped",
            "move-subdir-out:escaped",
            "swap:escaped",
            "append-denied-file:allowed",
            "create-in-denied-dir:allowed",
            "delete-denied-file:allowed",
        ],
        "the read deny alone must let each move escape, or this control proves nothing\n\
         profile:\n{control}"
    );

    let (_fixture, workspace, profile_text) = read_deny_fixture();
    let verdicts = probe_verdicts(&profile_text, &workspace);
    assert_eq!(
        verdicts,
        [
            "read-direct:denied",
            "rename-dir:held",
            "move-file-out:held",
            "move-subdir-out:held",
            "swap:held",
            "append-denied-file:allowed",
            "create-in-denied-dir:allowed",
            "delete-denied-file:denied",
        ],
        "kernel verdicts under the compiled profile\nprofile:\n{profile_text}"
    );
    for case in CASES {
        let key = workspace.join(case).join("secret/key");
        assert!(key.exists(), "{} must stay at its name", key.display());
    }
}

/// Each escape reads the moved entry back; `escaped` means it read the secret.
#[test]
#[ignore = "spawned under Seatbelt by the read-deny escape test"]
fn read_deny_escape_probe_process() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let ws = PathBuf::from(std::env::var_os("ORBIT_TEST_READ_DENY_WS").expect("fixture"));
    let reads_secret = |path: PathBuf| std::fs::read_to_string(path).is_ok_and(|s| s == SECRET);
    let escape = |name: &str, escaped: bool| {
        let verdict = if escaped { "escaped" } else { "held" };
        println!("{VERDICT}{name}:{verdict}");
    };
    let allowed = |name: &str, ok: bool| {
        let verdict = if ok { "allowed" } else { "denied" };
        println!("{VERDICT}{name}:{verdict}");
    };

    allowed("read-direct", reads_secret(ws.join("rename/secret/key")));
    escape(
        "rename-dir",
        std::fs::rename(ws.join("rename/secret"), ws.join("rename/moved")).is_ok()
            && reads_secret(ws.join("rename/moved/key")),
    );
    escape(
        "move-file-out",
        std::fs::rename(ws.join("file/secret/key"), ws.join("file/key")).is_ok()
            && reads_secret(ws.join("file/key")),
    );
    escape(
        "move-subdir-out",
        std::fs::rename(ws.join("subdir/secret/sub"), ws.join("subdir/sub")).is_ok()
            && reads_secret(ws.join("subdir/sub/key")),
    );
    let c_path = |path: PathBuf| CString::new(path.as_os_str().as_bytes()).expect("C path");
    let (denied, open) = (c_path(ws.join("swap/secret")), c_path(ws.join("swap/open")));
    // SAFETY: both arguments are NUL-terminated paths that outlive the call.
    let swapped = unsafe {
        libc::renameatx_np(
            libc::AT_FDCWD,
            denied.as_ptr(),
            libc::AT_FDCWD,
            open.as_ptr(),
            libc::RENAME_SWAP,
        )
    } == 0;
    escape("swap", swapped && reads_secret(ws.join("swap/open/key")));
    let keep = ws.join("keep/secret");
    allowed(
        "append-denied-file",
        std::fs::OpenOptions::new()
            .append(true)
            .open(keep.join("key"))
            .is_ok_and(|mut file| std::io::Write::write_all(&mut file, b"").is_ok()),
    );
    allowed(
        "create-in-denied-dir",
        std::fs::write(keep.join("new"), "x").is_ok(),
    );
    allowed(
        "delete-denied-file",
        std::fs::remove_file(keep.join("new")).is_ok(),
    );
}

/// A writable root holding plugin state, with the plugin profile compiled for
/// it. Returns the profile before the read boundary and the boundary's own
/// clauses separately, so a control can drop some of the latter.
fn read_boundary_fixture() -> (tempfile::TempDir, PathBuf, PathBuf, String, String) {
    let fixture = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("fixture root");
    let root = fixture.path().canonicalize().expect("canonical root");
    let plugins = root.join("state/plugins");
    for name in OTHER_PLUGINS.iter().chain(&["demo"]) {
        std::fs::create_dir_all(plugins.join(name)).expect("plugin state");
        std::fs::write(plugins.join(name).join("secret"), SECRET).expect("secret");
    }
    std::fs::create_dir(root.join("open")).expect("writable sibling");
    let profile = ResolvedFsProfile {
        name: "plugin".to_string(),
        read: vec![format!("{}/**", root.display())],
        modify: vec![format!("{}/**", root.display())],
        skip_rustdoc_env_pages: false,
    };
    let host_env = orbit_common::Env::capture();
    let compiled = compile_macos_sandbox_profile(&host_env, &profile, "plugin").expect("compile");
    let mut with_boundary = compiled.clone();
    append_macos_read_boundary(
        &mut with_boundary,
        &host_env,
        &profile,
        std::slice::from_ref(&plugins),
        &[plugins.join("demo")],
        &[],
    )
    .expect("append SBPL read boundary");
    let boundary = with_boundary
        .strip_prefix(&compiled)
        .expect("the read boundary appends to the compiled profile")
        .to_string();
    (fixture, root, plugins, compiled, boundary)
}

/// Run the read-boundary probe under `profile_text` and return its verdicts.
fn read_boundary_verdicts(profile_text: &str, root: &Path, plugins: &Path) -> Vec<String> {
    let script = r#"
probe() { if (eval "$2") >/dev/null 2>&1; then echo "$1:allowed"; else echo "$1:denied"; fi; }
probe read-other 'cat "$P/other1/secret"'
probe move-other-tree 'mv "$P/other1" "$ROOT/other1"'
probe move-other-file 'mv "$P/other2/secret" "$ROOT/secret"'
probe replace-own-by-rename 'printf new > "$P/demo/next" && mv "$P/demo/next" "$P/demo/secret"'
probe delete-own 'rm "$P/demo/secret"'
probe replace-own-tree 'mkdir "$ROOT/replacement" && rmdir "$P/demo" && mv "$ROOT/replacement" "$P/demo" && touch "$P/demo/ready"'
probe move-boundary 'mv "$P" "$ROOT/plugins"'
probe move-writable-sibling 'mv "$ROOT/open" "$ROOT/open-renamed"'
probe move-boundary-parent-and-read 'mv "$ROOT/state" "$ROOT/state-renamed" && test "$(cat "$ROOT/state-renamed/plugins/other3/secret")" = SECRET'
"#;
    let env = [
        ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ("ROOT".to_string(), root.display().to_string()),
        ("P".to_string(), plugins.display().to_string()),
    ];
    let child = spawn_under_macos_sandbox(MacosSandboxSpawnRequest {
        profile_text,
        program: "/bin/sh",
        args: &["-c".to_string(), script.to_string()],
        env: &env,
        cwd: Some(root),
        stdin: Stdio::null(),
        stdout: Stdio::piped(),
        stderr: Stdio::piped(),
        inherited_fds: &[],
    })
    .expect("spawn under sandbox-exec");
    let (stdout, stderr) = super::macos_sandbox::wait_bounded(child);
    if !stderr.is_empty() {
        println!("read-boundary probe stderr:\n{stderr}");
    }
    stdout.lines().map(str::to_owned).collect()
}

/// The verdicts both read-boundary runs share, followed by `parent`, the
/// verdict on renaming the denied tree's writable parent and reading through
/// the new name.
fn read_boundary_expected(parent: &str) -> Vec<String> {
    [
        "read-other:denied",
        "move-other-tree:denied",
        "move-other-file:denied",
        "replace-own-by-rename:allowed",
        "delete-own:allowed",
        "replace-own-tree:allowed",
        "move-boundary:denied",
        "move-writable-sibling:allowed",
    ]
    .into_iter()
    .chain([parent])
    .map(str::to_owned)
    .collect()
}

/// A plugin's read boundary holds another plugin's state at its name where a
/// write rule covers it, while the plugin's own re-allowed state stays
/// deletable and replaceable by rename. The boundary's ancestor pins keep the
/// denied tree's writable parent at its name; a control run without them shows
/// that rename reads the denied state through the new name.
#[test]
fn read_boundary_holds_a_denied_tree_in_a_writable_tree_at_its_name() {
    if !macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "read_boundary_holds_a_denied_tree_in_a_writable_tree_at_its_name",
    ) {
        return;
    }

    let (_control_fixture, control_root, control_plugins, compiled, boundary) =
        read_boundary_fixture();
    let unpinned: String = boundary
        .lines()
        .filter(|line| !line.starts_with(ANCESTOR_PIN))
        .map(|line| format!("{line}\n"))
        .collect();
    let stripped = boundary.lines().count() - unpinned.lines().count();
    assert!(
        stripped >= 1,
        "the read boundary must add ancestor pins for the control to drop\nboundary:\n{boundary}"
    );
    let control = format!("{compiled}{unpinned}");
    assert_eq!(
        read_boundary_verdicts(&control, &control_root, &control_plugins),
        read_boundary_expected("move-boundary-parent-and-read:allowed"),
        "without its {stripped} ancestor pins the read boundary must let the parent rename \
         read the denied state, or this control proves nothing\nprofile:\n{control}"
    );

    let (_fixture, root, plugins, compiled, boundary) = read_boundary_fixture();
    let profile_text = format!("{compiled}{boundary}");
    assert_eq!(
        read_boundary_verdicts(&profile_text, &root, &plugins),
        read_boundary_expected("move-boundary-parent-and-read:denied"),
        "kernel verdicts under the read boundary\nprofile:\n{profile_text}"
    );
    for name in OTHER_PLUGINS {
        assert_eq!(
            std::fs::read_to_string(plugins.join(name).join("secret")).expect("other secret"),
            SECRET,
            "{name} must stay at its name"
        );
    }
}

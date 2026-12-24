//! A write folder is resolved once: the folder that was checked is the folder
//! the sandbox rule names, and a start is refused when the path has moved.

use orbit_common::EnvSnapshot;
use orbit_common::test_env::{create_fixture_fifo, release_fixture_fifo};
use orbit_exec::{EnvironmentMode, ExecRequest, StdinMode, run_process};
use orbit_tools::plugin::PluginSandboxProfile;
use std::os::unix::fs::symlink;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use super::*;

/// A folder outside the host scratch folders, which a macOS profile leaves
/// writable whatever the plugin was granted.
fn fixture_root() -> (tempfile::TempDir, PathBuf) {
    let parent = env!("CARGO_TARGET_TMPDIR");
    // Cargo creates it, a runner of prebuilt tests does not.
    std::fs::create_dir_all(parent).expect("fixture parent");
    let temp = tempfile::tempdir_in(parent).expect("tempdir");
    let root = temp.path().canonicalize().expect("canonical root");
    for name in ["plugin", "workspace", "plain", "other", "star*"] {
        std::fs::create_dir(root.join(name)).expect("fixture dir");
    }
    (temp, root)
}

fn profile(root: &Path, permissions: PluginPermissions) -> PluginSandboxProfile {
    let plugin = root.join("plugin");
    spec(
        plugin.join("backend"),
        &plugin,
        permissions,
        &[PluginGrant::Fs],
    )
    .sandbox_profile(&EnvSnapshot::capture(), Some(&root.join("workspace")))
    .expect("an ordinary profile")
}

fn writing(entry: &str) -> PluginPermissions {
    let mut permissions = PluginPermissions::default();
    permissions.fs.write = vec![entry.to_string()];
    permissions
}

fn shell(script: &str) -> ExecRequest {
    ExecRequest {
        program: "/bin/sh".to_string(),
        args: vec!["-c".to_string(), script.to_string()],
        current_dir: None,
        timeout_ms: Some(30_000),
        stdin_mode: StdinMode::Null,
        environment_mode: EnvironmentMode::ClearAndSet(Vec::new()),
        debug: false,
    }
}

/// Whether this host can confine a child. A host that cannot is reported, not
/// counted as a pass of the boundary.
fn confines() -> bool {
    #[cfg(target_os = "linux")]
    {
        let probe = orbit_exec::probe_landlock();
        if !probe.available {
            #[allow(clippy::print_stdout)]
            {
                println!("skipping the native Landlock run: {}", probe.detail);
            }
            return false;
        }
    }
    true
}

#[test]
fn a_write_folder_that_leads_elsewhere_at_the_start_is_refused() {
    let (_temp, root) = fixture_root();
    let link = root.join("link");
    for target in ["star*", "other", "gone"] {
        symlink(root.join("plain"), &link).expect("link");
        let profile = profile(&root, writing(&link.display().to_string()));
        std::fs::remove_file(&link).expect("remove link");
        symlink(root.join(target), &link).expect("link");

        let error = run_process(&EnvSnapshot::capture(), &shell("exit 0"), &profile)
            .map(|_| ())
            .expect_err("not started");

        assert!(
            matches!(error, orbit_common::OrbitError::PolicyDenied(_)),
            "{target}: {error:?}"
        );
        let error = error.to_string();
        for part in [
            "spec.permissions.fs.write",
            &format!("`{}` now resolves to", link.display()),
            &format!("the granted `{}`", root.join("plain").display()),
            "Start it again",
        ] {
            assert!(error.contains(part), "{target}: {part}: {error}");
        }
        std::fs::remove_file(&link).expect("remove link");
    }
}

/// A folder that did not exist when it was checked is created where it was
/// checked, and nowhere else.
#[test]
fn an_absent_write_folder_is_created_where_it_was_checked() {
    if !confines() {
        return;
    }
    let (_temp, root) = fixture_root();
    let out = root.join("workspace/new/out");
    let entry = writing("{{workspace}}/new/out");

    let output = run_process(
        &EnvSnapshot::capture(),
        &shell(&format!("echo x > '{}/file'", out.display())),
        &profile(&root, entry.clone()),
    )
    .expect("the folder is created");
    assert!(output.success, "{output:?}");
    assert!(out.join("file").exists());

    std::fs::remove_dir_all(root.join("workspace/new")).expect("absent again");
    let profile = profile(&root, entry);
    symlink(root.join("other"), root.join("workspace/new")).expect("link");
    let error = run_process(&EnvSnapshot::capture(), &shell("exit 0"), &profile)
        .map(|_| ())
        .expect_err("not started");
    assert!(error.to_string().contains("now resolves to"), "{error}");
    assert!(!root.join("other/out").exists(), "created through the link");
}

/// The refusal of a start with `entry` granted beside the plugin's own state.
fn refused_with_state(root: &Path, entry: &str) -> String {
    let mut permissions = writing(entry);
    permissions.fs.write.push("{{plugin_state}}".to_string());
    run_process(
        &EnvSnapshot::capture(),
        &shell("exit 0"),
        &profile(root, permissions),
    )
    .map(|_| ())
    .expect_err("not started")
    .to_string()
}

/// An entry inside the workspace or the plugin's state reaches no folder
/// through a link, although the folder exists.
#[test]
fn a_link_below_the_workspace_or_plugin_state_opens_no_existing_folder() {
    for (entry, link) in [
        ("{{workspace}}/link", "workspace/link"),
        ("{{workspace}}/link/inner", "workspace/link"),
        ("{{plugin_state}}/sub", "plugin/state/sub"),
        ("{{plugin_state}}/sub/inner", "plugin/state/sub"),
    ] {
        for target in ["other", "workspace/real"] {
            let (_temp, root) = fixture_root();
            std::fs::create_dir(root.join("plugin/state")).expect("plugin state");
            std::fs::create_dir_all(root.join(target).join("inner")).expect("link target");
            symlink(root.join(target), root.join(link)).expect("link");

            let error = refused_with_state(&root, entry);

            assert!(
                error.contains("may not follow symbolic links"),
                "{entry} to {target}: {error}"
            );
        }
    }
}

/// A `..` after a link leads where the link points, not where the spelling
/// collapses to. The start is refused whether or not that folder exists, and
/// nothing is created on either path.
#[test]
fn a_write_folder_behind_a_link_and_parent_is_refused() {
    for (entry, link, lexical) in [
        (
            "{{workspace}}/link/../target",
            "workspace/link",
            "workspace/target",
        ),
        (
            "{{plugin_state}}/sub/../target",
            "plugin/state/sub",
            "plugin/state/target",
        ),
        (
            "{{plugin_state}}/sub/../../target",
            "plugin/state/sub",
            "plugin/target",
        ),
    ] {
        for exists in [false, true] {
            let (_temp, root) = fixture_root();
            let nested = root.join("other/one/two");
            std::fs::create_dir_all(&nested).expect("link target");
            std::fs::create_dir(root.join("plugin/state")).expect("plugin state");
            symlink(&nested, root.join(link)).expect("link");
            let resolved = root.join(if entry.contains("../..") {
                "other/target"
            } else {
                "other/one/target"
            });
            if exists {
                std::fs::create_dir(&resolved).expect("resolved folder");
            }

            let error = refused_with_state(&root, entry);

            assert!(
                error.contains(&format!("symbolic link to `{}`", resolved.display())),
                "{entry}: {error}"
            );
            assert!(!root.join(lexical).exists(), "{entry}: lexical path");
            assert_eq!(resolved.exists(), exists, "{entry}: resolved path");
        }
    }
}

/// The spelling may name a folder that exists while the resolved one does not.
#[test]
fn an_existing_spelling_does_not_stand_in_for_an_absent_write_folder() {
    let (_temp, root) = fixture_root();
    let nested = root.join("other/nested");
    std::fs::create_dir(&nested).expect("link target");
    symlink(&nested, root.join("plain/link")).expect("link");
    std::fs::create_dir(root.join("plain/target")).expect("lexical folder");
    let entry = format!("{}/plain/link/../target", root.display());

    let error = run_process(
        &EnvSnapshot::capture(),
        &shell("exit 0"),
        &profile(&root, writing(&entry)),
    )
    .map(|_| ())
    .expect_err("not started");

    assert!(error.to_string().contains("does not exist"), "{error}");
    assert!(!root.join("other/target").exists());
}

/// The rule names the folder that was checked: a link changed while the
/// backend runs opens nothing new, and the checked folder stays writable.
#[test]
fn a_link_changed_after_the_start_opens_nothing() {
    if !confines() {
        return;
    }
    let (_temp, root) = fixture_root();
    let link = root.join("link");
    symlink(root.join("plain"), &link).expect("link");
    let profile = profile(&root, writing(&link.display().to_string()));
    let go = root.join("plugin/go");
    create_fixture_fifo(&go).expect("fifo");
    let script = format!(
        "echo x > '{link}/before' || exit 10\n\
         read _ < '{go}' || exit 11\n\
         if echo x > '{link}/after'; then exit 12; fi 2>/dev/null\n\
         echo x > '{plain}/after' || exit 13",
        link = link.display(),
        go = go.display(),
        plain = root.join("plain").display(),
    );

    let output = std::thread::scope(|scope| {
        let child = scope.spawn(|| run_process(&EnvSnapshot::capture(), &shell(&script), &profile));
        let deadline = Instant::now() + Duration::from_secs(20);
        while !root.join("plain/before").exists() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        std::fs::remove_file(&link).expect("remove link");
        symlink(root.join("other"), &link).expect("link");
        let released = release_fixture_fifo(&go, deadline);
        let output = child.join().expect("child thread").expect("started");
        released.unwrap_or_else(|error| panic!("{error}: {output:?}"));
        output
    });

    assert!(output.success, "{output:?}");
    assert!(root.join("plain/after").exists());
    assert!(!root.join("other/after").exists());
}

/// A read entry names one path, whatever characters it holds: no macOS rule is
/// written from it, and Linux binds the one folder.
#[test]
fn a_read_folder_named_with_a_wildcard_is_taken_literally() {
    let (_temp, root) = fixture_root();
    let named = root.join("star*");
    let sibling = root.join("starling");
    std::fs::create_dir(&sibling).expect("sibling");
    for folder in [&named, &sibling] {
        std::fs::write(folder.join("file"), "text").expect("file");
    }
    let mut permissions = PluginPermissions::default();
    permissions.fs.read = vec![named.display().to_string()];
    let profile = profile(&root, permissions);

    let sbpl = orbit_exec::compile_macos_sandbox_profile(
        &EnvSnapshot::capture(),
        &profile.macos_fs_rules(),
        "plugin",
    )
    .expect("compile the macOS profile");
    assert!(!sbpl.contains("/star"), "{sbpl}");

    if cfg!(target_os = "linux") && confines() {
        let script = format!(
            "cat '{}/file' || exit 10\nif cat '{}/file'; then exit 11; fi",
            named.display(),
            sibling.display()
        );
        let output =
            run_process(&EnvSnapshot::capture(), &shell(&script), &profile).expect("started");
        assert!(output.success, "{output:?}");
    }
}

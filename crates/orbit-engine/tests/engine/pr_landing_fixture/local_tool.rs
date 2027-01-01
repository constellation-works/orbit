//! Local Git remotes and a substitute login shell for the PR landing scenarios.

use super::*;

/// A launcher environment with only [`MINIMAL_PATH`], plus a substitute login shell whose profile
/// prints a banner and prepends a toolchain directory holding [`PROFILE_TOOL`].
pub(super) fn login_shell_toolchain(sandbox: &Path) -> (Vec<(String, String)>, PathBuf, PathBuf) {
    let home = sandbox.join("owner-home");
    let tools = home.join(".toolchain/bin");
    fs::create_dir_all(&tools).unwrap();
    let tool = tools.join(PROFILE_TOOL);
    fs::write(&tool, "#!/bin/sh\necho lint-ok\n").unwrap();
    fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
    let shell = home.join("login-shell");
    fs::write(
        &shell,
        format!(
            "#!/bin/sh\n[ \"$1\" = -i ] && shift\n[ \"$1\" = -l ] && [ \"$2\" = -c ] || exit 64\n\
             echo 'Welcome back'\nPATH=\"{}:$PATH\"; export PATH\neval \"$3\"\n",
            tools.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&shell, fs::Permissions::from_mode(0o755)).unwrap();
    let launcher = vec![
        ("HOME".into(), home.display().to_string()),
        ("PATH".into(), MINIMAL_PATH.into()),
    ];
    (launcher, shell, tools)
}

/// The tip of `branch` in the bare repository at `bare`, when it has one.
pub(super) fn bare_tip(bare: &Path, branch: &str) -> Option<String> {
    let ref_name = format!("refs/heads/{branch}");
    let args = [
        "--git-dir",
        path_str(bare),
        "rev-parse",
        "--verify",
        "--quiet",
        &ref_name,
    ];
    let out = crate::git_test_support::command()
        .args(args)
        .output()
        .unwrap();
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub(super) fn install_upload_pack(fx: &Fixture, name: &str, body: &str) {
    let script = fx._root.path().join(name);
    fs::write(&script, body).unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    fx.git(&["config", "remote.origin.uploadpack", path_str(&script)]);
}

/// The panic message of the fixture's own guard when the checkout pushes its branch to `origin`.
pub(super) fn fixture_push_refusal(fx: &Fixture) -> String {
    *std::panic::catch_unwind(|| fx.git(&["push", "origin", BRANCH]))
        .unwrap_err()
        .downcast::<String>()
        .unwrap()
}

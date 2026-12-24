//  `run_git` argv admission at its public boundary: an argv that would have
//  Git run a caller-named program is refused before any process starts, and
//  the plumbing Orbit drives still runs.

fn git_ok(repo: &Path, args: &[&str]) -> String {
    let output = run_git(&orbit_common::EnvSnapshot::capture(), repo, args).expect("admitted argv");
    assert!(output.success, "git {args:?}: {}", output.stderr);
    output.stdout.trim().to_string()
}

fn repository() -> TempDir {
    const IDENTITY: [&str; 4] = [
        "-c",
        "user.name=fixture",
        "-c",
        "user.email=fixture@orbit.invalid",
    ];
    let repo = TempDir::new().expect("tempdir");
    git_ok(repo.path(), &["init", "-q", "--template=", "-b", "main"]);
    let commit = [
        &IDENTITY[..],
        &["commit", "--allow-empty", "-q", "-m", "base"],
    ]
    .concat();
    git_ok(repo.path(), &commit);
    repo
}

#[test]
fn program_running_argv_is_refused_before_git_runs() {
    let repo = repository();
    let marker = repo.path().join("ran");
    let touch = format!("touch {}", marker.display());
    let hooks = repo.path().join("hooks");
    std::fs::create_dir(&hooks).unwrap();
    let hook = hooks.join("pre-commit");
    std::fs::write(&hook, format!("#!/bin/sh\n{touch}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let template = TempDir::new().unwrap();
    std::fs::create_dir(template.path().join("hooks")).unwrap();
    std::fs::copy(&hook, template.path().join("hooks/post-checkout")).unwrap();

    let upload_pack = format!("--upload-pack={touch};");
    let abbreviated = format!("--upload-p={touch};");
    let hooks_path = format!("core.hooksPath={}", hooks.display());
    let fsmonitor = format!("core.fsmonitor={touch}");
    let alias = format!("alias.ran=!{touch}");
    let ssh = format!("core.sshCommand={touch};");
    let template_arg = format!("--template={}", template.path().display());
    let refused: Vec<Vec<&str>> = vec![
        vec!["fetch", &upload_pack, "."],
        vec!["fetch", &abbreviated, "."],
        vec!["fetch", "--upload-pack", &touch, "."],
        vec!["ls-remote", &upload_pack, "."],
        vec![
            "-c",
            &hooks_path,
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "x",
        ],
        vec![
            "-c",
            "core.hooksPath=",
            "commit",
            "--allow-empty",
            "-q",
            "-m",
            "x",
        ],
        vec!["-c", "core.fsmonitor=true", "status"],
        vec!["-c", &fsmonitor, "status"],
        vec!["-c", "core.fsmonitor", "status"],
        vec!["-c", &alias, "ran"],
        vec!["-C", ".", "-c", &alias, "ran"],
        vec!["-c", &ssh, "fetch", "ssh://example.invalid/repo"],
        vec!["--exec-path=/nonexistent", "status"],
        vec!["rebase", "-x", &touch, "HEAD"],
        vec!["init", "-q", &template_arg, "nested"],
        vec!["rev-parse", "HEAD\0"],
        vec![],
        vec!["-c"],
        vec!["--git-dir"],
        vec!["--git-dir="],
        vec!["--git-dir", ""],
    ];
    for args in refused {
        match run_git(&orbit_common::EnvSnapshot::capture(), repo.path(), &args) {
            Err(OrbitError::InvalidInput(message)) => {
                assert!(message.starts_with("refusing to run git"), "{message}");
            }
            Err(other) => panic!("git {args:?}: expected invalid input, got {other:?}"),
            Ok(output) => panic!("git {args:?} ran (success={})", output.success),
        }
        assert!(!marker.exists(), "git {args:?} ran a caller-named program");
    }
    assert!(!repo.path().join("nested").exists(), "refused init ran");
}

#[test]
fn orbit_plumbing_argv_still_runs() {
    let repo = repository();
    let path = repo.path();
    let head = git_ok(path, &["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]);

    let pinned = [
        "-c",
        "core.hooksPath=/dev/null",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "gc.auto=0",
        "-c",
        "protocol.file.allow=always",
    ];
    let status = [
        &pinned[..],
        &["status", "--porcelain=v1", "--untracked-files=all"],
    ]
    .concat();
    assert_eq!(git_ok(path, &status), "");

    let common = git_ok(
        path,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    );
    let git_dir = format!("--git-dir={common}");
    git_ok(
        path,
        &[
            git_dir.as_str(),
            "cat-file",
            "-e",
            &format!("{head}^{{commit}}"),
        ],
    );
    git_ok(path, &["--git-dir", &common, "rev-parse", "HEAD"]);
    // Git keys are case-insensitive; the admission compares them the same way.
    git_ok(
        path,
        &["-c", "CORE.HOOKSPATH=/dev/null", "rev-parse", "HEAD"],
    );

    git_ok(path, &["branch", "side"]);
    git_ok(path, &["merge-base", "--is-ancestor", &head, "side"]);
    assert_eq!(
        git_ok(path, &["symbolic-ref", "--quiet", "--short", "HEAD"]),
        "main"
    );

    let checkout = path.join("checkout");
    let target = checkout.to_string_lossy().to_string();
    git_ok(
        path,
        &["worktree", "add", "--detach", "--quiet", &target, &head],
    );
    git_ok(path, &["worktree", "remove", "--force", &target]);
    git_ok(path, &["worktree", "prune"]);
}

#[cfg(unix)]
#[test]
fn app_mode_refuses_network_git_before_spawn_but_allows_local_git() {
    use orbit_common::env::GithubApp;
    use std::os::unix::fs::PermissionsExt;

    let repo = repository();
    git_ok(
        repo.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/acme/orbit.git",
        ],
    );
    let bin = TempDir::new().unwrap();
    let marker = bin.path().join("spawned");
    let git = bin.path().join("git");
    std::fs::write(
        &git,
        format!(
            "#!/bin/sh\n[ \"$1\" = --warm-up ] && exit 0\n: > '{}'\n",
            marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut warm_up = Command::new(&git);
    warm_up.arg("--warm-up");
    test_env::prime_executable(&mut warm_up);

    let app = GithubApp {
        client_id: "fixture".into(),
        installation_id: 99,
        private_key: bin.path().join("key"),
        global_dir: bin.path().into(),
    };
    let sentinel_env =
        orbit_common::EnvSnapshot::from_vars([(
            "PATH".to_string(),
            bin.path().display().to_string(),
        )]);
    let app_sentinel_env = sentinel_env
        .clone()
        .with_github(Some(app.clone()), Some("test"));

    for args in [
        &["fetch", "origin"][..],
        &["push", "origin", "main"][..],
        &["-C", ".", "ls-remote", "origin"][..],
    ] {
        match run_git(&app_sentinel_env, repo.path(), args) {
            Err(OrbitError::InvalidInput(message)) => {
                assert!(
                    message.contains("GitHub App mode"),
                    "git {args:?}: expected App-mode refusal, got {message}"
                );
            }
            Err(other) => panic!("git {args:?}: expected App-mode InvalidInput, got {other:?}"),
            Ok(output) => panic!("git {args:?} ran in App mode (success={})", output.success),
        }
        assert!(!marker.exists(), "git {args:?} spawned in App mode");
    }

    let local_env = orbit_common::EnvSnapshot::capture().with_github(Some(app), Some("test"));
    let local = run_git(&local_env, repo.path(), &["rev-parse", "HEAD"]).unwrap();
    assert!(local.success, "{}", local.stderr);
    assert!(!local.stdout.trim().is_empty());
    let origin = run_git(
        &local_env,
        repo.path(),
        &["ls-remote", "--get-url", "origin"],
    )
    .unwrap();
    assert!(origin.success, "{}", origin.stderr);
    assert_eq!(origin.stdout.trim(), "https://github.com/acme/orbit.git");

    // Confirm the sentinel actually runs in default gh mode, proving the App
    // mode checks above stopped before spawn.
    let gh_mode = run_git(&sentinel_env, repo.path(), &["fetch", "origin"]).unwrap();
    assert!(gh_mode.success, "{}", gh_mode.stderr);
    assert!(marker.exists(), "default gh mode must reach git");
}

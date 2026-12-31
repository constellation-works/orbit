//! Worker sandbox tests of the stock dotenv sidecar deny.
#![cfg(unix)]

use orbit_exec::LinuxBwrapPostRunGuard;
#[cfg(target_os = "macos")]
use orbit_exec::{
    MacosSandboxSpawnRequest, compile_macos_sandbox_profile, macos_sandbox_test_guard,
    spawn_under_macos_sandbox,
};
#[cfg(target_os = "macos")]
use orbit_types::policy::{FsOperation, RUSTDOC_ENV_PAGES};
use orbit_types::policy::{LEGACY_DOTENV_SIDECAR_GLOB, PolicyDef, ResolvedFsProfile};
use std::fs;
use std::path::Path;
#[cfg(target_os = "macos")]
use std::process::Stdio;

#[cfg(target_os = "macos")]
use super::macos_sandbox::wait_bounded;

fn stock_policy() -> PolicyDef {
    let yaml = include_str!("../../../orbit-core/assets/policies/default.yaml");
    let resource = orbit_common::protocol::yaml::parse_policy_resource(yaml, "shipped default")
        .expect("policy resource");
    PolicyDef::from_resource(resource, true)
}

fn anchor_profile(policy: &PolicyDef, root: &Path) -> ResolvedFsProfile {
    let profile = policy
        .effective_profile("implementer")
        .expect("implementer");
    let anchor = |rules: Vec<String>| {
        rules
            .into_iter()
            .map(|rule| {
                let (prefix, body) = rule
                    .strip_prefix('!')
                    .map_or(("", rule.as_str()), |body| ("!", body));
                format!("{prefix}{}/{body}", root.display())
            })
            .collect()
    };
    ResolvedFsProfile {
        name: profile.name,
        read: anchor(profile.read),
        modify: anchor(profile.modify),
    }
}

#[test]
fn linux_post_run_guard_keeps_custom_denies_and_allows_stock_rustdoc_pages() {
    let fixture = tempfile::tempdir().expect("fixture root");
    let root = fixture.path().canonicalize().expect("physical root");
    let stock = stock_policy();
    let stock_guard = LinuxBwrapPostRunGuard::capture(&anchor_profile(&stock, &root))
        .expect("stock snapshot")
        .expect("guard");
    let mut custom = stock;
    custom
        .deny_modify
        .push(LEGACY_DOTENV_SIDECAR_GLOB.to_string());
    let custom_guard = LinuxBwrapPostRunGuard::capture(&anchor_profile(&custom, &root))
        .expect("custom snapshot")
        .expect("guard");
    fs::write(root.join("macro.env.html"), "rustdoc page").expect("page");
    assert!(
        stock_guard
            .verify(None)
            .expect("stock allows page")
            .is_empty()
    );
    assert!(
        custom_guard
            .verify(None)
            .expect_err("custom denies page")
            .to_string()
            .contains("macro.env.html")
    );
    for denied in [".env", ".env.local", "prod.env.local", "macro.env.html.bak"] {
        let file = root.join(denied);
        fs::write(&file, "fixture").expect("denied entry");
        assert!(
            stock_guard
                .verify(None)
                .expect_err("stock denies entry")
                .to_string()
                .contains(denied)
        );
        fs::remove_file(file).expect("remove denied entry");
    }
}

#[cfg(target_os = "macos")]
#[expect(
    clippy::print_stderr,
    reason = "Record the native cargo doc command and output"
)]
#[test]
fn macos_worker_makes_rustdoc_env_pages_and_keeps_secret_denials() {
    const TEST: &str = "macos_worker_makes_rustdoc_env_pages_and_keeps_secret_denials";
    let env = orbit_common::Env::capture();
    if !macos_sandbox_test_guard(&env, TEST) {
        return;
    }

    let fixture = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("fixture root");
    let root = fixture.path().canonicalize().expect("physical root");
    fs::create_dir(root.join("src")).expect("fixture source");
    fs::create_dir(root.join("probe")).expect("fixture probe directory");
    fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"env_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n",
    )
    .expect("fixture manifest");
    fs::write(
        root.join("src/lib.rs"),
        "pub mod structs { pub struct Env; }\n\
        pub mod traits { pub trait Env {} }\n\
        pub mod types { pub type Env = usize; }\n\
        pub mod enums { pub enum Env { Test } }\n\
        pub mod unions { pub union Env { pub value: usize } }\n\
        pub fn Env() {}\n\
        #[macro_export] macro_rules! env { () => {}; }\n",
    )
    .expect("fixture source");

    let policy = stock_policy();
    let profile = anchor_profile(&policy, &root);
    let secrets = [
        ".env",
        ".env.local",
        "prod.env.local",
        "PROD.ENV.BAK",
        "struct.Env.html.bak",
        "struct.Env.html\n",
    ];
    let mut args = vec![
        "-eu".to_string(),
        "-c".to_string(),
        r#"
cargo="$1"
shift
"$cargo" doc --offline --no-deps --target-dir target
for path do
    can_read=false
    can_write=false
    /bin/cat "$path" >/dev/null 2>&1 && can_read=true
    ( printf probe >> "$path" ) 2>/dev/null && can_write=true
    printf '%s %s\n' "$can_read" "$can_write"
done
"#
        .to_string(),
        TEST.to_string(),
        env!("CARGO").to_string(),
    ];
    let expected: Vec<_> = RUSTDOC_ENV_PAGES
        .iter()
        .copied()
        .chain(secrets)
        .map(|name| {
            let path = format!("probe/{name}");
            fs::write(root.join(&path), "test fixture\n").expect("probe path");
            let read = policy
                .check_path("implementer", FsOperation::Read, &path)
                .expect("read decision")
                .allowed;
            let write = policy
                .check_path("implementer", FsOperation::Modify, &path)
                .expect("write decision")
                .allowed;
            assert_eq!(read, RUSTDOC_ENV_PAGES.contains(&name), "{name:?}");
            assert_eq!(read, write, "{name:?}");
            args.push(path);
            format!("{read} {write}")
        })
        .collect();
    let text =
        compile_macos_sandbox_profile(&env, &profile, "codex").expect("compiled worker profile");
    let bin = Path::new(env!("CARGO")).parent().expect("cargo bin dir");
    let child_env = [
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", bin.display()),
        ),
        ("HOME".to_string(), root.display().to_string()),
        ("TMPDIR".to_string(), root.display().to_string()),
    ];
    let child = spawn_under_macos_sandbox(MacosSandboxSpawnRequest {
        profile_text: &text,
        program: "/bin/sh",
        args: &args,
        env: &child_env,
        cwd: Some(&root),
        stdin: Stdio::null(),
        stdout: Stdio::piped(),
        stderr: Stdio::piped(),
        inherited_fds: &[],
    })
    .expect("launch cargo under compiled worker profile");
    let (stdout, stderr) = wait_bounded(child);
    assert_eq!(stdout.lines().collect::<Vec<_>>(), expected);
    for page in [
        "structs/struct.Env.html",
        "traits/trait.Env.html",
        "types/type.Env.html",
        "enums/enum.Env.html",
        "unions/union.Env.html",
        "fn.Env.html",
        "macro.env.html",
    ] {
        assert!(
            root.join("target/doc/env_fixture").join(page).is_file(),
            "{page}: {stderr}"
        );
    }
    eprintln!("cargo doc --offline --no-deps --target-dir target\n{stderr}");
}

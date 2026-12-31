//! Worker sandbox tests of the stock dotenv sidecar deny.
#![cfg(unix)]

#[cfg(target_os = "linux")]
use orbit_exec::compile_linux_bwrap_argv;
use orbit_exec::{LinuxBwrapPostRunGuard, linux_bwrap_write_grant_diagnostic};
#[cfg(target_os = "macos")]
use orbit_exec::{
    MacosSandboxSpawnRequest, compile_macos_sandbox_profile, macos_sandbox_test_guard,
    spawn_under_macos_sandbox,
};
#[cfg(target_os = "macos")]
use orbit_types::policy::{FsOperation, RUSTDOC_ENV_PAGES};
use orbit_types::policy::{LEGACY_DOTENV_SIDECAR_GLOB, PolicyDef, ResolvedFsProfile};
use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::symlink;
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

fn workspace_custom_dotenv_policy(stock: &PolicyDef) -> PolicyDef {
    let workspace = PolicyDef {
        name: stock.name.clone(),
        description: None,
        deny_read: Vec::new(),
        deny_modify: vec![LEGACY_DOTENV_SIDECAR_GLOB.to_string()],
        skip_rustdoc_env_pages: false,
        fs_profiles: HashMap::new(),
        created_at: None,
        updated_at: None,
    };
    PolicyDef::merged(stock, &workspace).expect("merged workspace policy")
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
        skip_rustdoc_env_pages: profile.skip_rustdoc_env_pages,
    }
}

#[test]
fn linux_post_run_guard_and_write_grants_enforce_stock_and_strict_rules() {
    let fixture = tempfile::tempdir().expect("fixture root");
    let root = fixture.path().canonicalize().expect("physical root");
    let stock = stock_policy();
    let stock_profile = anchor_profile(&stock, &root);
    assert!(stock_profile.skip_rustdoc_env_pages);
    assert!(
        stock_profile
            .modify
            .iter()
            .all(|rule| !rule.contains(":rustdoc-env")),
        "resolved rules must stay plain globs without internal sentinels"
    );
    let stock_guard = LinuxBwrapPostRunGuard::capture(&stock_profile)
        .expect("stock snapshot")
        .expect("guard");

    let custom = workspace_custom_dotenv_policy(&stock);
    let custom_profile = anchor_profile(&custom, &root);
    assert!(!custom_profile.skip_rustdoc_env_pages);
    let custom_guard = LinuxBwrapPostRunGuard::capture(&custom_profile)
        .expect("custom snapshot")
        .expect("guard");

    // On Linux, `**/*.env.*` is case-sensitive, so `macro.env.html` is the
    // listed page that the rule reaches; stock allows a plain regular file,
    // while a workspace layer with `**/*.env.*` turns off the exception.
    fs::write(root.join("macro.env.html"), "rustdoc page").expect("macro page");
    assert!(
        stock_guard
            .verify(None)
            .expect("stock allows listed macro.env.html")
            .is_empty()
    );
    assert!(
        custom_guard
            .verify(None)
            .expect_err("workspace policy denies macro.env.html")
            .to_string()
            .contains("macro.env.html")
    );

    // Write-grant diagnostics use Linux case-sensitive matching and report the
    // plain glob with no internal marker.
    assert_eq!(
        linux_bwrap_write_grant_diagnostic(&stock_profile, &root.join("macro.env.html"))
            .expect("diagnostic"),
        None
    );
    let lowercase_diag =
        linux_bwrap_write_grant_diagnostic(&stock_profile, &root.join("struct.env.html"))
            .expect("diagnostic")
            .expect("Linux must deny lowercase struct.env.html");
    assert!(lowercase_diag.contains("**/*.env.*"), "{lowercase_diag}");
    assert!(!lowercase_diag.contains(":rustdoc-env"), "{lowercase_diag}");
    assert!(
        linux_bwrap_write_grant_diagnostic(&custom_profile, &root.join("macro.env.html"))
            .expect("diagnostic")
            .is_some()
    );

    // Linux keeps lowercase `struct.env.html` and ordinary `.env` files denied.
    for denied in [
        ".env",
        ".env.local",
        "prod.env.local",
        "macro.env.html.bak",
        "struct.env.html",
    ] {
        let file = root.join(denied);
        fs::write(&file, "fixture").expect("denied entry");
        assert!(
            stock_guard
                .verify(None)
                .expect_err(&format!("stock must deny {denied} on Linux"))
                .to_string()
                .contains(denied)
        );
        fs::remove_file(file).expect("remove denied entry");
    }

    // A symlink with a listed name keeps its target denied (both live and dangling).
    let target_dir = tempfile::tempdir().expect("outside target");
    let target_secret = target_dir.path().join("outside.secret");
    fs::write(&target_secret, "secret").expect("secret");
    let link_dir = root.join("link_case");
    fs::create_dir(&link_dir).expect("link case dir");
    let link = link_dir.join("macro.env.html");
    symlink(&target_secret, &link).expect("symlink with listed name");
    assert!(
        stock_guard
            .verify(None)
            .expect_err("symlink with listed name must stay denied")
            .to_string()
            .contains("macro.env.html")
    );
    fs::remove_file(&link).expect("remove symlink");

    let dangling = link_dir.join("macro.env.html");
    symlink(target_dir.path().join("missing.secret"), &dangling).expect("dangling symlink");
    assert!(
        stock_guard
            .verify(None)
            .expect_err("dangling symlink with listed name must stay denied")
            .to_string()
            .contains("macro.env.html")
    );
    fs::remove_file(&dangling).expect("remove dangling symlink");

    // A hardlink with a listed name stays denied.
    let hardlink_target = root.join("ordinary.txt");
    fs::write(&hardlink_target, "data").expect("hardlink target");
    let hardlink = link_dir.join("macro.env.html");
    fs::hard_link(&hardlink_target, &hardlink).expect("hardlink with listed name");
    assert!(
        stock_guard
            .verify(None)
            .expect_err("hardlink with listed name must stay denied")
            .to_string()
            .contains("macro.env.html")
    );
    fs::remove_file(&hardlink).expect("remove hardlink");

    // A directory with a listed name (and secret files inside it) stays denied.
    let listed_dir = link_dir.join("macro.env.html");
    fs::create_dir(&listed_dir).expect("directory with listed name");
    assert!(
        stock_guard
            .verify(None)
            .expect_err("directory with listed name must stay denied")
            .to_string()
            .contains("macro.env.html")
    );
    fs::write(listed_dir.join("prod.env.local"), "secret").expect("secret under listed dir");
    assert!(
        stock_guard
            .verify(None)
            .expect_err("secret beneath directory with listed name must stay denied")
            .to_string()
            .contains("macro.env.html")
    );
    fs::remove_dir_all(&listed_dir).expect("remove listed dir");
}

#[cfg(target_os = "linux")]
#[test]
fn linux_bwrap_argv_masks_lowercase_links_and_dirs_but_leaves_plain_listed_pages_writable() {
    let fixture = tempfile::tempdir().expect("fixture root");
    let root = fixture.path().canonicalize().expect("physical root");
    let home = tempfile::tempdir().expect("separate home outside workspace");
    let home_root = home.path().canonicalize().expect("physical home");
    let env = orbit_common::Env::from_vars([("HOME", home_root.display().to_string())]);
    let stock = stock_policy();
    let profile = anchor_profile(&stock, &root);

    fs::create_dir(root.join("plain")).expect("plain dir");
    fs::create_dir(root.join("link")).expect("link dir");
    fs::create_dir(root.join("dir")).expect("dir case");

    let plain_page = root.join("plain/macro.env.html");
    let lowercase_page = root.join("struct.env.html");
    let secret = root.join("prod.env.local");
    let outside = root.join("target.txt");
    let linked_page = root.join("link/macro.env.html");
    let listed_dir = root.join("dir/macro.env.html");
    let nested_secret = listed_dir.join("prod.env.local");

    fs::write(&plain_page, "rustdoc").expect("plain page");
    fs::write(&lowercase_page, "lowercase").expect("lowercase");
    fs::write(&secret, "secret").expect("secret");
    fs::write(&outside, "target").expect("outside");
    symlink(&outside, &linked_page).expect("symlink");
    fs::create_dir(&listed_dir).expect("listed dir");
    fs::write(&nested_secret, "nested").expect("nested secret");

    let plan = compile_linux_bwrap_argv(&env, &profile, "/bin/true", &[], Some(&root), true)
        .expect("compile linux bwrap plan");
    let ro_binds: Vec<&str> = plan
        .args
        .windows(3)
        .filter(|window| window[0] == "--ro-bind")
        .map(|window| window[2].as_str())
        .collect();

    assert!(
        !ro_binds.contains(&plain_page.to_str().expect("utf8")),
        "plain listed rustdoc page must stay writable: {ro_binds:?}"
    );
    for denied in [
        &lowercase_page,
        &secret,
        &outside,
        &listed_dir,
        &nested_secret,
    ] {
        assert!(
            ro_binds.contains(&denied.to_str().expect("utf8")),
            "expected --ro-bind mask for {}: {ro_binds:?}",
            denied.display()
        );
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
        "[package]\nname = \"env_fixture\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .expect("fixture manifest");
    fs::write(
        root.join("src/lib.rs"),
        "pub mod structs { pub struct Env; }\n\
        pub mod traits { pub trait Env {} impl Env for () {} }\n\
        pub mod types { pub type Env = usize; }\n\
        pub mod enums { pub enum Env { Test } }\n\
        pub mod unions { pub union Env { pub value: usize } }\n\
        pub type StructAlias = structs::Env;\n\
        pub type EnumAlias = enums::Env;\n\
        pub type UnionAlias = unions::Env;\n\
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
# Directory with a listed name holding a denied secret stays pinned against rename.
dir_renamed=false
/bin/mv "dir_case/struct.Env.html" "dir_case/renamed" 2>/dev/null && dir_renamed=true
printf 'dir_renamed=%s\n' "$dir_renamed"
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
    let mut expected = vec!["dir_renamed=false".to_string()];
    expected.extend(
        RUSTDOC_ENV_PAGES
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
            }),
    );

    // Symlink with a listed name pointing to a denied secret keeps its target denied.
    fs::create_dir(root.join("link_case")).expect("link case dir");
    symlink(
        "../probe/prod.env.local",
        root.join("link_case/struct.Env.html"),
    )
    .expect("symlink with listed name");
    args.push("link_case/struct.Env.html".to_string());
    expected.push("false false".to_string());

    // Directory with a listed name keeps secret files beneath it denied.
    let dir_case = root.join("dir_case/struct.Env.html");
    fs::create_dir_all(&dir_case).expect("directory with listed name");
    fs::write(dir_case.join(".env"), "secret\n").expect("nested .env");
    fs::write(dir_case.join("prod.env.local"), "secret\n").expect("nested prod.env.local");
    for nested in [
        "dir_case/struct.Env.html/.env",
        "dir_case/struct.Env.html/prod.env.local",
    ] {
        assert!(
            !policy
                .check_path("implementer", FsOperation::Read, nested)
                .expect("read decision")
                .allowed
        );
        assert!(
            !policy
                .check_path("implementer", FsOperation::Modify, nested)
                .expect("write decision")
                .allowed
        );
        args.push(nested.to_string());
        expected.push("false false".to_string());
    }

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
        "env_fixture/structs/struct.Env.html",
        "env_fixture/traits/trait.Env.html",
        "env_fixture/types/type.Env.html",
        "env_fixture/enums/enum.Env.html",
        "env_fixture/unions/union.Env.html",
        "env_fixture/fn.Env.html",
        "env_fixture/macro.env.html",
        "trait.impl/env_fixture/traits/trait.Env.js",
        "type.impl/env_fixture/enums/enum.Env.js",
        "type.impl/env_fixture/structs/struct.Env.js",
        "type.impl/env_fixture/unions/union.Env.js",
    ] {
        assert!(
            root.join("target/doc").join(page).is_file(),
            "{page}: {stderr}"
        );
    }
    eprintln!("cargo doc --offline --no-deps --target-dir target\n{stderr}");
}

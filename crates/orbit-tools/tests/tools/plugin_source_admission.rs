//! Unsafe Git sources and symbolic links in a plugin source or installed tree
//! are refused through the exported resolver and loaders.

use orbit_tools::plugin::{
    PluginLoadError, PluginSourceRequest, load_plugin_dir, load_plugin_dir_without_tests,
    resolve_plugin_source,
};
use orbit_types::plugin::{MANIFEST_FILE_NAME, PLUGIN_DIR_NAME};
use std::io::Write;
use std::path::{Path, PathBuf};

const PIN_LABEL: &str = "the `.orbit/plugins.yaml` pin for 'demo'";

const MANIFEST: &str = "\
schemaVersion: 2
kind: Plugin
metadata:
  name: demo
  version: 1.0.0
  description: Fixture.
spec:
  backend:
    type: exec
    command: bin/backend.sh
  tools:
    - name: hello
      description: Hello.
      execution_kind: read_only
";

/// A source with no pinned digest, as `orbit plugin add <path>` supplies one.
fn unpinned<'a>(source: &'a str, scratch_root: &'a std::path::Path) -> PluginSourceRequest<'a> {
    PluginSourceRequest {
        source,
        scratch_root,
        expected_digest: None,
        digest_origin: PIN_LABEL,
    }
}

#[cfg(unix)]
fn enter_fake_git_child(test: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    let module = module_path!()
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .unwrap_or(module_path!());
    let exact_test = format!("{module}::{test}");
    if std::env::var("ORBIT_TEST_PLUGIN_GIT_CHILD").ok().as_deref() == Some(&exact_test) {
        return true;
    }

    let temp = tempfile::tempdir().expect("fake git directory");
    let args_capture = temp.path().join("args");
    let quote =
        |value: &std::path::Path| format!("'{}'", value.to_string_lossy().replace('\'', "'\"'\"'"));
    let script = format!(
        "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$@\" > {args}\ncheckout=''\nfor arg in \"$@\"; do checkout=$arg; done\nmkdir -p \"$checkout/.git\" \"$checkout/.orbit-plugin\"\nprintf 'schemaVersion: 2\\nkind: Plugin\\n' > \"$checkout/.orbit-plugin/plugin.yaml\"\nprintf 'url=https://user:secret@example.com/demo.git\\n' > \"$checkout/.git/config\"\n",
        args = quote(&args_capture),
    );
    let git = temp.path().join("git");
    std::fs::write(&git, script).expect("write fake git");
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755))
        .expect("make fake git executable");

    let mut paths = vec![temp.path().to_path_buf()];
    paths.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let output = Command::new(std::env::current_exe().expect("test executable"))
        .args(["--exact", &exact_test, "--nocapture"])
        .env("ORBIT_TEST_PLUGIN_GIT_CHILD", &exact_test)
        .env("ORBIT_TEST_PLUGIN_GIT_ARGS", &args_capture)
        .env("PATH", std::env::join_paths(paths).expect("fake git PATH"))
        .output()
        .expect("run isolated fake-git test");
    orbit_common::test_env::assert_child_test_passed(
        &exact_test,
        output.status,
        &output.stdout,
        &output.stderr,
    );
    false
}

#[cfg(unix)]
#[test]
fn unsafe_git_sources_are_refused_before_git_is_spawned() {
    if !enter_fake_git_child("unsafe_git_sources_are_refused_before_git_is_spawned") {
        return;
    }
    let args_capture = std::path::PathBuf::from(
        std::env::var_os("ORBIT_TEST_PLUGIN_GIT_ARGS").expect("args capture path"),
    );
    for source in [
        "git+ext::sh -c 'exit 0' %S",
        "git+file:///tmp/plugin",
        "git+-uplugin",
        "git+https://example.com/demo.git#-upload-pack=payload",
    ] {
        let error = resolve_plugin_source(
            &orbit_common::Env::capture(),
            &unpinned(source, args_capture.parent().unwrap()),
        )
        .expect_err("unsafe Git source must be refused")
        .to_string();
        assert!(
            error.contains(source),
            "refusal must name the source entry {source:?}: {error}"
        );
    }
    assert!(
        !args_capture.exists(),
        "Git must not be spawned for any refused source"
    );
}

/// Resolve `source` the way `orbit plugin add <path>` does and return the
/// refusal.
fn source_refusal(source: &Path, scratch_root: &Path) -> String {
    resolve_plugin_source(
        &orbit_common::Env::capture(),
        &PluginSourceRequest {
            source: source.to_str().expect("utf-8 path"),
            scratch_root,
            expected_digest: None,
            digest_origin: "the test source",
        },
    )
    .expect_err("a source holding a symbolic link must be refused")
    .to_string()
}

/// A directory outside every plugin root, holding one file a link can target.
fn outside_dir() -> (tempfile::TempDir, PathBuf) {
    let outside = tempfile::tempdir().expect("outside dir");
    let secret = outside.path().join("secret");
    std::fs::write(&secret, "outside bytes").expect("outside file");
    (outside, secret)
}

fn assert_outside_untouched(outside: &Path) {
    let names: Vec<_> = std::fs::read_dir(outside)
        .expect("read outside dir")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    assert_eq!(names, ["secret"], "nothing may be written outside");
    assert_eq!(
        std::fs::read_to_string(outside.join("secret")).expect("outside file"),
        "outside bytes"
    );
}

#[test]
fn a_directory_source_with_a_symlink_is_refused() {
    let (outside, secret) = outside_dir();
    for (entry, target) in [("env", secret.as_path()), ("bin/assets", outside.path())] {
        let checkout = tempfile::tempdir().expect("checkout");
        let root = checkout.path().join(PLUGIN_DIR_NAME);
        std::fs::create_dir_all(root.join("bin")).expect("plugin dirs");
        std::fs::write(root.join(MANIFEST_FILE_NAME), "schemaVersion: 2\n").expect("manifest");
        std::os::unix::fs::symlink(target, root.join(entry)).expect("symlink");

        let error = source_refusal(checkout.path(), checkout.path());
        assert!(
            error.contains(entry) && error.contains("symbolic link"),
            "the refusal must name the link and why: {error}"
        );
    }
    assert_outside_untouched(outside.path());
}

/// A link inside the plugin root would be copied into the install as its
/// target's bytes. One in the wrapper beside it is never walked afterwards, and
/// a later member may name a path through it.
#[test]
fn a_tar_source_with_a_symlink_member_is_refused() {
    let (outside, secret) = outside_dir();
    let inside = format!("{PLUGIN_DIR_NAME}/env");
    let cases = [
        ("assets", outside.path(), None),
        ("assets", outside.path(), Some("assets/planted")),
        (inside.as_str(), secret.as_path(), None),
    ];
    for (link, target, through) in cases {
        for name in ["plugin.tar", "plugin.tar.gz"] {
            let staging = tempfile::tempdir().expect("staging dir");
            let mut builder = tar::Builder::new(Vec::new());
            let manifest = format!("{PLUGIN_DIR_NAME}/{MANIFEST_FILE_NAME}");
            let append_file = |builder: &mut tar::Builder<Vec<u8>>, path: &str| {
                let mut header = tar::Header::new_gnu();
                header.set_size(b"schemaVersion: 2\n".len() as u64);
                header.set_mode(0o644);
                builder
                    .append_data(&mut header, path, &b"schemaVersion: 2\n"[..])
                    .expect("file member");
            };
            append_file(&mut builder, &manifest);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            builder
                .append_link(&mut header, link, target)
                .expect("symlink member");
            if let Some(through) = through {
                append_file(&mut builder, through);
            }
            let mut bytes = builder.into_inner().expect("finish tar");
            if name.ends_with(".gz") {
                let mut encoder =
                    flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
                encoder.write_all(&bytes).expect("gzip");
                bytes = encoder.finish().expect("finish gzip");
            }
            let archive = staging.path().join(name);
            std::fs::write(&archive, bytes).expect("write archive");

            let error = source_refusal(&archive, staging.path());
            assert!(
                error.contains(link) && error.contains("symbolic link"),
                "{name}: the refusal must name the link member {link:?} and why: {error}"
            );
            assert_outside_untouched(outside.path());
        }
    }
}

/// Install refuses links in a source; load refuses one planted in the installed
/// tree afterwards, including on the path that serves installed plugins.
#[test]
fn an_installed_tree_with_a_planted_non_page_symlink_is_refused_at_load() {
    let (outside, secret) = outside_dir();
    let installed = tempfile::tempdir().expect("installed tree");
    std::fs::create_dir_all(installed.path().join("bin")).expect("plugin dirs");
    std::fs::write(installed.path().join(MANIFEST_FILE_NAME), MANIFEST).expect("manifest");
    std::fs::write(installed.path().join("bin/backend.sh"), "#!/bin/sh\n").expect("backend");
    load_plugin_dir_without_tests(installed.path()).expect("the tree loads before the edit");
    std::os::unix::fs::symlink(&secret, installed.path().join("bin/env")).expect("symlink");

    for load in [load_plugin_dir, load_plugin_dir_without_tests] {
        let error = load(installed.path()).expect_err("a planted link must refuse the load");
        assert!(
            matches!(&error, PluginLoadError::SymlinkRefused(text) if text.contains("bin/env")),
            "the refusal must name the planted link: {error}"
        );
    }
    assert_outside_untouched(outside.path());
}

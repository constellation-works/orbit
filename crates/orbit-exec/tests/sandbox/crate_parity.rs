//! `cw-sandbox` keeps its own copy of two answers Orbit also gives outside
//! the sandbox: how a policy glob reads, and which directory a path names.
//! A profile is checked with Orbit's copy and enforced with the crate's, so
//! the two must agree.

use cw_sandbox::rule::Glob;
use orbit_common::fs::physical::physical_with_missing_tail;
use orbit_types::policy::{compile_glob_regex, render_glob_path};
use std::path::PathBuf;

#[test]
fn a_policy_glob_reads_the_same_in_orbit_and_in_the_crate() {
    let rules = [
        "",
        ".",
        "/",
        "/**",
        "**",
        "*",
        "?",
        "/work",
        "/work/",
        "/work/**",
        "/work/*",
        "/work/*/**",
        "/work/**/.env",
        "/work/**/*.env.*",
        "**/secrets/**",
        "**/.env",
        "/work/a**b",
        "/work/***/c",
        "/work/?.txt",
        "/work/[a-z]{1,2}(x|y)+^$.txt",
        r"/work/a\b.env",
        "/work/naïve/\u{fffd}",
        "/work/line\nbreak/*",
        "/work/nul\0/*",
        "/Work/CASE",
        "/work/**/",
    ];
    let mut paths: Vec<PathBuf> = [
        "",
        "/",
        "/work",
        "/work/",
        "/work/.env",
        "/work/a/b/.env",
        "/work/a/b.env.local",
        "/work/secrets/key",
        "/work/a/secrets",
        "/work/ab",
        "/work/axxb",
        "/work/a/c",
        "/work/1.txt",
        "/work/é.txt",
        "/work/[a-z]{1,2}(x|y)+^$.txt",
        r"/work/a\b.env",
        "/work/a/b.env",
        "/work/naïve/\u{fffd}",
        "/work/line\nbreak/x",
        "/work/new\nline/.env",
        "/work/case",
        "/other/work",
    ]
    .map(PathBuf::from)
    .to_vec();
    #[cfg(unix)]
    paths.extend(
        [
            b"/work/\xff.txt".as_slice(),
            b"/work/naive/\xff",
            b"/work/\xff/.env",
        ]
        .map(|bytes| {
            use std::os::unix::ffi::OsStrExt;
            PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
        }),
    );

    for rule in rules {
        let orbit = compile_glob_regex(rule).expect("Orbit compiles the rule");
        let glob = Glob::new(rule).expect("the crate compiles the rule");
        assert_eq!(glob.pattern(), orbit.as_str(), "{rule:?}");
        // A rule body is the same with the `!` of an exclusion before it.
        let exclusion = Glob::new(&format!("!{rule}")).expect("the crate compiles the exclusion");
        assert_eq!(exclusion.pattern(), orbit.as_str(), "!{rule:?}");
        // The pattern text leaves out the case and newline flags.
        for path in &paths {
            assert_eq!(
                glob.matches(path),
                orbit.is_match(&render_glob_path(path)),
                "{rule:?} on {path:?}"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn a_path_names_the_same_directory_in_orbit_and_in_the_crate() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    std::fs::create_dir_all(root.join("real/inner")).expect("real tree");
    std::fs::write(root.join("file"), "").expect("file");
    symlink(root.join("real/inner"), root.join("link")).expect("link");
    symlink("real", root.join("relative-link")).expect("relative link");
    symlink(root.join("gone"), root.join("dangling")).expect("dangling link");
    symlink(root.join("loop"), root.join("loop")).expect("link loop");

    for tail in [
        "",
        ".",
        "real",
        "real/",
        "real/./inner",
        "real/missing/deep",
        "link",
        "link/missing",
        "link/..",
        "link/../sibling",
        "link/missing/..",
        "link/missing/../../up",
        "relative-link/inner/missing",
        "dangling",
        "dangling/child",
        "dangling/../real",
        "loop",
        "loop/child",
        "file/child",
        "missing/../link",
        "../../../../../../../../../../../../..",
    ] {
        let path = root.join(tail);
        assert_eq!(
            cw_sandbox::path::physical(&path),
            physical_with_missing_tail(&path),
            "{tail:?}"
        );
    }
}

use orbit_types::plugin::{
    ArchiveDigestError, PluginPin, PluginPinError, PluginPinFile, RenderedShellArg,
    git_commit_source, remote_archive_source, render_shell_arg,
};

const ARCHIVE_URL: &str = "https://example.com/orbit-graph-0.4.1.tar.gz";

const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn archive_pin(digest: Option<&str>) -> PluginPinFile {
    let mut file = PluginPinFile::default();
    file.plugins.push(PluginPin {
        name: "graph".into(),
        version: None,
        source: Some(ARCHIVE_URL.into()),
        digest: digest.map(str::to_string),
        artifact_digest: None,
        enabled: true,
    });
    file
}

/// No trust on first use: the fetch an unpinned archive source would make is
/// exactly the one whoever controls the URL would tamper with, so the pin
/// file refuses to describe it at all.
#[test]
fn an_archive_source_without_a_digest_is_refused() {
    let error = archive_pin(None).validate().unwrap_err();
    assert_eq!(
        error,
        PluginPinError::ArchiveDigestMissing {
            index: 0,
            url: ARCHIVE_URL.to_string()
        },
        "the refusal must name the pin entry and its source"
    );
}

#[test]
fn a_malformed_or_misplaced_digest_is_refused() {
    let error = archive_pin(Some("sha256:not-hex")).validate().unwrap_err();
    assert!(
        matches!(
            error,
            PluginPinError::InvalidDigest {
                index: 0,
                reason: ArchiveDigestError::Malformed { .. }
            }
        ),
        "a malformed digest names its entry: {error}"
    );
    let error = archive_pin(Some("0123456789abcdef"))
        .validate()
        .unwrap_err();
    assert!(
        matches!(
            error,
            PluginPinError::InvalidDigest {
                index: 0,
                reason: ArchiveDigestError::UnsupportedAlgorithm { .. }
            }
        ),
        "a digest without its algorithm prefix is refused: {error}"
    );

    // A digest on a source Orbit never downloads would claim a verification
    // the install does not perform.
    let mut git = archive_pin(Some(DIGEST));
    git.plugins[0].source = Some("git+https://example.com/graph.git#v0.4.1".into());
    let error = git.validate().unwrap_err();
    assert_eq!(
        error,
        PluginPinError::DigestWithoutArchive { index: 0 },
        "only a fetched archive is digest-verified"
    );
}

fn built_pin(source: &str, artifact_digest: &str) -> PluginPinFile {
    let mut file = PluginPinFile::default();
    file.plugins.push(PluginPin {
        name: "graph".into(),
        version: None,
        source: Some(source.into()),
        digest: None,
        artifact_digest: Some(artifact_digest.into()),
        enabled: true,
    });
    file
}

/// An artifact digest states what building one commit produces, so it is
/// only accepted beside a source pinned to a full commit: a branch, tag or
/// abbreviation names whatever the repository serves at fetch time.
#[test]
fn an_artifact_digest_requires_a_commit_pinned_git_source() {
    built_pin(
        &format!("git+https://example.com/graph.git#{COMMIT}"),
        DIGEST,
    )
    .validate()
    .expect("a full commit may carry an artifact digest");

    for source in [
        "git+https://example.com/graph.git#v0.4.1",
        "git+https://example.com/graph.git#0123456",
        "git+https://example.com/graph.git",
        "/srv/plugins/graph",
    ] {
        let error = built_pin(source, DIGEST).validate().unwrap_err();
        assert_eq!(
            error,
            PluginPinError::ArtifactDigestWithoutCommit { index: 0 },
            "{source}"
        );
    }

    let error = built_pin(
        &format!("git+https://example.com/graph.git#{COMMIT}"),
        "abc",
    )
    .validate()
    .unwrap_err();
    assert!(
        matches!(
            error,
            PluginPinError::InvalidArtifactDigest { index: 0, .. }
        ),
        "{error}"
    );
}

#[test]
fn pin_validation_and_source_matchers_reject_control_and_ansi_bytes() {
    for bad_source in [
        "https://example.com/graph.tar.gz?x=\x1b[31mpwn",
        "https://example.com/graph.tar.gz?x=a\nb",
        "https://example.com/graph.tar.gz?x=a\rb",
        "https://example.com/graph.tar.gz?x=a\0b",
        "https://example.com/graph.tar.gz?x=\u{202e}pwn",
        &format!("git+https://example.com/graph.git?x=\x1b[31mpwn#{COMMIT}"),
        "plain-source\x1b[31m",
    ] {
        let mut file = PluginPinFile::default();
        file.plugins.push(PluginPin {
            name: "graph".into(),
            version: None,
            source: Some(bad_source.into()),
            digest: None,
            artifact_digest: None,
            enabled: true,
        });
        let error = file.validate().unwrap_err();
        assert!(
            matches!(error, PluginPinError::InvalidSource { index: 0, .. }),
            "expected InvalidSource for {bad_source:?}, got {error:?}"
        );
        let rendered = error.to_string();
        assert!(
            !rendered.contains('\x1b')
                && !rendered.contains('\n')
                && !rendered.contains('\r')
                && !rendered.contains('\0')
                && !rendered.contains('\u{202e}'),
            "pin validation error must escape control characters: {rendered:?}"
        );
    }

    let mut bad_name_file = PluginPinFile::default();
    bad_name_file.plugins.push(PluginPin {
        name: "graph\x1b[31m".into(),
        version: None,
        source: None,
        digest: None,
        artifact_digest: None,
        enabled: true,
    });
    let name_error = bad_name_file.validate().unwrap_err().to_string();
    assert!(
        !name_error.contains('\x1b'),
        "invalid name error must escape control characters: {name_error:?}"
    );

    assert_eq!(remote_archive_source(ARCHIVE_URL), Some(ARCHIVE_URL));
    assert_eq!(
        remote_archive_source("https://example.com/graph.tar.gz?x=\x1b[31m"),
        None
    );

    let valid_git = format!("git+https://example.com/graph.git#{COMMIT}");
    assert_eq!(
        git_commit_source(&valid_git),
        Some(("https://example.com/graph.git", COMMIT.to_string()))
    );
    assert_eq!(
        git_commit_source(&format!(
            "git+https://example.com/graph.git?x=\x1b[31m#{COMMIT}"
        )),
        None
    );
}

#[test]
fn render_shell_arg_preserves_literal_metacharacters_and_separates_controls() {
    assert_eq!(
        render_shell_arg(ARCHIVE_URL),
        RenderedShellArg::Quoted(ARCHIVE_URL.into())
    );
    let git = format!("git+https://example.com/graph.git#{COMMIT}");
    assert_eq!(
        render_shell_arg(&git),
        RenderedShellArg::Quoted(format!("'{git}'").into())
    );

    for payload in [
        "https://example.com/demo.tar.gz?x=$(id);'q'",
        "git+https://example.com/repo.git;id;`uname`;\"q\"|cat&echo",
        "dir with spaces/'single'/$(sub)",
    ] {
        let RenderedShellArg::Quoted(quoted) = render_shell_arg(payload) else {
            panic!("printable metacharacter payload should quote: {payload:?}");
        };
        #[cfg(unix)]
        {
            let output = std::process::Command::new("sh")
                .args(["-c", &format!("printf '%s' {quoted}")])
                .output()
                .expect("run sh");
            assert!(output.status.success(), "{output:?}");
            assert_eq!(
                String::from_utf8(output.stdout).expect("utf8"),
                payload,
                "shell evaluation must recover exact literal payload for {quoted}"
            );
        }
    }

    let RenderedShellArg::Separated(escaped) = render_shell_arg("bad\x1b[31m\n\u{202e}") else {
        panic!("control characters must not be inlined into shell commands");
    };
    assert!(!escaped.contains('\x1b') && !escaped.contains('\n') && !escaped.contains('\u{202e}'));
    assert!(escaped.contains("\\u{1b}") && escaped.contains("\\n"));
}

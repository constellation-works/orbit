//  `decode_worktree_porcelain` at its public boundary: paths with embedded
//  newlines, `branch`, `locked <reason>`, and strict refusal of malformed
//  NUL-delimited listings.

#[test]
fn worktree_porcelain_decoder_handles_newlines_and_refuses_malformed_input() {
    use orbit_common::fs::git::{GitWorktreePorcelainRecord, decode_worktree_porcelain};

    let newline_listing = [
        b"worktree /tmp/repo/line\nbreak\0".as_slice(),
        b"HEAD 0123456789abcdef\0",
        b"branch refs/heads/feature/newline\0",
        b"locked reason with\nnewline\0\0",
    ]
    .concat();
    assert_eq!(
        decode_worktree_porcelain(&newline_listing).expect("valid NUL-delimited listing"),
        vec![GitWorktreePorcelainRecord {
            path: PathBuf::from("/tmp/repo/line\nbreak"),
            branch: Some("refs/heads/feature/newline".to_string()),
            locked: true,
        }]
    );

    let truncated = b"worktree /tmp/repo";
    let err = decode_worktree_porcelain(truncated).expect_err("missing NUL terminator must fail");
    assert!(
        err.to_string()
            .contains("git's worktree list ended inside a field"),
        "unexpected error: {err}"
    );

    let stray_attribute = b"locked reason\0\0";
    let err =
        decode_worktree_porcelain(stray_attribute).expect_err("attribute outside entry must fail");
    assert!(
        err.to_string()
            .contains("git's worktree list has an attribute outside any entry"),
        "unexpected error: {err}"
    );
}

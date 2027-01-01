//! Command evidence fixtures: the reporter's modes, the bytes each mode reports, and the secret
//! fragments no retained artifact may hold.

/// Every reporter mode `report_evidence.py` understands, in scenario order.
pub(super) const EVIDENCE_MODES: &str = "complete both partial-ghp partial redacted \
    partial-token partial-key partial-assignment partial-bearer partial-utf8 partial-both \
    secret-complete malformed malformed-secret missing-complete foreign outside outside-source \
    symlink fifo manifest-symlink manifest-oversized total-oversized invalid-utf8 parent-swap \
    oversized digest size unknown-write foreign-owner";

/// Secret fragments a boundary mode reports; none may survive in a retained artifact.
pub(super) const EVIDENCE_SECRETS: &[&str] = &[
    "ghp_Q",
    "github_pat_Q",
    "sk-QQ",
    "glpat-QQ",
    "AIzaQQ",
    "AKIAQQ",
    "npm_QQ",
    "xoxb-QQ",
    "fixture-secret-token",
    "QQQQ",
];

/// A long runner log whose only failure detail sits between large head and tail noise.
pub(super) fn evidence_raw_log() -> String {
    format!(
        "{}        FAIL [0.001s] fixture::suite broken\n  \
         scenario: middle-failure\n  assertion: durable-detail\n{}",
        "héád noise\n".repeat(20000),
        "tail noise\n".repeat(20000)
    )
}

/// The bytes the reporter copies into its evidence directory for `mode`.
pub(super) fn reported_evidence_bytes(mode: &str, raw: &str) -> Vec<u8> {
    match mode {
        "partial-ghp" | "partial-both" => {
            format!("{}ghp_{}", " ".repeat(1048576 - 38), "Q".repeat(34)).into_bytes()
        }
        "partial-token" => b"github_pat_QQQQQQQ".to_vec(),
        "partial-key" => concat!(
            "sk-QQQQQQQ\nglpat-QQQQQQQ\nAIzaQQQQQQQ\n",
            "AKIAQQQQQQQ\nnpm_QQQQQQQ\nxoxb-QQQQ",
        )
        .as_bytes()
        .to_vec(),
        "partial-assignment" => b"aws_secret_access_key=QQQQ\n{\"api_key\":\"QQQQ\nQQQQ".to_vec(),
        "partial-bearer" => b"Authorization: Bearer QQQQ\nBearer [REDACTED_AUTH]".to_vec(),
        "partial-utf8" => b"{\"api_key\":\"QQQQ\nQQQQ\xf0\x9f".to_vec(),
        "secret-complete" => format!(
            "{}ghp_{}\nsk-{}\nglpat-{}\ngithub_pat_{}\nAIza{}\nAKIA{}\nnpm_{}\nxoxb-{}\n\
             aws_secret_access_key=QQQQ\n{{\"api_key\":\"QQQQ\"}}\n\
             Bearer QQQQ\nBearer [REDACTED_AUTH]\n",
            " ".repeat(16384 - 38),
            "Q".repeat(36),
            "Q".repeat(20),
            "Q".repeat(20),
            "Q".repeat(22),
            "Q".repeat(35),
            "Q".repeat(16),
            "Q".repeat(36),
            "Q".repeat(10),
        )
        .into_bytes(),
        "redacted" => b"Authorization: Bearer fixture-secret-token\n".to_vec(),
        _ => raw.as_bytes().to_vec(),
    }
}

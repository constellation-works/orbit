// Existing expect calls in this module document local invariants; keep the allow scoped while the workspace lint is ratcheted.
#![allow(clippy::expect_used)]

use regex::{Captures, Regex};
use std::borrow::Cow;
use std::sync::OnceLock;

use super::env::redact_sensitive_env_text;

/// Marker that replaces an explicit secret value in literal-masked text.
pub(super) const LITERAL_MARKER: &str = "[REDACTED]";

static DEFAULT_PATTERN_REDACTOR: OnceLock<PatternRedactor> = OnceLock::new();

static ARGV_PATTERN_REDACTOR: OnceLock<PatternRedactor> = OnceLock::new();

static HIGH_CONFIDENCE_SINGLE_TOKEN_PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();

// ---------------------------------------------------------------------------
// Pattern-based redaction (HTTP + argv)
// ---------------------------------------------------------------------------

/// Regex-driven scrubber for credential shapes and infrastructure identifiers.
///
/// Builds to `default()` cover Authorization / x-api-key / URL key params /
/// Bearer / raw header lines, high-confidence provider credentials, and
/// structurally recognizable SSH fingerprints, public-key comments, and
/// connection hosts. Use [`argv_redactor`]
/// to also catch short bare `sk-…` tokens — needed when scrubbing subprocess
/// argv where a provider key sometimes ends up mis-configured.
///
/// Pattern compilation is process-cached. [`Regex`] is Arc-backed, so cloning
/// a redactor does not recompile.
#[derive(Clone)]
pub struct PatternRedactor {
    patterns: Vec<PatternRule>,
}

impl PatternRedactor {
    /// Shared default for unknown-shape persisted text.
    ///
    /// Clones the process-cached HTTP redactor; patterns are compiled once.
    pub fn http_default() -> Self {
        default_pattern_redactor().clone()
    }

    fn compile_http_default() -> Self {
        const OP_REDACT_SECRET: &[MatchOp] = &[MatchOp::RedactGap("[REDACTED_SECRET]")];
        const OP_REDACT_FINGERPRINT: &[MatchOp] =
            &[MatchOp::RedactGap("[REDACTED_SSH_FINGERPRINT]")];
        const OP_KEEP1_REDACT_SECRET: &[MatchOp] = &[
            MatchOp::KeepGroup(1),
            MatchOp::RedactGap("[REDACTED_SECRET]"),
        ];
        const OP_KEEP1_REDACT_AUTH: &[MatchOp] =
            &[MatchOp::KeepGroup(1), MatchOp::RedactGap("[REDACTED_AUTH]")];
        const OP_KEEP12_REDACT_AUTH: &[MatchOp] = &[
            MatchOp::KeepGroup(1),
            MatchOp::KeepGroup(2),
            MatchOp::RedactGap("[REDACTED_AUTH]"),
        ];
        const OP_KEEP12_REDACT_AUTH_KEEP3: &[MatchOp] = &[
            MatchOp::KeepGroup(1),
            MatchOp::KeepGroup(2),
            MatchOp::RedactGap("[REDACTED_AUTH]"),
            MatchOp::KeepGroup(3),
        ];
        const OP_KEEP12_REDACT_AUTH_KEEP4: &[MatchOp] = &[
            MatchOp::KeepGroup(1),
            MatchOp::KeepGroup(2),
            MatchOp::RedactGap("[REDACTED_AUTH]"),
            MatchOp::KeepGroup(4),
        ];
        const OP_KEEP1_REDACT_SSH_HOST_KEEP2: &[MatchOp] = &[
            MatchOp::KeepGroup(1),
            MatchOp::RedactGap("[REDACTED_SSH_HOST]"),
            MatchOp::KeepGroup(2),
        ];

        // JSON string contents: escapes pass through, a bare quote or line break ends them.
        let json_string_body = r#"((?:\\[^\r\n]|[^"\\\r\n])*)"#;

        let patterns = vec![
            PatternRule::new(
                Regex::new(&format!(r#"(?i)("authorization"\s*:\s*"){json_string_body}(")"#))
                    .expect("valid regex"),
                r#""authorization":"[REDACTED_AUTH]""#,
                &[
                    MatchOp::NormalizeGroup(1, "\"authorization\":\""),
                    MatchOp::RedactGroup(2, "[REDACTED_AUTH]"),
                    MatchOp::KeepGroup(3),
                ],
            ),
            PatternRule::new(
                Regex::new(r#"(?i)("x-api-key"\s*:\s*")((?:\\[^\r\n]|[^"\\\r\n])*)(")"#)
                    .expect("valid regex"),
                r#""x-api-key":"[REDACTED_AUTH]""#,
                &[
                    MatchOp::NormalizeGroup(1, "\"x-api-key\":\""),
                    MatchOp::RedactGroup(2, "[REDACTED_AUTH]"),
                    MatchOp::KeepGroup(3),
                ],
            ),
            PatternRule::new(
                Regex::new(&format!(
                    r#"(?i)("x-orbit-press-token"\s*:\s*"){json_string_body}(")"#
                ))
                .expect("valid regex"),
                r#""x-orbit-press-token":"[REDACTED_AUTH]""#,
                &[
                    MatchOp::NormalizeGroup(1, "\"x-orbit-press-token\":\""),
                    MatchOp::RedactGroup(2, "[REDACTED_AUTH]"),
                    MatchOp::KeepGroup(3),
                ],
            ),
            PatternRule::new(
                Regex::new(&format!(
                    r#"(?i)("claim_token"[ \t\r\n]*:[ \t\r\n]*"){json_string_body}(")"#
                ))
                .expect("valid regex"),
                "${1}[REDACTED_AUTH]${3}",
                &[
                    MatchOp::KeepGroup(1),
                    MatchOp::RedactGroup(2, "[REDACTED_AUTH]"),
                    MatchOp::KeepGroup(3),
                ],
            ),
            PatternRule::new(
                Regex::new(
                    r#"(?i)(\\"claim_token\\"[ \t]*:[ \t]*\\")((?:\\\\|\\[^"\\\r\n]|[^"\\\r\n])*)(\\")"#,
                )
                .expect("valid regex"),
                "${1}[REDACTED_AUTH]${3}",
                &[
                    MatchOp::KeepGroup(1),
                    MatchOp::RedactGroup(2, "[REDACTED_AUTH]"),
                    MatchOp::KeepGroup(3),
                ],
            ),
            PatternRule::new(
                Regex::new(
                    r#"(?i)("(?:set-)?cookie"[ \t\r\n]*:[ \t\r\n]*")((?:\\[^\r\n]|[^"\\\r\n])+)(")"#,
                )
                .expect("valid regex"),
                "${1}[REDACTED_AUTH]${3}",
                &[
                    MatchOp::KeepGroup(1),
                    MatchOp::RedactGroup(2, "[REDACTED_AUTH]"),
                    MatchOp::KeepGroup(3),
                ],
            ),
            PatternRule::new(
                Regex::new(
                    r#"(?i)(\\"(?:authorization|x-api-key|x-orbit-press-token|(?:set-)?cookie)\\"(?:[ \t]|\\[rn])*:(?:[ \t]|\\[rn])*\\")((?:\\\\\\"|\\\\|\\[^"\\\r\n]|[^"\\\r\n])+)(\\")"#,
                )
                .expect("valid regex"),
                "${1}[REDACTED_AUTH]${3}",
                &[
                    MatchOp::KeepGroup(1),
                    MatchOp::RedactGroup(2, "[REDACTED_AUTH]"),
                    MatchOp::KeepGroup(3),
                ],
            ),
            PatternRule::new(
                Regex::new(r#"(?i)("api[_-]?key"\s*:\s*")((?:\\[^\r\n]|[^"\\\r\n])*)(")"#)
                    .expect("valid regex"),
                r#""api_key":"[REDACTED_AUTH]""#,
                &[
                    MatchOp::NormalizeGroup(1, "\"api_key\":\""),
                    MatchOp::RedactGroup(2, "[REDACTED_AUTH]"),
                    MatchOp::KeepGroup(3),
                ],
            ),
            // Pretty-printed JSON API-key properties allow JSON whitespace
            // (including line breaks) around the colon. Keep this separate
            // from general assignments, whose horizontal-only separators
            // prevent an empty assignment from consuming the next line.
            PatternRule::new(
                Regex::new(
                    r#"(?i)(^|[^\p{L}\p{N}_-])("(?:[a-z0-9]+[_-])*api[_-]?key"[ \t\r\n]*:[ \t\r\n]*")(?:\\[^\r\n]|[^"\\\r\n])+(\")"#,
                )
                .expect("valid regex"),
                "$1$2[REDACTED_AUTH]$3",
                OP_KEEP12_REDACT_AUTH_KEEP3,
            ),
            PatternRule::new(
                Regex::new(
                    r#"(^|[^\p{L}\p{N}_-])("(?:(?:[A-Za-z0-9_-]*?(?:[a-z0-9](?:Api|API)|[A-Z]Api|API)(?i:key)))"[ \t\r\n]*:[ \t\r\n]*")(?:\\[^\r\n]|[^"\\\r\n])+(\")"#,
                )
                .expect("valid regex"),
                "$1$2[REDACTED_AUTH]$3",
                OP_KEEP12_REDACT_AUTH_KEEP3,
            ),
            // Same-line API-key assignments (`key=value` / `key: value`),
            // wherever they appear on the line, not only at line start.
            // The key must end in an `api key` segment at a separator,
            // camel-case or all-caps `API` boundary (mirroring the log
            // window classifier), so `capiKey` and `api_keyboard` stay
            // readable. An empty value has nothing to mask. Separator
            // whitespace is horizontal-only so an empty assignment never
            // consumes a value from the following line.
            PatternRule::new(
                Regex::new(
                    r#"(?i)(^|[^\p{L}\p{N}_-])(((?:[a-z0-9]+[_-])*api[_-]?key)["'\)\]]?[ \t]*[:=][ \t]*")(?:\\[^\r\n]|[^"\\\r\n])+(\")"#,
                )
                .expect("valid regex"),
                "${1}${2}[REDACTED_AUTH]${4}",
                OP_KEEP12_REDACT_AUTH_KEEP4,
            ),
            PatternRule::new(
                Regex::new(
                    r#"(?i)(^|[^\p{L}\p{N}_-])(((?:[a-z0-9]+[_-])*api[_-]?key)["'\)\]]?[ \t]*[:=][ \t]*')(?:\\[^\r\n]|[^'\\\r\n])+(')"#,
                )
                .expect("valid regex"),
                "${1}${2}[REDACTED_AUTH]${4}",
                OP_KEEP12_REDACT_AUTH_KEEP4,
            ),
            // Literal single-quoted values ending in one backslash: the
            // escape-aware entry above consumes the closing quote as an
            // escape, so this ordered fallback (no quote in the value body,
            // final backslash before the terminator) masks them instead.
            PatternRule::new(
                Regex::new(
                    r#"(?i)(^|[^\p{L}\p{N}_-])(((?:[a-z0-9]+[_-])*api[_-]?key)["'\)\]]?[ \t]*[:=][ \t]*')(?:[^'\r\n]*\\)(')"#,
                )
                .expect("valid regex"),
                "${1}${2}[REDACTED_AUTH]${4}",
                OP_KEEP12_REDACT_AUTH_KEEP4,
            ),
            PatternRule::new(
                Regex::new(
                    r#"(^|[^\p{L}\p{N}_-])((?:[A-Za-z0-9_-]*?(?:[a-z0-9](?:Api|API)|[A-Z]Api|API)(?i:key))["'\)\]]?[ \t]*[:=][ \t]*")(?:\\[^\r\n]|[^"\\\r\n])+(\")"#,
                )
                .expect("valid regex"),
                "${1}${2}[REDACTED_AUTH]${3}",
                OP_KEEP12_REDACT_AUTH_KEEP3,
            ),
            PatternRule::new(
                Regex::new(
                    r#"(^|[^\p{L}\p{N}_-])((?:[A-Za-z0-9_-]*?(?:[a-z0-9](?:Api|API)|[A-Z]Api|API)(?i:key))["'\)\]]?[ \t]*[:=][ \t]*')(?:\\[^\r\n]|[^'\\\r\n])+(')"#,
                )
                .expect("valid regex"),
                "${1}${2}[REDACTED_AUTH]${3}",
                OP_KEEP12_REDACT_AUTH_KEEP3,
            ),
            // Camel-case counterpart of the literal trailing-backslash
            // fallback above.
            PatternRule::new(
                Regex::new(
                    r#"(^|[^\p{L}\p{N}_-])((?:[A-Za-z0-9_-]*?(?:[a-z0-9](?:Api|API)|[A-Z]Api|API)(?i:key))["'\)\]]?[ \t]*[:=][ \t]*')(?:[^'\r\n]*\\)(')"#,
                )
                .expect("valid regex"),
                "${1}${2}[REDACTED_AUTH]${3}",
                OP_KEEP12_REDACT_AUTH_KEEP3,
            ),
            PatternRule::new(
                Regex::new(
                    r#"(?i)(^|[^\p{L}\p{N}_-])(((?:[a-z0-9]+[_-])*api[_-]?key)["'\)\]]?[ \t]*[:=][ \t]*)(?:\[REDACTED[A-Z_]*\]|\[|[^\s"',;\[\]\)}]+)+"#,
                )
                .expect("valid regex"),
                "${1}${2}[REDACTED_AUTH]",
                OP_KEEP12_REDACT_AUTH,
            )
            .with_bridge_chars(is_api_key_value_char),
            PatternRule::new(
                Regex::new(
                    r#"(^|[^\p{L}\p{N}_-])((?:[A-Za-z0-9_-]*?(?:[a-z0-9](?:Api|API)|[A-Z]Api|API)(?i:key))["'\)\]]?[ \t]*[:=][ \t]*)(?:\[REDACTED[A-Z_]*\]|\[|[^\s"',;\[\]\)}]+)+"#,
                )
                .expect("valid regex"),
                "${1}${2}[REDACTED_AUTH]",
                OP_KEEP12_REDACT_AUTH,
            )
            .with_bridge_chars(is_api_key_value_char),
            PatternRule::new(
                Regex::new(r#"(?i)(bearer\s+)([A-Za-z0-9._\-+/=]+)"#).expect("valid regex"),
                "Bearer [REDACTED_AUTH]",
                &[
                    MatchOp::NormalizeGroup(1, "Bearer "),
                    MatchOp::RedactGroup(2, "[REDACTED_AUTH]"),
                ],
            ),
            PatternRule::new(
                Regex::new(r"(?im)^(\s*authorization\s*:\s*).+$").expect("valid regex"),
                "${1}[REDACTED_AUTH]",
                OP_KEEP1_REDACT_AUTH,
            ),
            PatternRule::new(
                Regex::new(r"(?im)^(\s*x-api-key\s*:\s*).+$").expect("valid regex"),
                "${1}[REDACTED_AUTH]",
                OP_KEEP1_REDACT_AUTH,
            ),
            PatternRule::new(
                Regex::new(r"(?im)^(\s*api[_-]?key\s*:\s*).+$").expect("valid regex"),
                "${1}[REDACTED_AUTH]",
                OP_KEEP1_REDACT_AUTH,
            ),
            PatternRule::new(
                Regex::new(r"(?im)^([ \t]*x-orbit-press-token[ \t]*:[ \t]*).+$")
                    .expect("valid regex"),
                "${1}[REDACTED_AUTH]",
                OP_KEEP1_REDACT_AUTH,
            ),
            PatternRule::new(
                Regex::new(
                    r#"(?i)(^|[^\p{L}\p{N}_-])(x-orbit-press-token[ \t]*[:=][ \t]*)(?:\[REDACTED[A-Z_]*\]|\[|[^\s"',;\[\]\)}]+)+"#,
                )
                .expect("valid regex"),
                "${1}${2}[REDACTED_AUTH]",
                OP_KEEP12_REDACT_AUTH,
            )
            .with_bridge_chars(is_api_key_value_char),
            PatternRule::new(
                Regex::new(r"(?im)^([ \t]*(?:set-)?cookie[ \t]*:[ \t]*).+$").expect("valid regex"),
                "${1}[REDACTED_AUTH]",
                OP_KEEP1_REDACT_AUTH,
            ),
            PatternRule::new(
                Regex::new(
                    r#"(?i)((?:(?:^|[^\\])"|\\r\\n|\\n)[ \t]*(?:authorization|x-api-key|x-orbit-press-token|(?:set-)?cookie)[ \t]*:[ \t]*)(?:\\[^rn\\\r\n]|\\\\|[^"\\\r\n])+"#,
                )
                .expect("valid regex"),
                "${1}[REDACTED_AUTH]",
                OP_KEEP1_REDACT_AUTH,
            ),
            PatternRule::new(
                Regex::new(
                    r#"(?i)(\\"[ \t]*(?:authorization|x-api-key|x-orbit-press-token|(?:set-)?cookie)[ \t]*:[ \t]*)(?:\\\\|\\[^rn"\\\r\n]|[^"\\\r\n])+"#,
                )
                .expect("valid regex"),
                "${1}[REDACTED_AUTH]",
                OP_KEEP1_REDACT_AUTH,
            ),
            // Press enrolment tickets carried in URL fragments or query strings.
            PatternRule::new(
                Regex::new(
                    r#"(?i)([#?&]press-ticket=)(?:\[REDACTED[A-Z_]*\]|\[|[^&#\s"',;\[\]\)}>\\]+)+"#,
                )
                .expect("valid regex"),
                "${1}[REDACTED_AUTH]",
                OP_KEEP1_REDACT_AUTH,
            )
            .with_bridge_chars(is_press_ticket_value_char),
            // The value stops at JSON / quoting delimiters (`"`, `}`, `]`,
            // `)`, …) as well as `&` and whitespace, so redacting a
            // serialized JSON document cannot consume its terminators and
            // leave an unterminated string. An already-redacted placeholder
            // is matched whole so it is replaced by itself, not truncated
            // at its closing bracket.
            PatternRule::new(
                Regex::new(r#"(?i)([?&]key=)(?:\[REDACTED[A-Z_]*\]|\[|[^&\s"',;\[\]\)}]+)+"#)
                    .expect("valid regex"),
                "${1}[REDACTED_AUTH]",
                OP_KEEP1_REDACT_AUTH,
            )
            .with_bridge_chars(is_query_key_value_char),
            // `ssh-keygen -l` output: redact the fingerprint and the key comment,
            // while retaining key size and algorithm for diagnostic value.
            PatternRule::new(
                Regex::new(
                    r"(?im)^(\s*\d{3,4}\s+)SHA256:[A-Za-z0-9+/]{43}\s+[^\r\n]+?\s+(\((?:RSA|DSA|ECDSA|ED25519)\))\s*$",
                )
                .expect("valid regex"),
                "${1}[REDACTED_SSH_FINGERPRINT] [REDACTED_SSH_KEY_COMMENT] ${2}",
                &[
                    MatchOp::KeepGroup(1),
                    MatchOp::RedactGap("[REDACTED_SSH_FINGERPRINT] [REDACTED_SSH_KEY_COMMENT] "),
                    MatchOp::KeepGroup(2),
                ],
            ),
            // OpenSSH verbose key-offer lines identify the local key through a
            // path or comment immediately before its algorithm and fingerprint.
            PatternRule::new(
                Regex::new(
                    r"(?im)^(\s*(?:debug\d+:\s*)?(?:Offering public key|Will attempt key|Server accepts key):\s+)[^\r\n]+?\s+((?:RSA|DSA|ECDSA|ED25519)(?:-SK)?\s+)SHA256:[A-Za-z0-9+/]{43}([^\r\n]*)$",
                )
                .expect("valid regex"),
                "${1}[REDACTED_SSH_KEY_COMMENT] ${2}[REDACTED_SSH_FINGERPRINT]${3}",
                &[
                    MatchOp::KeepGroup(1),
                    MatchOp::RedactGap("[REDACTED_SSH_KEY_COMMENT] "),
                    MatchOp::KeepGroup(2),
                    MatchOp::RedactGap("[REDACTED_SSH_FINGERPRINT]"),
                    MatchOp::KeepGroup(3),
                ],
            ),
            // A serialized OpenSSH public key may carry an arbitrary comment
            // after its base64 material. Preserve the public key, redact only
            // the comment that commonly names a person, host, or key role.
            PatternRule::new(
                Regex::new(
                    r"(?im)^(\s*(?:ssh-(?:rsa|dss|ed25519)|ecdsa-sha2-nistp(?:256|384|521)|sk-(?:ssh-ed25519|ecdsa-sha2-nistp256)@openssh\.com)\s+[A-Za-z0-9+/]{20,}={0,3})(\s+)([^\r\n]+)$",
                )
                .expect("valid regex"),
                "${1} [REDACTED_SSH_KEY_COMMENT]",
                &[
                    MatchOp::KeepGroup(1),
                    MatchOp::NormalizeGroup(2, " "),
                    MatchOp::RedactGroup(3, "[REDACTED_SSH_KEY_COMMENT]"),
                ],
            ),
            // Host redaction is deliberately limited to canonical OpenSSH
            // diagnostic sentences. A general hostname regex would erase
            // repository prose, model names, paths, and other useful records.
            PatternRule::new(
                Regex::new(
                    r"(?im)^(\s*(?:debug\d+:\s*)?Connecting to\s+)\S+(?:\s+\[[^\]\r\n]+\])?(\s+port\s+\d+\.)\s*$",
                )
                .expect("valid regex"),
                "${1}[REDACTED_SSH_HOST]${2}",
                OP_KEEP1_REDACT_SSH_HOST_KEEP2,
            ),
            PatternRule::new(
                Regex::new(
                    r"(?im)^(\s*(?:debug\d+:\s*)?Authenticating to\s+)\S+(\s+as\s+[^\r\n]+)$",
                )
                .expect("valid regex"),
                "${1}[REDACTED_SSH_HOST]${2}",
                OP_KEEP1_REDACT_SSH_HOST_KEEP2,
            ),
            PatternRule::new(
                Regex::new(
                    r"(?im)^(\s*Authenticated to\s+)\S+(?:\s+\([^\r\n)]+\))?(\.)\s*$",
                )
                .expect("valid regex"),
                "${1}[REDACTED_SSH_HOST]${2}",
                OP_KEEP1_REDACT_SSH_HOST_KEEP2,
            ),
            PatternRule::new(
                Regex::new(r"SHA256:[A-Za-z0-9+/]{43}=").expect("valid regex"),
                "[REDACTED_SSH_FINGERPRINT]",
                OP_REDACT_FINGERPRINT,
            ),
            PatternRule::new(
                Regex::new(r"SHA256:[A-Za-z0-9+/]{43}\b").expect("valid regex"),
                "[REDACTED_SSH_FINGERPRINT]",
                OP_REDACT_FINGERPRINT,
            ),
            PatternRule::new(
                // Keep provider-key matching at a token boundary. Without the
                // prefix capture, `task-checkout-projections` is misread from
                // its trailing `sk-` as a provider key.
                Regex::new(r"(^|[^\p{L}\p{N}_-])sk-[A-Za-z0-9_\-]{20,}")
                    .expect("valid regex"),
                "${1}[REDACTED_SECRET]",
                OP_KEEP1_REDACT_SECRET,
            )
            // When an inner literal secret is masked to `[REDACTED]`, match
            // across it only if its original bytes are token characters, and
            // enforce the 20-char tail floor (`sk-` + 20) against the
            // original span so short non-secret strings are not expanded into
            // matches. A `[REDACTED]` in the original text never bridges.
            .with_literal_regex(
                Regex::new(r"(^|[^\p{L}\p{N}_-])sk-(?:\[REDACTED\]|[A-Za-z0-9_\-])+")
                    .expect("valid regex"),
                Some(23),
                is_sk_token_char,
            ),
            PatternRule::new(
                Regex::new(r"AIza[0-9A-Za-z_\-]{35}").expect("valid regex"),
                "[REDACTED_SECRET]",
                OP_REDACT_SECRET,
            ),
            PatternRule::new(
                Regex::new(r"glpat-[A-Za-z0-9_\-]{20,}").expect("valid regex"),
                "[REDACTED_SECRET]",
                OP_REDACT_SECRET,
            ),
            PatternRule::new(
                Regex::new(r"github_pat_[A-Za-z0-9_]{22,}").expect("valid regex"),
                "[REDACTED_SECRET]",
                OP_REDACT_SECRET,
            ),
            PatternRule::new(
                Regex::new(r"(?:ghs_[A-Za-z0-9_.\-]{36,}|gh[opur]_[A-Za-z0-9]{36,})")
                    .expect("valid regex"),
                "[REDACTED_SECRET]",
                OP_REDACT_SECRET,
            ),
            PatternRule::new(
                Regex::new(r"AKIA[0-9A-Z]{16}").expect("valid regex"),
                "[REDACTED_SECRET]",
                OP_REDACT_SECRET,
            ),
            PatternRule::new(
                Regex::new(&format!(
                    r#"(?i)("aws[_-]?secret[_-]?access[_-]?key"\s*:\s*"){json_string_body}(")"#
                ))
                    .expect("valid regex"),
                "${1}[REDACTED_SECRET]\"",
                &[
                    MatchOp::KeepGroup(1),
                    MatchOp::RedactGroup(2, "[REDACTED_SECRET]"),
                    MatchOp::KeepGroup(3),
                ],
            ),
            PatternRule::new(
                Regex::new(r"(?i)\b(aws[_-]?secret[_-]?access[_-]?key\s*=\s*)[^&\s]+")
                    .expect("valid regex"),
                "${1}[REDACTED_SECRET]",
                OP_KEEP1_REDACT_SECRET,
            ),
            PatternRule::new(
                Regex::new(r"npm_[A-Za-z0-9]{36}").expect("valid regex"),
                "[REDACTED_SECRET]",
                OP_REDACT_SECRET,
            ),
            PatternRule::new(
                Regex::new(r"([A-Za-z][A-Za-z0-9+.\-]*://[^/\s:@?#]+:)[^@\s/?#]+(@)")
                    .expect("valid regex"),
                "${1}[REDACTED_SECRET]${2}",
                &[
                    MatchOp::KeepGroup(1),
                    MatchOp::RedactGap("[REDACTED_SECRET]"),
                    MatchOp::KeepGroup(2),
                ],
            ),
            PatternRule::new(
                Regex::new(r"xox[baprs]-[A-Za-z0-9\-]{10,}").expect("valid regex"),
                "[REDACTED_SECRET]",
                OP_REDACT_SECRET,
            ),
            // Bearer tokens of the removed Orbit lease listener.
            PatternRule::new(
                Regex::new(r"orbl_[A-Za-z0-9]{32,}").expect("valid regex"),
                "[REDACTED_SECRET]",
                OP_REDACT_SECRET,
            ),
        ];
        Self { patterns }
    }

    fn compile_argv_secrets() -> Self {
        let mut me = default_pattern_redactor().clone();
        me.patterns.push(
            PatternRule::new(
                Regex::new(r"(^|[^\p{L}\p{N}_-])sk-[A-Za-z0-9_\-]+").expect("valid regex"),
                "${1}[REDACTED_API_KEY]",
                &[
                    MatchOp::KeepGroup(1),
                    MatchOp::RedactGap("[REDACTED_API_KEY]"),
                ],
            )
            .with_literal_regex(
                Regex::new(r"(^|[^\p{L}\p{N}_-])sk-(?:\[REDACTED\]|[A-Za-z0-9_\-])+")
                    .expect("valid regex"),
                None,
                is_sk_token_char,
            ),
        );
        me
    }

    /// Apply all patterns in order to `input`.
    pub fn apply_str(&self, input: &str) -> String {
        let mut out: Cow<'_, str> = Cow::Borrowed(input);
        for rule in &self.patterns {
            match rule.regex.replace_all(&out, rule.replacement) {
                Cow::Borrowed(_) => {}
                Cow::Owned(new) => out = Cow::Owned(new),
            }
        }
        out.into_owned()
    }

    /// Apply all patterns in order while preserving original byte-span origins
    /// for every segment of the result.
    pub(super) fn apply_with_segments(&self, input: &str) -> Vec<RedactionSegment> {
        if input.is_empty() {
            return Vec::new();
        }
        let segments = vec![RedactionSegment::Original {
            start: 0,
            end: input.len(),
        }];
        self.apply_to_segments(input, segments, SegmentPassMode::OriginalText)
    }

    /// Match again with literal spans masked, preserving their original offsets.
    pub(super) fn apply_with_literal_spans(
        &self,
        input: &str,
        literal_spans: &[(usize, usize)],
    ) -> Vec<RedactionSegment> {
        let mut segments = Vec::new();
        let mut cursor = 0;
        for &(start, end) in literal_spans {
            if cursor < start {
                segments.push(RedactionSegment::Original {
                    start: cursor,
                    end: start,
                });
            }
            segments.push(RedactionSegment::Redacted {
                start,
                end,
                marker: LITERAL_MARKER,
            });
            cursor = end;
        }
        if cursor < input.len() {
            segments.push(RedactionSegment::Original {
                start: cursor,
                end: input.len(),
            });
        }
        self.apply_to_segments(input, segments, SegmentPassMode::LiteralMasked)
    }

    fn apply_to_segments(
        &self,
        input: &str,
        mut segments: Vec<RedactionSegment>,
        mode: SegmentPassMode,
    ) -> Vec<RedactionSegment> {
        let mut cur = String::new();
        for segment in &segments {
            segment.push_text(input, &mut cur);
        }
        for rule in &self.patterns {
            let regex = match mode {
                SegmentPassMode::OriginalText => &rule.regex,
                SegmentPassMode::LiteralMasked => {
                    rule.literal_regex.as_ref().unwrap_or(&rule.regex)
                }
            };
            let haystack = match (mode, rule.bridge_chars) {
                (SegmentPassMode::LiteralMasked, Some(allows)) => Cow::Owned(bridge_text(
                    input,
                    &segments,
                    allows,
                    rule.literal_regex.is_some(),
                )),
                _ => Cow::Borrowed(cur.as_str()),
            };
            let mut matches = regex.captures_iter(&haystack).peekable();
            if matches.peek().is_none() {
                continue;
            }
            let seg_offsets = segment_offsets(&segments);
            let view = SegmentView {
                segments: &segments,
                offsets: &seg_offsets,
                cur_len: cur.len(),
            };
            let mut next_segments = Vec::with_capacity(segments.len());
            let mut pos = 0usize;
            let mut changed = false;
            for caps in matches {
                let Some(full) = caps.get(0) else {
                    continue;
                };
                if let Some(min_bytes) = rule.min_tail_origin_bytes
                    && matches!(mode, SegmentPassMode::LiteralMasked)
                {
                    let tail_start = caps.get(1).map_or(full.start(), |prefix| prefix.end());
                    let (orig_start, orig_end) = view.origin_span(tail_start, full.end());
                    if orig_end.saturating_sub(orig_start) < min_bytes {
                        continue;
                    }
                }
                changed = true;
                view.slice_into(pos, full.start(), &mut next_segments);
                apply_match_ops(
                    &view,
                    (full.start(), full.end()),
                    &caps,
                    rule.ops,
                    &mut next_segments,
                );
                pos = full.end();
            }
            if !changed {
                continue;
            }
            view.slice_into(pos, cur.len(), &mut next_segments);
            segments = next_segments;
            cur.clear();
            for segment in &segments {
                segment.push_text(input, &mut cur);
            }
        }
        segments
    }
}

impl Default for PatternRedactor {
    fn default() -> Self {
        Self::http_default()
    }
}

#[derive(Clone, Copy)]
enum SegmentPassMode {
    OriginalText,
    LiteralMasked,
}

#[derive(Clone)]
struct PatternRule {
    regex: Regex,
    literal_regex: Option<Regex>,
    min_tail_origin_bytes: Option<usize>,
    /// Characters a literal-masked span's original bytes may contain for the
    /// rule to match across its `[REDACTED]` marker.
    bridge_chars: Option<fn(char) -> bool>,
    replacement: &'static str,
    ops: &'static [MatchOp],
}

impl PatternRule {
    fn new(regex: Regex, replacement: &'static str, ops: &'static [MatchOp]) -> Self {
        Self {
            regex,
            literal_regex: None,
            min_tail_origin_bytes: None,
            bridge_chars: None,
            replacement,
            ops,
        }
    }

    fn with_literal_regex(
        mut self,
        literal_regex: Regex,
        min_tail_origin_bytes: Option<usize>,
        bridge_chars: fn(char) -> bool,
    ) -> Self {
        self.literal_regex = Some(literal_regex);
        self.min_tail_origin_bytes = min_tail_origin_bytes;
        self.bridge_chars = Some(bridge_chars);
        self
    }

    /// Restrict literal-masked bridging of the rule's own regex to spans whose
    /// original bytes are all `bridge_chars`.
    fn with_bridge_chars(mut self, bridge_chars: fn(char) -> bool) -> Self {
        self.bridge_chars = Some(bridge_chars);
        self
    }
}

#[derive(Clone, Copy)]
enum MatchOp {
    /// Keep capture group `usize` verbatim.
    KeepGroup(usize),
    /// Replace capture group `usize` with normalized non-secret text.
    NormalizeGroup(usize, &'static str),
    /// Replace capture group `usize` with a redacted placeholder.
    RedactGroup(usize, &'static str),
    /// Replace the span up to the next captured op (or match end) with a
    /// redacted placeholder.
    RedactGap(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RedactionSegment {
    Original {
        start: usize,
        end: usize,
    },
    Normalized {
        start: usize,
        end: usize,
        text: String,
    },
    Redacted {
        start: usize,
        end: usize,
        marker: &'static str,
    },
}

impl RedactionSegment {
    fn current_len(&self) -> usize {
        match self {
            Self::Original { start, end } => end - start,
            Self::Normalized { text, .. } => text.len(),
            Self::Redacted { marker, .. } => marker.len(),
        }
    }

    fn orig_range(&self) -> (usize, usize) {
        match self {
            Self::Original { start, end }
            | Self::Normalized { start, end, .. }
            | Self::Redacted { start, end, .. } => (*start, *end),
        }
    }

    fn push_text(&self, input: &str, out: &mut String) {
        match self {
            Self::Original { start, end } => out.push_str(&input[*start..*end]),
            Self::Normalized { text, .. } => out.push_str(text),
            Self::Redacted { marker, .. } => out.push_str(marker),
        }
    }
}

struct SegmentView<'a> {
    segments: &'a [RedactionSegment],
    offsets: &'a [usize],
    cur_len: usize,
}

impl<'a> SegmentView<'a> {
    fn slice_into(&self, a: usize, b: usize, out: &mut Vec<RedactionSegment>) {
        if a >= b {
            return;
        }
        let first = self
            .offsets
            .partition_point(|&off| off <= a)
            .saturating_sub(1);
        for (idx, seg) in self.segments.iter().enumerate().skip(first) {
            let seg_start = self.offsets[idx];
            if seg_start >= b {
                break;
            }
            let seg_end = self.offsets[idx + 1];
            let local_a = a.saturating_sub(seg_start);
            let local_b = b.min(seg_end) - seg_start;
            if local_a >= local_b {
                continue;
            }
            match seg {
                RedactionSegment::Original { start, .. } => {
                    out.push(RedactionSegment::Original {
                        start: start + local_a,
                        end: start + local_b,
                    });
                }
                RedactionSegment::Normalized { start, end, text } => {
                    let sliced = if local_a == 0 && local_b == text.len() {
                        text.clone()
                    } else {
                        text[local_a..local_b].to_string()
                    };
                    out.push(RedactionSegment::Normalized {
                        start: *start,
                        end: *end,
                        text: sliced,
                    });
                }
                RedactionSegment::Redacted { start, end, marker } => {
                    if local_a == 0 && local_b == marker.len() {
                        out.push(RedactionSegment::Redacted {
                            start: *start,
                            end: *end,
                            marker,
                        });
                    } else {
                        out.push(RedactionSegment::Normalized {
                            start: *start,
                            end: *end,
                            text: marker[local_a..local_b].to_string(),
                        });
                    }
                }
            }
        }
    }

    fn origin_span(&self, a: usize, b: usize) -> (usize, usize) {
        if self.segments.is_empty() {
            return (0, 0);
        }
        if a >= b {
            let offset =
                if a >= self.cur_len {
                    self.segments.last().map_or(0, |seg| seg.orig_range().1)
                } else {
                    let idx = self
                        .offsets
                        .partition_point(|&off| off <= a)
                        .saturating_sub(1);
                    match &self.segments[idx] {
                        RedactionSegment::Original { start, .. } => start + (a - self.offsets[idx]),
                        RedactionSegment::Normalized { start, end, .. }
                        | RedactionSegment::Redacted { start, end, .. } => {
                            if a <= self.offsets[idx] { *start } else { *end }
                        }
                    }
                };
            return (offset, offset);
        }
        let first = self
            .offsets
            .partition_point(|&off| off <= a)
            .saturating_sub(1);
        let last = self
            .offsets
            .partition_point(|&off| off < b)
            .saturating_sub(1)
            .min(self.segments.len() - 1);
        let orig_start = match &self.segments[first] {
            RedactionSegment::Original { start, .. } => start + (a - self.offsets[first]),
            RedactionSegment::Normalized { start, .. }
            | RedactionSegment::Redacted { start, .. } => *start,
        };
        let orig_end = match &self.segments[last] {
            RedactionSegment::Original { start, .. } => start + (b - self.offsets[last]),
            RedactionSegment::Normalized { end, .. } | RedactionSegment::Redacted { end, .. } => {
                *end
            }
        };
        (orig_start, orig_end.max(orig_start))
    }
}

// ---------------------------------------------------------------------------
// Combined
// ---------------------------------------------------------------------------

/// Apply env-value and default pattern redaction in one pass. Use when the
/// input shape is unknown (knowledge records, log lines, aggregated errors).
pub fn redact_all(input: &str) -> String {
    let env_scrubbed = redact_sensitive_env_text(input);
    default_pattern_redactor().apply_str(&env_scrubbed)
}

/// Apply [`redact_all`] to valid UTF-8 spans while preserving non-UTF-8 bytes.
pub fn redact_all_bytes(input: &[u8]) -> Vec<u8> {
    super::env::redact_utf8_spans(input, redact_all)
}

/// Return true when `input` is exactly one high-confidence credential token.
///
/// Callers that persist free-text artifacts can reject these whole-token values
/// instead of merely masking them; embedded occurrences are still handled by
/// [`redact_all`].
pub fn is_high_confidence_single_token_credential(input: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.is_empty() || trimmed.split_whitespace().count() != 1 {
        return false;
    }
    high_confidence_single_token_patterns()
        .iter()
        .any(|pattern| pattern.is_match(trimmed))
}

/// Process-cached argv redactor (HTTP defaults plus the short `sk-…` pattern).
pub fn argv_redactor() -> &'static PatternRedactor {
    ARGV_PATTERN_REDACTOR.get_or_init(PatternRedactor::compile_argv_secrets)
}

pub(crate) fn default_pattern_redactor() -> &'static PatternRedactor {
    DEFAULT_PATTERN_REDACTOR.get_or_init(PatternRedactor::compile_http_default)
}

fn high_confidence_single_token_patterns() -> &'static [Regex] {
    HIGH_CONFIDENCE_SINGLE_TOKEN_PATTERNS
        .get_or_init(|| {
            vec![
                Regex::new(r"^sk-[A-Za-z0-9_\-]{20,}$").expect("valid regex"),
                Regex::new(r"^AIza[0-9A-Za-z_\-]{35}$").expect("valid regex"),
                Regex::new(r"^glpat-[A-Za-z0-9_\-]{20,}$").expect("valid regex"),
                Regex::new(r"^github_pat_[A-Za-z0-9_]{22,}$").expect("valid regex"),
                Regex::new(r"^(?:ghs_[A-Za-z0-9_.\-]{36,}|gh[opur]_[A-Za-z0-9]{36,})$")
                    .expect("valid regex"),
                Regex::new(r"^AKIA[0-9A-Z]{16}$").expect("valid regex"),
                Regex::new(r"(?i)^aws[_-]?secret[_-]?access[_-]?key=[^&\s]+$")
                    .expect("valid regex"),
                Regex::new(r"^npm_[A-Za-z0-9]{36}$").expect("valid regex"),
                Regex::new(
                    r"^[A-Za-z][A-Za-z0-9+.\-]*://[^/\s:@?#]+:[^@\s/?#]+@[^/\s?#]+(?:[/?#]\S*)?$",
                )
                .expect("valid regex"),
                Regex::new(r"^xox[baprs]-[A-Za-z0-9\-]{10,}$").expect("valid regex"),
                Regex::new(r"^orbl_[A-Za-z0-9]{32,}$").expect("valid regex"),
            ]
        })
        .as_slice()
}

fn is_sk_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

fn is_api_key_value_char(c: char) -> bool {
    !c.is_whitespace() && !matches!(c, '"' | '\'' | ',' | ';' | '[' | ']' | ')' | '}')
}

fn is_query_key_value_char(c: char) -> bool {
    is_api_key_value_char(c) && c != '&'
}

fn is_press_ticket_value_char(c: char) -> bool {
    is_query_key_value_char(c) && !matches!(c, '#' | '>' | '\\')
}

/// The text a bridging rule matches in a literal-masked pass: same byte
/// length as the current text, so match offsets stay valid. A literal-masked
/// `[REDACTED]` whose original bytes are not all `allows` becomes line breaks,
/// which stop every bridging rule. With `hide_text_markers`, a `[REDACTED]`
/// that sits in unmasked text is blanked too so it cannot bridge.
fn bridge_text(
    input: &str,
    segments: &[RedactionSegment],
    allows: fn(char) -> bool,
    hide_text_markers: bool,
) -> String {
    let stop = "\n".repeat(LITERAL_MARKER.len());
    let mut out = String::new();
    for segment in segments {
        match segment {
            RedactionSegment::Redacted { start, end, marker } if *marker == LITERAL_MARKER => {
                if input[*start..*end].chars().all(allows) {
                    out.push_str(marker);
                } else {
                    out.push_str(&stop);
                }
            }
            _ if hide_text_markers => {
                let mut text = String::new();
                segment.push_text(input, &mut text);
                out.push_str(&text.replace(LITERAL_MARKER, &stop));
            }
            _ => segment.push_text(input, &mut out),
        }
    }
    out
}

fn segment_offsets(segments: &[RedactionSegment]) -> Vec<usize> {
    let mut offsets = Vec::with_capacity(segments.len() + 1);
    let mut acc = 0usize;
    offsets.push(acc);
    for segment in segments {
        acc += segment.current_len();
        offsets.push(acc);
    }
    offsets
}

fn apply_match_ops(
    view: &SegmentView<'_>,
    full_range: (usize, usize),
    caps: &Captures<'_>,
    ops: &[MatchOp],
    out: &mut Vec<RedactionSegment>,
) {
    let (full_start, full_end) = full_range;
    let mut cur_pos = full_start;
    for (idx, op) in ops.iter().enumerate() {
        match *op {
            MatchOp::KeepGroup(group) => {
                if let Some(m) = caps.get(group) {
                    view.slice_into(m.start(), m.end(), out);
                    cur_pos = m.end();
                }
            }
            MatchOp::NormalizeGroup(group, text) => {
                if let Some(m) = caps.get(group) {
                    let (start, end) = view.origin_span(m.start(), m.end());
                    out.push(RedactionSegment::Normalized {
                        start,
                        end,
                        text: text.to_string(),
                    });
                    cur_pos = m.end();
                }
            }
            MatchOp::RedactGroup(group, marker) => {
                if let Some(m) = caps.get(group) {
                    let (start, end) = view.origin_span(m.start(), m.end());
                    out.push(RedactionSegment::Redacted { start, end, marker });
                    cur_pos = m.end();
                }
            }
            MatchOp::RedactGap(marker) => {
                let next_start = ops[idx + 1..]
                    .iter()
                    .find_map(|next| match *next {
                        MatchOp::KeepGroup(g)
                        | MatchOp::NormalizeGroup(g, _)
                        | MatchOp::RedactGroup(g, _) => caps.get(g).map(|m| m.start()),
                        MatchOp::RedactGap(_) => None,
                    })
                    .unwrap_or(full_end);
                let (start, end) = view.origin_span(cur_pos, next_start);
                out.push(RedactionSegment::Redacted { start, end, marker });
                cur_pos = next_start;
            }
        }
    }
    if cur_pos < full_end {
        let (start, end) = view.origin_span(cur_pos, full_end);
        out.push(RedactionSegment::Normalized {
            start,
            end,
            text: String::new(),
        });
    }
}

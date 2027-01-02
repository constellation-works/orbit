//! The child-process environment allowlist, operator env files, redaction and
//! release-manifest signature verification.

use chrono::NaiveDate;
use orbit_common::security::child_env::{
    allowlisted_child_env_from, apply_crew_env_from, crew_env_file_problem, unset_crew_env_from,
};
use orbit_common::security::operator_env::{
    SecretFileError, parse_env_text, read_env_file, read_secret_file,
};
use orbit_common::security::redaction::{
    argv_redactor, is_high_confidence_single_token_credential, is_sensitive_env_name, redact_all,
    redact_all_and_home_json, redact_all_json_with_keys, redact_home_dir,
    redact_secret_values_text, redact_secret_values_with_redactor, redact_sensitive_env_json,
    redact_sensitive_env_response_json, redact_sensitive_env_text, register_process_secret,
};
use orbit_common::security::release::{
    TrustedReleaseKey, checksum_for_asset, sha256_hex, verify_checksum_signature,
    verify_release_version,
};
use orbit_common::test_env::{age_process_secrets, process_secret_count, scoped};
use orbit_types::identity::CrewEnvVar;
use serde_json::{Value, json};

/// A throwaway 2048-bit key generated for these tests only. The matching
/// private key is not held anywhere, so the fixture below is the only
/// signature that will ever verify against it.
const TEST_KEY_PEM: &str = r#"-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAzCOZ+2ay5FVATadsgbNO
0BlIPVszeZOpB+BRhKGjeJ8ZkBAaUXwSHbdjplsjhiqe8LJ8LEksJqAoM6tXXOFl
eVN1a/d7SmPyoWQdMFb7vPOi6zstKVyuhWMUfNG+e9gn8/0sutpRRbbFf1crGF8b
R7dTEa7m1rPGwS7jBMC+avb7EOPmVyZuIRqHwzDITTeCpT+R1YWu0DyFJdZyvPvB
+lGYDw8K58yOd5omN3P+9hFKWc63kSSwdNgfwFCMLao6GYdDqUOlpws3Ert6RmCe
23oO0DJ/uusklfzfjOstoF//Cf9QOfWn/dfAS1DN7BtmCsAUMn7uHxAbJX3O1gDr
6QIDAQAB
-----END PUBLIC KEY-----"#;

const TEST_MANIFEST: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  orbit-x86_64-unknown-linux-gnu.tar.gz\nbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  ./dist/orbit-aarch64-apple-darwin.tar.gz\n";

const TEST_SIGNATURE_HEX: &str = "2efdd73ddeece32bf49e9fcab691553c117778d3e9351493a6096b6d9af9891baae264d7147cd4bd4d0a802f0c208c254a70fd06f151c726f662f9b00e157dcccf2b94d983e829a8ab631a7bbd91a1a89ee01185756631c2ce32f7060aa85ca78032cb7abc2772d612d2ced7ada71cb3dbf91e87cd6453b3ee23968dac921533b78899a02ae5936d53051cc2fcb7949aa72c462073b6d07c21c73ec9fa5e8e5921665f550d27425d53b2d16467f406dac1ef66a2cc5b743c59165aed168a055b94bbc1bda1127c79ea8a32fcab2aa1bb74aa07f2b8cb38520916ca058b0c49d64815a2e3b8d10bc1129e48e276b616a629b1b5bb182bcc8bf4a6699d4d0d3ee8";

const PROCESS_SECRET_CHILD: &str = "security::process_secret_registry_child";

const PROCESS_SECRET_CHILD_CASE: &str = "ORBIT_COMMON_PROCESS_SECRET_CHILD_CASE";

fn env_names(env: &[(String, String)]) -> Vec<&str> {
    env.iter().map(|(name, _)| name.as_str()).collect()
}

#[test]
fn an_explicit_pass_list_cannot_smuggle_a_privilege_bearing_orbit_name() {
    let parent = [
        ("ORBIT_OPERATOR", "1"),
        ("ORBIT_WORKSPACE_CLAIM_TOKEN", "abc123"),
        ("ORBIT_RUN_ID", "r1"),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_string(), value.to_string()))
    .collect::<Vec<_>>();
    let pass = vec![
        "ORBIT_OPERATOR".to_string(),
        "ORBIT_WORKSPACE_CLAIM_TOKEN".to_string(),
    ];

    let env = allowlisted_child_env_from(
        &orbit_common::Env::capture(),
        &parent,
        &pass,
        &["ORBIT_OPERATOR"],
    );

    // Named in `pass` and `extras` alike; still refused. Only the named
    // envelope variable, admitted on its own terms, survives.
    let orbit_names: Vec<&str> = env_names(&env)
        .into_iter()
        .filter(|name| name.starts_with("ORBIT_"))
        .collect();
    assert_eq!(
        orbit_names,
        ["ORBIT_RUN_ID"],
        "a privilege-bearing name must not ride an explicit pass/extras list either"
    );
}

fn pass_names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_string()).collect()
}

#[test]
fn only_pass_listed_non_empty_names_are_taken_from_the_text() {
    let text = "\
# comment
export CLAUDE_CODE_OAUTH_TOKEN=\"quoted token\"
UNLISTED_SECRET=nope
ORBIT_OPERATOR=1
EMPTY=
 SINGLE = 'single quoted'
DUP=first
DUP=second
no equals sign
";
    let pass = pass_names(&[
        "CLAUDE_CODE_OAUTH_TOKEN",
        "ORBIT_OPERATOR",
        "EMPTY",
        "SINGLE",
        "DUP",
    ]);
    assert_eq!(
        parse_env_text(text, &pass),
        [
            (
                "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
                "quoted token".to_string()
            ),
            ("SINGLE".to_string(), "single quoted".to_string()),
            ("DUP".to_string(), "second".to_string()),
        ],
        "unlisted, ORBIT_ and empty entries are dropped; the last duplicate wins"
    );
}

#[cfg(unix)]
#[test]
fn a_file_other_users_can_read_is_refused_and_an_owner_only_one_is_read() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("clock.env");
    let pass = pass_names(&["TOKEN"]);
    assert!(
        read_env_file(&path, &pass).unwrap().is_none(),
        "absent file"
    );

    std::fs::write(&path, "TOKEN=abc\n").unwrap();
    for mode in [0o644, 0o640, 0o604] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let error = read_env_file(&path, &pass).unwrap_err().to_string();
        assert!(
            error.contains("chmod 600") && !error.contains("abc"),
            "mode {mode:o} must be refused without echoing the value: {error}"
        );
    }

    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        read_env_file(&path, &pass).unwrap().unwrap(),
        [("TOKEN".to_string(), "abc".to_string())]
    );

    let link = dir.path().join("link.env");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(
        read_env_file(&link, &pass).is_err(),
        "a symlinked env file is refused"
    );
}

#[cfg(unix)]
#[test]
fn inspect_clock_env_file_reports_state_and_names_without_values() {
    use orbit_common::security::operator_env::{ClockEnvFileState, inspect_clock_env_file};
    use std::os::unix::fs::PermissionsExt;

    let root = tempfile::tempdir().unwrap();
    let wanted = pass_names(&["CLAUDE_CODE_OAUTH_TOKEN"]);
    let secret = "sk-ant-fixture-secret-value-9941";
    let path = root.path().join("clock.env");

    assert_eq!(
        inspect_clock_env_file(root.path(), &wanted),
        ClockEnvFileState::Missing
    );

    // Comments, blank lines, and empty assignments report Empty.
    std::fs::write(&path, "# comment only\n\nCLAUDE_CODE_OAUTH_TOKEN=\n").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        inspect_clock_env_file(root.path(), &wanted),
        ClockEnvFileState::Empty
    );

    // Overwriting a non-empty entry with empty leaves Empty.
    std::fs::write(
        &path,
        format!("CLAUDE_CODE_OAUTH_TOKEN={secret}\nCLAUDE_CODE_OAUTH_TOKEN=\n"),
    )
    .unwrap();
    assert_eq!(
        inspect_clock_env_file(root.path(), &wanted),
        ClockEnvFileState::Empty
    );

    // Unrequested assignments count as Present with empty matched_names.
    std::fs::write(&path, format!("OTHER_VAR={secret}\n")).unwrap();
    let state = inspect_clock_env_file(root.path(), &wanted);
    assert_eq!(
        state,
        ClockEnvFileState::Present {
            matched_names: Vec::new()
        }
    );
    assert!(!format!("{state:?}").contains(secret));

    // Requested assignment returns only the variable name, never its value.
    std::fs::write(
        &path,
        format!("export CLAUDE_CODE_OAUTH_TOKEN=\"{secret}\"\n"),
    )
    .unwrap();
    let state = inspect_clock_env_file(root.path(), &wanted);
    assert_eq!(
        state,
        ClockEnvFileState::Present {
            matched_names: vec!["CLAUDE_CODE_OAUTH_TOKEN".to_string()]
        }
    );
    assert!(!format!("{state:?}").contains(secret));

    // Too-open permissions report Unreadable without leaking contents.
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let state = inspect_clock_env_file(root.path(), &wanted);
    assert!(
        matches!(
            &state,
            ClockEnvFileState::Unreadable { reason }
                if reason.contains("chmod 600") && !reason.contains(secret)
        ),
        "{state:?}"
    );
}

/// The agent sandbox hides `clock.env` by binding `/dev/null` over it: that
/// device reads as absent, with no warning. Anything else that is not a regular
/// file, including a symlink to `/dev/null`, keeps its operator-repairable refusal.
#[cfg(unix)]
#[test]
fn the_null_device_sandbox_mask_reads_as_absent_and_other_refusals_stay() {
    let dir = tempfile::tempdir().unwrap();
    let pass = pass_names(&["TOKEN"]);
    assert!(
        read_env_file(std::path::Path::new("/dev/null"), &pass)
            .unwrap()
            .is_none(),
        "the /dev/null mask is absent"
    );

    let link = dir.path().join("null-link.env");
    std::os::unix::fs::symlink("/dev/null", &link).unwrap();
    for refused in [
        link.as_path(),
        std::path::Path::new("/dev/zero"),
        dir.path(),
    ] {
        assert!(
            read_env_file(refused, &pass).is_err(),
            "{} stays refused",
            refused.display()
        );
    }
}

#[cfg(unix)]
fn secret_file(dir: &std::path::Path, contents: &str, mode: u32) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join("credits-key");
    std::fs::write(&path, contents).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    path
}

#[cfg(unix)]
#[test]
fn a_secret_file_is_read_trimmed_and_every_unsafe_state_is_refused_without_the_value() {
    let dir = tempfile::tempdir().unwrap();
    let path = secret_file(dir.path(), "sk-secret-value\n", 0o600);
    let written = path.to_str().unwrap();
    assert_eq!(
        read_secret_file(&orbit_common::Env::capture(), written).unwrap(),
        "sk-secret-value"
    );
    std::fs::write(&path, "sk-secret-value\r\n\n").unwrap();
    assert_eq!(
        read_secret_file(&orbit_common::Env::capture(), written).unwrap(),
        "sk-secret-value"
    );

    for mode in [0o644, 0o640, 0o604, 0o660] {
        let path = secret_file(dir.path(), "sk-secret-value\n", mode);
        let error =
            read_secret_file(&orbit_common::Env::capture(), path.to_str().unwrap()).unwrap_err();
        assert_eq!(error, SecretFileError::Shared { mode }, "mode {mode:o}");
        assert!(!error.to_string().contains("sk-secret-value"), "{error}");
    }

    let real = secret_file(dir.path(), "sk-secret-value\n", 0o600);
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    assert_eq!(
        read_secret_file(&orbit_common::Env::capture(), link.to_str().unwrap()).unwrap_err(),
        SecretFileError::Symlink
    );

    assert_eq!(
        read_secret_file(
            &orbit_common::Env::capture(),
            dir.path().join("absent").to_str().unwrap()
        )
        .unwrap_err(),
        SecretFileError::Missing
    );
    for empty in ["", "\n", "  \n"] {
        let path = secret_file(dir.path(), empty, 0o600);
        assert_eq!(
            read_secret_file(&orbit_common::Env::capture(), path.to_str().unwrap()).unwrap_err(),
            SecretFileError::Empty,
            "{empty:?}"
        );
    }
    assert_eq!(
        read_secret_file(&orbit_common::Env::capture(), dir.path().to_str().unwrap()).unwrap_err(),
        SecretFileError::NotRegular
    );
}

/// Test-support simulates a different effective uid; without it the real
/// foreign-owner fixture needs a privileged identity.
#[cfg(unix)]
#[test]
fn a_secret_file_owned_by_another_user_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = secret_file(dir.path(), "sk-secret-value\n", 0o600);
    let env = orbit_common::Env::default();
    let read = || read_secret_file(&env, path.to_str().unwrap());
    assert_eq!(read().unwrap(), "sk-secret-value");

    #[cfg(feature = "test-support")]
    {
        use std::os::unix::fs::MetadataExt;
        let owner = std::fs::metadata(&path).unwrap().uid();
        let result = orbit_common::security::operator_env::with_test_effective_uid(
            owner.wrapping_add(1),
            read,
        );
        assert_eq!(result.unwrap_err(), SecretFileError::ForeignOwner);
    }
    #[cfg(not(feature = "test-support"))]
    {
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            let _ = std::io::Write::write_all(
                &mut std::io::stderr(),
                b"SKIP: foreign-owner fixture requires root or test-support\n",
            );
            assert!(
                std::env::var_os("CI").is_none(),
                "CI must exercise foreign-owner refusal"
            );
            return;
        }
        let c_path = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
        // SAFETY: c_path is a valid NUL-terminated path.
        assert_eq!(unsafe { libc::chown(c_path.as_ptr(), 65534, 65534) }, 0);
        assert_eq!(read().unwrap_err(), SecretFileError::ForeignOwner);
    }
}

#[cfg(unix)]
#[test]
fn a_tilde_secret_path_expands_to_the_home_directory() {
    let home = tempfile::tempdir().unwrap();
    secret_file(home.path(), "sk-home-value\n", 0o600);
    let env = orbit_common::Env::from_vars([("HOME", home.path().to_str().unwrap())]);
    assert_eq!(
        read_secret_file(&env, "~/credits-key").unwrap(),
        "sk-home-value"
    );
}

#[cfg(unix)]
#[test]
fn a_file_backed_crew_entry_sets_only_its_target_and_an_unusable_file_leaves_it_unset() {
    let dir = tempfile::tempdir().unwrap();
    let path = secret_file(dir.path(), "sk-credits-value\n", 0o600);
    let entry = CrewEnvVar::parse(&format!("ANTHROPIC_API_KEY=file:{}", path.display())).unwrap();
    let shared = [
        ("PATH".to_string(), "/usr/bin".to_string()),
        ("ANTHROPIC_API_KEY".to_string(), "shared-key".to_string()),
        (
            "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
            "shared-oauth".to_string(),
        ),
    ];

    let mut child = shared.to_vec();
    apply_crew_env_from(
        &orbit_common::Env::capture(),
        &mut child,
        &shared,
        std::slice::from_ref(&entry),
    );
    assert_eq!(
        child,
        [
            ("PATH".to_string(), "/usr/bin".to_string()),
            (
                "ANTHROPIC_API_KEY".to_string(),
                "sk-credits-value".to_string()
            ),
        ],
        "the file's trimmed contents replace the shared key and the other Claude credential goes"
    );
    assert!(
        unset_crew_env_from(
            &orbit_common::Env::capture(),
            &shared,
            std::slice::from_ref(&entry)
        )
        .is_empty()
    );
    assert_eq!(
        crew_env_file_problem(&orbit_common::Env::capture(), &entry),
        None
    );

    // The same entry once the file is group-readable: the crew never falls
    // back to the shared credential.
    secret_file(dir.path(), "sk-credits-value\n", 0o640);
    let mut child = shared.to_vec();
    apply_crew_env_from(
        &orbit_common::Env::capture(),
        &mut child,
        &shared,
        std::slice::from_ref(&entry),
    );
    assert!(
        !child.iter().any(|(name, _)| name == "ANTHROPIC_API_KEY"),
        "a refused file leaves the target unset: {child:?}"
    );
    assert_eq!(
        unset_crew_env_from(
            &orbit_common::Env::capture(),
            &shared,
            std::slice::from_ref(&entry)
        ),
        std::slice::from_ref(&entry)
    );
    let problem = crew_env_file_problem(&orbit_common::Env::capture(), &entry)
        .expect("a refused file has a reason");
    assert!(
        problem.contains("chmod 600") && !problem.contains("sk-credits-value"),
        "{problem}"
    );

    // The variable form is unchanged.
    let variable = CrewEnvVar::parse("ANTHROPIC_API_KEY=CREDITS_KEY").unwrap();
    let parent = [("CREDITS_KEY".to_string(), "from-variable".to_string())];
    let mut child = shared.to_vec();
    apply_crew_env_from(
        &orbit_common::Env::capture(),
        &mut child,
        &parent,
        &[variable],
    );
    assert!(child.contains(&("ANTHROPIC_API_KEY".to_string(), "from-variable".to_string())));
}

/// A tool response hands the holder its own `claim_token` unmasked, so the
/// holder can present it on later calls. Persisted and other walks still mask
/// it, and every other credential key stays masked in a response.
#[test]
fn a_tool_response_keeps_the_holder_claim_token_while_persisted_copies_mask_it() {
    let token = "claim-token-tok123";
    let response = json!({
        "acquired": true,
        "claim_token": token,
        "claim": { "actor": "claude" },
    });
    let returned = redact_sensitive_env_response_json(response.clone());
    assert_eq!(returned["claim_token"], json!(token));
    assert_eq!(returned["claim"]["actor"], json!("claude"));

    let masked = redact_sensitive_env_json(response);
    assert_ne!(masked["claim_token"], json!(token));
    let audited = redact_all_json_with_keys(json!({ "claim_token": token }));
    assert_ne!(audited["claim_token"], json!(token));
    let nested = redact_all_json_with_keys(json!({ "args": [{ "claim_token": token }] }));
    assert!(!nested.to_string().contains(token), "{nested}");

    let other = redact_sensitive_env_response_json(json!({ "authorization": "tok123" }));
    assert_ne!(other["authorization"], json!("tok123"));
}

/// Credential/session classification and the numeric floor prevent the owner
/// reply corruption incident without exempting session credentials.
#[test]
fn env_redaction_preserves_session_metadata_and_small_counters() {
    crate::run_isolated_test(
        "security::env_redaction_preserves_session_metadata_and_small_counters_child",
    );
}

#[test]
#[ignore = "re-executed in an isolated environment process"]
fn env_redaction_preserves_session_metadata_and_small_counters_child() {
    for name in [
        "XDG_SESSION_ID",
        "XDG_SESSION_TYPE",
        "XDG_SESSION_CLASS",
        "DBUS_SESSION_BUS_ADDRESS",
        "CLAUDE_CODE_SESSION_ID",
        "CODEX_SESSION_ID",
        "ORBIT_SESSION_ID",
        "SESSION_MANAGER",
        "TERM_SESSION_ID",
    ] {
        let _env = scoped([(name, Some("ordinary-session-metadata-35912"))]);
        assert_eq!(
            redact_sensitive_env_text("ordinary-session-metadata-35912"),
            "ordinary-session-metadata-35912",
            "non-credential session metadata: {name}"
        );
    }
    for digits in ["35912", "12345678901", "123456789012"] {
        let _env = scoped([("MY_SESSION_TOKEN", Some(digits))]);
        let raw = format!("hash-prefix-{digits}-suffix");
        let expected = if digits.len() < 12 {
            raw.clone()
        } else {
            "hash-prefix-[REDACTED_ENV]-suffix".into()
        };
        assert_eq!(
            redact_sensitive_env_text(&raw),
            expected,
            "numeric floor: {digits}"
        );
    }
    for name in [
        "GITHUB_TOKEN",
        "AWS_SECRET_ACCESS_KEY",
        "MY_SESSION_TOKEN",
        "ANTHROPIC_API_KEY",
        "OAUTH_ACCESS",
        "SESSION_COOKIE",
        "SESSION_KEY_ID",
        "XDG_SESSION_TOKEN",
        "XDG_SESSION_KEY_ID",
        "MY_SESSION_ID",
        "CODEX_SESSION_KEY",
        "CODEX_SESSION_TOKEN",
    ] {
        let _env = scoped([(name, Some("realistic-credential-value-a8b92c6d"))]);
        assert_eq!(
            redact_sensitive_env_text("prefix realistic-credential-value-a8b92c6d suffix"),
            "prefix [REDACTED_ENV] suffix",
            "credential still scrubbed: {name}"
        );
    }
}

/// The metadata exclusion names `CODEX_SESSION_ID` and nothing wider: credential
/// words and unlisted `SESSION` names stay sensitive under the same predicate.
#[test]
fn session_metadata_exclusion_keeps_credential_and_unlisted_session_names_sensitive() {
    assert!(!is_sensitive_env_name("CODEX_SESSION_ID"));
    for name in [
        "CODEX_SESSION_KEY",
        "CODEX_SESSION_TOKEN",
        "MY_SESSION_TOKEN",
        "SESSION_SECRET",
        "FOO_SESSION",
        "XDG_SESSION_TOKEN",
    ] {
        assert!(is_sensitive_env_name(name), "must stay sensitive: {name}");
    }
}

/// [ORB-12508] An `AUTH` segment at the start or end of a name marks a
/// credential, so `AUTHORIZATION`, `AUTHZ`, `AUTHKEY` and `OAUTH` names stay
/// sensitive. Each sensitive name below relies only on its AUTH segment (no
/// `TOKEN`/`SECRET`/… substring), so narrowing the segment test fails here.
/// `AUTHOR` identity segments are not credentials and stay readable.
#[test]
fn auth_family_names_are_sensitive_and_author_identity_is_not() {
    for name in [
        // AUTH-prefixed segments.
        "AUTHORIZATION",
        "AUTHZ",
        "AUTHKEY",
        "AUTHN",
        "BASIC_AUTHORIZATION",
        // AUTH-suffixed segments.
        "OAUTH",
        "GOOGLE_OAUTH",
        "GITHUB_OAUTH",
        "OAUTH_ACCESS",
        "XAUTH",
    ] {
        assert!(is_sensitive_env_name(name), "must stay sensitive: {name}");
    }
    for name in [
        "AUTHOR",
        "AUTHORS",
        "AUTHORED_BY",
        "GIT_AUTHOR_NAME",
        "GIT_AUTHOR_EMAIL",
        "GIT_AUTHOR_DATE",
    ] {
        assert!(
            !is_sensitive_env_name(name),
            "must stay a non-credential author identity var: {name}"
        );
    }
}

#[test]
fn auth_family_env_values_are_redacted_while_author_names_survive() {
    crate::run_isolated_test(
        "security::auth_family_env_values_are_redacted_while_author_names_survive_child",
    );
}

#[test]
#[ignore = "re-executed in an isolated environment process"]
fn auth_family_env_values_are_redacted_while_author_names_survive_child() {
    let authorization = "sec-authorization-42195-aaa";
    let authz = "sec-authz-42195-bbb";
    let authkey = "sec-authkey-42195-ccc";
    let oauth = "sec-oauth-42195-ddd";
    let google_oauth = "sec-google-oauth-42195-eee";
    let basic_authorization = "sec-basic-authorization-42195-fff";
    let author_name = "OrbitAuthorFixture42195";
    let author_email = "orbit-author-42195@example.test";
    let _env = scoped([
        ("AUTHORIZATION", Some(authorization)),
        ("AUTHZ", Some(authz)),
        ("AUTHKEY", Some(authkey)),
        ("OAUTH", Some(oauth)),
        ("GOOGLE_OAUTH", Some(google_oauth)),
        ("BASIC_AUTHORIZATION", Some(basic_authorization)),
        ("GIT_AUTHOR_NAME", Some(author_name)),
        ("GIT_AUTHOR_EMAIL", Some(author_email)),
    ]);
    let raw = format!(
        "1={authorization} 2={authz} 3={authkey} 4={oauth} \
         5={google_oauth} 6={basic_authorization} \
         author={author_name} email={author_email}"
    );

    let redacted = redact_sensitive_env_text(&raw);
    for secret in [
        authorization,
        authz,
        authkey,
        oauth,
        google_oauth,
        basic_authorization,
    ] {
        assert!(
            !redacted.contains(secret),
            "credential value must be redacted: {redacted}"
        );
    }
    assert_eq!(redacted.matches("[REDACTED_ENV]").count(), 6);
    assert!(
        redacted.contains(author_name),
        "GIT_AUTHOR_NAME must survive: {redacted}"
    );
    assert!(
        redacted.contains(author_email),
        "GIT_AUTHOR_EMAIL must survive: {redacted}"
    );
}

#[test]
fn explicit_values_cover_overlapping_original_spans() {
    for values in [vec!["abcd", "cdef"], vec!["cdef", "abcd", "abcd"]] {
        let secrets: Vec<String> = values.into_iter().map(str::to_owned).collect();
        assert_eq!(
            redact_secret_values_text("before abcdef after", &secrets),
            "before [REDACTED] after"
        );
    }

    assert_eq!(
        redact_secret_values_text("before éééé after", &["ééé".to_owned()]),
        "before [REDACTED] after"
    );

    let value = "line\nquote\"\u{7}";
    let json = serde_json::to_string(value).unwrap();
    let debug = format!("{value:?}");
    for form in [value, &json[1..json.len() - 1], &debug[1..debug.len() - 1]] {
        assert_eq!(
            redact_secret_values_text(&format!("before {form} after"), &[value.to_owned()]),
            "before [REDACTED] after"
        );
    }
}

#[test]
fn explicit_values_keep_adjacent_matches_as_separate_markers() {
    let secrets = ["abc".to_owned(), "def".to_owned()];
    assert_eq!(
        redact_secret_values_text("abcdef", &secrets),
        "[REDACTED][REDACTED]"
    );
    assert_eq!(
        redact_secret_values_text("xabcdefy", &secrets),
        "x[REDACTED][REDACTED]y"
    );
}

#[test]
fn explicit_values_collapse_dense_overlaps_across_variants() {
    // Every offset in the run starts an occurrence of each variant.
    let text = format!("x{}y", "a".repeat(64));
    let secrets: Vec<String> = ["a", "aa", "aaaa"].into_iter().map(str::to_owned).collect();
    assert_eq!(redact_secret_values_text(&text, &secrets), "x[REDACTED]y");
}

#[test]
fn explicit_values_advance_past_multibyte_characters_when_overlapping() {
    assert_eq!(
        redact_secret_values_text("a€€€b", &["€€".to_owned()]),
        "a[REDACTED]b"
    );
}

#[test]
fn explicit_value_masking_exposes_adjacent_credential_boundary() {
    let secrets = ["prefix".to_owned()];
    let long_key = format!("sk-{}", "a".repeat(24));
    let stdout = format!("prefix{long_key}");
    assert_eq!(
        redact_secret_values_text(&stdout, &secrets),
        "[REDACTED][REDACTED_SECRET]"
    );
    assert_eq!(
        redact_secret_values_with_redactor("prefixsk-short99", &secrets, argv_redactor()),
        "[REDACTED][REDACTED_API_KEY]"
    );
}

#[test]
fn explicit_value_masking_masks_boundary_exposed_credentials_containing_inner_literals() {
    let api_key_secrets = ["prefix".to_owned(), "foo".to_owned()];
    for raw in [
        "prefixapi_key=foosecret99",
        "prefixapiKey=abc_foo_secret99",
        "prefixserviceApiKey=secretfoo",
    ] {
        let key = raw
            .strip_prefix("prefix")
            .unwrap()
            .split('=')
            .next()
            .unwrap();
        assert_eq!(
            redact_secret_values_text(raw, &api_key_secrets),
            format!("[REDACTED]{key}=[REDACTED]"),
            "boundary-exposed assignment with inner literal: {raw}"
        );
    }
    assert_eq!(
        redact_secret_values_text("prefix[api_key=abcfoosecret99] after", &api_key_secrets),
        "[REDACTED][api_key=[REDACTED]] after"
    );
    assert_eq!(
        redact_secret_values_text(r#"{"msg":"prefixapi_key=foosecret99"}"#, &api_key_secrets),
        r#"{"msg":"[REDACTED]api_key=[REDACTED]"}"#
    );
    assert_eq!(
        redact_secret_values_text("xapi_key=xsecret99", &["x".to_owned()]),
        "[REDACTED]api_key=[REDACTED]"
    );

    let sk_secrets = ["prefix".to_owned(), "secret".to_owned()];
    let sk_input = "prefixsk-abcde_secret_123456789012345";
    assert_eq!(
        redact_secret_values_text(sk_input, &sk_secrets),
        "[REDACTED][REDACTED]"
    );
    assert_eq!(
        redact_secret_values_with_redactor(sk_input, &sk_secrets, argv_redactor()),
        "[REDACTED][REDACTED]"
    );

    // A long inner literal still satisfies the 20-char http_default floor on
    // the original token, while a short token expanded by `[REDACTED]` does not.
    assert_eq!(
        redact_secret_values_text(
            "prefixsk-secret12345678901234_tail",
            &["prefix".to_owned(), "secret12345678901234".to_owned()],
        ),
        "[REDACTED][REDACTED]"
    );
    assert_eq!(
        redact_secret_values_text("xsk-abcde_x_123456789012345", &["x".to_owned()]),
        "[REDACTED][REDACTED]"
    );
    let short_sk = "prefixsk-a_b_c_12345";
    let short_secrets = ["prefix".to_owned(), "a".to_owned(), "b".to_owned()];
    assert_eq!(
        redact_secret_values_text(short_sk, &short_secrets),
        "[REDACTED]sk-[REDACTED]_[REDACTED]_c_12345"
    );
    assert_eq!(
        redact_secret_values_with_redactor(short_sk, &short_secrets, argv_redactor()),
        "[REDACTED][REDACTED]"
    );
}

#[test]
fn explicit_value_masking_ignores_literal_marker_text_in_original_input() {
    let secrets = ["other".to_owned()];
    let short_sk = "[REDACTED]sk-[REDACTED]_[REDACTED]_c_12345";
    assert_eq!(
        redact_secret_values_text(&format!("other {short_sk}"), &secrets),
        format!("[REDACTED] {short_sk}")
    );
    assert_eq!(
        redact_secret_values_with_redactor("other sk-[REDACTED]", &secrets, argv_redactor()),
        "[REDACTED] sk-[REDACTED]"
    );
}

#[test]
fn explicit_value_masking_does_not_bridge_inner_literals_with_delimiters() {
    let argv = argv_redactor();
    let http = |text: &str, secret: &str| redact_secret_values_text(text, &[secret.to_owned()]);
    let via_argv = |text: &str, secret: &str| {
        redact_secret_values_with_redactor(text, &[secret.to_owned()], argv)
    };

    assert_eq!(
        http("prefix sk-foo\npublic_next_line_1234567890", "foo\n"),
        "prefix sk-[REDACTED]public_next_line_1234567890"
    );
    assert_eq!(
        via_argv("prefix sk-foo\npublic_next_line_1234567890", "foo\n"),
        "prefix [REDACTED]public_next_line_1234567890"
    );
    assert_eq!(via_argv("sk-foo bar", "foo "), "[REDACTED]bar");
    assert_eq!(http("sk-foo bar", "foo "), "sk-[REDACTED]bar");
    assert_eq!(via_argv("sk-foo&bar", "foo&"), "[REDACTED]bar");
    assert_eq!(via_argv("(sk-foo)bar", "foo)"), "([REDACTED]bar");
    assert_eq!(
        http("api_key=foo\nnext_line_token", "foo\n"),
        "api_key=[REDACTED]next_line_token"
    );
    assert_eq!(http("apiKey=foo bar", "foo "), "apiKey=[REDACTED]bar");
    assert_eq!(
        http("https://example.test/?key=foo&alt=sse", "foo&"),
        "https://example.test/?key=[REDACTED]alt=sse"
    );
    assert_eq!(
        http("https://example.test/?key=foo]alt=sse", "foo]"),
        "https://example.test/?key=[REDACTED]alt=sse"
    );
}

#[test]
fn explicit_value_masking_does_not_count_non_ascii_inner_literals_toward_sk_floor() {
    let secrets = ["prefix".to_owned(), "ééééééé".to_owned()];
    let text = "prefixsk-ééééééé_123456";
    let expected = "[REDACTED]sk-[REDACTED]_123456";
    assert_eq!(redact_secret_values_text(text, &secrets), expected);
    // The argv redactor has no tail floor; the non-ASCII span still must not bridge.
    assert_eq!(
        redact_secret_values_with_redactor(text, &secrets, argv_redactor()),
        expected
    );
}

#[test]
fn explicit_values_do_not_duplicate_empty_json_credential_markers() {
    let cases = [
        (
            r#"{"authorization": ""}"#,
            r#"{"authorization":"[REDACTED_AUTH]"}"#,
        ),
        (r#"{"x-api-key": ""}"#, r#"{"x-api-key":"[REDACTED_AUTH]"}"#),
        (r#"{"api_key": ""}"#, r#"{"api_key":"[REDACTED_AUTH]"}"#),
        (
            r#"{"aws_secret_access_key": ""}"#,
            r#"{"aws_secret_access_key": "[REDACTED_SECRET]"}"#,
        ),
    ];
    let secrets = ["other".to_owned()];

    for (field, expected_field) in cases {
        let text = format!("other {field}");
        let expected = format!("[REDACTED] {expected_field}");
        assert_eq!(redact_secret_values_text(&text, &secrets), expected);
        assert_eq!(
            redact_secret_values_with_redactor(&text, &secrets, argv_redactor()),
            expected
        );
    }
}

#[test]
fn explicit_values_and_credential_patterns_merge_overlapping_spans_in_either_direction() {
    let argv = argv_redactor();

    // Literal strictly contains an argv credential shape.
    assert_eq!(
        redact_secret_values_with_redactor(
            "orchid sk-meadow-5521 quartz",
            &["orchid sk-meadow-5521 quartz".to_owned()],
            argv,
        ),
        "[REDACTED]"
    );

    // Literal sits strictly inside a larger argv credential span, with and
    // without a non-secret boundary prefix.
    assert_eq!(
        redact_secret_values_with_redactor("sk-cedar-4410", &["cedar".to_owned()], argv),
        "[REDACTED]"
    );
    assert_eq!(
        redact_secret_values_with_redactor("--token=sk-cedar-4410", &["cedar".to_owned()], argv),
        "--token=[REDACTED]"
    );

    // Partial overlaps in both directions mask the full union span.
    assert_eq!(
        redact_secret_values_with_redactor(
            "saffron sk-amber-7720",
            &["saffron sk-amber".to_owned()],
            argv,
        ),
        "[REDACTED]"
    );
    assert_eq!(
        redact_secret_values_with_redactor(
            "sk-cobalt-8830 velvet",
            &["cobalt-8830 velvet".to_owned()],
            argv,
        ),
        "[REDACTED]"
    );
    assert_eq!(
        redact_secret_values_with_redactor(
            "--flag=sk-cobalt-8830",
            &["--flag=sk-cobalt".to_owned()],
            argv,
        ),
        "[REDACTED]"
    );

    // A literal bridging two separate credentials merges across both.
    assert_eq!(
        redact_secret_values_with_redactor(
            "sk-first-11 sk-second-22",
            &["first-11 sk-second".to_owned()],
            argv,
        ),
        "[REDACTED]"
    );

    // Adjacent non-overlapping literal and credential keep separate markers.
    assert_eq!(
        redact_secret_values_with_redactor(
            "orchid=sk-plainkey-9988",
            &["orchid=".to_owned()],
            argv
        ),
        "[REDACTED][REDACTED_API_KEY]"
    );

    // Default HTTP pattern redaction also merges overlapping literals inside
    // provider tokens, Bearer headers, and JSON auth fields.
    assert_eq!(
        redact_secret_values_text("glpat-abcmeadowxyz1234567890", &["meadow".to_owned()]),
        "[REDACTED]"
    );
    assert_eq!(
        redact_secret_values_text("Bearer my-meadow-token", &["meadow".to_owned()]),
        "Bearer [REDACTED]"
    );
    assert_eq!(
        redact_secret_values_text("Bearer my-meadow-token", &["Bearer my".to_owned()]),
        "[REDACTED]"
    );
    assert_eq!(
        redact_secret_values_text(
            r#"{"authorization": "secret-val"}"#,
            &["authorization".to_owned()],
        ),
        r#"{"[REDACTED]": "[REDACTED_AUTH]"}"#
    );
    assert_eq!(
        redact_secret_values_text(
            r#"{"authorization": "secret-val"}"#,
            &["secret-val".to_owned()],
        ),
        r#"{"authorization":"[REDACTED]"}"#
    );
    assert_eq!(
        redact_secret_values_text(r#"{"authorization": ""}"#, &["other".to_owned()]),
        r#"{"authorization":"[REDACTED_AUTH]"}"#
    );
}

#[test]
fn segment_tracking_pattern_redactor_matches_apply_str_across_all_rule_shapes() {
    let argv = argv_redactor();
    let long_sk = format!("sk-{}", "a".repeat(24));
    let google = format!("AIza{}", "A".repeat(35));
    let gitlab = format!("glpat-{}", "B".repeat(20));
    let github_fg = format!("github_pat_{}", "C".repeat(22));
    let github_classic = format!("ghp_{}", "D".repeat(36));
    let aws_key = format!("AKIA{}", "1".repeat(16));
    let npm = format!("npm_{}", "E".repeat(36));
    let orbl = format!("orbl_{}", "F".repeat(32));
    let ssh_fp = format!("SHA256:{}", "A".repeat(43));
    let ssh_key = format!("ssh-ed25519 {} user@host", "A".repeat(32));
    let ssh_keygen = format!("256 {ssh_fp} user@host (ED25519)");
    let ssh_offer = format!("debug1: Offering public key: /home/user/.ssh/id ED25519 {ssh_fp}");

    let samples = [
        r#"{"authorization" : "tok123"}"#,
        r#"{"x-api-key" : "tok\"123"}"#,
        r#"{"api-key" : "tok123"}"#,
        "{\"my_api_key\":\n  \"tok123\"}",
        "{\"serviceApiKey\":\n  \"tok123\"}",
        "api_key=\"tok123\" after",
        "api_key='tok123' after",
        "api_key='tok\\' after",
        "serviceApiKey=\"tok123\" after",
        "serviceApiKey='tok123' after",
        "serviceApiKey='tok\\' after",
        "api_key=tok123 after",
        "serviceApiKey=tok123 after",
        "bearer tok123",
        "Authorization: tok123",
        "X-Api-Key: tok123",
        "Api_Key: tok123",
        r#"{"x-orbit-press-token" : "tok123"}"#,
        "X-Orbit-Press-Token: tok123",
        "sent x-orbit-press-token: tok123 now",
        r#"{"claim_token": "tok123"}"#,
        r#"{\"claim_token\":\"tok123\"}"#,
        r#"{"cookie": "sid=tok123"}"#,
        "Cookie: sid=tok123; theme=dark",
        "Set-Cookie: sid=tok123; HttpOnly",
        "\"Cookie: sid=tok123\"",
        "http://127.0.0.1:4123/#press-ticket=abc123.def456",
        "https://example.test/?key=tok123&alt=1",
        &ssh_keygen,
        &ssh_offer,
        &ssh_key,
        "Connecting to host.example [127.0.0.1] port 22.  ",
        "Authenticating to host.example as user",
        "Authenticated to host.example (via proxy).",
        &format!("{ssh_fp}="),
        &ssh_fp,
        &long_sk,
        &google,
        &gitlab,
        &github_fg,
        &github_classic,
        &aws_key,
        r#"{"aws_secret_access_key": "tok123"}"#,
        "aws_secret_access_key=tok123 after",
        &npm,
        "postgres://orbit_user:pass123@db.example.test/orbit",
        "xoxb-1234567890-abcdef",
        &orbl,
        "sk-short99",
    ];

    for sample in samples {
        let with_sentinel = format!("sentinel-literal\n{sample}");
        assert_eq!(
            redact_secret_values_with_redactor(
                &with_sentinel,
                &["sentinel-literal".to_owned()],
                argv,
            ),
            format!("[REDACTED]\n{}", argv.apply_str(sample)),
            "segment tracking diverged from apply_str on {sample:?}"
        );
    }
}

#[test]
fn redact_all_scrubs_key_query_params_case_insensitively() {
    let raw = concat!(
        "failed for url (https://example.test/v1beta/models/m:generateContent",
        "?key=AIzaSyQuerySecret&alt=sse) and ",
        "https://example.test/v1beta/cachedContents?foo=1&KEY=second-secret"
    );

    let redacted = redact_all(raw);

    assert!(!redacted.contains("AIzaSyQuerySecret"));
    assert!(!redacted.contains("second-secret"));
    assert!(redacted.contains("?key=[REDACTED_AUTH]&alt=sse"));
    assert!(redacted.contains("&KEY=[REDACTED_AUTH]"));
}

#[test]
fn redact_all_on_serialized_json_keeps_it_parseable() {
    for raw in [
        r#"{"message":"request failed https://example.test/?key=json-secret-123"}"#,
        r#"{"message":"request failed https://example.test/?key=[REDACTED_AUTH]"}"#,
    ] {
        let redacted = redact_all(raw);
        assert!(
            !redacted.contains("json-secret-123"),
            "secret leaked: {redacted}"
        );
        let parsed: serde_json::Value = serde_json::from_str(&redacted)
            .unwrap_or_else(|err| panic!("redacted JSON no longer parses: {err}: {redacted}"));
        assert_eq!(
            parsed["message"], "request failed https://example.test/?key=[REDACTED_AUTH]",
            "redacted message: {redacted}"
        );
        assert_eq!(redact_all(&redacted), redacted, "idempotent: {redacted}");
    }
}

#[test]
fn redact_all_masks_same_line_api_key_assignments_and_keeps_key_names() {
    const VALUE: &str = "q7Lx2Rv9Kp4Nm8Zs3Tw6";
    for (key, separator) in [
        ("HTTPAPIKey", "="),
        ("SERVICEAPIKey", ": "),
        ("api_key", "="),
        ("serviceApiKey", "="),
        ("api-key", ": "),
        ("x-api-key", "="),
        ("my_api_key", " = "),
        ("APIKEY", "="),
        ("serviceAPIKey", "="),
        ("HTTPApiKey", "="),
        ("apiKey", "="),
        ("apikey", "="),
        ("API_KEY", ": "),
    ] {
        for prefix in ["", "2026-10-26T14:42:00.0000000Z "] {
            let raw = format!("{prefix}{key}{separator}{VALUE}");
            let redacted = redact_all(&raw);
            assert!(
                !redacted.contains(VALUE),
                "{key} value leaked for prefix {prefix:?}: {redacted}"
            );
            assert!(
                redacted.contains(key),
                "key name must stay for {key}: {redacted}"
            );
            assert!(
                redacted.contains("[REDACTED_AUTH]"),
                "marker style for {key}: {redacted}"
            );
            // Redacting an already-redacted line is idempotent.
            assert_eq!(redact_all(&redacted), redacted, "idempotent: {key}");
        }
    }

    // A value ends at whitespace; following prose stays readable.
    assert_eq!(
        redact_all(&format!("api_key={VALUE} after")),
        "api_key=[REDACTED_AUTH] after"
    );

    // Quoted assignments keep their quotes and mask only the value.
    let quoted = redact_all(&format!("api_key=\"{VALUE}\""));
    assert_eq!(quoted, "api_key=\"[REDACTED_AUTH]\"");

    // Text that is not a credential stays unchanged.
    for raw in [
        "the api_key setting is documented here",
        "apikey",
        "api_key=",
        "api_key:",
        "api_keyboard=ordinarybuildvalue",
        "serviceApiKeyboard=ordinarybuildvalue",
        "capiKey=ordinarybuildvalue",
        "build_id=ordinarybuildvalue",
    ] {
        assert_eq!(redact_all(raw), raw, "non-credential changed: {raw}");
    }

    // Existing Bearer / Authorization behaviour is unchanged.
    assert_eq!(
        redact_all(&format!("Bearer {VALUE}")),
        "Bearer [REDACTED_AUTH]"
    );
    assert_eq!(
        redact_all(&format!("Authorization: Bearer {VALUE}")),
        "Authorization: [REDACTED_AUTH]"
    );
    assert_eq!(
        redact_all(&format!("Authorization: {VALUE}")),
        "Authorization: [REDACTED_AUTH]"
    );
}

#[test]
fn redact_all_leaves_following_line_alone_after_empty_api_key_assignment() {
    const TIMESTAMP: &str = "2026-10-26T14:42:00.0000000Z";
    // An empty `=` assignment carries no value, so the next line's timestamp
    // and prose must stay readable (ORB-19017 regression).
    for key in ["apiKey", "serviceApiKey", "api_key", "my_api_key"] {
        let raw = format!("{key}=\n{TIMESTAMP} safe output");
        assert_eq!(redact_all(&raw), raw, "next line masked after empty {key}=");
    }

    // A same-line value still masks through the public boundary.
    let redacted = redact_all("serviceApiKey=q7Lx2Rv9Kp4Nm8Zs3Tw6");
    assert_eq!(redacted, "serviceApiKey=[REDACTED_AUTH]");

    // The pinned multi-line `api_key:` mapping still masks its next-line
    // value via the line-start pattern.
    assert_eq!(
        redact_all("api_key:\nSYNTHETICVALUE1234567890\nsafe output\n"),
        "api_key:\n[REDACTED_AUTH]\nsafe output\n"
    );
}

#[test]
fn redact_all_masks_prefixed_api_key_values_in_pretty_printed_json() {
    const VALUE: &str = "q7Lx2Rv9Kp4Nm8Zs3Tw6";
    for key in ["serviceApiKey", "my_api_key"] {
        let raw = format!("{{\"{key}\":\n  \"{VALUE}\"}}\n");
        let redacted = redact_all(&raw);
        assert_eq!(
            redacted,
            format!("{{\"{key}\":\n  \"[REDACTED_AUTH]\"}}\n"),
            "pretty-printed JSON value leaked for {key}"
        );
        assert!(!redacted.contains(VALUE), "credential leaked for {key}");
    }

    // An empty JSON value and an empty unquoted assignment carry no secret;
    // neither may consume an unrelated value from the following line.
    let empty_json = "{\"serviceApiKey\":\n  \"\"}\n2026-10-26T14:42:00.0000000Z safe output";
    assert_eq!(redact_all(empty_json), empty_json);

    let empty_assignment = "serviceApiKey=\n2026-10-26T14:42:00.0000000Z safe output";
    assert_eq!(redact_all(empty_assignment), empty_assignment);
}

#[test]
fn redact_all_masks_embedded_quotes_in_api_key_assignments() {
    for key in ["api_key", "serviceApiKey", "\"api_key\""] {
        for (value, quote) in [
            ("abcdefgh'ijklmnop", '"'),
            ("abcdefgh\"ijklmnop", '\''),
            (r#"abcdefgh\"ijklmnop"#, '"'),
            (r"abcdefgh\'ijklmnop", '\''),
            (r"abcdefgh\\", '"'),
            (r"abcdefgh\", '\''),
        ] {
            let raw = format!("{key}={quote}{value}{quote} after");
            let redacted = redact_all(&raw);
            assert!(!redacted.contains("abcdefgh"), "prefix leaked: {redacted}");
            assert!(!redacted.contains("ijklmnop"), "suffix leaked: {redacted}");
            assert!(
                redacted.ends_with(" after"),
                "following text changed: {redacted}"
            );
            assert_eq!(redact_all(&redacted), redacted, "idempotence: {redacted}");
        }
    }
    let json = r#"{"api_key":"abcdefgh\"ijklmnop","other":"visible"}"#;
    assert_eq!(
        redact_all(json),
        r#"{"api_key":"[REDACTED_AUTH]","other":"visible"}"#
    );
    let json_header = r#"{"x-api-key":"abcdefgh\"ijklmnop","other":"visible"}"#;
    assert_eq!(
        redact_all(json_header),
        r#"{"x-api-key":"[REDACTED_AUTH]","other":"visible"}"#
    );
}

#[test]
fn redact_all_scrubs_provider_scm_cloud_tokens_and_connection_passwords() {
    let google = format!("AIza{}", "A".repeat(35));
    let gitlab = format!("glpat-{}", "B".repeat(20));
    let github_fine_grained = format!("github_pat_{}", "C".repeat(22));
    let github_oauth = format!("gho_{}", "D".repeat(36));
    let github_classic = format!("ghp_{}", "E".repeat(36));
    let github_server = format!("ghs_{}", "F".repeat(36));
    let github_user_server = format!("ghu_{}", "G".repeat(36));
    let github_refresh = format!("ghr_{}", "H".repeat(36));
    let aws_access_key_id = format!("AKIA{}", "1".repeat(16));
    let aws_secret_key = "aws_secret_access_key=awsSecretAccessKeyFixtureValue1234567890";
    let npm = format!("npm_{}", "I".repeat(36));
    let connection_string = "postgres://orbit_user:connection-pass@db.example.test/orbit";

    let raw = format!(
        "google={google}\n\
         gitlab={gitlab}\n\
         github_fine_grained={github_fine_grained}\n\
         github_oauth={github_oauth}\n\
         github_classic={github_classic}\n\
         github_server={github_server}\n\
         github_user_server={github_user_server}\n\
         github_refresh={github_refresh}\n\
         aws_access_key_id={aws_access_key_id}\n\
         {aws_secret_key}\n\
         npm={npm}\n\
         dsn={connection_string}"
    );

    let redacted = redact_all(&raw);

    for secret in [
        google.as_str(),
        gitlab.as_str(),
        github_fine_grained.as_str(),
        github_oauth.as_str(),
        github_classic.as_str(),
        github_server.as_str(),
        github_user_server.as_str(),
        github_refresh.as_str(),
        aws_access_key_id.as_str(),
        "awsSecretAccessKeyFixtureValue1234567890",
        npm.as_str(),
        "connection-pass",
    ] {
        assert!(!redacted.contains(secret), "{secret} was not redacted");
    }

    assert!(redacted.contains("postgres://orbit_user:[REDACTED_SECRET]@db.example.test/orbit"));
}

#[test]
fn redact_all_masks_lease_listener_tokens_in_captured_output() {
    // ORB-18410: lease tokens carry the `orbl_` prefix so captured output that
    // echoes one (a client's error, a shell transcript) cannot leak it.
    let token = format!("orbl_{}", "0123456789abcdef".repeat(4));
    let captured = format!(
        "Authorization: Bearer {token}\ncurl -H 'x: {token}' failed\n{{\"token\":\"{token}\"}}"
    );

    let redacted = redact_all(&captured);

    assert!(!redacted.contains(&token), "lease token leaked: {redacted}");
    assert!(!redacted.contains("0123456789abcdef"), "{redacted}");
    assert!(is_high_confidence_single_token_credential(&token));
}

#[test]
fn genuine_credential_all_letter_secret_still_redacted_alongside_git_author_name() {
    crate::run_isolated_test(
        "security::genuine_credential_all_letter_secret_still_redacted_alongside_git_author_name_child",
    );
}

#[test]
#[ignore = "re-executed in an isolated environment process"]
fn genuine_credential_all_letter_secret_still_redacted_alongside_git_author_name_child() {
    // [DANI-10514] Pins that the GIT_AUTHOR_NAME / false / null carve-outs
    // don't regress the DANI-10471 fix: an all-letter secret in a
    // genuine credential variable must still be scrubbed.
    let _env = scoped([
        ("GIT_AUTHOR_NAME", Some("Daniel")),
        ("GITHUB_TOKEN", Some("correcthorse")),
    ]);
    let raw = "committed by Daniel using token correcthorse";

    let redacted = redact_all(raw);
    assert!(redacted.contains("Daniel"), "author name must survive");
    assert!(
        !redacted.contains("correcthorse"),
        "credential value must still be redacted: {redacted}"
    );
    assert!(redacted.contains("[REDACTED_ENV]"));
}

fn decode_hex(value: &str) -> Vec<u8> {
    value
        .as_bytes()
        .chunks(2)
        .map(|pair| {
            u8::from_str_radix(std::str::from_utf8(pair).expect("hex pair"), 16).expect("hex byte")
        })
        .collect()
}

fn key_set(not_after: &'static str, revoked_at: Option<&'static str>) -> Vec<TrustedReleaseKey> {
    vec![TrustedReleaseKey {
        id: "orbit-test-key-1",
        not_after,
        revoked_at,
        public_key_pem: TEST_KEY_PEM,
    }]
}

fn leaked(keys: Vec<TrustedReleaseKey>) -> &'static [TrustedReleaseKey] {
    Box::leak(keys.into_boxed_slice())
}

fn today() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 9, 5).expect("valid date")
}

#[test]
fn tampered_manifest_fails_signature_verification() {
    let keys = leaked(key_set("2099-12-31", None));
    let tampered = TEST_MANIFEST.replace("aaaa", "cccc");

    let error = verify_checksum_signature(
        tampered.as_bytes(),
        &decode_hex(TEST_SIGNATURE_HEX),
        keys,
        today(),
    )
    .expect_err("tampered manifest");

    assert!(
        error
            .to_string()
            .contains("no trusted release signing key matched"),
        "{error}"
    );
}

#[test]
fn redact_all_json_with_keys_preserves_literal_suffixes_and_bounds_collision_allocations() {
    // Warm up process-cached regexes before counting per-call allocations.
    let _ = redact_all_json_with_keys(json!({ "sk-warmup0000000000000000000000": 1 }));

    // 1. Literal suffix names before and after colliding redacted keys, plus an
    // independent colliding prefix group (`Bearer ...`).
    let mut mixed = serde_json::Map::new();
    mixed.insert("[REDACTED_SECRET]#2".to_string(), json!(100));
    mixed.insert("[REDACTED_SECRET]#4".to_string(), json!(101));
    mixed.insert("sk-collisionkey0000000000000000a".to_string(), json!(1));
    mixed.insert("sk-collisionkey0000000000000000b".to_string(), json!(2));
    mixed.insert("sk-collisionkey0000000000000000c".to_string(), json!(3));
    mixed.insert("sk-collisionkey0000000000000000d".to_string(), json!(4));
    mixed.insert("[REDACTED_SECRET]#3".to_string(), json!(102));
    mixed.insert("sk-collisionkey0000000000000009#3".to_string(), json!(103));
    mixed.insert("Bearer bearercollision0000000001".to_string(), json!(201));
    mixed.insert("Bearer bearercollision0000000002".to_string(), json!(202));

    let redacted_mixed = redact_all_json_with_keys(Value::Object(mixed));
    let obj = redacted_mixed
        .as_object()
        .expect("redacted result is an object");
    assert_eq!(obj.len(), 10, "all members preserved: {obj:?}");
    assert_eq!(obj.get("[REDACTED_SECRET]#2"), Some(&json!(100)));
    assert_eq!(obj.get("[REDACTED_SECRET]#4"), Some(&json!(101)));
    assert_eq!(obj.get("[REDACTED_SECRET]"), Some(&json!(1)));
    assert_eq!(obj.get("[REDACTED_SECRET]#3"), Some(&json!(2)));
    assert_eq!(obj.get("[REDACTED_SECRET]#5"), Some(&json!(3)));
    assert_eq!(obj.get("[REDACTED_SECRET]#6"), Some(&json!(4)));
    assert_eq!(obj.get("[REDACTED_SECRET]#3#2"), Some(&json!(102)));
    assert_eq!(obj.get("[REDACTED_SECRET]#3#3"), Some(&json!(103)));
    assert_eq!(obj.get("Bearer [REDACTED_AUTH]"), Some(&json!(201)));
    assert_eq!(obj.get("Bearer [REDACTED_AUTH]#2"), Some(&json!(202)));

    // 2. Large collision group: quadratic rescanning allocates O(k^2) suffix
    // probes; per-name progress tracking keeps allocations within O(k),
    // comparable to redacting the same count of distinct redacted keys.
    const COLLISIONS: usize = 2000;
    let mut distinct = serde_json::Map::with_capacity(COLLISIONS);
    let mut colliding = serde_json::Map::with_capacity(COLLISIONS);
    for i in 0..COLLISIONS {
        distinct.insert(
            format!("key{i:04} sk-distinctkey0000000000000000"),
            json!(i),
        );
        colliding.insert(format!("sk-groupcollision000000000000{i:04}"), json!(i));
    }

    super::ALLOCATED.with(|count| count.set(Some(0)));
    let redacted_distinct = redact_all_json_with_keys(Value::Object(distinct));
    let distinct_allocated = super::ALLOCATED.with(|count| count.replace(None).unwrap());

    super::ALLOCATED.with(|count| count.set(Some(0)));
    let redacted_large = redact_all_json_with_keys(Value::Object(colliding));
    let colliding_allocated = super::ALLOCATED.with(|count| count.replace(None).unwrap());

    assert_eq!(
        redacted_distinct.as_object().map(|obj| obj.len()),
        Some(COLLISIONS)
    );
    let large_obj = redacted_large
        .as_object()
        .expect("large redacted result is an object");
    assert_eq!(large_obj.len(), COLLISIONS);
    assert_eq!(large_obj.get("[REDACTED_SECRET]"), Some(&json!(0)));
    assert_eq!(
        large_obj.get(&format!("[REDACTED_SECRET]#{COLLISIONS}")),
        Some(&json!(COLLISIONS - 1))
    );
    assert!(
        colliding_allocated <= distinct_allocated * 2,
        "colliding member-name redaction must avoid quadratic suffix scans: {colliding_allocated} bytes vs {distinct_allocated} distinct-key bytes for {COLLISIONS} keys"
    );
}

#[test]
fn escaped_quotes_in_authorization_and_aws_secret_json_values_redact_completely() {
    for (input, expected) in [
        (
            r#"{"authorization":"Bearer ab\"leaktail","other":"visible"}"#,
            r#"{"authorization":"[REDACTED_AUTH]","other":"visible"}"#,
        ),
        (
            r#"{"authorization": "tok\\\"leaktail", "other": "visible"}"#,
            r#"{"authorization":"[REDACTED_AUTH]", "other": "visible"}"#,
        ),
        (
            r#"{"aws_secret_access_key":"ab\"leaktail","other":"visible"}"#,
            r#"{"aws_secret_access_key":"[REDACTED_SECRET]","other":"visible"}"#,
        ),
    ] {
        let redacted = redact_all(input);
        assert_eq!(redacted, expected);
        assert!(!redacted.contains("leaktail"));
        assert!(serde_json::from_str::<Value>(&redacted).is_ok());
    }
}

#[cfg(unix)]
#[test]
fn home_dir_redaction_covers_delimited_and_trailing_separator_homes_but_not_siblings() {
    crate::run_isolated_test(
        "security::home_dir_redaction_covers_delimited_and_trailing_separator_homes_but_not_siblings_child",
    );
}

#[cfg(unix)]
#[test]
#[ignore = "re-executed in an isolated environment process"]
fn home_dir_redaction_covers_delimited_and_trailing_separator_homes_but_not_siblings_child() {
    let _env = scoped([("HOME", Some("/home/alice/")), ("USERPROFILE", None)]);
    for (input, expected) in [
        ("/home/alice/foo", "~/foo"),
        ("/home/alice", "~"),
        (
            "cannot open '/home/alice': Permission denied",
            "cannot open '~': Permission denied",
        ),
        (r#"read "/home/alice/x""#, r#"read "~/x""#),
        ("(/home/alice)", "(~)"),
        ("HOME=/home/alice\nnext", "HOME=~\nnext"),
        (r"/home/alice\sub", r"~\sub"),
        ("/home/alice2/foo", "/home/alice2/foo"),
        ("/home/alice-old", "/home/alice-old"),
        ("/home/alice.bak", "/home/alice.bak"),
        ("/home/alice_x", "/home/alice_x"),
    ] {
        assert_eq!(redact_home_dir(input), expected, "input: {input}");
    }

    let report = redact_all_and_home_json(json!({
        "command": "cargo test --manifest-path /home/alice/repo/Cargo.toml",
        "exit_code": 0,
        "passed": true,
        "validation_env": {
            "HOME": "/home/alice",
            "api_key": "plain-secret-value",
            "authorization": "Basic dXNlcjpwYXNz",
            "claim_token": "claim-token-value",
            "nested": ["/home/alice/work", "Bearer tok_1234567890abcdef"]
        }
    }));
    assert_eq!(
        report["command"],
        json!("cargo test --manifest-path ~/repo/Cargo.toml")
    );
    assert_eq!(report["exit_code"], json!(0));
    assert_eq!(report["passed"], json!(true));
    assert_eq!(report["validation_env"]["HOME"], json!("~"));
    assert_eq!(
        report["validation_env"]["api_key"],
        json!("[REDACTED_AUTH]")
    );
    assert_eq!(
        report["validation_env"]["authorization"],
        json!("[REDACTED_AUTH]")
    );
    assert_eq!(
        report["validation_env"]["claim_token"],
        json!("[REDACTED_AUTH]")
    );
    assert_eq!(report["validation_env"]["nested"][0], json!("~/work"));
    assert!(
        !report.to_string().contains("tok_1234567890abcdef"),
        "{report}"
    );
    assert!(
        !report.to_string().contains("plain-secret-value"),
        "{report}"
    );
}

#[cfg(unix)]
#[test]
fn home_dir_redaction_ignores_a_root_home() {
    crate::run_isolated_test("security::home_dir_redaction_ignores_a_root_home_child");
}

#[cfg(unix)]
#[test]
#[ignore = "re-executed in an isolated environment process"]
fn home_dir_redaction_ignores_a_root_home_child() {
    let _env = scoped([("HOME", Some("/")), ("USERPROFILE", None)]);
    assert_eq!(redact_home_dir("/etc/hosts"), "/etc/hosts");
}

fn run_process_secret_registry_case(case: &str) {
    let output_dir = tempfile::tempdir().expect("isolated test output");
    let mut command =
        std::process::Command::new(std::env::current_exe().expect("locate common test executable"));
    command
        .args(["--exact", PROCESS_SECRET_CHILD, "--ignored", "--nocapture"])
        .env(PROCESS_SECRET_CHILD_CASE, case);
    let output = orbit_common::test_env::run_child_test(
        &mut command,
        PROCESS_SECRET_CHILD,
        output_dir.path(),
    );
    orbit_common::test_env::assert_child_test_passed(
        PROCESS_SECRET_CHILD,
        output.status,
        output.stdout,
        output.stderr,
    );
}

#[test]
fn a_registered_secret_is_covered_in_its_escaped_forms() {
    run_process_secret_registry_case("escaped_forms");
}

fn assert_registered_secret_escaped_forms() {
    let secret = "reg-form\"quote\\slash\nline-9f3a";
    register_process_secret(secret);
    let json_form = serde_json::to_string(secret).unwrap();
    let json_body = &json_form[1..json_form.len() - 1];
    let debug_form = format!("{secret:?}");
    let debug_body = &debug_form[1..debug_form.len() - 1];
    for shown in [secret, json_body, debug_body] {
        let redacted = redact_sensitive_env_text(&format!("a {shown} b"));
        assert_eq!(redacted, "a [REDACTED_ENV] b", "form: {shown}");
    }
    age_process_secrets(std::time::Duration::from_secs(7201));
    redact_sensitive_env_text("x");
}

#[test]
fn registered_secrets_expire_on_read_without_a_later_registration() {
    run_process_secret_registry_case("expires_on_read");
}

fn assert_registered_secrets_expire_on_read() {
    register_process_secret("reg-expiring-secret-77aa");
    assert_eq!(
        redact_sensitive_env_text("t reg-expiring-secret-77aa"),
        "t [REDACTED_ENV]"
    );
    assert!(process_secret_count() > 0);

    age_process_secrets(std::time::Duration::from_secs(7201));
    assert_eq!(
        redact_sensitive_env_text("t reg-expiring-secret-77aa"),
        "t reg-expiring-secret-77aa"
    );
    assert_eq!(process_secret_count(), 0, "a read evicts expired entries");
}

#[test]
fn registered_secrets_are_bounded_and_the_oldest_give_way() {
    run_process_secret_registry_case("bounded_capacity");
}

fn assert_registered_secrets_are_bounded() {
    for index in 0..400 {
        register_process_secret(&format!("reg-bounded-{index:04}-zz"));
    }
    assert!(process_secret_count() <= 256);
    assert_eq!(
        redact_sensitive_env_text("reg-bounded-0000-zz"),
        "reg-bounded-0000-zz"
    );
    assert_eq!(
        redact_sensitive_env_text("reg-bounded-0399-zz"),
        "[REDACTED_ENV]"
    );
    age_process_secrets(std::time::Duration::from_secs(7201));
    redact_sensitive_env_text("x");
    assert_eq!(process_secret_count(), 0);
}

#[test]
#[ignore = "re-executed by the process-secret registry isolation cases"]
fn process_secret_registry_child() {
    match std::env::var(PROCESS_SECRET_CHILD_CASE).as_deref() {
        Ok("escaped_forms") => assert_registered_secret_escaped_forms(),
        Ok("expires_on_read") => assert_registered_secrets_expire_on_read(),
        Ok("bounded_capacity") => assert_registered_secrets_are_bounded(),
        Ok(case) => panic!("unknown process-secret registry child case `{case}`"),
        Err(error) => panic!("missing process-secret registry child case: {error}"),
    }
}

#[test]
fn a_release_manifest_must_name_the_requested_version_once() {
    let digest = "a".repeat(64);
    let archive = format!("{digest}  ./dist/orbit-x.tar.gz\n");
    let names = |version: &str| {
        format!(
            "{}  orbit-version.txt\n",
            sha256_hex(format!("{version}\n").as_bytes())
        )
    };

    let manifest = format!("{archive}{}", names("0.63.0"));
    verify_release_version(&manifest, "0.63.0").unwrap();
    assert_eq!(
        checksum_for_asset(&manifest, "orbit-x.tar.gz").unwrap(),
        digest
    );

    for (manifest, reason) in [
        (archive.clone(), "does not list orbit-version.txt"),
        (
            format!("{archive}{}", names("0.62.0")),
            "belongs to another release",
        ),
        (
            format!("{archive}{}{}", names("0.63.0"), names("0.62.0")),
            "lists `orbit-version.txt` more than once",
        ),
    ] {
        let error = verify_release_version(&manifest, "0.63.0").unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
    }

    // Any repeated name refuses the list, also when another asset is wanted
    // and when only one of the two entries carries a directory or a `*`.
    for again in ["orbit-x.tar.gz", "*orbit-x.tar.gz"] {
        let repeated = format!("{archive}{}  {again}\n", "b".repeat(64));
        for asset in ["orbit-x.tar.gz", "orbit-other"] {
            let error = checksum_for_asset(&repeated, asset).unwrap_err();
            assert!(error.to_string().contains("more than once"), "{error}");
        }
    }
}

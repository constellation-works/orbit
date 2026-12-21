use orbit_types::workflow::{
    CommitEmails, CommitRole, orbit_identity_with_emails, orbit_role_for_email,
};

#[test]
fn orbit_invalid_recognizes_only_written_roles_and_keeps_orbit_local_history() {
    for (email, expected) in [
        ("implementer@orbit.invalid", Some(CommitRole::Implementer)),
        ("reviewer@orbit.invalid", Some(CommitRole::Reviewer)),
        ("recovery@orbit.invalid", Some(CommitRole::Recovery)),
        ("orbit@orbit.invalid", Some(CommitRole::Orbit)),
        ("someone@orbit.invalid", None),
        ("agent@orbit.invalid", None),
        ("@orbit.invalid", None),
        ("claude@orbit.local", Some(CommitRole::Implementer)),
        ("codex-reviewer@orbit.local", Some(CommitRole::Reviewer)),
        ("orbit-recovery@orbit.local", Some(CommitRole::Recovery)),
        ("orbit@orbit.local", Some(CommitRole::Orbit)),
        ("270255973+orbit-agent-01@users.noreply.github.com", None),
        ("human@example.com", None),
    ] {
        assert_eq!(orbit_role_for_email(email), expected, "{email}");
    }
}

#[test]
fn commit_emails_validate_safe_addresses_and_reject_malformed_values() {
    for (raw, expected) in [
        (
            "270255973+orbit-agent-01@users.noreply.github.com",
            "270255973+orbit-agent-01@users.noreply.github.com",
        ),
        (
            "  bot.name+tag_1@sub-domain.example.co.uk  ",
            "bot.name+tag_1@sub-domain.example.co.uk",
        ),
        ("implementer@orbit.invalid", "implementer@orbit.invalid"),
        ("bot@example.xn--p1ai", "bot@example.xn--p1ai"),
    ] {
        assert_eq!(
            CommitEmails::parse_email("commit.implementer_email", raw).unwrap(),
            expected,
            "{raw:?}"
        );
    }

    for invalid in [
        "",
        "   ",
        "not-an-email",
        "@example.com",
        "bot@",
        "a@b@c.com",
        "Orbit <bot@example.com>",
        "<bot@example.com>",
        "bot@example.com, other@example.com",
        "bot@example.com;other@example.com",
        "bot name@example.com",
        "bot@example.com\n",
        "bot@example.com\r\nCo-authored-by: evil <e@example.com>",
        "bot\t@example.com",
        "bot\0@example.com",
        "bot\x1b@example.com",
        "bot@example.com\u{2028}",
        ".bot@example.com",
        "bot.@example.com",
        "b..ot@example.com",
        "bot@localhost",
        "bot@.example.com",
        "bot@example..com",
        "bot@-example.com",
        "bot@example-.com",
        "bot@127.0.0.1",
        "bot@example.c",
        "böt@example.com",
    ] {
        let error = CommitEmails::parse_email("commit.implementer_email", invalid)
            .expect_err(&format!("must reject {invalid:?}"))
            .to_string();
        assert!(
            error.contains("commit.implementer_email"),
            "{invalid:?} -> {error}"
        );
    }
}

#[test]
fn commit_emails_map_roles_preserve_dynamic_models_and_allow_shared_addresses() {
    let unset = CommitEmails::default();
    assert_eq!(
        orbit_identity_with_emails(
            CommitRole::Implementer,
            Some("google / gemini-helium-high"),
            &unset
        ),
        (
            "orbit[gemini-helium-high]".to_string(),
            "implementer@orbit.invalid".to_string()
        )
    );
    assert_eq!(
        orbit_identity_with_emails(CommitRole::Orbit, None, &unset),
        ("orbit".to_string(), "orbit@orbit.invalid".to_string())
    );

    let configured = CommitEmails {
        implementer: Some("270255973+orbit-agent-01@users.noreply.github.com".to_string()),
        reviewer: None,
        recovery: Some("recovery-bot@example.com".to_string()),
        committer: Some("committer-bot@example.com".to_string()),
    };
    configured.validate().expect("valid partial config");
    assert_eq!(
        orbit_identity_with_emails(
            CommitRole::Implementer,
            Some("google / gemini-helium-high"),
            &configured
        ),
        (
            "orbit[gemini-helium-high]".to_string(),
            "270255973+orbit-agent-01@users.noreply.github.com".to_string()
        )
    );
    assert_eq!(
        orbit_identity_with_emails(CommitRole::Reviewer, Some("anthropic / haiku"), &configured),
        (
            "orbit[haiku]".to_string(),
            "reviewer@orbit.invalid".to_string()
        )
    );
    assert_eq!(
        orbit_identity_with_emails(CommitRole::Recovery, Some("gpt-6.1-sol"), &configured),
        (
            "orbit[gpt-6.1-sol]".to_string(),
            "recovery-bot@example.com".to_string()
        )
    );
    assert_eq!(
        orbit_identity_with_emails(CommitRole::Orbit, None, &configured),
        ("orbit".to_string(), "committer-bot@example.com".to_string())
    );

    let shared = CommitEmails {
        implementer: Some("shared@example.com".to_string()),
        reviewer: Some("shared@example.com".to_string()),
        recovery: Some("shared@example.com".to_string()),
        committer: Some("shared@example.com".to_string()),
    };
    shared
        .validate()
        .expect("shared address across roles is valid");
    for role in [
        CommitRole::Implementer,
        CommitRole::Reviewer,
        CommitRole::Recovery,
        CommitRole::Orbit,
    ] {
        assert_eq!(shared.email_for(role), "shared@example.com");
    }
}

//! Standing act lines (operator acts §5.1): a pre-approved line matches as
//! words, never as text. An entry of the deprecated `[[acts.allow]]` that
//! breaks the pattern rules fails the load.

use orbit_config::{
    ActAllowList, ConfigRoots, NotPlain, ResolvedConfig, read_plain_words, read_shell_words,
};
use std::fs;
use std::path::Path;
use tempfile::tempdir;

const CWD: &str = "/srv/checkouts/orbit";

/// The three lines the design's operator asked for, as entries.
const ENTRIES: &str = "[[acts.allow]]\nline = \"make install\"\ncwd = \"/srv/checkouts/orbit\"\n\
                       branch = \"agent-main\"\ntimeout_seconds = 1800\n\n\
                       [[acts.allow]]\nline = \"git tag -a v* * -m **\"\ncwd = \"/srv/checkouts/orbit\"\n\n\
                       [[acts.allow]]\nline = \"git push origin refs/tags/v*\"\n\
                       cwd = \"/srv/checkouts/orbit\"\nby = \"any\"\napproval = \"single\"\n";

fn load_global(text: &str) -> Result<ResolvedConfig, orbit_common::OrbitError> {
    let global = tempdir().expect("global tempdir");
    fs::write(global.path().join("config.toml"), text).expect("write global config");
    super::operation::capture_logs(|| {
        ResolvedConfig::load(
            &orbit_common::Env::capture(),
            &ConfigRoots::global_only(global.path()),
        )
    })
    .0
}

fn allow_list() -> ActAllowList {
    load_global(ENTRIES)
        .expect("the design's entries load")
        .legacy_act_allow
}

#[test]
fn a_line_matches_an_entry_word_by_word_in_its_directory() {
    let allow = allow_list();
    let matched = |line: &str| {
        allow
            .check(line, Path::new(CWD))
            .entry
            .map(|e| e.name.clone())
    };
    for (line, entry) in [
        ("make install", "acts.allow[1]"),
        ("git tag -a v1 abc123 -m \"msg\"", "acts.allow[2]"),
        (
            "git tag -a v0.61.0 9f3c2e1 -m 'Release v0.61.0: --force && more'",
            "acts.allow[2]",
        ),
        ("git push origin refs/tags/v0.61.0", "acts.allow[3]"),
    ] {
        assert_eq!(matched(line).as_deref(), Some(entry), "{line}");
    }
    let check = allow.check("git tag -a v1 abc123 -m \"a && b\"", Path::new(CWD));
    assert_eq!(
        check.words.as_deref(),
        Some(&["git", "tag", "-a", "v1", "abc123", "-m", "a && b"].map(String::from)[..]),
        "a quoted operator reaches the program as one word"
    );

    for line in [
        "make install PREFIX=/x",
        "make install -f other.mk",
        "git tag -d v0.53.0",
        "git tag -f -a v1 abc123 -m msg",
        // `*` never matches an option or a word that climbs out.
        "git tag -a v1 --force -m msg",
        "git push --force origin refs/tags/v1",
        "git push origin refs/tags/v1:refs/heads/main",
        "git push origin refs/tags/v../../heads/main",
        "git push origin main",
        // Not plain: the line is not words for a program to run.
        "git tag -a v1 abc123 -m \"msg\" && true",
        "make install; rm -rf x",
        "make $TARGET",
        "MAKEFLAGS=-j8 make install",
    ] {
        assert_eq!(matched(line), None, "{line}");
    }

    let elsewhere = allow.check("make install", Path::new("/srv/other"));
    assert!(elsewhere.entry.is_none() && elsewhere.misses.is_empty());
    assert!(
        elsewhere
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains("/srv/other"),
        "{elsewhere:?}"
    );
}

#[test]
fn words_are_read_by_the_shell_quoting_rules_and_nothing_more() {
    for (line, words) in [
        (
            "echo 'a b' \"c d\" e\\ f",
            &["echo", "a b", "c d", "e f"][..],
        ),
        ("echo '$HOME' \\; \"\"", &["echo", "$HOME", ";", ""][..]),
        ("echo \"a \\\"q\\\" \\n\"", &["echo", "a \"q\" \\n"][..]),
    ] {
        let words: Vec<String> = words.iter().map(|word| word.to_string()).collect();
        assert_eq!(read_plain_words(line), Ok(words), "{line}");
    }
    for (line, why) in [
        ("", NotPlain::Empty),
        ("echo $HOME", NotPlain::ShellCharacter('$')),
        ("echo \"$HOME\"", NotPlain::Substitution('$')),
        ("echo \"`id`\"", NotPlain::Substitution('`')),
        ("ls *.rs", NotPlain::ShellCharacter('*')),
        ("cat ~/.netrc", NotPlain::ShellCharacter('~')),
        ("echo 'open", NotPlain::Unclosed('\'')),
        ("echo trailing\\", NotPlain::TrailingBackslash),
        ("echo a\nrm b", NotPlain::Control),
        ("A=1 make", NotPlain::Assignment("A=1".into())),
    ] {
        assert_eq!(read_plain_words(line), Err(why), "{line:?}");
    }
}

/// Operators and assignments stay words. Expansion and an unfinished quote
/// do not: the words that would run are not the literal text.
#[test]
fn shell_words_keep_operators_and_refuse_expansion() {
    for (line, words) in [
        ("echo ran > out", &["echo", "ran", ">", "out"][..]),
        (
            r"env ORB\IT_OPERATOR=1 true",
            &["env", "ORBIT_OPERATOR=1", "true"][..],
        ),
        (
            "env 'ORB''IT_OPERATOR=1' true",
            &["env", "ORBIT_OPERATOR=1", "true"][..],
        ),
        (
            r#"env "ORB""IT_OPERATOR=1" true"#,
            &["env", "ORBIT_OPERATOR=1", "true"][..],
        ),
        ("A=1 make index", &["A=1", "make", "index"][..]),
        ("echo '$HOME'", &["echo", "$HOME"][..]),
    ] {
        let words: Vec<String> = words.iter().map(|word| (*word).to_string()).collect();
        assert_eq!(read_shell_words(line), Ok(words), "{line}");
    }
    for (line, why) in [
        ("", NotPlain::Empty),
        ("echo $HOME", NotPlain::ShellCharacter('$')),
        ("echo \"$HOME\"", NotPlain::Substitution('$')),
        ("echo \"`id`\"", NotPlain::Substitution('`')),
        ("echo `id`", NotPlain::ShellCharacter('`')),
        ("echo 'open", NotPlain::Unclosed('\'')),
        ("echo trailing\\", NotPlain::TrailingBackslash),
        ("echo a\nrm b", NotPlain::Control),
    ] {
        assert_eq!(read_shell_words(line), Err(why), "{line:?}");
    }
}

#[test]
fn an_entry_that_breaks_the_rules_fails_the_load() {
    for (entry, says) in [
        ("line = \"g* tag\"\ncwd = \"/x\"", "first word"),
        ("line = \"?ake install\"\ncwd = \"/x\"", "first word"),
        ("line = \"** install\"\ncwd = \"/x\"", "first word"),
        (
            "line = \"make install && rm -rf x\"\ncwd = \"/x\"",
            "`&` outside quotes",
        ),
        (
            "line = \"make install > out\"\ncwd = \"/x\"",
            "`>` outside quotes",
        ),
        (
            "line = \"git tag v[0-9]\"\ncwd = \"/x\"",
            "`[` outside quotes",
        ),
        ("line = \"echo \\\"$(id)\\\"\"\ncwd = \"/x\"", "not plain"),
        ("line = \"A=1 make\"\ncwd = \"/x\"", "assignment"),
        ("line = \"make install\"", "no `cwd`"),
        ("line = \"make install\"\ncwd = \"srv/orbit\"", "absolute"),
        ("line = \"make install\"\ncwd = \"/srv/../etc\"", "absolute"),
        ("cwd = \"/x\"", "no `line`"),
        ("line = \"make\"\ncwd = \"/x\"\nby = \"anyone\"", "`by`"),
        (
            "line = \"make\"\ncwd = \"/x\"\napproval = \"operator\"",
            "`approval`",
        ),
        (
            "line = \"make\"\ncwd = \"/x\"\ntimeout_seconds = 0",
            "`timeout_seconds`",
        ),
        ("line = \"make\"\ncwd = \"/x\"\nbranch = \"\"", "`branch`"),
        (
            "line = \"make\"\ncwd = \"/x\"\nshell = true",
            "unknown field",
        ),
    ] {
        let error = load_global(&format!("[[acts.allow]]\n{entry}\n"))
            .expect_err(entry)
            .to_string();
        assert!(
            error.contains("acts.allow") && error.contains(says),
            "{entry}: {error}"
        );
    }
}

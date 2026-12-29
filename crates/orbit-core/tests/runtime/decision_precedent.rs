//! Only an operator-approved current rule can answer a matching request.

mod numbered_document;

use orbit_common::OrbitError;
use orbit_core::app::task::TaskAddParams;
use orbit_core::app::task::{
    self, CorpusDigest, citable_decision_rules, corpus_content_digest, parse_decision_rules,
};
use orbit_core::runtime::Run;
use orbit_core::runtime::context::ActorIdentity;
use orbit_types::task::{DecisionRequestState, TaskRelation, TaskRelationType};
use orbit_types::task::{TaskComplexity, TaskStatus};
use serde_json::{Value, json};
use std::path::PathBuf;
use tempfile::TempDir;

use crate::git_test_support;

const CONFIG: &str = "[workflow]\ndefault_crew = \"sol\"\n\n\
     [crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n\
     [crews.dk]\nkind = \"human\"\ndescription = \"Daniel's own work\"\n";

const TODAY: &str = "2026-10-31";

const FUTURE: &str = "2027-06-01";

struct Fixture {
    _root: TempDir,
    global: PathBuf,
    repo: PathBuf,
    runtime: Run,
}

impl Fixture {
    fn new() -> Self {
        crate::scenarios::require_isolated_mutable_fixture("decision_precedent::Fixture::new");
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("global");
        let repo = root.path().join("repo");
        let workspace = repo.join(".orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(workspace.join("config.toml"), CONFIG).unwrap();
        std::fs::write(repo.join(".gitignore"), ".orbit/\n").unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn price() {}\n").unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "fixture@example.com"],
            &["config", "user.name", "Fixture"],
            &["config", "commit.gpgsign", "false"],
            &["add", "-A"],
            &["commit", "-q", "-m", "fixture"],
        ] {
            let status = git_test_support::command()
                .args(args)
                .current_dir(&repo)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
        let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        Self {
            _root: root,
            global,
            repo,
            runtime,
        }
    }

    fn operator(&self) -> Run {
        orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&self.global, &self.repo.join(".orbit")).unwrap(),
            ActorIdentity::human("human:operator"),
        )
    }

    fn task(&self, title: &str) -> String {
        self.task_with(title, Vec::new())
    }

    fn task_with(&self, title: &str, relations: Vec<TaskRelation>) -> String {
        task::add_task(
            &self.runtime,
            TaskAddParams {
                title: title.into(),
                description: "Fixture work".into(),
                acceptance_criteria: vec!["Done".into()],
                complexity: TaskComplexity::Low,
                context_files: vec!["file:src/lib.rs".into()],
                crew: Some("dk".into()),
                status: Some(TaskStatus::Backlog),
                relations,
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string()
    }

    fn raise_as(&self, model: &str, input: Value) -> Result<Value, OrbitError> {
        let mut input = input;
        input["model"] = json!(model);
        orbit_core::adapter::tool_execution::run_tool(&self.runtime, "orbit.decision.raise", input)
    }

    fn raise(&self, input: Value) -> Result<Value, OrbitError> {
        self.raise_as("claude", input)
    }

    fn write_rules(&self, markdown: &str) {
        let dir = self.repo.join("docs/agents/corpus/decisions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("pricing.md"), markdown).unwrap();
    }

    fn commit_all(&self, message: &str) {
        for args in [&["add", "-A"][..], &["commit", "-q", "-m", message][..]] {
            let status = git_test_support::command()
                .args(args)
                .current_dir(&self.repo)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        }
    }

    /// Write rules and commit them, so the pinned base revision auto-answer
    /// reads contains them (as a merged rule would be).
    fn write_rules_committed(&self, markdown: &str) {
        self.write_rules(markdown);
        self.commit_all("rules");
    }

    /// Write another decision file and commit it, so the pinned base revision
    /// reads it alongside the rules already committed.
    fn write_decision_file_committed(&self, name: &str, markdown: &str) {
        let dir = self.repo.join("docs/agents/corpus/decisions");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.md")), markdown).unwrap();
        self.commit_all("decision file");
    }

    fn rule_bytes(&self) -> Vec<u8> {
        std::fs::read(self.repo.join("docs/agents/corpus/decisions/pricing.md")).unwrap()
    }
}

fn options() -> Value {
    json!([
        {"label": "Keep the price", "consequence": "No change to the price table."},
        {"label": "Raise the price 10%", "consequence": "The unblocked task edits the price table.", "recommended": true},
        {"label": "Drop the model", "consequence": "The unblocked task removes the entry."},
    ])
}

fn raise_input(task: &str, question: &str, topic: Option<&str>) -> Value {
    let mut input = json!({"task_id": task, "question": question, "options": options()});
    if let Some(topic) = topic {
        input["topic"] = json!(topic);
    }
    input
}

fn rule_doc(answer: &str, status: &str, review_by: &str, auto: bool, digest: &str) -> String {
    let auto_by = if auto {
        "\nauto_set_by: \"operator\""
    } else {
        ""
    };
    let auto_word = if auto { "true" } else { "false" };
    format!(
        "---\ntype: decision\napplies_to: [agent_implement]\nstatus: active\nlinks: []\n---\n\n# Pricing\n\n## Scope\n\nCurated rules.\n\n## Entries\n\n## Rules\n\n```yaml\nid: \"sign-off\"\nquestion: \"Which price do we ship?\"\nanswer: \"{answer}\"\nwhy: \"The operator chose this option.\"\ncitations:\n  - task: \"T-1\"\n    date: \"2026-01-01\"\n    option: \"{answer}\"\ndepends_on:\n  - kind: \"path\"\n    name: \"src/lib.rs\"\n    digest: \"{digest}\"\nstatus: \"{status}\"\nreview_by: \"{review_by}\"\nauto: {auto_word}{auto_by}\n```\n"
    )
}

fn digest_of(name: &str, digest: &str) -> CorpusDigest {
    CorpusDigest {
        kind: "path".into(),
        name: name.into(),
        digest: digest.into(),
    }
}

#[test]
fn precedent_requires_a_current_unexpired_rule_and_matching_digests() {
    let digest = corpus_content_digest(b"pub fn price() {}\n");
    let digests = [digest_of("src/lib.rs", &digest)];
    let current = rule_doc("Raise the price 10%", "current", FUTURE, true, &digest);
    assert_eq!(citable_decision_rules(&current, TODAY, &digests).len(), 1);
    assert!(citable_decision_rules(&current, TODAY, &[]).is_empty());
    for (status, review_by) in [
        ("current", "2026-10-30"),
        ("stale", FUTURE),
        ("superseded", FUTURE),
    ] {
        let markdown = rule_doc("Raise the price 10%", status, review_by, true, &digest);
        assert!(citable_decision_rules(&markdown, TODAY, &digests).is_empty());
    }
}

fn an_operator_approved_auto_rule_answers_and_can_be_reversed() {
    let fx = Fixture::new();
    let digest = corpus_content_digest(b"pub fn price() {}\n");
    fx.write_rules_committed(&rule_doc(
        "Raise the price 10%",
        "current",
        FUTURE,
        false,
        &digest,
    ));

    let waiting = fx.task("Waiting on a price");
    let open = fx
        .raise(raise_input(
            &waiting,
            "Which price do we ship?",
            Some("pricing/sign-off"),
        ))
        .unwrap();
    assert_eq!(open["state"], "open", "{open}");
    assert!(open.get("resolution").is_none(), "{open}");

    let agent_set =
        task::set_decision_rule_auto(fx.runtime.base(), "pricing/sign-off", true, "claude")
            .expect_err("an agent cannot set auto");
    assert!(agent_set.to_string().contains("operator"), "{agent_set}");
    let precedent_set =
        task::set_decision_rule_auto(fx.runtime.base(), "pricing/sign-off", true, "precedent")
            .expect_err("precedent cannot set auto");
    assert!(
        precedent_set.to_string().contains("operator"),
        "{precedent_set}"
    );
    let tool_set = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.rule_auto",
        json!({"rule": "pricing/sign-off", "auto": true}),
    );
    assert!(
        matches!(&tool_set, Err(OrbitError::PolicyDenied(message)) if message.contains("operator")),
        "rule-auto is refused to agents as an operator-only verb: {tool_set:?}"
    );
    let still = parse_decision_rules(&String::from_utf8(fx.rule_bytes()).unwrap());
    assert!(
        !still
            .iter()
            .find(|rule| rule.id == "sign-off")
            .unwrap()
            .auto
    );

    let duplicate = fx
        .raise(raise_input(
            &waiting,
            "Which price do we ship?",
            Some("pricing/sign-off"),
        ))
        .unwrap();
    assert_eq!(duplicate["deduplicated"], true, "{duplicate}");
    assert_eq!(duplicate["state"], "open", "{duplicate}");

    task::set_decision_rule_auto(
        fx.operator().base(),
        "pricing/sign-off",
        true,
        "human:operator",
    )
    .unwrap();
    let armed = parse_decision_rules(&String::from_utf8(fx.rule_bytes()).unwrap());
    let armed_rule = armed.iter().find(|rule| rule.id == "sign-off").unwrap();
    assert!(armed_rule.auto);
    assert_eq!(armed_rule.auto_set_by.as_deref(), Some("operator"));

    let still_open = fx
        .raise(raise_input(
            &waiting,
            "Which price do we ship?",
            Some("pricing/sign-off"),
        ))
        .unwrap();
    assert_eq!(still_open["deduplicated"], true, "{still_open}");
    assert_eq!(still_open["state"], "open", "{still_open}");

    // The operator's auto edit answers only once it is committed, as a
    // merged rule would be; the working-tree edit alone must not answer.
    fx.commit_all("arm auto rule");

    let decision = fx.task("Sign off a different wording");
    let dependent = task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Apply the price".into(),
            description: "Fixture work".into(),
            acceptance_criteria: vec!["Done".into()],
            complexity: TaskComplexity::Low,
            context_files: vec!["file:src/lib.rs".into()],
            crew: Some("sol".into()),
            status: Some(TaskStatus::Backlog),
            relations: vec![TaskRelation {
                relation_type: TaskRelationType::BlockedBy,
                target: decision.clone(),
                regression: None,
            }],
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    let raised = fx
        .raise(raise_input(
            &decision,
            "Do we raise this year's price?",
            Some("pricing/sign-off"),
        ))
        .unwrap();
    assert_eq!(raised["deduplicated"], false, "{raised}");
    assert_eq!(raised["state"], "answered", "{raised}");
    assert_eq!(raised["resolution"]["answered_by"], "precedent");
    assert_eq!(raised["resolution"]["answer_id"], "1");
    assert_eq!(raised["resolution"]["precedent"]["rule_id"], "sign-off");
    assert_eq!(raised["resolution"]["precedent"]["operator_approved"], true);
    assert_eq!(
        raised["resolution"]["precedent"]["citations"][0]["task"],
        "T-1"
    );
    let request_id = raised["id"].as_str().unwrap();
    assert_eq!(
        task::get_task(fx.runtime.stored(), &decision)
            .unwrap()
            .status,
        TaskStatus::Done
    );
    let comments = task::get_task_comments(fx.runtime.stored(), &decision).unwrap();
    let notice = comments
        .iter()
        .find(|comment| comment.by == "precedent")
        .unwrap();
    assert!(notice.message.contains("sign-off"), "{}", notice.message);
    assert!(notice.message.contains("operator"), "{}", notice.message);
    assert!(
        notice
            .message
            .contains(&format!("orbit decision reverse {request_id}")),
        "{}",
        notice.message
    );
    assert!(notice.message.contains("T-1"), "{}", notice.message);
    let blocker = task::get_task(fx.runtime.stored(), &dependent).unwrap();
    assert_eq!(
        task::dependency_status_index(fx.runtime.stored(), [&blocker])
            .unwrap()
            .get(&decision)
            .copied(),
        Some(TaskStatus::Done)
    );

    let agent_reverse = task::reverse_decision_answer(&fx.runtime, request_id, "claude")
        .expect_err("an agent cannot reverse");
    assert!(
        agent_reverse.to_string().contains("operator"),
        "{agent_reverse}"
    );
    let tool_reverse = orbit_core::adapter::tool_execution::run_tool(
        &fx.runtime,
        "orbit.decision.reverse",
        json!({"id": request_id}),
    );
    assert!(
        matches!(&tool_reverse, Err(OrbitError::PolicyDenied(message)) if message.contains("operator")),
        "reverse is refused to agents as an operator-only verb: {tool_reverse:?}"
    );
    assert_eq!(
        task::get_task(fx.runtime.stored(), &decision)
            .unwrap()
            .status,
        TaskStatus::Done
    );

    let reopened =
        task::reverse_decision_answer(&fx.operator(), request_id, "human:operator").unwrap();
    assert_eq!(reopened.state, DecisionRequestState::Open);
    assert!(reopened.resolution.is_none());
    assert_eq!(
        task::get_task(fx.runtime.stored(), &decision)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );
    let blocker = task::get_task(fx.runtime.stored(), &dependent).unwrap();
    assert_eq!(
        task::dependency_status_index(fx.runtime.stored(), [&blocker])
            .unwrap()
            .get(&decision)
            .copied(),
        Some(TaskStatus::Backlog)
    );
    let again = fx
        .raise(raise_input(
            &decision,
            "Do we raise this year's price?",
            Some("pricing/sign-off"),
        ))
        .unwrap();
    assert_eq!(again["deduplicated"], true, "{again}");
    assert_eq!(again["state"], "open", "{again}");

    let as_precedent = task::answer_decision_request_as_human(
        &fx.runtime,
        request_id,
        "1",
        None,
        "precedent".into(),
        None,
    )
    .expect_err("precedent is not a human answer");
    assert!(
        as_precedent.to_string().contains("precedent"),
        "{as_precedent}"
    );
    let as_agent = task::answer_decision_request_as_human(
        &fx.runtime,
        request_id,
        "1",
        None,
        "claude".into(),
        None,
    )
    .expect_err("an agent label is refused");
    assert!(as_agent.to_string().contains("automation"), "{as_agent}");

    let bytes = fx.rule_bytes();
    task::answer_decision_request_as_human(
        &fx.operator(),
        open["id"].as_str().unwrap(),
        "2",
        Some("Ship a different price.".into()),
        "human:operator".into(),
        Some("cli".into()),
    )
    .unwrap();
    assert_eq!(
        fx.rule_bytes(),
        bytes,
        "a human answer leaves reviewed rules unchanged"
    );
}

fn non_auto_stale_and_ambiguous_rules_do_not_answer() {
    let fx = Fixture::new();
    let digest = corpus_content_digest(b"pub fn price() {}\n");
    let cases = [
        (
            rule_doc("Raise the price 10%", "current", FUTURE, false, &digest),
            Some("pricing/sign-off"),
            "auto off",
        ),
        (
            rule_doc("Raise the price 10%", "stale", FUTURE, true, &digest),
            Some("pricing/sign-off"),
            "stale",
        ),
        (
            rule_doc("Raise the price 10%", "superseded", FUTURE, true, &digest),
            Some("pricing/sign-off"),
            "superseded",
        ),
        (
            rule_doc(
                "Raise the price 10%",
                "current",
                "2020-01-01",
                true,
                &digest,
            ),
            Some("pricing/sign-off"),
            "past review",
        ),
        (
            rule_doc(
                "Raise the price 10%",
                "current",
                FUTURE,
                true,
                "not-the-digest",
            ),
            Some("pricing/sign-off"),
            "changed dependency",
        ),
        (
            rule_doc("Ship free forever", "current", FUTURE, true, &digest),
            Some("pricing/sign-off"),
            "option not offered",
        ),
        (
            rule_doc("Raise the price 10%", "current", FUTURE, true, &digest),
            None,
            "no topic",
        ),
    ];
    // A filer may hold five open agent requests. Rotate families so that cap
    // is not what these cases exercise.
    const FILERS: [&str; 5] = ["claude", "codex", "gemini", "grok", "muse"];
    for (index, (markdown, topic, label)) in cases.into_iter().enumerate() {
        fx.write_rules_committed(&markdown);
        let task = fx.task(&format!("case {index}"));
        let raised = fx
            .raise_as(
                FILERS[index % FILERS.len()],
                raise_input(&task, &format!("Question {index} for {label}?"), topic),
            )
            .unwrap();
        assert_eq!(raised["state"], "open", "{label}: {raised}");
        assert!(raised.get("resolution").is_none(), "{label}: {raised}");
        assert_eq!(
            task::get_task(fx.runtime.stored(), &task).unwrap().status,
            TaskStatus::Backlog
        );
    }

    let ambiguous = format!(
        "{}\n```yaml\nid: \"drop-model\"\nquestion: \"Drop it?\"\nanswer: \"Drop the model\"\nwhy: \"Also approved.\"\ncitations: []\ndepends_on: []\nstatus: \"current\"\nreview_by: \"{FUTURE}\"\nauto: true\nauto_set_by: \"operator\"\n```\n",
        rule_doc("Raise the price 10%", "current", FUTURE, true, &digest)
    );
    // `sign-off` names an auto rule in pricing.md and another in shipping.md,
    // so the bare id is ambiguous and keeps the request open. `drop-model` is
    // unique in the same corpus and answers, so the open request comes from
    // the collision rather than from an unreadable file.
    fx.write_rules_committed(&ambiguous);
    fx.write_decision_file_committed(
        "shipping",
        &rule_doc("Raise the price 10%", "current", FUTURE, true, &digest),
    );
    let task = fx.task("ambiguous topic");
    let raised = fx
        .raise_as(
            "gemini",
            raise_input(&task, "Which price do we ship?", Some("sign-off")),
        )
        .unwrap();
    assert_eq!(raised["state"], "open", "{raised}");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &task).unwrap().status,
        TaskStatus::Backlog
    );
    let unique = fx.task("unique rule id");
    let raised = fx
        .raise(raise_input(&unique, "Drop the model?", Some("drop-model")))
        .unwrap();
    assert_eq!(raised["state"], "answered", "{raised}");
    assert_eq!(raised["resolution"]["answered_by"], "precedent");
}

fn uncommitted_auto_rule_and_dependency_do_not_answer() {
    let fx = Fixture::new();
    let digest = corpus_content_digest(b"pub fn price() {}\n");
    // An auto rule that exists only in the working tree (never committed,
    // as on an unmerged branch checkout) must not answer.
    fx.write_rules(&rule_doc(
        "Raise the price 10%",
        "current",
        FUTURE,
        true,
        &digest,
    ));
    let uncommitted = fx.task("Uncommitted rule");
    let raised = fx
        .raise(raise_input(
            &uncommitted,
            "Which price do we ship?",
            Some("pricing/sign-off"),
        ))
        .unwrap();
    assert_eq!(raised["state"], "open", "{raised}");
    assert!(raised.get("resolution").is_none(), "{raised}");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &uncommitted)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );

    // Once committed (as a merged rule would be), the same rule answers.
    fx.commit_all("add pricing rule");
    let committed = fx.task("Committed rule");
    let raised = fx
        .raise(raise_input(
            &committed,
            "Which price do we ship?",
            Some("pricing/sign-off"),
        ))
        .unwrap();
    assert_eq!(raised["state"], "answered", "{raised}");
    assert_eq!(raised["resolution"]["answered_by"], "precedent");

    // An uncommitted edit to the rule's path dependency must not stale it:
    // the digest is read at the same pinned revision as the rule.
    std::fs::write(
        fx.repo.join("src/lib.rs"),
        "pub fn price() { /* edit */ }\n",
    )
    .unwrap();
    let drifted = fx.task("Uncommitted dependency edit");
    let raised = fx
        .raise(raise_input(
            &drifted,
            "Which price do we ship?",
            Some("pricing/sign-off"),
        ))
        .unwrap();
    assert_eq!(raised["state"], "answered", "{raised}");
    assert_eq!(raised["resolution"]["answered_by"], "precedent");
}

fn bare_file_stem_topic_does_not_auto_answer() {
    // `pricing` is the stem of decisions/pricing.md, not a rule id. It must not
    // borrow that file's only auto rule, even when the question is different.
    let fx = Fixture::new();
    let digest = corpus_content_digest(b"pub fn price() {}\n");
    fx.write_rules_committed(&rule_doc(
        "Raise the price 10%",
        "current",
        FUTURE,
        true,
        &digest,
    ));

    let by_stem = fx.task("Stem topic");
    let raised = fx
        .raise(raise_input(
            &by_stem,
            "Which shipping carrier do we use?",
            Some("pricing"),
        ))
        .unwrap();
    assert_eq!(raised["state"], "open", "{raised}");
    assert!(raised.get("resolution").is_none(), "{raised}");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &by_stem)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );

    // The same rule still answers by its unique id and by its file/rule form.
    let by_id = fx.task("Rule id topic");
    let raised = fx
        .raise(raise_input(
            &by_id,
            "Which price do we ship?",
            Some("sign-off"),
        ))
        .unwrap();
    assert_eq!(raised["state"], "answered", "{raised}");
    assert_eq!(raised["resolution"]["answered_by"], "precedent");

    let by_path = fx.task("File and rule topic");
    let raised = fx
        .raise(raise_input(
            &by_path,
            "Which price do we ship?",
            Some("pricing/sign-off"),
        ))
        .unwrap();
    assert_eq!(raised["state"], "answered", "{raised}");
    assert_eq!(raised["resolution"]["answered_by"], "precedent");
}

fn bare_rule_id_in_two_files_does_not_auto_answer() {
    // A rule id that appears in exactly one topic file answers. The same id in
    // a second file is ambiguous, whatever that second rule's auto flag.
    let fx = Fixture::new();
    let digest = corpus_content_digest(b"pub fn price() {}\n");
    fx.write_rules_committed(&rule_doc(
        "Raise the price 10%",
        "current",
        FUTURE,
        true,
        &digest,
    ));
    fx.write_decision_file_committed(
        "shipping",
        &rule_doc("Raise the price 10%", "current", FUTURE, true, &digest),
    );
    let both_auto = fx.task("Two auto rules");
    let raised = fx
        .raise(raise_input(
            &both_auto,
            "Which price do we ship?",
            Some("sign-off"),
        ))
        .unwrap();
    assert_eq!(raised["state"], "open", "{raised}");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &both_auto)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );

    fx.write_decision_file_committed(
        "shipping",
        &rule_doc("Raise the price 10%", "current", FUTURE, false, &digest),
    );
    let auto_and_manual = fx.task("Auto and non-auto rule");
    let raised = fx
        .raise(raise_input(
            &auto_and_manual,
            "Which price do we ship?",
            Some("sign-off"),
        ))
        .unwrap();
    assert_eq!(raised["state"], "open", "{raised}");
    assert_eq!(
        task::get_task(fx.runtime.stored(), &auto_and_manual)
            .unwrap()
            .status,
        TaskStatus::Backlog
    );

    // The file/rule form names exactly one rule, so it still answers.
    let by_path = fx.task("File and rule topic");
    let raised = fx
        .raise(raise_input(
            &by_path,
            "Which price do we ship?",
            Some("pricing/sign-off"),
        ))
        .unwrap();
    assert_eq!(raised["state"], "answered", "{raised}");
    assert_eq!(raised["resolution"]["answered_by"], "precedent");
}

fn rule_edits_preserve_unparsed_content_and_crlf() {
    let fx = Fixture::new();
    let digest = corpus_content_digest(b"pub fn price() {}\n");
    let original = format!(
        "{}\nProse café stays.\n\n```yaml\nid: bad\nstatus: typo\n```\n\n## Later\nFin.\n",
        rule_doc("1", "current", "2020-01-01", false, &digest)
    )
    .replace('\n', "\r\n");
    fx.write_rules(&original);
    task::set_decision_rule_auto(
        fx.operator().base(),
        "pricing/sign-off",
        true,
        "human:operator",
    )
    .unwrap();
    let expected = original.replace(
        "auto: false\r\n",
        "auto: true\r\nauto_set_by: \"operator\"\r\n",
    );
    assert_eq!(String::from_utf8(fx.rule_bytes()).unwrap(), expected);
    task::set_decision_rule_auto(
        fx.operator().base(),
        "pricing/sign-off",
        false,
        "human:operator",
    )
    .unwrap();
    assert_eq!(String::from_utf8(fx.rule_bytes()).unwrap(), original);
}

fn unclosed_final_rule_fence_stays_parseable_after_edits() {
    let digest = corpus_content_digest(b"pub fn price() {}\n");
    let closed_current = rule_doc("1", "current", FUTURE, false, &digest);
    let unclosed = closed_current
        .strip_suffix("```\n")
        .expect("rule_doc ends with a closing fence")
        .to_string();
    assert!(unclosed.ends_with("auto: false\n"));
    assert_eq!(parse_decision_rules(&unclosed).len(), 1);

    // Rule-auto agrees with the reader about the EOF-terminated rule.
    let fx = Fixture::new();
    fx.write_rules(&unclosed);
    task::set_decision_rule_auto(
        fx.operator().base(),
        "pricing/sign-off",
        true,
        "human:operator",
    )
    .unwrap();
    let rewritten = String::from_utf8(fx.rule_bytes()).unwrap();
    let expected = unclosed.replace(
        "auto: false\n",
        "auto: true\nauto_set_by: \"operator\"\n```\n",
    );
    assert_eq!(rewritten, expected);
    let armed = parse_decision_rules(&rewritten);
    assert_eq!(armed.len(), 1);
    assert!(armed[0].auto);
    assert_eq!(armed[0].auto_set_by.as_deref(), Some("operator"));

    // The CRLF variant inserts the new lines and closing fence with CRLF.
    let unclosed_crlf = unclosed.replace('\n', "\r\n");
    fx.write_rules(&unclosed_crlf);
    task::set_decision_rule_auto(
        fx.operator().base(),
        "pricing/sign-off",
        true,
        "human:operator",
    )
    .unwrap();
    let rewritten_crlf = String::from_utf8(fx.rule_bytes()).unwrap();
    assert_eq!(
        rewritten_crlf,
        unclosed_crlf.replace(
            "auto: false\r\n",
            "auto: true\r\nauto_set_by: \"operator\"\r\n```\r\n",
        )
    );
    assert_eq!(parse_decision_rules(&rewritten_crlf).len(), 1);
    assert!(parse_decision_rules(&rewritten_crlf)[0].auto);
}

fn precedent_matches_approved_choice_not_position_and_rejects_invalid_dependencies() {
    let fx = Fixture::new();
    let digest = corpus_content_digest(b"pub fn price() {}\n");

    // 1. A bare positional rule (`answer: "1"`) must not answer an agent request
    // whose options carry different labels, because option 1 changes with the
    // raiser's recommendation.
    fx.write_rules_committed(&rule_doc("1", "current", FUTURE, true, &digest));
    let positional = fx.task("Positional rule check");
    let flipped_options = json!([
        {"label": "Keep the price", "consequence": "No change.", "recommended": true},
        {"label": "Raise the price 10%", "consequence": "Edits the price table."},
        {"label": "Drop the model", "consequence": "Removes the entry."},
    ]);
    let res = fx
        .raise(json!({
            "task_id": positional,
            "question": "Which price do we ship?",
            "topic": "pricing/sign-off",
            "options": flipped_options,
        }))
        .unwrap();
    assert_eq!(
        res["state"], "open",
        "positional `1` must not auto-answer the opposite choice: {res}"
    );

    // 2. A rule naming the approved choice ("Raise the price 10%") answers
    // option `2` when another agent recommends "Keep the price" first, answers
    // option `1` when it is recommended first, and answers nothing when that
    // choice is not offered.
    fx.write_rules_committed(&rule_doc(
        "Raise the price 10%",
        "current",
        FUTURE,
        true,
        &digest,
    ));
    let flipped = fx.task("Flipped recommendation");
    let answered_flipped = fx
        .raise_as(
            "codex",
            json!({
                "task_id": flipped,
                "question": "Which price do we ship?",
                "topic": "pricing/sign-off",
                "options": flipped_options,
            }),
        )
        .unwrap();
    assert_eq!(answered_flipped["state"], "answered", "{answered_flipped}");
    assert_eq!(
        answered_flipped["resolution"]["answer_id"], "2",
        "must pick the matching option label (id 2), not positional 1: {answered_flipped}"
    );

    let unoffered = fx.task("Choice not offered");
    let stays_open = fx
        .raise_as(
            "gemini",
            json!({
                "task_id": unoffered,
                "question": "Which price do we ship?",
                "topic": "pricing/sign-off",
                "options": [
                    {"label": "Keep the price", "consequence": "No change.", "recommended": true},
                    {"label": "Drop the model", "consequence": "Removes the entry."},
                ],
            }),
        )
        .unwrap();
    assert_eq!(
        stays_open["state"], "open",
        "unoffered approved choice must leave request open: {stays_open}"
    );
}

fn malformed_rule_dependency_is_not_citable_and_answers_nothing() {
    let fx = Fixture::new();
    let digest = corpus_content_digest(b"pub fn price() {}\n");
    let digests = [digest_of("src/lib.rs", &digest)];
    for (case, bad_dep) in [
        (
            "unsupported_kind",
            format!("  - kind: \"env\"\n    name: \"PRICE\"\n    digest: \"{digest}\""),
        ),
        (
            "traversal_path",
            format!("  - kind: \"path\"\n    name: \"../escape.rs\"\n    digest: \"{digest}\""),
        ),
        (
            "bad_config_name",
            format!("  - kind: \"config\"\n    name: \"bad name!\"\n    digest: \"{digest}\""),
        ),
    ] {
        let invalid_doc = format!(
            "---\ntype: decision\napplies_to: [agent_implement]\nstatus: active\nlinks: []\n---\n\n# Pricing\n\n## Rules\n\n```yaml\nid: \"sign-off\"\nquestion: \"Which price do we ship?\"\nanswer: \"Raise the price 10%\"\nwhy: \"The operator chose this option.\"\ncitations: []\ndepends_on:\n  - kind: \"path\"\n    name: \"src/lib.rs\"\n    digest: \"{digest}\"\n{bad_dep}\nstatus: \"current\"\nreview_by: \"{FUTURE}\"\nauto: true\nauto_set_by: \"operator\"\n```\n"
        );
        assert!(
            citable_decision_rules(&invalid_doc, TODAY, &digests).is_empty(),
            "{case}: rule with malformed dependency must not be citable"
        );
        fx.write_rules_committed(&invalid_doc);
        let held = fx.task(&format!("Invalid dep {case}"));
        let raised = fx
            .raise_as(
                "grok",
                raise_input(&held, "Which price do we ship?", Some("pricing/sign-off")),
            )
            .unwrap();
        assert_eq!(
            raised["state"], "open",
            "{case}: malformed dependency must keep request open: {raised}"
        );
    }
}

crate::scenario_table!(
    mutable_scenarios,
    an_operator_approved_auto_rule_answers_and_can_be_reversed,
    non_auto_stale_and_ambiguous_rules_do_not_answer,
    uncommitted_auto_rule_and_dependency_do_not_answer,
    bare_file_stem_topic_does_not_auto_answer,
    bare_rule_id_in_two_files_does_not_auto_answer,
    rule_edits_preserve_unparsed_content_and_crlf,
    unclosed_final_rule_fence_stays_parseable_after_edits,
    precedent_matches_approved_choice_not_position_and_rejects_invalid_dependencies,
    malformed_rule_dependency_is_not_citable_and_answers_nothing,
);

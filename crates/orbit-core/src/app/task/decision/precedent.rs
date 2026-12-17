//! Precedent auto-answer and reversal.
//!
//! An operator-approved current rule can answer a matching agent request.
//! Reversal reopens the request after a precedent or a historical model answer.

use orbit_common::fs::io::atomic_write_text;
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_types::identity::is_automation_actor;
use orbit_types::task::{
    ACCEPT_FINDINGS_ANSWER_ID, ConsensusResolutionSource, DECISION_ANSWERED_EVENT,
    DECISION_REOPENED_EVENT, DecisionGate, DecisionRequest, DecisionRequestState,
    DecisionResolution, MODEL_ANSWER_ACTOR, PRECEDENT_ACTOR, PrecedentCitation, PrecedentSource,
    TaskHistoryEntry, TaskStatus,
};
use serde_json::json;
use std::fs;
use std::path::PathBuf;

use super::rules::{
    CorpusDecisionDocument, CorpusDigest, CorpusRuleDependency, corpus_config_digest,
    corpus_content_digest, decision_document_slug, match_auto_decision_rule, parse_decision_rules,
    set_rule_auto_in_markdown,
};
use crate::app::task;
use crate::app::task::TaskRecordUpdateParams;
use crate::app::task::TaskRecords;
use crate::app::task::TaskUpdateParams;
use crate::app::task::base_revision::{list_blob_paths_at, read_blob_at};
use crate::runtime::Base;
use crate::runtime::Run;

const CORPUS_REL: &str = "docs/agents/corpus";

/// Answer `request` from a matching operator-approved rule, or return it
/// unchanged when nothing matches. A missing or unreadable corpus leaves
/// the request open. The caller holds the task write lock.
///
/// Rules and path dependency digests are read at the workspace's pinned
/// integration revision (see `workspace_base_revision`). An uncommitted
/// or unmerged rule cannot answer a request.
pub(crate) fn auto_answer_from_precedent(
    rt: &Run,
    task_status: TaskStatus,
    request: &DecisionRequest,
) -> Result<DecisionRequest, OrbitError> {
    let Some(topic) = request.topic.as_deref() else {
        return Ok(request.clone());
    };
    if request.gate != DecisionGate::AgentRequest
        || request.answers.iter().any(|answer| {
            answer.id == ACCEPT_FINDINGS_ANSWER_ID
                || answer.option.as_ref().is_some_and(|option| {
                    option.action == Some(orbit_types::task::DecisionAction::Land)
                })
        })
    {
        return Ok(request.clone());
    }
    let Ok(revision) = task::workspace_base_revision(rt.base()) else {
        return Ok(request.clone());
    };
    let documents = read_corpus_decision_documents_at(rt.base(), &revision);
    let digests = corpus_digests_at_revision(rt.base(), &documents, &revision);
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let option_ids = request
        .answers
        .iter()
        .map(|answer| answer.id.clone())
        .collect::<Vec<_>>();
    let Some(rule) = match_auto_decision_rule(&documents, topic, &option_ids, &today, &digests)
    else {
        return Ok(request.clone());
    };
    let citations = rule
        .citations
        .iter()
        .map(|citation| {
            format!(
                "{} on {} chose {}",
                citation.task, citation.date, citation.option
            )
        })
        .collect::<Vec<_>>()
        .join("; ");
    let citation_text = if citations.is_empty() {
        "none recorded".to_string()
    } else {
        citations
    };
    let comment = format!(
        "Precedent answer: rule `{}` chose option `{}` because the operator approved auto on this current rule. Citations: {citation_text}. Reverse it with `orbit decision reverse {}`, which re-opens the request.",
        rule.id, rule.answer, request.id
    );
    task::update_task_as_precedent(
        rt,
        &request.task_id,
        TaskUpdateParams {
            comment: Some(comment),
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
    )?;
    let now = chrono::Utc::now();
    let resolution = DecisionResolution {
        actor: None,
        request_id: request.id.clone(),
        answer_id: rule.answer.clone(),
        answered_by: PRECEDENT_ACTOR.to_string(),
        provenance: Some("precedent".to_string()),
        consensus_source: None,
        note: Some(format!("operator approved auto on rule {}", rule.id)),
        answered_at: now,
        precedent: Some(PrecedentCitation {
            rule_id: rule.id,
            citations: rule
                .citations
                .into_iter()
                .map(|citation| PrecedentSource {
                    task: citation.task,
                    date: citation.date,
                    option: citation.option,
                })
                .collect(),
            operator_approved: true,
            previous_status: Some(task_status),
        }),
        model: None,
        confirmation: None,
        apply: None,
        act_apply: None,
        allowed: None,
    };
    let entry = TaskHistoryEntry::new(now, PRECEDENT_ACTOR, DECISION_ANSWERED_EVENT)
        .with_note(serde_json::to_string(&resolution).ok())
        .with_operation_id(Some(request.id.clone()));
    rt.stored().stores().task_records().update(
        &request.task_id,
        TaskRecordUpdateParams {
            actor: PRECEDENT_ACTOR.to_string(),
            append_history: vec![entry],
            ..Default::default()
        },
    )?;
    super::query::get_task_decision_requests(rt, &request.task_id)?
        .into_iter()
        .find(|candidate| candidate.id == request.id)
        .ok_or_else(|| {
            OrbitError::Execution(format!(
                "precedent answer for `{}` was not recorded",
                request.id
            ))
        })
}

/// Re-open an automation answer (a `precedent` rule answer or a `model`
/// answer) and restore the task status it recorded. Only an operator
/// label may call this. Automation, `precedent` and `model` are refused,
/// and a human answer is not reversible here. An election that kept its
/// incumbent when it split or timed out is refused too: nothing was
/// answered, so nothing is written.
pub fn reverse_decision_answer(
    rt: &Run,
    request_id: &str,
    actor_label: &str,
) -> Result<DecisionRequest, OrbitError> {
    ensure_operator_precedent_actor(rt.base(), actor_label, "reverse an automation answer")?;
    let not_found = || {
        OrbitError::decision_refused(
            DecisionRefusalCode::RequestNotFound,
            format!("no decision request `{request_id}` in this workspace"),
        )
    };
    let located = super::listing::get_decision_request(rt, request_id)?.ok_or_else(not_found)?;
    let task_id = located.task_id.clone();
    let mut reopened = None;
    rt.stored()
        .stores()
        .tasks()
        .with_task_write_lock(&task_id, &mut || {
            let request = super::query::get_task_decision_requests(rt, &task_id)?
                .into_iter()
                .find(|candidate| candidate.id == request_id)
                .ok_or_else(not_found)?;
            reopen_automation_answer(rt, &request, actor_label.trim())?;
            reopened = super::query::get_task_decision_requests(rt, &task_id)?
                .into_iter()
                .find(|candidate| candidate.id == request_id);
            Ok(())
        })?;
    let reopened = reopened.ok_or_else(|| {
        OrbitError::Execution(format!(
            "decision request `{request_id}` vanished after it was re-opened"
        ))
    })?;
    Ok(reopened)
}

/// The reversal step of `orbit decision reverse`: check `request` holds a
/// reversible automation answer (a precedent answer, or a model answer
/// recorded before decision assistance was removed [ORB-22808]),
/// restore the status it recorded and append the re-open event as
/// `actor_label`. The caller holds the task write lock.
pub(super) fn reopen_automation_answer(
    rt: &Run,
    request: &DecisionRequest,
    actor_label: &str,
) -> Result<(), OrbitError> {
    let request_id = request.id.as_str();
    let task_id = request.task_id.as_str();
    let refuse = |why: &str| {
        OrbitError::decision_refused(
            DecisionRefusalCode::AnswerNotApplicable,
            format!("decision request `{request_id}` {why}; nothing was changed"),
        )
    };
    let Some(resolution) = request
        .resolution
        .as_ref()
        .filter(|_| request.state == DecisionRequestState::Answered)
    else {
        return Err(refuse("is not an openable automation answer"));
    };
    // An election that closed short of a quorum keeps the incumbent by
    // derivation, with no stored answer to re-open: a `decision_reopened`
    // event would change nothing and the next read would answer it again.
    // The operator replaces the leader by naming one [ORB-33606].
    if resolution.consensus_resolution_source()
        == Some(ConsensusResolutionSource::ElectionIncumbentKept)
    {
        return Err(refuse(
            "kept the incumbent leader when its election closed without a winner, which is not \
             an answer to re-open",
        ));
    }
    let peer = resolution.answered_by == orbit_types::workflow::CONSENSUS_PEER_ACTOR
        && request
            .consensus_route()
            .is_some_and(|route| route.list != orbit_types::workflow::ConsensusList::NoApproval);
    if !peer {
        let (writer, previous, kind) = match resolution.answered_by.as_str() {
            PRECEDENT_ACTOR => {
                let Some(precedent) = resolution.precedent.as_ref() else {
                    return Err(refuse("has no precedent record to reverse"));
                };
                if !precedent.operator_approved {
                    return Err(refuse("was not approved by the operator"));
                }
                (PRECEDENT_ACTOR, precedent.previous_status, "Precedent")
            }
            MODEL_ANSWER_ACTOR => {
                let Some(model) = resolution.model.as_ref() else {
                    return Err(refuse("has no model record to reverse"));
                };
                (MODEL_ANSWER_ACTOR, model.previous_status, "Model answer")
            }
            _ => return Err(refuse("is not an openable automation answer")),
        };
        let Some(previous) = previous else {
            return Err(refuse("does not record the status to restore"));
        };
        let task = task::get_task(rt.stored(), task_id)?;
        if task.status != previous {
            let comment =
                format!("{kind} reversed by {actor_label}: request {request_id} is open again.");
            task::update_task_as_decision_automation(
                rt,
                task_id,
                TaskUpdateParams {
                    comment: Some(comment),
                    status: Some(previous),
                    ..Default::default()
                },
                writer,
            )?;
        }
    }

    let entry = TaskHistoryEntry::new(
        chrono::Utc::now(),
        actor_label.to_string(),
        DECISION_REOPENED_EVENT,
    )
    .with_note(Some(json!({"request_id": request_id}).to_string()))
    .with_operation_id(Some(request_id.to_string()));
    rt.stored().stores().task_records().update(
        task_id,
        TaskRecordUpdateParams {
            actor: actor_label.to_string(),
            append_history: vec![entry],
            ..Default::default()
        },
    )?;
    Ok(())
}

/// Set `auto` on one current rule. Only an operator label may call this.
/// `auto_set_by` becomes `operator` when auto is turned on, and is cleared
/// when auto is turned off. The edited file is the one-line curation edit
/// the operator commits.
pub fn set_decision_rule_auto(
    rt: &Base,
    rule_ref: &str,
    auto: bool,
    actor_label: &str,
) -> Result<(), OrbitError> {
    ensure_operator_precedent_actor(rt, actor_label, "set auto on a decision rule")?;
    let path = locate_rule_file(rt, rule_ref)?;
    let markdown = fs::read_to_string(&path).map_err(|error| {
        OrbitError::InvalidInput(format!("could not read {}: {error}", path.display()))
    })?;
    let Some((rewritten, _)) = set_rule_auto_in_markdown(&markdown, rule_ref, auto) else {
        return Err(OrbitError::InvalidInput(format!(
            "no current rule `{rule_ref}` to edit"
        )));
    };
    if rewritten == markdown {
        return Ok(());
    }
    atomic_write_text(&path, &rewritten).map_err(|error| {
        OrbitError::Execution(format!("could not write {}: {error}", path.display()))
    })?;
    Ok(())
}

fn ensure_operator_precedent_actor(
    _rt: &Base,
    actor_label: &str,
    action: &str,
) -> Result<(), OrbitError> {
    let actor = actor_label.trim();
    if actor.is_empty()
        || is_automation_actor(actor)
        || actor == PRECEDENT_ACTOR
        || actor == MODEL_ANSWER_ACTOR
    {
        return Err(OrbitError::PolicyDenied(format!(
            "only the operator can {action}; `{actor}` was refused and nothing was changed"
        )));
    }
    Ok(())
}

fn corpus_root(rt: &Base) -> PathBuf {
    rt.paths().repo_root.join(CORPUS_REL)
}

fn read_corpus_decision_documents(rt: &Base) -> Vec<CorpusDecisionDocument> {
    let dir = corpus_root(rt).join("decisions");
    let Ok(entries) = fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut documents = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.ends_with(".md") {
            continue;
        }
        let Ok(markdown) = fs::read_to_string(entry.path()) else {
            continue;
        };
        documents.push(CorpusDecisionDocument {
            path: format!("decisions/{name}"),
            markdown,
        });
    }
    documents.sort_by(|left, right| left.path.cmp(&right.path));
    documents
}

/// Decision documents at `revision`, in the same shape the working-tree
/// read returns. A corpus absent at that revision reads as empty.
fn read_corpus_decision_documents_at(rt: &Base, revision: &str) -> Vec<CorpusDecisionDocument> {
    let dir = format!("{CORPUS_REL}/decisions");
    let Ok(paths) = list_blob_paths_at(&rt.paths().repo_root, revision, &dir) else {
        return Vec::new();
    };
    let mut documents = Vec::new();
    for path in paths {
        let Some(name) = path.rsplit('/').next() else {
            continue;
        };
        if !name.ends_with(".md") {
            continue;
        }
        let Ok(bytes) = read_blob_at(&rt.paths().repo_root, revision, &path) else {
            continue;
        };
        let Ok(markdown) = String::from_utf8(bytes) else {
            continue;
        };
        documents.push(CorpusDecisionDocument {
            path: format!("decisions/{name}"),
            markdown,
        });
    }
    documents.sort_by(|left, right| left.path.cmp(&right.path));
    documents
}

fn corpus_digests_at_revision(
    rt: &Base,
    documents: &[CorpusDecisionDocument],
    revision: &str,
) -> Vec<CorpusDigest> {
    let mut digests = Vec::new();
    for document in documents {
        for rule in parse_decision_rules(&document.markdown) {
            for dependency in rule.depends_on {
                if digests.iter().any(|digest: &CorpusDigest| {
                    digest.kind == dependency.kind && digest.name == dependency.name
                }) {
                    continue;
                }
                digests.push(corpus_digest_at_revision(rt, revision, &dependency));
            }
        }
    }
    digests
}

fn locate_rule_file(rt: &Base, rule_ref: &str) -> Result<PathBuf, OrbitError> {
    let documents = read_corpus_decision_documents(rt);
    let (topic, rule_id) = rule_ref
        .split_once('/')
        .map_or((None, rule_ref), |(topic, rule)| (Some(topic), rule));
    if rule_id.contains('/') {
        return Err(OrbitError::InvalidInput(
            "a rule reference is `topic/rule` or a single rule id".into(),
        ));
    }
    let mut holders = documents.iter().filter(|document| {
        topic.is_none_or(|slug| {
            decision_document_slug(&document.path, &document.markdown) == Some(slug)
        }) && parse_decision_rules(&document.markdown)
            .iter()
            .any(|rule| rule.id == rule_id)
    });
    match (holders.next(), holders.next()) {
        (Some(document), None) => Ok(corpus_root(rt).join(&document.path)),
        (None, _) => Err(OrbitError::InvalidInput(format!(
            "no rule `{rule_ref}` in the decision corpus"
        ))),
        _ if topic.is_none() => Err(OrbitError::InvalidInput(format!(
            "rule id `{rule_ref}` is in more than one topic file; pass `topic/{rule_ref}`"
        ))),
        _ => Err(OrbitError::InvalidInput(format!(
            "rule `{rule_ref}` is in more than one decision document"
        ))),
    }
}

fn corpus_digest_at_revision(
    rt: &Base,
    revision: &str,
    dependency: &CorpusRuleDependency,
) -> CorpusDigest {
    let digest = match dependency.kind.as_str() {
        "path" => match read_blob_at(&rt.paths().repo_root, revision, &dependency.name) {
            Ok(bytes) => corpus_content_digest(&bytes),
            Err(_) => corpus_content_digest(b"missing"),
        },
        "config" => {
            let text = std::fs::read_to_string(rt.paths().orbit_dir.join("config.toml"))
                .unwrap_or_default();
            let value = toml::from_str::<toml::Value>(&text)
                .ok()
                .and_then(|document| dotted_toml(&document, &dependency.name));
            corpus_config_digest(&dependency.name, value.as_deref())
        }
        _ => corpus_content_digest(b"missing"),
    };
    CorpusDigest {
        kind: dependency.kind.clone(),
        name: dependency.name.clone(),
        digest,
    }
}

fn dotted_toml(document: &toml::Value, key: &str) -> Option<String> {
    let mut current = document;
    for part in key.split('.') {
        current = current.get(part)?;
    }
    Some(match current {
        toml::Value::String(value) => value.clone(),
        other => other.to_string(),
    })
}

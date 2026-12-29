//! Keeps `pr.awaiting_approval_label` on the pull requests that wait only for
//! a person, and takes it off when that ends.
//!
//! A small file in the workspace's state directory remembers which labels
//! Orbit asked for, so a pass without a change sends no request and a task
//! that left review still loses its label. The file is read here only.

use orbit_common::OrbitError;
use orbit_common::fs::io::atomic_write_text;
use orbit_types::task::TaskStatus;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::awaited_approval;
use crate::runtime::Run;

const LABELS_FILE: &str = "awaiting-approval-labels.json";

/// One label Orbit asked for, by task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AskedLabel {
    pull_request: u64,
    label: String,
    /// False until the forge confirmed it. An unconfirmed request may still
    /// have taken effect, so it is repeated while wanted and undone after.
    confirmed: bool,
}

type AskedLabels = BTreeMap<String, AskedLabel>;

/// Bring the labels in line with [`awaited_approval`] for every task in
/// review. Sends nothing while no label is configured. A failed read or label
/// call is logged and tried again on the next pass; it changes nothing about
/// the delivery.
pub fn refresh_awaiting_approval_labels(rt: &Run) -> Result<(), OrbitError> {
    let settings = rt.base().settings().pr_settings();
    let Some(label) = settings.awaiting_approval_label.clone() else {
        return Ok(());
    };
    if rt.base().role().is_replica() {
        return Ok(());
    }
    let path = rt.base().paths().state_dir.join(LABELS_FILE);
    let mut asked = read_asked(&path)?;
    let mut wanted = BTreeMap::new();
    let mut unread = BTreeSet::new();
    let in_review = rt.stored().stores().tasks().list_tasks_filtered(
        Some(TaskStatus::Review),
        None,
        None,
        None,
        None,
        None,
    )?;
    for task in in_review {
        match awaited_approval(rt, &task) {
            Ok(Some(awaited)) => {
                wanted.insert(task.id.clone(), awaited.pull_request);
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(
                    task_id = %task.id,
                    %error,
                    "could not tell whether a pull request waits only for approval; \
                     its label stays as it is"
                );
                unread.insert(task.id.clone());
            }
        }
    }

    let forge = rt.host().task_pr_forge();
    let repo_root = &rt.base().paths().repo_root;
    let ended: Vec<_> = asked
        .iter()
        .filter(|(id, had)| {
            !unread.contains(*id)
                && (wanted.get(*id) != Some(&had.pull_request) || had.label != label)
        })
        .map(|(id, had)| (id.clone(), had.clone()))
        .collect();
    for (id, had) in ended {
        // Another task may still want the same label on a shared pull request.
        let shared = had.label == label && wanted.values().any(|pull| *pull == had.pull_request);
        if !shared
            && let Err(error) =
                forge.remove_pull_request_label(repo_root, had.pull_request, &had.label)
        {
            warn_failed(&id, &had, &error);
            continue;
        }
        asked.remove(&id);
        write_asked(&path, &asked)?;
    }
    for (id, pull_request) in wanted {
        if asked.get(&id).is_some_and(|had| {
            had.confirmed || had.pull_request != pull_request || had.label != label
        }) {
            continue;
        }
        let mut wants = AskedLabel {
            pull_request,
            label: label.clone(),
            confirmed: false,
        };
        // Written first, so a request whose answer is lost is still undone.
        asked.insert(id.clone(), wants.clone());
        write_asked(&path, &asked)?;
        match forge.add_pull_request_label(repo_root, pull_request, &label) {
            Ok(()) => {
                wants.confirmed = true;
                asked.insert(id, wants);
                write_asked(&path, &asked)?;
            }
            Err(error) => warn_failed(&id, &wants, &error),
        }
    }
    Ok(())
}

fn warn_failed(task_id: &str, asked: &AskedLabel, error: &OrbitError) {
    tracing::warn!(
        %task_id,
        pull_request = asked.pull_request,
        label = %asked.label,
        %error,
        "could not change the awaiting-approval label; the delivery is unaffected"
    );
}

fn read_asked(path: &Path) -> Result<AskedLabels, OrbitError> {
    match std::fs::read_to_string(path) {
        Ok(body) => serde_json::from_str(&body)
            .map_err(|error| OrbitError::Store(format!("read {}: {error}", path.display()))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(AskedLabels::new()),
        Err(error) => Err(error.into()),
    }
}

fn write_asked(path: &Path, asked: &AskedLabels) -> Result<(), OrbitError> {
    let body = serde_json::to_string(asked)
        .map_err(|error| OrbitError::Store(format!("encode the asked labels: {error}")))?;
    Ok(atomic_write_text(path, &body)?)
}

use orbit_common::fs::physical::normalize_path;
use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::PathBuf;

use super::*;
use crate::contract::TaskBundleBinding;
use crate::driver::file::task_bundle::{bundle_io, read_bundle_lightweight_at};
use crate::repository::task_bundle::envelope_cache::persisted_metadata_stamp;

pub(super) struct DependencyObservation {
    path: PathBuf,
    stamp: String,
    depends_on_target: bool,
}

impl TaskV2Store {
    pub(super) fn observe_dependencies(
        &self,
        target: &str,
    ) -> Result<HashMap<String, DependencyObservation>, OrbitError> {
        let bindings = self.dependency_bindings(target)?;
        let read = |bindings: &[TaskBundleBinding]| {
            let mut observations = Vec::with_capacity(bindings.len());
            for binding in bindings {
                // Writers replace task.yaml atomically. Stamp it before reading
                // so a replacement during the read forces a fresh decision.
                let Some(stamp) = dependency_envelope_stamp(binding) else {
                    continue;
                };
                // A live writer can leave the envelope temporarily unreadable.
                // The locked pass verifies everything this pass could not read.
                let Ok(Some(depends_on_target)) = self.read_dependency_relation(binding, target)
                else {
                    continue;
                };
                observations.push((
                    binding.task_id.clone(),
                    DependencyObservation {
                        path: binding.canonical_path.clone(),
                        stamp,
                        depends_on_target,
                    },
                ));
            }
            Ok(observations)
        };
        let mut observations = HashMap::with_capacity(bindings.len());
        for chunk in parallel_chunks(&bindings, 512, 4, read, dependency_scan_failed) {
            observations.extend(chunk?);
        }
        Ok(observations)
    }

    /// Run under host admission, which prevents new writes across partitions.
    /// A canonical history can be newer than the first pass even when its
    /// dependency relation still matches.
    pub(super) fn read_verified_dependent_histories(
        &self,
        target: &str,
        observations: &HashMap<String, DependencyObservation>,
    ) -> Result<Vec<(String, Vec<TaskHistoryEntry>)>, OrbitError> {
        let pending_commits = self.pending_dependency_commits()?;
        let bindings = self.dependency_bindings(target)?;
        let recheck = |bindings: &[TaskBundleBinding]| {
            let mut histories = Vec::new();
            let mut absent = Vec::new();
            for binding in bindings {
                let observed = observations
                    .get(&binding.task_id)
                    .filter(|observation| observation.path == binding.canonical_path)
                    .filter(|observation| {
                        dependency_envelope_stamp(binding).as_ref() == Some(&observation.stamp)
                    });
                let depends = match observed {
                    Some(observation) => Some(observation.depends_on_target),
                    None => self.read_dependency_relation(binding, target)?,
                };
                match depends {
                    Some(true) => histories.push(read_dependent_history(
                        binding,
                        pending_commits.contains(&binding.task_id),
                    )?),
                    Some(false) => {}
                    None => absent.push(binding.clone()),
                }
            }
            Ok((histories, absent))
        };
        let mut histories = Vec::new();
        let mut absent = Vec::new();
        for chunk in parallel_chunks(&bindings, 512, 4, recheck, dependency_scan_failed) {
            let (chunk_histories, chunk_absent) = chunk?;
            histories.extend(chunk_histories);
            absent.extend(chunk_absent);
        }
        self.check_absent_dependency_folders(target, &absent)?;
        Ok(histories)
    }

    fn dependency_bindings(&self, target: &str) -> Result<Vec<TaskBundleBinding>, OrbitError> {
        let mut bindings = Vec::new();
        for partition in self
            .registry
            .partition_ids()
            .map_err(|_| reopen_registry_error())?
        {
            let dir = self.registry.workspace_partition_dir(&partition)?;
            let dir = normalize_path(&dir);
            for binding in self.registry.tasks_for_workspace(&partition).map_err(|_| {
                OrbitError::Store(format!(
                    "Could not read tasks registered to workspace {partition}."
                ))
            })? {
                if binding.task_id == target {
                    continue;
                }
                if !orbit_types::task::is_valid_orb_task_id(&binding.task_id)
                    || dir.join(&binding.task_id) != binding.canonical_path
                {
                    return Err(reopen_task_error(&binding, "registration"));
                }
                bindings.push(binding);
            }
        }
        bindings.sort_unstable_by(|left, right| left.task_id.cmp(&right.task_id));
        Ok(bindings)
    }

    fn read_dependency_relation(
        &self,
        binding: &TaskBundleBinding,
        target: &str,
    ) -> Result<Option<bool>, OrbitError> {
        let text = match bundle_io::read_bundle_file_string(&dependency_envelope_path(binding)) {
            Ok(text) => text,
            Err(error)
                if error.kind() == ErrorKind::NotFound
                    && binding
                        .canonical_path
                        .symlink_metadata()
                        .is_err_and(|error| error.kind() == ErrorKind::NotFound) =>
            {
                return Ok(None);
            }
            Err(_) => return Err(reopen_task_error(binding, "envelope")),
        };
        // The bundle writer serializes validated ASCII task IDs as literal
        // YAML scalars. Escaped scalars from other writers still need parsing.
        if !text.contains(target) && !text.contains('\\') {
            return Ok(Some(false));
        }
        let owner = TaskBundleStoreV2::new(self.registry.clone(), binding.partition_id.clone());
        let envelope = owner
            .read_envelope_if_settled(&binding.task_id)
            .ok()
            .flatten()
            .ok_or_else(|| reopen_task_error(binding, "envelope"))?;
        Ok(Some(envelope.relations.iter().any(|relation| {
            relation.relation_type == TaskRelationType::BlockedBy && relation.target == target
        })))
    }

    fn check_absent_dependency_folders(
        &self,
        target: &str,
        absent: &[TaskBundleBinding],
    ) -> Result<(), OrbitError> {
        if absent.is_empty() {
            return Ok(());
        }
        // Only an absent task folder needs the projection. For a readable
        // folder the canonical relation remains the authority.
        let indexed: HashSet<_> = self
            .registry
            .relation_sources_for_target(TaskRelationType::BlockedBy, target)
            .map_err(|_| {
                OrbitError::Store(format!(
                    "Could not check the dependency index for missing task folders of {target}."
                ))
            })?
            .into_iter()
            .collect();
        let mut skipped_by_workspace = BTreeMap::new();
        for binding in absent {
            if indexed.contains(&binding.task_id) {
                return Err(OrbitError::Store(format!(
                    "Reopen {target} refused: indexed dependent {} has no folder in workspace {}.",
                    binding.task_id, binding.partition_id
                )));
            }
            *skipped_by_workspace
                .entry(binding.partition_id.as_str())
                .or_insert(0) += 1;
        }
        for (workspace_id, missing_task_folders) in skipped_by_workspace {
            orbit_common::tracing::warn!(
                workspace_id,
                missing_task_folders,
                "Skipped registered tasks with missing folders during the reopen check"
            );
        }
        Ok(())
    }

    fn pending_dependency_commits(&self) -> Result<HashSet<String>, OrbitError> {
        let store = self.coordination.commit_boundary().store();
        let mut task_ids = HashSet::new();
        for partition in self
            .registry
            .partition_ids()
            .map_err(|_| reopen_registry_error())?
        {
            // A commit decided before we took the host lock can still be
            // applying its bundle. Inspect its journal without replaying it.
            let pending = store
                .unsettled_task_commit_journal(&partition)
                .map_err(|_| {
                    OrbitError::Store(format!(
                        "Could not verify task commits in workspace {partition}."
                    ))
                })?;
            task_ids.extend(pending.into_iter().map(|commit| commit.task_id));
        }
        Ok(task_ids)
    }
}

fn dependency_envelope_path(binding: &TaskBundleBinding) -> PathBuf {
    binding
        .canonical_path
        .join(orbit_types::task::TASK_ENVELOPE_FILE_NAME)
}

fn dependency_envelope_stamp(binding: &TaskBundleBinding) -> Option<String> {
    let metadata = dependency_envelope_path(binding).symlink_metadata().ok()?;
    if metadata.is_file() {
        persisted_metadata_stamp(&metadata)
    } else {
        None
    }
}

fn read_dependent_history(
    binding: &TaskBundleBinding,
    commit_pending: bool,
) -> Result<(String, Vec<TaskHistoryEntry>), OrbitError> {
    if commit_pending {
        return Err(OrbitError::Store(format!(
            "Could not verify task {} in workspace {} while its commit is pending.",
            binding.task_id, binding.partition_id
        )));
    }
    // The host admission section prevents new commits. Reading directly does
    // not create a lock or repair the owner's bundle.
    let bundle = read_bundle_lightweight_at(&binding.canonical_path)
        .map_err(|_| reopen_task_error(binding, "history"))?;
    Ok((
        binding.task_id.clone(),
        task_history_from_events(bundle.events),
    ))
}

fn dependency_scan_failed<T>(_: &[TaskBundleBinding]) -> Result<T, OrbitError> {
    Err(OrbitError::Store(
        "Could not finish reading task dependencies.".into(),
    ))
}

fn reopen_registry_error() -> OrbitError {
    OrbitError::Store("Could not read registered workspaces for the reopen check.".into())
}

fn reopen_task_error(binding: &TaskBundleBinding, evidence: &str) -> OrbitError {
    OrbitError::Store(format!(
        "Could not verify the {evidence} of task {} in workspace {}.",
        binding.task_id, binding.partition_id
    ))
}

pub(super) fn relations_from_create_params(
    params: &TaskCreateParams,
) -> Result<Vec<TaskRelation>, OrbitError> {
    // A `dependencies` entry is stored as a `BlockedBy` edge, exactly like a
    // `blocked_by` entry in `relations`. Name both inputs in the refusal so a
    // caller supplying the same prerequisite twice knows to keep only one.
    for dependency in &params.dependencies {
        if params.relations.iter().any(|relation| {
            relation.relation_type == TaskRelationType::BlockedBy && relation.target == *dependency
        }) {
            return Err(OrbitError::InvalidInput(format!(
                "duplicate task relation BlockedBy -> '{dependency}': 'dependencies' and a 'blocked_by' entry in 'relations' represent the same prerequisite edge; supply '{dependency}' once (remove it from one of the two fields)"
            )));
        }
    }
    let mut relations = Vec::new();
    if let Some(parent_id) = &params.parent_id {
        relations.push(TaskRelation {
            relation_type: TaskRelationType::ChildOf,
            target: parent_id.clone(),
            regression: None,
        });
    }
    for dependency in &params.dependencies {
        relations.push(TaskRelation {
            relation_type: TaskRelationType::BlockedBy,
            target: dependency.clone(),
            regression: None,
        });
    }
    if let Some(source_task_id) = &params.source_task_id {
        let regression_targets: Vec<&str> = params
            .relations
            .iter()
            .filter(|relation| relation.relation_type == TaskRelationType::RegressionFrom)
            .map(|relation| relation.target.as_str())
            .collect();
        if regression_targets.is_empty() {
            relations.push(TaskRelation {
                relation_type: TaskRelationType::RegressionFrom,
                target: source_task_id.clone(),
                regression: None,
            });
        } else if let Some(differing) = regression_targets
            .iter()
            .find(|target| **target != source_task_id.as_str())
        {
            return Err(OrbitError::InvalidInput(format!(
                "conflicting regression sources: `source_task_id` is '{source_task_id}' but `relations` carries a `regression_from` relation to '{differing}'; set `source_task_id` and the `regression_from` entry in `relations` to the same target, or send only one of them"
            )));
        }
        // Same target in both fields: the `relations` entry below is the
        // single link, so its regression classification is preserved.
    }
    relations.extend(params.relations.clone());
    Ok(relations)
}

pub(super) fn replace_relations(
    relations: &mut Vec<TaskRelation>,
    relation_type: TaskRelationType,
    replacements: impl IntoIterator<Item = TaskRelation>,
) {
    relations.retain(|relation| relation.relation_type != relation_type);
    relations.extend(replacements);
}

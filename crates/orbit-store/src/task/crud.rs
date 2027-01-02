use orbit_common::fs::physical::normalize_path;

use super::*;
use crate::contract::TaskListFilter;

impl TaskV2Store {
    pub(crate) fn automation_task_for_key_bare(
        &self,
        key: &str,
    ) -> Result<Option<Task>, OrbitError> {
        self.ensure_recovered()?;
        match self.registry.task_action_id(&self.workspace_id, key)? {
            Some(id) => self.get_task_bare(&id),
            None => Ok(None),
        }
    }

    pub fn create_task(&self, params: TaskCreateParams) -> Result<Task, OrbitError> {
        self.create_task_with_key(params, None)
            .map(|(task, _)| task)
    }

    pub(crate) fn create_task_with_key(
        &self,
        params: TaskCreateParams,
        key: Option<&str>,
    ) -> Result<(Task, bool), OrbitError> {
        self.in_boundary(|| self.create_task_locked(params, key, None))
    }

    pub fn lookup_desktop_creation(
        &self,
        key: &str,
        digest: &str,
    ) -> Result<Option<Task>, OrbitError> {
        self.in_boundary(
            || match self.registry.task_action(&self.workspace_id, key, digest)? {
                Some(id) => self.get_task_bare(&id),
                None => Ok(None),
            },
        )
    }

    pub fn lookup_committed_creation_id(
        &self,
        key: &str,
        digest: &str,
    ) -> Result<Option<String>, OrbitError> {
        self.in_boundary(
            || match self.registry.task_action(&self.workspace_id, key, digest)? {
                Some(id) => self.bundle_store.committed_creation_id(&id),
                None => Ok(None),
            },
        )
    }

    pub fn create_desktop_task(
        &self,
        params: TaskCreateParams,
        key: &str,
        digest: &str,
    ) -> Result<(Task, bool), OrbitError> {
        self.in_boundary(|| {
            // Only a registered publication can take the replay shortcut.
            // A complete bundle left before registration must go through
            // create_or_recover_action_bundle to commit that registration.
            if self.lookup_committed_creation_id(key, digest)?.is_some()
                && let Some(task) = self.lookup_desktop_creation(key, digest)?
            {
                return Ok((task, true));
            }
            self.create_task_locked(params, Some(key), Some(digest))
        })
    }

    pub(super) fn read_task_bundle(&self, id: &str) -> Result<Option<Task>, OrbitError> {
        match self.bundle_store.read_bundle(id) {
            Ok(bundle) => Ok(Some(super::task_from_bundle(bundle))),
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => Ok(None),
            Err(err) => Err(err),
        }
    }

    pub(super) fn registered_task_with(
        &self,
        id: &str,
        read_local: fn(&Self, &str) -> Result<Option<Task>, OrbitError>,
    ) -> Result<RegisteredTaskResolution, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        let Some(binding) = self.registry.find_task_binding(id)? else {
            let known = match orbit_types::task::task_id_prefix(id) {
                Some(prefix) => self.registry.task_prefix_is_known(prefix)?,
                None => false,
            };
            return Ok(if known {
                RegisteredTaskResolution::Missing
            } else {
                RegisteredTaskResolution::ForeignAuthority
            });
        };
        if binding.partition_id == self.workspace_id {
            return match read_local(self, id)? {
                Some(task) => Ok(RegisteredTaskResolution::Resolved(Box::new(task))),
                None => {
                    self.ensure_registered_bundle_absent(
                        &binding,
                        &self.bundle_store.bundle_path(id)?,
                    )?;
                    Ok(RegisteredTaskResolution::Missing)
                }
            };
        }
        Ok(match self.read_registered_owner_bundle(&binding)? {
            Some(bundle) => {
                RegisteredTaskResolution::Resolved(Box::new(super::task_from_bundle(bundle)))
            }
            None => RegisteredTaskResolution::Missing,
        })
    }

    fn create_task_locked(
        &self,
        params: TaskCreateParams,
        key: Option<&str>,
        digest: Option<&str>,
    ) -> Result<(Task, bool), OrbitError> {
        if params.title.trim().is_empty() {
            return Err(OrbitError::InvalidInput(
                "task title must not be empty".to_string(),
            ));
        }
        if params.actor.trim().is_empty() {
            return Err(OrbitError::InvalidInput(
                "task actor must not be empty".to_string(),
            ));
        }
        // The one choke point every creation path reaches — CLI, MCP,
        // dashboard, auto-task mint, import — so the reserved `os:` namespace
        // cannot be bypassed by any of them.
        let tags = normalize_task_tags(params.tags.clone());
        validate_os_tags(&tags)?;
        if let Some(hold) = &params.hold {
            hold.validate()?;
            super::update::require_hold_tag(&tags)?;
        }
        let requires_labels = orbit_types::task::normalize_host_labels(
            params.requires_labels.clone(),
            orbit_types::task::REQUIRES_LABELS_FIELD,
        )?;
        if !orbit_types::task::is_no_diff_expected(&tags) {
            self.coordination
                .guard_ordinary_footprint(params.status, &params.context_files)?;
        }
        let relations = relations_from_create_params(&params)?;
        self.registry
            .validate_new_task_relation_targets(&self.workspace_id, &relations)?;
        // Validated before an id is reserved; recorded once the id exists.
        orbit_types::task::ContextCreationState::Absent.next_grant(
            "",
            &params.context_files,
            &params.context_creation,
            Utc::now(),
        )?;

        let now = Utc::now();
        // Validate and stage initial artifact metadata before allocating an id
        // so a malformed path or payload never consumes an id or writes a bundle.
        let (artifact_manifest, initial_blobs) = super::artifacts::prepare_initial_artifacts(
            &params.initial_artifacts,
            &params.actor,
            params.write_provenance.as_ref(),
            now,
        )?;
        let id = if let Some(key) = key {
            let bytes =
                serde_json::to_vec(&params).map_err(|e| OrbitError::Store(e.to_string()))?;
            self.registry.reserve_task_action(
                &self.workspace_id,
                key,
                digest.unwrap_or(&sha256_hex(&bytes)),
            )?
        } else {
            self.registry.allocate_task_id(&self.workspace_id)?
        };
        self.registry
            .validate_task_relations(&self.workspace_id, &id, &relations)?;
        let comments = params
            .comments
            .iter()
            .enumerate()
            .map(|(index, comment)| orbit_types::task::TaskCommentRowV2 {
                actor: params
                    .write_provenance
                    .as_ref()
                    .and_then(|write| write.actor.clone()),
                schema_version: orbit_types::task::TASK_ARTIFACT_SCHEMA_VERSION,
                comment_id: format!("C-{number:04}", number = index + 1),
                at: comment.at,
                by: comment.by.clone(),
                body: comment.message.clone(),
                operation_id: None,
            })
            .collect();
        let mut events = vec![orbit_types::task::TaskEventRowV2 {
            actor: None,
            schema_version: orbit_types::task::TASK_ARTIFACT_SCHEMA_VERSION,
            event_id: "EV-0001".to_string(),
            at: now,
            by: params.actor.clone(),
            event_type: "created".to_string(),
            note: None,
            from_status: None,
            to_status: Some(params.status),
            operation_id: None,
            decision: params.creation_decision.clone(),
            surface: None,
            caller: None,
        }];
        if let Some(hold) = &params.hold {
            events.push(super::update::event_row(
                next_event_id(&events),
                now,
                &params.actor,
                orbit_types::task::HOLD_SET_EVENT,
                Some(hold.event_note()),
            ));
        }
        // The initial grant is part of the bundle the create publishes, so a
        // task never exists without the creation intent its writer declared.
        let mut context_creation_sealed_at = None;
        if let Some(mut grant) = orbit_types::task::ContextCreationState::Absent.next_grant(
            &id,
            &params.context_files,
            &params.context_creation,
            now,
        )? {
            let event_id = next_event_id(&events);
            if grant.generation.is_none() {
                grant.generation = Some(event_id.clone());
            }
            events.push(orbit_types::task::TaskEventRowV2 {
                actor: None,
                schema_version: orbit_types::task::TASK_ARTIFACT_SCHEMA_VERSION,
                event_id,
                at: now,
                by: params.actor.clone(),
                event_type: orbit_types::task::CONTEXT_CREATION_AUTHORIZED_EVENT.to_string(),
                note: Some(grant.to_note()),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: Some(orbit_types::task::TaskDecision::ContextCreationAuthorized(
                    grant,
                )),
                surface: None,
                caller: None,
            });
            context_creation_sealed_at = Some(now);
        }
        // A creation grant is a grant change like any later one: history
        // names who set it, the tool set and that no run or claim existed.
        let granted_tools = orbit_types::task::normalize_required_tools(params.granted_tools);
        if !granted_tools.is_empty() {
            let event_id = next_event_id(&events);
            events.push(orbit_types::task::TaskEventRowV2 {
                actor: None,
                schema_version: orbit_types::task::TASK_ARTIFACT_SCHEMA_VERSION,
                event_id,
                at: now,
                by: params.actor.clone(),
                event_type: orbit_types::task::GRANTED_TOOLS_CHANGED_EVENT.to_string(),
                note: Some(orbit_types::task::granted_tools_change_note(
                    &[],
                    &granted_tools,
                    "set at creation; no run or claim exists",
                )),
                from_status: None,
                to_status: None,
                operation_id: None,
                decision: None,
                surface: None,
                caller: None,
            });
        }
        for event in &mut events {
            event.stamp_human_provenance(params.write_provenance.as_ref());
        }
        let bundle = TaskBundleV2 {
            envelope: orbit_types::task::TaskEnvelopeV2 {
                job_run_machine: None,
                schema_version: orbit_types::task::TASK_ARTIFACT_SCHEMA_VERSION,
                id: id.clone(),
                title: params.title,
                status: params.status,
                task_type: params.task_type,
                priority: params.priority,
                complexity: params.complexity,
                pr_status: None,
                job_run_id: None,
                crew: params.crew,
                crew_source: params.crew_source,
                orchestrator: params.orchestrator,
                orchestrator_model: params.orchestrator_model,
                orchestrator_model_source: params.orchestrator_model_source,
                origin: params.origin,
                rule_fingerprint: params.rule_fingerprint,
                relations,
                tags,
                required_tools: orbit_types::task::normalize_required_tools(params.required_tools),
                granted_tools,
                requires_labels,
                not_before: params.not_before,
                context_files: params.context_files,
                external_refs: params.external_refs,
                created_by: params.created_by,
                created_by_model: params.created_by_model,
                planned_by: params.planned_by,
                implemented_by: params.implemented_by,
                created_at: now,
                updated_at: now,
                context_creation_sealed_at,
            },
            description: params.description,
            acceptance: render_acceptance(&params.acceptance_criteria),
            plan: params.plan,
            execution_summary: params.execution_summary,
            events,
            comments,
            artifact_manifest,
        };

        if key.is_some() {
            let (bundle, replayed) = self
                .bundle_store
                .create_or_recover_action_bundle(&bundle, &initial_blobs)?;
            self.publish_task_index(&bundle.envelope, "idempotent task creation")?;
            return Ok((super::task_from_bundle(bundle), replayed));
        }
        self.bundle_store.create_bundle(&bundle, &initial_blobs)?;
        self.publish_task_index(&bundle.envelope, "task creation")?;
        Ok((super::task_from_bundle(bundle), false))
    }

    /// Materialize tasks on the lightweight bundle path: no artifact hashing.
    pub(crate) fn list_tasks_bare(&self) -> Result<Vec<Task>, OrbitError> {
        self.ensure_recovered()?;
        self.tasks_for_index_filter(TaskIndexFilter::default())
    }

    pub(crate) fn list_tasks_filtered_bare(
        &self,
        status: Option<TaskStatus>,
        priority: Option<TaskPriority>,
        parent_id: Option<&str>,
        job_run_id: Option<&str>,
        external_ref: Option<&ExternalRef>,
        has_external_ref_system: Option<&str>,
    ) -> Result<Vec<Task>, OrbitError> {
        self.ensure_recovered()?;
        let mut tasks = self.tasks_for_index_filter(TaskIndexFilter {
            statuses: status.into_iter().collect(),
            priority,
            job_run_id: job_run_id.map(ToOwned::to_owned),
            ..Default::default()
        })?;
        tasks.retain(|task| {
            status.is_none_or(|value| task.status == value)
                && priority.is_none_or(|value| task.priority == value)
                && parent_id.is_none_or(|value| task.parent_id() == Some(value))
                && job_run_id.is_none_or(|value| task.job_run_id.as_deref() == Some(value))
                && external_ref.is_none_or(|value| {
                    task.external_refs.iter().any(|candidate| {
                        candidate.system == value.system && candidate.id == value.id
                    })
                })
                && has_external_ref_system.is_none_or(|value| {
                    task.external_refs
                        .iter()
                        .any(|candidate| candidate.system == value)
                })
        });
        Ok(tasks)
    }

    pub(crate) fn list_tasks_by_tags_bare(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        self.ensure_recovered()?;
        let required_tags = normalize_task_tags(tags.to_vec());
        if required_tags.is_empty() {
            return self.list_tasks_bare();
        }
        // The index answers the tag filter itself; a bundle scan returns
        // every task, so the predicate is re-applied either way.
        let mut tasks = self.tasks_for_index_filter(TaskIndexFilter {
            tags: required_tags.clone(),
            ..Default::default()
        })?;
        tasks.retain(|task| {
            required_tags
                .iter()
                .all(|required| task.tags.iter().any(|tag| tag == required))
        });
        Ok(tasks)
    }

    pub(crate) fn get_task_bare(&self, id: &str) -> Result<Option<Task>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.ensure_recovered()?;
        self.read_task_bundle(id)
    }

    /// Resolve `id` through the registry's ownership binding, so a dependency
    /// owned by another workspace on this machine reads from its owner instead
    /// of being reported missing because this partition has no bundle for it.
    ///
    /// Read-only and authority-preserving. The owner's bundle is read at the
    /// path the registry registered for it, no binding or index row is
    /// written, and the owner partition's commit boundary is deliberately not
    /// settled from here: recovering another workspace's interrupted commit
    /// would be a write to a workspace this caller does not own, so an
    /// unreadable owner bundle fails closed as an error instead.
    pub(crate) fn registered_task_bare(
        &self,
        id: &str,
    ) -> Result<RegisteredTaskResolution, OrbitError> {
        self.registered_task_with(id, Self::get_task_bare)
    }

    /// Read `id`'s status history through its registered owner, with the
    /// authority and fail-closed reads of [`Self::registered_task`]. `None`
    /// when no local workspace holds the task.
    pub(crate) fn registered_task_history_bare(
        &self,
        id: &str,
    ) -> Result<Option<Vec<TaskHistoryEntry>>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        let Some(binding) = self.registry.find_task_binding(id)? else {
            return Ok(None);
        };
        if binding.partition_id == self.workspace_id {
            return self.get_task_history(id);
        }
        Ok(self
            .read_registered_owner_bundle(&binding)?
            .map(|bundle| super::task_history_from_events(bundle.events)))
    }

    /// The partition the registry binds `id` to, when a workspace on this
    /// machine owns it.
    pub(crate) fn registered_task_workspace_bare(
        &self,
        id: &str,
    ) -> Result<Option<String>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        Ok(self
            .registry
            .find_task_binding(id)?
            .map(|binding| binding.partition_id))
    }

    /// Read the bundle another workspace partition registered for a task,
    /// without settling that partition's commit boundary. `None` when the
    /// bundle is gone.
    fn read_registered_owner_bundle(
        &self,
        binding: &crate::contract::TaskBundleBinding,
    ) -> Result<Option<TaskBundleV2>, OrbitError> {
        let id = binding.task_id.as_str();
        let owner = TaskBundleStoreV2::new(self.registry.clone(), binding.partition_id.clone());
        let canonical = owner.bundle_path(id)?;
        // The registry normalizes a path when it stores the binding, resolving
        // symlinks once the directory exists, while the owner derives its path
        // lexically from its root. Normalize both sides the same way so a
        // store under a symlinked ancestor (macOS `/tmp`, `/var`) is not
        // refused; a binding that names any other bundle still differs.
        if normalize_path(&canonical) != normalize_path(&binding.canonical_path) {
            return Err(OrbitError::Store(format!(
                "task '{id}' is bound to workspace '{}' at '{}', which is not its canonical bundle path '{}'; reindex that workspace before reading it as a dependency",
                binding.partition_id,
                binding.canonical_path.display(),
                canonical.display()
            )));
        }
        let checkout = self
            .registry
            .find_workspace_checkout(&binding.partition_id)?;
        let selector = checkout
            .as_ref()
            .map(|checkout| checkout.repo_root.to_string_lossy().into_owned())
            .unwrap_or_else(|| binding.partition_id.clone());
        match owner.read_bundle_for_owner(id, (&binding.partition_id, &selector)) {
            Ok(bundle) => Ok(Some(bundle)),
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => {
                self.ensure_registered_bundle_absent(binding, &canonical)?;
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    /// Classify a registered binding whose bundle read found no task.
    ///
    /// A bundle read reports an unopenable directory the same way it reports
    /// an absent one, and the binding says this machine did hold the task. A
    /// directory that is still there is therefore unreadable rather than
    /// gone — a distinction a caller has to act on differently, so it is an
    /// error naming the owner instead of a prerequisite declared missing.
    fn ensure_registered_bundle_absent(
        &self,
        binding: &crate::contract::TaskBundleBinding,
        bundle_dir: &Path,
    ) -> Result<(), OrbitError> {
        if bundle_dir.try_exists().unwrap_or(false) {
            return Err(OrbitError::Store(format!(
                "task '{}' is registered to workspace '{}' but its bundle at '{}' could not be read; check that workspace's permissions or reindex it",
                binding.task_id,
                binding.partition_id,
                bundle_dir.display()
            )));
        }
        Ok(())
    }

    pub(crate) fn search_tasks_bare(&self, query: &str) -> Result<Vec<Task>, OrbitError> {
        self.search_tasks_filtered_bare(query, &[])
    }

    pub(crate) fn search_tasks_filtered_bare(
        &self,
        query: &str,
        tags: &[String],
    ) -> Result<Vec<Task>, OrbitError> {
        let mut matches = Vec::new();
        self.search_tasks_visit_bare(query, tags, None, &|_| true, &mut |task| {
            matches.push(task);
            true
        })?;
        Ok(matches)
    }

    /// Stream the tasks matching `query` in listing order (newest first) to
    /// `visit` until it returns `false`.
    ///
    /// `statuses` and `tags` select candidates through the generated index,
    /// so a task in another status costs no envelope read at all. `admit`
    /// sees each candidate's envelope-only task before anything more of it is
    /// read, so tasks the caller would discard anyway (a path filter) cost no
    /// bundle read, and stopping early costs none for the tasks that were
    /// never reached. An admitted task is first pruned from its envelope
    /// and search documents (no event log, no consistency checks); only a task
    /// that can match is read whole on the lightweight listing path, which
    /// decides the match. Artifact payloads stay unopened and only the manifest
    /// paths participate in matching. A match is admitted again as hydrated, so
    /// an update that raced the envelope read is judged on the task actually
    /// returned.
    ///
    /// Integrity is judged for the bundles this reads whole: a damaged bundle
    /// the caller does not admit, that lies past the point where `visit`
    /// stopped, or whose search documents hold no match, no longer fails the
    /// search.
    pub(crate) fn search_tasks_visit_bare(
        &self,
        query: &str,
        tags: &[String],
        statuses: Option<&[TaskStatus]>,
        admit: &dyn Fn(&Task) -> bool,
        visit: &mut dyn FnMut(Task) -> bool,
    ) -> Result<(), OrbitError> {
        self.ensure_recovered()?;
        // Candidate materialization is lightweight; artifact content search
        // below may still open matching text blobs on demand.
        let lowered = query.to_lowercase();
        let candidates = self.task_candidates_bare(
            &TaskListFilter {
                statuses: statuses.map(<[TaskStatus]>::to_vec),
                tags: tags.to_vec(),
                ..Default::default()
            },
            usize::MAX,
        )?;
        for envelope in candidates.items {
            if !admit(&Self::metadata_task(&envelope)) {
                continue;
            }
            if !self.may_match(&envelope, &lowered) {
                continue;
            }
            let Some(bundle) = self.bundle_store.read_bundle_if_settled(&envelope.id)? else {
                continue;
            };
            let Some(task) = self.matching_task(bundle, &lowered)? else {
                continue;
            };
            if admit(&task) && !visit(task) {
                break;
            }
        }
        Ok(())
    }

    pub fn delete_task(&self, id: &str) -> Result<bool, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.in_boundary(|| {
            self.coordination.refuse_unscoped_claim_write(id)?;
            self.bundle_store.delete_bundle(id)
        })
    }
}

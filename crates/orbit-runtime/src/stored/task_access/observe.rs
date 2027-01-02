use super::*;

impl RunTaskScope {
    /// Drop the tasks another machine's run of the same id bound.
    pub fn narrow(&self, tasks: &mut Vec<Task>) {
        let Self::ExecutedOn(executed_on) = self else {
            return;
        };
        tasks.retain(|task| match &task.job_run_machine {
            Some(bound) => executed_on
                .as_ref()
                .is_some_and(|local| local.machine_id == bound.machine_id),
            // Only a claim binds a task for another machine, and a claim always
            // records that machine. An unrecorded location is a local binding
            // made by a run without a machine identity or before locations
            // were recorded.
            None => true,
        });
    }
}

impl<'a> TaskAccess<'a> {
    /// [`Self::metadata_for_ids`] from the settled snapshot, for display
    /// labels. Local: one keyed envelope read per id with no commit-boundary
    /// section or recovery; an id whose bundle is in flight is absent. Owner:
    /// bounded `task_metadata` ID selections, which the owner answers the same
    /// way.
    pub fn observe_metadata_for_ids(
        &self,
        ids: &BTreeSet<String>,
    ) -> Result<Vec<Task>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => metadata::collect_owner_metadata(&owner, Some(ids)),
            Some(Chosen::Local(stores)) => Ok(stores
                .tasks()
                .observe_task_envelopes_for_ids(ids)?
                .into_iter()
                .map(metadata_task)
                .collect()),
        }
    }

    /// The settled status of one named task, for display; `None` when it is
    /// absent or its bundle is in flight. Local, on a replica too: one keyed
    /// envelope read outside the commit boundary, with no recovery. Owner: as
    /// [`Self::observe_metadata_for_ids`].
    pub fn observe_status(&self, id: &str) -> Result<Option<TaskStatus>, OrbitError> {
        let ids = BTreeSet::from([id.to_string()]);
        Ok(match self.chosen() {
            Chosen::Owner(owner) => metadata::collect_owner_metadata(&owner, Some(&ids))?
                .first()
                .map(|task| task.status),
            Chosen::Local(stores) => stores
                .tasks()
                .observe_task_envelopes_for_ids(&ids)?
                .first()
                .map(|envelope| envelope.status),
        })
    }

    /// [`Self::status_index`] for display. Local: the registry's projection
    /// read outside the commit boundary. Owner: the `status_index`
    /// projection.
    pub fn observe_status_index(&self) -> Result<BTreeMap<String, TaskStatus>, OrbitError> {
        match self.visible_read() {
            None => Ok(BTreeMap::new()),
            Some(Chosen::Owner(owner)) => owner.projection("", "status_index"),
            Some(Chosen::Local(stores)) => stores.tasks().observe_task_status_index(),
        }
    }

    /// [`Self::metadata_covering`] for a diagnostic. Local: an interrupted
    /// commit is settled first, as a coordinated read would, then the
    /// observational candidate selection runs outside the commit boundary, so
    /// the boundary is held for the settle check alone rather than for the
    /// index freshness scan. Owner: as [`Self::metadata_covering`]. Never an
    /// admission decision.
    pub fn observe_metadata_covering(
        &self,
        filter: &TaskListFilter,
    ) -> Result<Vec<Task>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => metadata::collect_owner_metadata(&owner, None),
            Some(Chosen::Local(stores)) => Ok(stores
                .tasks()
                .diagnostic_task_candidates(filter, usize::MAX)?
                .items
                .into_iter()
                .map(metadata_task)
                .collect()),
        }
    }

    /// Every blocked task with its history, comments and artifact manifest,
    /// for a diagnostic. Local: an interrupted commit is settled first, then
    /// one observational page is read outside the commit boundary, in place
    /// of a coordinated freshness scan and one coordinated read per task and
    /// per sidecar. Owner: the `filtered`, `history`, `comments` and
    /// `manifest` projections, as before. Never a decision to recover or
    /// requeue.
    pub fn observe_blocked_rows(&self) -> Result<Vec<TaskRow>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(_)) => self
                .list_filtered(Some(TaskStatus::Blocked), None, None, None, None, None)?
                .into_iter()
                .map(|task| {
                    Ok(TaskRow {
                        history: self.history(&task.id)?,
                        comments: self.comments(&task.id)?,
                        artifacts: self.artifact_manifest(&task.id)?,
                        task,
                    })
                })
                .collect(),
            Some(Chosen::Local(stores)) => {
                let filter = TaskListFilter {
                    statuses: Some(vec![TaskStatus::Blocked]),
                    ..TaskListFilter::default()
                };
                let page = stores
                    .tasks()
                    .diagnostic_task_rows(&filter, TaskListHydration::Full)?;
                Ok(page
                    .items
                    .into_iter()
                    .filter(|row| row.task.status == TaskStatus::Blocked)
                    .collect())
            }
        }
    }

    /// Observe the history of each listed task in request order without
    /// entering the commit boundary or recovering an interrupted commit.
    ///
    /// Local: reads settled event logs and returns
    /// [`ObservedTaskHistories::Pending`] when the partition or any listed
    /// bundle awaits recovery. Owner: reads each task's `history` projection
    /// through the owner.
    pub fn observe_histories(&self, ids: &[String]) -> Result<ObservedTaskHistories, OrbitError> {
        match self.visible_read() {
            None => Ok(ObservedTaskHistories::Settled(vec![None; ids.len()])),
            Some(Chosen::Owner(_)) => {
                let mut rows = Vec::with_capacity(ids.len());
                for id in ids {
                    match self.history(id) {
                        Ok(history) => rows.push(Some(history)),
                        Err(OrbitError::NotFound {
                            kind: NotFoundKind::Task,
                            ..
                        }) => rows.push(None),
                        Err(error) => return Err(error),
                    }
                }
                Ok(ObservedTaskHistories::Settled(rows))
            }
            Some(Chosen::Local(stores)) => stores.task_history().observe_task_histories(ids),
        }
    }

    /// Local: the store's `list_tasks`. Owner: the `tasks` projection.
    pub fn list(&self) -> Result<Vec<Task>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => owner.projection("", "tasks"),
            Some(Chosen::Local(stores)) => stores.tasks().list_tasks(),
        }
    }

    /// Every task without its body documents. Local: the index. Owner:
    /// complete bounded `task_metadata` pages; any failed page fails the read.
    pub fn metadata(&self) -> Result<Vec<Task>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => metadata::collect_owner_metadata(&owner, None),
            Some(Chosen::Local(stores)) => list_task_metadata_in(stores.tasks()),
        }
    }

    /// [`Self::metadata`] narrowed to the tasks carrying at least one of
    /// `tags`. Local: the index selects them. Owner: every `task_metadata`
    /// page, filtered here.
    pub fn metadata_with_any_tag(&self, tags: &BTreeSet<String>) -> Result<Vec<Task>, OrbitError> {
        let any_tags: Vec<String> = tags.iter().cloned().collect();
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => {
                let mut tasks = metadata::collect_owner_metadata(&owner, None)?;
                let normalized = orbit_types::task::normalize_task_tags(any_tags);
                tasks.retain(|task| {
                    task.tags
                        .iter()
                        .any(|tag| normalized.contains(&tag.trim().to_lowercase()))
                });
                Ok(tasks)
            }
            Some(Chosen::Local(stores)) => list_task_metadata_matching(
                stores.tasks(),
                &TaskListFilter {
                    any_tags,
                    ..TaskListFilter::default()
                },
            ),
        }
    }

    /// Metadata covering what `filter` selects, for a caller that applies its
    /// own predicate to the answer. Local: exactly the filter's selection,
    /// from the index. Owner: every task, since the owner answers whole
    /// `task_metadata` scans only.
    pub fn metadata_covering(&self, filter: &TaskListFilter) -> Result<Vec<Task>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => metadata::collect_owner_metadata(&owner, None),
            Some(Chosen::Local(stores)) => list_task_metadata_matching(stores.tasks(), filter),
        }
    }

    /// [`Self::metadata`] for the listed `ids` only. Local: one keyed envelope
    /// read per id. Owner: bounded `task_metadata` ID selections, answered from
    /// its settled snapshot, so an in-flight task is absent there.
    pub fn metadata_for_ids(&self, ids: &BTreeSet<String>) -> Result<Vec<Task>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => metadata::collect_owner_metadata(&owner, Some(ids)),
            Some(Chosen::Local(stores)) => Ok(stores
                .tasks()
                .task_envelopes_for_ids(ids)?
                .into_iter()
                .map(metadata_task)
                .collect()),
        }
    }

    /// Creation time and status of the tasks in `statuses` or updated at or
    /// after `updated_since`. Local: the store's validated index. Owner:
    /// [`Self::metadata`], filtered here.
    pub fn lifecycle_stamps_matching(
        &self,
        statuses: &[TaskStatus],
        updated_since: DateTime<Utc>,
    ) -> Result<Vec<TaskLifecycleStamp>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(_)) => Ok(self
                .metadata()?
                .into_iter()
                .filter(|task| statuses.contains(&task.status) || task.updated_at >= updated_since)
                .map(|task| TaskLifecycleStamp {
                    id: task.id,
                    status: task.status,
                    created_at: task.created_at,
                })
                .collect()),
            Some(Chosen::Local(stores)) => stores
                .tasks()
                .task_lifecycle_stamps_matching(statuses, updated_since),
        }
    }

    /// Local: the store's `task_status_index`. Owner: the `status_index`
    /// projection.
    pub fn status_index(&self) -> Result<BTreeMap<String, TaskStatus>, OrbitError> {
        match self.visible_read() {
            None => Ok(BTreeMap::new()),
            Some(Chosen::Owner(owner)) => owner.projection("", "status_index"),
            Some(Chosen::Local(stores)) => stores.tasks().task_status_index(),
        }
    }

    /// Local: the store's `task_completion_by_complexity`. Owner: the
    /// `completion_by_complexity` projection.
    pub fn completion_by_complexity(&self) -> Result<Vec<TaskCompletionByComplexity>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => {
                let rows: Vec<(String, i64, BTreeMap<String, i64>)> =
                    owner.projection("", "completion_by_complexity")?;
                Ok(rows
                    .into_iter()
                    .map(
                        |(complexity, total, by_status)| TaskCompletionByComplexity {
                            complexity,
                            total,
                            by_status,
                        },
                    )
                    .collect())
            }
            Some(Chosen::Local(stores)) => stores.tasks().task_completion_by_complexity(),
        }
    }

    /// Local: the store's `task_complexity_by_id`. Owner: the
    /// `complexity_by_id` projection.
    pub fn complexity_by_id(&self) -> Result<BTreeMap<String, String>, OrbitError> {
        match self.visible_read() {
            None => Ok(BTreeMap::new()),
            Some(Chosen::Owner(owner)) => owner.projection("", "complexity_by_id"),
            Some(Chosen::Local(stores)) => stores.tasks().task_complexity_by_id(),
        }
    }

    /// Local: the store's `task_terminal_transitions`. Owner: the
    /// `terminal_transitions` projection.
    pub fn terminal_transitions(
        &self,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<TaskTerminalTransition>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => {
                owner.request(json!({"_worker_read": "terminal_transitions", "since": since}))
            }
            Some(Chosen::Local(stores)) => stores.tasks().task_terminal_transitions(since),
        }
    }

    /// Local: the store's `task_defect_filings`. Owner: the `defect_filings`
    /// projection.
    pub fn defect_filings(
        &self,
        since: Option<DateTime<Utc>>,
    ) -> Result<Vec<TaskDefectFiling>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => {
                owner.request(json!({"_worker_read": "defect_filings", "since": since}))
            }
            Some(Chosen::Local(stores)) => stores.tasks().task_defect_filings(since),
        }
    }

    /// Local: the store's `list_tasks_by_tags`. Owner: the `tags` projection.
    pub fn list_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => {
                owner.request(json!({"_worker_read": "tags", "tags": tags}))
            }
            Some(Chosen::Local(stores)) => stores.tasks().list_tasks_by_tags(tags),
        }
    }

    /// Local: the store's `list_tasks_filtered`. Owner: the `filtered`
    /// projection.
    pub fn list_filtered(
        &self,
        status: Option<TaskStatus>,
        priority: Option<TaskPriority>,
        parent_id: Option<&str>,
        job_run_id: Option<&str>,
        external_ref: Option<&ExternalRef>,
        has_external_ref_system: Option<&str>,
    ) -> Result<Vec<Task>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => owner.request(json!({
                "_worker_read": "filtered", "status": status, "priority": priority,
                "parent_id": parent_id, "job_run_id": job_run_id,
                "external_ref": external_ref, "has_external_ref_system": has_external_ref_system
            })),
            Some(Chosen::Local(stores)) => stores.tasks().list_tasks_filtered(
                status,
                priority,
                parent_id,
                job_run_id,
                external_ref,
                has_external_ref_system,
            ),
        }
    }

    /// The admission candidates the local store ranks for `filter`, or none
    /// where this checkout exposes no coordination listing.
    pub fn candidates(
        &self,
        filter: &TaskListFilter,
        limit: usize,
    ) -> Result<TaskCandidates, OrbitError> {
        if !self.reads_visible() {
            return Ok(TaskCandidates::default());
        }
        self.stored.stores.tasks().task_candidates(filter, limit)
    }

    /// [`Self::candidates`] for a pass that repeats: when `filter` names
    /// non-terminal statuses only, the read costs nothing per finished task.
    pub fn open_candidates(
        &self,
        filter: &TaskListFilter,
        limit: usize,
    ) -> Result<TaskCandidates, OrbitError> {
        if !self.reads_visible() {
            return Ok(TaskCandidates::default());
        }
        self.stored
            .stores
            .tasks()
            .open_task_candidates(filter, limit)
    }

    /// [`Self::metadata_covering`] at the terms of [`Self::open_candidates`].
    pub fn open_metadata_covering(&self, filter: &TaskListFilter) -> Result<Vec<Task>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => metadata::collect_owner_metadata(&owner, None),
            Some(Chosen::Local(stores)) => Ok(stores
                .tasks()
                .open_task_candidates(filter, usize::MAX)?
                .items
                .into_iter()
                .map(metadata_task)
                .collect()),
        }
    }

    /// Every blocked task with its history, comments and artifact manifest,
    /// for a pass that acts on what it reads. Local: one coordinated read, at
    /// no cost per finished task. Owner: as [`Self::observe_blocked_rows`].
    pub fn blocked_rows(&self) -> Result<Vec<TaskRow>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(_)) => self.observe_blocked_rows(),
            Some(Chosen::Local(stores)) => stores.tasks().open_task_rows(&TaskListFilter {
                statuses: Some(vec![TaskStatus::Blocked]),
                ..TaskListFilter::default()
            }),
        }
    }

    /// Which machine's bindings the task list of run `run_id` keeps. Local:
    /// the machine the run's own stored record names. Owner: nothing is read,
    /// since the owner scopes the `filtered` projection to the worker's
    /// trusted execution machine.
    pub fn run_task_scope(&self, run_id: &str) -> Result<RunTaskScope, OrbitError> {
        match self.chosen() {
            Chosen::Owner(_) => Ok(RunTaskScope::ScopedByOwner),
            Chosen::Local(stores) => Ok(RunTaskScope::ExecutedOn(
                stores
                    .jobs()
                    .get_job_run(run_id)?
                    .and_then(|run| run.executed_on),
            )),
        }
    }

    /// Local: the store's `search_tasks`. Owner: the `search` projection with
    /// no tags.
    pub fn search(&self, query: &str) -> Result<Vec<Task>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(_)) => self.search_filtered(query, &[]),
            Some(Chosen::Local(stores)) => stores.tasks().search_tasks(query),
        }
    }

    /// Local: the store's `search_tasks_filtered`. Owner: the `search`
    /// projection.
    pub fn search_filtered(&self, query: &str, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        match self.visible_read() {
            None => Ok(Vec::new()),
            Some(Chosen::Owner(owner)) => {
                owner.request(json!({"_worker_read": "search", "query": query, "tags": tags}))
            }
            Some(Chosen::Local(stores)) => stores.tasks().search_tasks_filtered(query, tags),
        }
    }
}

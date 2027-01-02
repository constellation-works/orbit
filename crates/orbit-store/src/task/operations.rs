use orbit_common::OrbitError;
use orbit_types::task::{ExternalRef, Task, TaskHistoryEntry, TaskPriority, TaskStatus};
use std::collections::{BTreeMap, BTreeSet};

use super::TaskV2Store;
use crate::contract::{RegisteredTaskResolution, TaskCreateParams};

/// The task operations callers reach on the concrete store: each enters the
/// commit boundary or the claim section it needs, then delegates.
impl TaskV2Store {
    /// Revalidate the prerequisite's canonical dependents before taking back
    /// its close. The expensive scan precedes the host admission section;
    /// the final read and task write share that section.
    pub fn with_registered_dependent_write_lock<T>(
        &self,
        id: &str,
        op: impl FnOnce(Vec<(String, Vec<TaskHistoryEntry>)>) -> Result<T, OrbitError>,
    ) -> Result<T, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        let observations = self.observe_dependencies(id)?;
        self.coordination.commit_boundary().with_host_admission(|| {
            let histories = self.read_verified_dependent_histories(id, &observations)?;
            self.with_task_lock(id, || op(histories))
        })
    }

    /// Run an optional coordination write under the task lock, skipping a
    /// task protected by an execution claim. Claim admission cannot race
    /// the check because both participate in the task commit boundary.
    pub fn with_unclaimed_task_write_lock(
        &self,
        id: &str,
        op: &mut dyn FnMut() -> Result<(), OrbitError>,
    ) -> Result<(), OrbitError> {
        self.with_task_comment_lock(id, |claimed| if claimed { Ok(()) } else { op() })
    }

    /// Accepted handoff for a claim, if one was accepted.
    pub fn find_accepted_handoff(
        &self,
        claim_id: &str,
    ) -> Result<Option<orbit_types::workflow::handoff::AcceptedHandoff>, OrbitError> {
        self.coordination.find_accepted_handoff(claim_id)
    }

    /// Observe a claim's accepted handoff without entering or waiting on the
    /// commit boundary.
    pub fn observe_accepted_handoff(
        &self,
        claim_id: &str,
    ) -> Result<Option<orbit_types::workflow::handoff::AcceptedHandoff>, OrbitError> {
        self.coordination.observe_accepted_handoff(claim_id)
    }

    /// Observe one handoff's landing attempt without entering or waiting on
    /// the commit boundary.
    pub fn observe_landing_attempt(
        &self,
        handoff_id: &str,
    ) -> Result<Option<orbit_types::workflow::handoff::LandingAttempt>, OrbitError> {
        self.coordination.observe_landing_attempt(handoff_id)
    }

    /// Observe one handoff's landing start request without entering or
    /// waiting on the commit boundary.
    pub fn observe_landing_start_request(
        &self,
        handoff_id: &str,
    ) -> Result<Option<orbit_types::workflow::handoff::LandingStartRequest>, OrbitError> {
        self.coordination.observe_landing_start_request(handoff_id)
    }

    /// Landing start requests for this owner.
    pub fn landing_start_requests(
        &self,
    ) -> Result<Vec<orbit_types::workflow::handoff::LandingStartRequest>, OrbitError> {
        self.coordination.landing_start_requests()
    }

    /// Every handoff this owner accepted.
    pub fn accepted_handoffs(
        &self,
    ) -> Result<Vec<orbit_types::workflow::handoff::AcceptedHandoff>, OrbitError> {
        self.coordination.accepted_handoffs()
    }

    /// Owner landing attempts, one per handoff.
    pub fn landing_attempts(
        &self,
    ) -> Result<Vec<orbit_types::workflow::handoff::LandingAttempt>, OrbitError> {
        self.coordination.landing_attempts()
    }

    /// Owner landing attempt for one handoff.
    pub fn landing_attempt(
        &self,
        handoff_id: &str,
    ) -> Result<Option<orbit_types::workflow::handoff::LandingAttempt>, OrbitError> {
        self.coordination.landing_attempt(handoff_id)
    }

    /// Durable operator retry receipt for one handoff.
    pub fn landing_retry_receipt(
        &self,
        handoff_id: &str,
        request_key: &str,
    ) -> Result<Option<orbit_types::workflow::handoff::LandingRetryReceipt>, OrbitError> {
        self.coordination
            .landing_retry_receipt(handoff_id, request_key)
    }

    /// Current or archived attempt for one handoff.
    pub fn landing_attempt_record(
        &self,
        handoff_id: &str,
        attempt: u32,
    ) -> Result<Option<orbit_types::workflow::handoff::LandingAttempt>, OrbitError> {
        self.coordination
            .landing_attempt_record(handoff_id, attempt)
    }

    /// Candidate the task's latest claim settlement kept, if any.
    pub fn kept_claim_candidate(
        &self,
        task_id: &str,
        machine_id: &str,
    ) -> Result<Option<crate::contract::KeptClaimCandidate>, OrbitError> {
        self.coordination.kept_claim_candidate(task_id, machine_id)
    }

    /// Observational counterpart of [`Self::kept_claim_candidate`] using the
    /// already-loaded task and history without entering bundle reads.
    pub fn observe_kept_claim_candidate(
        &self,
        task: &orbit_types::task::Task,
        history: &[orbit_types::task::TaskHistoryEntry],
        machine_id: &str,
    ) -> Result<Option<crate::contract::KeptClaimCandidate>, OrbitError> {
        self.coordination
            .observe_kept_claim_candidate(task, history, machine_id)
    }

    /// Apply a claim mutation and report whether it committed or replayed.
    pub fn mutate_execution_claim_outcome(
        &self,
        context: Option<&crate::contract::ClaimInvocation>,
        mutation_id: &str,
        mutation: &crate::contract::ClaimMutation,
    ) -> Result<crate::contract::ClaimMutationOutcome, OrbitError> {
        self.coordination
            .mutate_execution_claim_outcome(context, mutation_id, mutation)
    }

    /// Apply a claim mutation with a guard inside its admission section.
    pub fn mutate_execution_claim_guarded(
        &self,
        context: Option<&crate::contract::ClaimInvocation>,
        mutation_id: &str,
        mutation: &crate::contract::ClaimMutation,
        guard: impl Fn() -> Result<(), OrbitError>,
    ) -> Result<crate::contract::ClaimMutationOutcome, OrbitError> {
        self.coordination
            .mutate_execution_claim_guarded(context, mutation_id, mutation, guard)
    }

    /// Mid-run steering records for a claimed leaf.
    pub fn worker_claim_steering(
        &self,
        context: &crate::contract::ClaimInvocation,
    ) -> Result<crate::contract::ClaimSteeringReading, OrbitError> {
        self.coordination.worker_claim_steering(context)
    }

    /// Steering watermark the task's most recent claim recorded.
    pub fn task_claim_steering(
        &self,
        task_id: &str,
    ) -> Result<Option<orbit_types::workflow::SteeringWatermark>, OrbitError> {
        self.coordination.task_claim_steering(task_id)
    }

    /// Upsert one executor's census row.
    pub fn record_executor_census(
        &self,
        entry: &crate::contract::ExecutorCensusEntry,
    ) -> Result<(), OrbitError> {
        self.coordination.record_executor_census(entry)
    }

    /// Census rows live at the given time.
    pub fn live_executor_census(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<crate::contract::ExecutorCensusEntry>, OrbitError> {
        self.coordination.live_executor_census(now)
    }

    /// Every recorded census row, live or not.
    pub fn recorded_executor_census(
        &self,
    ) -> Result<Vec<crate::contract::ExecutorCensusEntry>, OrbitError> {
        self.coordination.recorded_executor_census()
    }

    /// Inspect execution claims.
    pub fn inspect_execution_claims(
        &self,
    ) -> Result<Vec<crate::contract::ClaimInspection>, OrbitError> {
        self.coordination.inspect_execution_claims()
    }

    /// Inspect claims whose phase protects a footprint.
    pub fn inspect_live_execution_claims(
        &self,
    ) -> Result<Vec<crate::contract::ClaimInspection>, OrbitError> {
        self.coordination.inspect_live_execution_claims()
    }

    /// Inspect one task's claims.
    pub fn inspect_task_execution_claims(
        &self,
        task_id: &str,
    ) -> Result<Vec<crate::contract::ClaimInspection>, OrbitError> {
        self.coordination.inspect_task_execution_claims(task_id)
    }

    /// Observe one task's claims without entering or waiting on the commit
    /// boundary.
    pub fn observe_task_execution_claims(
        &self,
        task_id: &str,
    ) -> Result<Vec<crate::contract::ClaimInspection>, OrbitError> {
        self.coordination.observe_task_execution_claims(task_id)
    }

    /// Logical storage diagnostic for admission and mutation receipts.
    pub fn inspect_admission_receipt_storage(
        &self,
    ) -> Result<crate::contract::AdmissionReceiptStorage, OrbitError> {
        self.coordination.inspect_admission_receipt_storage()
    }

    /// Settle an interrupted commit, then read footprint-protecting claims.
    pub fn resolve_live_execution_claims(
        &self,
    ) -> Result<Vec<crate::contract::ClaimInspection>, OrbitError> {
        self.coordination.resolve_live_execution_claims()
    }

    /// Settle an interrupted commit, then read one task's claims.
    pub fn resolve_task_execution_claims(
        &self,
        task_id: &str,
    ) -> Result<Vec<crate::contract::ClaimInspection>, OrbitError> {
        self.coordination.resolve_task_execution_claims(task_id)
    }

    /// One claim and its lifecycle state, whatever its phase.
    pub fn execution_claim_state(
        &self,
        claim_id: &str,
    ) -> Result<Option<crate::contract::ClaimInspection>, OrbitError> {
        self.coordination.execution_claim_state(claim_id)
    }

    /// Record operator-observed leaf-run evidence for a settled claim.
    pub fn record_hydrated_leaf_evidence(
        &self,
        claim_id: &str,
        report: crate::contract::LeafRunReport,
    ) -> Result<crate::contract::LeafEvidenceWrite, OrbitError> {
        self.coordination
            .record_hydrated_leaf_evidence(claim_id, report)
    }

    /// Record a follower's late report of a settled claim's leaf effort,
    /// model, crew and completed invocations.
    pub fn record_late_leaf_report(
        &self,
        claim_id: &str,
        machine_id: &str,
        run_id: &str,
        report: crate::contract::LateLeafReport,
    ) -> Result<crate::contract::LateLeafReportWrite, OrbitError> {
        self.coordination
            .record_late_leaf_report(claim_id, machine_id, run_id, report)
    }

    /// Keep the executing machine's newest report of a live claimed leaf.
    pub fn record_leaf_observation(
        &self,
        claim_id: &str,
        observation: &crate::contract::LeafObservation,
    ) -> Result<(), OrbitError> {
        self.coordination
            .record_leaf_observation(claim_id, observation)
    }

    /// Retain one task-branch CI receipt, or queue it for a protecting claim.
    pub fn record_deferred_branch_observation(
        &self,
        observation: &crate::contract::DeferredBranchObservation,
    ) -> Result<crate::contract::BranchObservationOutcome, OrbitError> {
        self.coordination
            .record_deferred_branch_observation(observation)
    }

    /// Repairs still waiting for a repair leaf, with take eligibility.
    pub fn pending_repairs(
        &self,
        owner: &crate::contract::AdmissionIdentity,
    ) -> Result<Vec<crate::contract::PendingRepair>, OrbitError> {
        self.coordination.pending_repairs(owner)
    }

    /// Reconcile one admission receipt without creating or binding anything.
    pub fn lookup_admission(
        &self,
        identity: &crate::contract::AdmissionIdentity,
        request_id: &str,
    ) -> Result<crate::contract::AdmissionLookup, OrbitError> {
        self.coordination.lookup_admission(identity, request_id)
    }

    /// Create a task under a durable key, reporting whether it replayed.
    pub fn create_task_idempotent(
        &self,
        params: TaskCreateParams,
        key: &str,
    ) -> Result<(Task, bool), OrbitError> {
        self.create_task_with_key(params, Some(key))
    }

    /// Published task for an automation action key, if readable.
    pub fn automation_task_for_key(&self, key: &str) -> Result<Option<Task>, OrbitError> {
        self.in_boundary(|| self.automation_task_for_key_bare(key))
    }

    /// Run `op` as one read section sharing a single boundary acquisition.
    pub fn in_read_section(
        &self,
        op: &mut dyn FnMut() -> Result<(), OrbitError>,
    ) -> Result<(), OrbitError> {
        // The boundary's locks are re-entrant per thread, so each read inside
        // `op` runs under this acquisition.
        self.in_boundary(op)
    }

    /// [`Self::task_candidates`] for a diagnostic: an interrupted commit is
    /// settled first, as the coordinated read would. The index freshness scan
    /// and selection run outside the boundary. While a coordinated commit is
    /// applying, its decided envelope supplies the filter fields even if its
    /// index row still reflects the previous state.
    pub fn diagnostic_task_candidates(
        &self,
        filter: &crate::contract::TaskListFilter,
        limit: usize,
    ) -> Result<crate::contract::TaskCandidates, OrbitError> {
        // The boundary is held for the settle alone: one existence check when
        // no commit is pending.
        self.in_boundary(|| self.ensure_recovered())?;
        self.observe_task_candidates(filter, limit)
    }

    /// [`Self::query_task_rows`] for a diagnostic, settled and then read
    /// outside the boundary like [`Self::diagnostic_task_candidates`]. Full
    /// row hydration also waits for any selected bundle outside the boundary.
    pub fn diagnostic_task_rows(
        &self,
        filter: &crate::contract::TaskListFilter,
        hydration: crate::contract::TaskListHydration,
    ) -> Result<crate::contract::TaskPage, OrbitError> {
        // The boundary is held for the settle alone: one existence check when
        // no commit is pending.
        self.in_boundary(|| self.ensure_recovered())?;
        self.observe_task_rows(filter, usize::MAX, None, hydration)
    }

    /// Select metadata before hydration, retaining all-envelope index validation.
    pub fn task_candidates(
        &self,
        filter: &crate::contract::TaskListFilter,
        limit: usize,
    ) -> Result<crate::contract::TaskCandidates, OrbitError> {
        self.in_boundary(|| self.task_candidates_bare(filter, limit))
    }

    /// [`Self::task_candidates`] for a caller that reads often and wants open
    /// tasks only. When `filter` names non-terminal statuses alone, the
    /// freshness scan covers the tasks the index holds as open, so the read
    /// costs nothing per finished task; any other filter, or an index with no
    /// rows, takes the ordinary route.
    ///
    /// A task whose reopening failed to reach the index is missing here until
    /// a scan of every registration, which an ordinary listing makes, repairs
    /// its row.
    pub fn open_task_candidates(
        &self,
        filter: &crate::contract::TaskListFilter,
        limit: usize,
    ) -> Result<crate::contract::TaskCandidates, OrbitError> {
        self.in_boundary(|| self.open_task_candidates_bare(filter, limit))
    }

    /// Every row `filter` selects with its body documents, history, comments
    /// and artifact manifest, at the terms of [`Self::open_task_candidates`].
    pub fn open_task_rows(
        &self,
        filter: &crate::contract::TaskListFilter,
    ) -> Result<Vec<crate::contract::TaskRow>, OrbitError> {
        self.in_boundary(|| self.open_task_rows_bare(filter))
    }

    /// The action key `task_id` was created under, if an automation or a
    /// desktop request created it.
    pub fn task_action_key(&self, task_id: &str) -> Result<Option<String>, OrbitError> {
        self.registry.task_action_key(&self.workspace_id, task_id)
    }

    /// Select a fully indexed page from the generated index alone, reading no
    /// envelope; `None` when the filter or the index cannot answer that way.
    pub fn task_candidate_keys(
        &self,
        filter: &crate::contract::TaskListFilter,
        limit: usize,
    ) -> Result<Option<crate::contract::TaskCandidateKeys>, OrbitError> {
        self.in_boundary(|| self.task_candidate_keys_bare(filter, limit))
    }

    /// Every registered bundle id, in newest-first listing order when the
    /// index covers every registration and in `task_id` order otherwise.
    pub fn registered_task_bundle_ids(&self) -> Result<Vec<String>, OrbitError> {
        self.in_boundary(|| self.registered_task_bundle_ids_bare())
    }

    /// The bundle directory of a task that holds data but has no
    /// `task.yaml`, which aggregate listing refuses as damage; `None` for an
    /// absent directory, an unpublished stub or a present envelope.
    pub fn damaged_task_bundle_dir(
        &self,
        id: &str,
    ) -> Result<Option<std::path::PathBuf>, OrbitError> {
        self.bundle_store.damaged_bundle_dir(id)
    }

    pub fn query_task_rows(
        &self,
        filter: &crate::contract::TaskListFilter,
        limit: usize,
        residual: crate::contract::TaskResidualFilter<'_>,
        hydration: crate::contract::TaskListHydration,
    ) -> Result<crate::contract::TaskPage, OrbitError> {
        self.in_boundary(|| self.query_task_rows_bare(filter, limit, residual, hydration))
    }

    /// [`Self::query_task_rows`] for several pages of one request, in request
    /// order, through one whole-workspace index freshness validation. Each
    /// page keeps its own selection, hydration and stale-row fallback; when
    /// the index cannot serve, every page takes the unbatched route.
    pub fn query_task_row_pages(
        &self,
        pages: &[(crate::contract::TaskListFilter, usize)],
        residual: crate::contract::TaskResidualFilter<'_>,
        hydration: crate::contract::TaskListHydration,
    ) -> Result<Vec<crate::contract::TaskPage>, OrbitError> {
        self.in_boundary(|| self.query_task_row_pages_bare(pages, residual, hydration))
    }

    /// Direct reads remain strict; list reads tolerate concurrent creation/deletion.
    pub fn get_task_row(
        &self,
        id: &str,
        list_read: bool,
    ) -> Result<Option<crate::contract::TaskRow>, OrbitError> {
        self.in_boundary(|| self.get_task_row_bare(id, list_read))
    }

    /// Read one task row bypassing the listed-row cache.
    pub fn get_task_row_uncached(
        &self,
        id: &str,
    ) -> Result<Option<crate::contract::TaskRow>, OrbitError> {
        self.in_boundary(|| TaskV2Store::get_task_row_uncached_bare(self, id))
    }

    /// Read the current task for lexical repair without requiring readable
    /// comments or an artifact manifest. This read cannot establish coverage
    /// of either sidecar.
    pub fn get_task_search_fields(&self, id: &str) -> Result<Task, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.in_boundary(|| {
            self.ensure_recovered()?;
            self.bundle_store
                .read_task_search_fields(id)
                .map(super::task_from_bundle)
        })
    }

    /// Envelopes of the listed `ids`, one keyed read per id: no index
    /// validation and no body documents. An id with no settled bundle is absent.
    pub fn task_envelopes_for_ids(
        &self,
        ids: &BTreeSet<String>,
    ) -> Result<Vec<orbit_types::task::TaskEnvelopeV2>, OrbitError> {
        self.in_boundary(|| self.task_envelopes_for_ids_bare(ids))
    }

    /// Read one task's settled envelope under its shared bundle lock.
    ///
    /// Unlike [`Self::task_envelopes_for_ids`], which omits in-flight bundles
    /// from batch lookups, this waits for an active writer on `id` to settle
    /// (or fails with contention on timeout) and returns `None` only when no
    /// bundle exists for `id`.
    pub fn task_envelope(
        &self,
        id: &str,
    ) -> Result<Option<orbit_types::task::TaskEnvelopeV2>, OrbitError> {
        self.in_boundary(|| self.task_envelope_bare(id))
    }

    pub fn list_tasks(&self) -> Result<Vec<Task>, OrbitError> {
        self.in_boundary(|| self.list_tasks_bare())
    }

    /// Status projection for every task.
    pub fn task_status_index(&self) -> Result<BTreeMap<String, TaskStatus>, OrbitError> {
        self.in_boundary(|| self.task_status_index_bare())
    }

    /// Bounded status projection for one task's dependency targets.
    pub fn task_status_index_for(
        &self,
        workspace_id: &str,
        targets: &BTreeSet<String>,
    ) -> Result<BTreeMap<String, TaskStatus>, OrbitError> {
        self.in_boundary(|| TaskV2Store::task_status_index_for_bare(self, workspace_id, targets))
    }

    /// Bodyless scan identity inputs for every task.
    pub fn task_metadata_scan_stamps(
        &self,
    ) -> Result<Vec<crate::contract::TaskChangeStamp>, OrbitError> {
        Ok(TaskV2Store::task_change_stamps(self)?.as_ref().clone())
    }

    /// Creation time and status for settled tasks whose current status
    /// is in `statuses` or whose `updated_at` is at or after `updated_since`.
    /// Backends may project this directly from a validated index.
    pub fn task_lifecycle_stamps_matching(
        &self,
        statuses: &[TaskStatus],
        updated_since: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<crate::contract::TaskLifecycleStamp>, OrbitError> {
        self.in_boundary(|| self.task_lifecycle_stamps_matching_bare(statuses, updated_since))
    }

    /// Which of the given ids carry a tag.
    pub fn task_ids_with_tag(
        &self,
        tag: &str,
        task_ids: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>, OrbitError> {
        self.in_boundary(|| TaskV2Store::task_ids_with_tag_bare(self, tag, task_ids))
    }

    /// Resolve one task through the owner its registry binds it to.
    pub fn registered_task(&self, id: &str) -> Result<RegisteredTaskResolution, OrbitError> {
        self.in_boundary(|| TaskV2Store::registered_task_bare(self, id))
    }

    /// Registered dependents present in the generated relation projection.
    /// Use [`Self::with_registered_dependent_write_lock`] for a decision that
    /// must account for canonical dependents omitted from that projection.
    pub fn registered_dependent_ids(&self, id: &str) -> Result<Vec<String>, OrbitError> {
        self.in_boundary(|| {
            self.registry
                .relation_sources_for_target(orbit_types::task::TaskRelationType::BlockedBy, id)
        })
    }

    /// Status history of a dependency target through its registered owner.
    pub fn registered_task_history(
        &self,
        id: &str,
    ) -> Result<Option<Vec<TaskHistoryEntry>>, OrbitError> {
        self.in_boundary(|| TaskV2Store::registered_task_history_bare(self, id))
    }

    /// Workspace partition the registry binds an id to, if any.
    pub fn registered_task_workspace(&self, id: &str) -> Result<Option<String>, OrbitError> {
        self.in_boundary(|| TaskV2Store::registered_task_workspace_bare(self, id))
    }

    /// List tasks carrying all of the given tags.
    pub fn list_tasks_by_tags(&self, tags: &[String]) -> Result<Vec<Task>, OrbitError> {
        self.in_boundary(|| self.list_tasks_by_tags_bare(tags))
    }

    pub fn list_tasks_filtered(
        &self,
        status: Option<TaskStatus>,
        priority: Option<TaskPriority>,
        parent_id: Option<&str>,
        job_run_id: Option<&str>,
        external_ref: Option<&ExternalRef>,
        has_external_ref_system: Option<&str>,
    ) -> Result<Vec<Task>, OrbitError> {
        self.in_boundary(|| {
            self.list_tasks_filtered_bare(
                status,
                priority,
                parent_id,
                job_run_id,
                external_ref,
                has_external_ref_system,
            )
        })
    }

    pub fn get_task(&self, id: &str) -> Result<Option<Task>, OrbitError> {
        self.in_boundary(|| self.get_task_bare(id))
    }

    pub fn search_tasks(&self, query: &str) -> Result<Vec<Task>, OrbitError> {
        self.in_boundary(|| self.search_tasks_bare(query))
    }

    /// Search tasks by query, filtered to those carrying all tags.
    pub fn search_tasks_filtered(
        &self,
        query: &str,
        tags: &[String],
    ) -> Result<Vec<Task>, OrbitError> {
        self.in_boundary(|| self.search_tasks_filtered_bare(query, tags))
    }

    /// Stream tasks matching a query to `visit` until it returns false.
    pub fn search_tasks_visit(
        &self,
        query: &str,
        tags: &[String],
        statuses: Option<&[TaskStatus]>,
        admit: &dyn Fn(&Task) -> bool,
        visit: &mut dyn FnMut(Task) -> bool,
    ) -> Result<(), OrbitError> {
        self.in_boundary(|| self.search_tasks_visit_bare(query, tags, statuses, admit, visit))
    }

    /// Run `op` while holding a task's write lock.
    pub fn with_task_write_lock(
        &self,
        id: &str,
        op: &mut dyn FnMut() -> Result<(), OrbitError>,
    ) -> Result<(), OrbitError> {
        self.with_task_lock(id, op)
    }

    /// Run an operator comment-only update under a task's write lock.
    pub fn with_task_comment_write_lock(
        &self,
        id: &str,
        op: &mut dyn FnMut() -> Result<(), OrbitError>,
    ) -> Result<(), OrbitError> {
        self.with_task_comment_lock(id, |_| op())
    }

    /// Status counts per complexity bucket from the task index.
    pub fn task_completion_by_complexity(
        &self,
    ) -> Result<Vec<crate::contract::TaskCompletionByComplexity>, OrbitError> {
        self.in_boundary(|| self.task_completion_by_complexity_bare())
    }

    /// Complexity bucket per task id from the index.
    pub fn task_complexity_by_id(&self) -> Result<BTreeMap<String, String>, OrbitError> {
        self.in_boundary(|| self.task_complexity_by_id_bare())
    }

    /// Terminal tasks whose index `updated_at` is at or after `since`.
    pub fn task_terminal_transitions(
        &self,
        since: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<Vec<crate::contract::TaskTerminalTransition>, OrbitError> {
        self.in_boundary(|| self.task_terminal_transitions_bare(since))
    }

    /// `bug` tasks whose index `created_at` is at or after `since`.
    pub fn task_defect_filings(
        &self,
        since: Option<chrono::DateTime<chrono::Utc>>,
    ) -> Result<Vec<crate::contract::TaskDefectFiling>, OrbitError> {
        self.in_boundary(|| self.task_defect_filings_bare(since))
    }

    /// Internal lifecycle seam; unavailable backends fail closed.
    pub fn mutate_execution_claim(
        &self,
        context: Option<&crate::contract::ClaimInvocation>,
        mutation_id: &str,
        mutation: &crate::contract::ClaimMutation,
    ) -> Result<crate::contract::ClaimMutationResult, OrbitError> {
        self.mutate_execution_claim_outcome(context, mutation_id, mutation)
            .map(|outcome| outcome.result)
    }
}

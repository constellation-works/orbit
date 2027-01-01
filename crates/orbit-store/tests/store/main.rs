//! Orbit-store integration coverage in one area binary.
//!
//! Public persistence, admission, publication and retention cases share
//! this target. Child processes still go through `orbit_common::test_env`.
//! `support` and `git_test_support` are declared once for every included file.

#![allow(clippy::expect_used, clippy::unwrap_used, missing_docs)]

#[cfg(unix)]
#[path = "publication/archive.rs"]
mod archive;
#[path = "task_mutations/artifact_payload_fault.rs"]
mod artifact_payload_fault;
mod audit_denial;
#[path = "allocation_admission/claim_reads.rs"]
mod claim_reads;
#[path = "allocation_admission/claim_retention.rs"]
mod claim_retention;
#[path = "task_mutations/concurrency.rs"]
mod concurrency;
#[path = "task_mutations/creation_grant.rs"]
mod creation_grant;
#[cfg(unix)]
#[path = "publication/credentials.rs"]
mod credentials;
#[path = "allocation_admission/dependencies.rs"]
mod dependencies;
#[cfg(target_os = "linux")]
#[path = "descriptor_bound.rs"]
mod descriptor_bound;
#[path = "file_store/executor.rs"]
mod executor;
#[path = "support/git.rs"]
mod git_test_support;
#[path = "allocation_admission/handoff_compatibility.rs"]
mod handoff_compatibility;
#[path = "allocation_admission/import_relations.rs"]
mod import_relations;
#[path = "publication/inspect.rs"]
mod inspect;
#[path = "task_mutations/jsonl.rs"]
mod jsonl;
#[path = "allocation_admission/known_red.rs"]
mod known_red;
#[cfg(unix)]
#[path = "file_store/layout.rs"]
mod layout;
#[path = "migration_freeze/ledger.rs"]
mod ledger;
#[path = "allocation_admission/mutation_receipts.rs"]
mod mutation_receipts;
#[path = "nested_read.rs"]
mod nested_read;
#[path = "allocation_admission/ordering.rs"]
mod ordering;
#[path = "publication/pending.rs"]
mod pending;
#[path = "plugin_page_digest.rs"]
mod plugin_page_digest;
#[path = "file_store/policy.rs"]
mod policy;
#[path = "task_registry/relations.rs"]
mod relations;
#[path = "task_mutations/repair_gate.rs"]
mod repair_gate;
#[path = "allocation_admission/reservation_grants.rs"]
mod reservation_grants;
#[path = "publication/restore_relation.rs"]
mod restore_relation;
#[path = "task_mutations/row_cache.rs"]
mod row_cache;
#[path = "publication/shared_repo.rs"]
mod shared_repo;
#[path = "file_store/skills.rs"]
mod skills;
mod support;
#[path = "allocation_admission/task_index/mod.rs"]
mod task_index;
#[path = "allocation_admission/unscoped_claim_writes.rs"]
mod unscoped_claim_writes;
#[path = "allocation_admission/work_fit.rs"]
mod work_fit;
#[cfg(unix)]
#[path = "file_store/workspace_claim.rs"]
mod workspace_claim;

use chrono::DateTime;
use chrono::Duration as invocation_workspace_scope_Duration;
use chrono::Duration as provider_ledger_Duration;
use chrono::Duration as provider_limit_observations_Duration;
use chrono::TimeDelta;
use chrono::TimeZone;
use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::StorageLayer;
use orbit_common::process;
use orbit_common::test_env;
use orbit_store::CoordinatedWorkspaceBackends;
use orbit_store::Store;
use orbit_store::WorkspaceTaskBackends;
use orbit_store::contract::ActiveTaskReservation;
use orbit_store::contract::AdmissionIdentity;
use orbit_store::contract::AdmissionLookup;
use orbit_store::contract::AdmissionOrdering;
use orbit_store::contract::AdmissionReceipt;
use orbit_store::contract::AdmissionRequest;
use orbit_store::contract::AdmissionReviewContract;
use orbit_store::contract::AdmissionRunContext;
use orbit_store::contract::AdmissionShipContract;
use orbit_store::contract::AuditRetentionTable;
use orbit_store::contract::BacklogForecastCandidates;
use orbit_store::contract::BacklogForecastKeep;
use orbit_store::contract::CauseBasis;
use orbit_store::contract::ClaimEvidence;
use orbit_store::contract::ClaimInvocation;
use orbit_store::contract::ClaimMutation;
use orbit_store::contract::ClaimMutationResult;
use orbit_store::contract::ClaimRun;
use orbit_store::contract::ClaimWorkerUpdate;
use orbit_store::contract::CompatibilityRecord;
use orbit_store::contract::ExecutionClaim;
use orbit_store::contract::ExecutionClaimPhase;
use orbit_store::contract::ExecutionLocation;
use orbit_store::contract::FailureIncident;
use orbit_store::contract::HandoffObservation;
use orbit_store::contract::HandoffReviewObservation;
use orbit_store::contract::HandoffReviewRefusal;
use orbit_store::contract::InvocationAccountingQuery;
use orbit_store::contract::InvocationInsertParams;
use orbit_store::contract::InvocationQuery;
use orbit_store::contract::JournalRetentionCandidates;
use orbit_store::contract::KnownRedObservation;
use orbit_store::contract::MigrationCompatibility;
use orbit_store::contract::RetentionIdSource;
use orbit_store::contract::RetentionSelection;
use orbit_store::contract::RetentionWorkspaceScope;
use orbit_store::contract::SessionLogAppendParams;
use orbit_store::contract::SessionLogEntry;
use orbit_store::contract::SessionLogFilter;
use orbit_store::contract::SessionLogKind;
use orbit_store::contract::TaskArtifactUpdateParams;
use orbit_store::contract::TaskCreateParams;
use orbit_store::contract::TaskHistoryUpdateParams;
use orbit_store::contract::{ResourceHistoryKeep, ResourceMinutesTable};
use orbit_store::contract::{V2AuditEventFilter, V2AuditEventInsertParams};
use orbit_store::maintenance::migration::SUPPORTED_SCHEMA_VERSION;
use orbit_store::maintenance::migration::read_schema_ledger_status;
use orbit_store::maintenance::task_registry::BindWorkspaceParams;
use orbit_store::maintenance::task_registry::TaskRegistryStore;
use orbit_store::maintenance::task_registry::WorkspaceCheckoutBinding;
use orbit_store::maintenance::task_registry::task_registry_path;
use orbit_store::migrate::task::AttachmentPolicy;
use orbit_store::migrate::task::AttachmentPolicyKind;
use orbit_store::migrate::task::ExportSelection;
use orbit_store::migrate::task::ImportConflictPolicy;
use orbit_store::migrate::task::PublicationCallerRole;
use orbit_store::migrate::task::PublicationInspectRequest;
use orbit_store::migrate::task::PublicationPublishRequest;
use orbit_store::migrate::task::PublicationRestoreMode;
use orbit_store::migrate::task::PublicationRestoreRequest;
use orbit_store::migrate::task::ScannerFailureBehavior;
use orbit_store::migrate::task::export_tasks;
use orbit_store::migrate::task::import_tasks;
#[cfg(unix)]
use orbit_store::migrate::task::inspect_publication;
use orbit_store::migrate::task::publish_task_snapshot;
use orbit_store::migrate::task::restore_publication;
use orbit_types::identity::lower_hex;
use orbit_types::task::CONTEXT_FILES_WIDENED_EVENT;
use orbit_types::task::ContextWideningStep;
use orbit_types::task::ORB_TASK_ID_MAX;
use orbit_types::task::TASK_ACCEPTANCE_FILE_NAME;
use orbit_types::task::TASK_ARTIFACT_SCHEMA_VERSION;
use orbit_types::task::TASK_COMMENTS_FILE_NAME;
use orbit_types::task::TASK_DESCRIPTION_FILE_NAME;
use orbit_types::task::TASK_ENVELOPE_FILE_NAME;
use orbit_types::task::TASK_EVENTS_FILE_NAME;
use orbit_types::task::TASK_EXECUTION_SUMMARY_FILE_NAME;
use orbit_types::task::TASK_PLAN_FILE_NAME;
use orbit_types::task::TaskArtifact;
use orbit_types::task::TaskComment;
use orbit_types::task::TaskCommentRowV2;
use orbit_types::task::TaskComplexity;
use orbit_types::task::TaskDecision;
use orbit_types::task::TaskEnvelopeV2;
use orbit_types::task::TaskEventRowV2;
use orbit_types::task::TaskPriority;
use orbit_types::task::TaskStatus;
use orbit_types::task::TaskType;
use orbit_types::telemetry::ACTOR_ALIAS_MAP_VERSION;
use orbit_types::telemetry::AuditEvent;
use orbit_types::telemetry::InvocationTrace;
use orbit_types::telemetry::ProviderLimitObservation;
use orbit_types::telemetry::ProviderLimitSource;
use orbit_types::telemetry::TokenUsage;
use orbit_types::telemetry::canonical_actor_for_role_label;
use orbit_types::telemetry::incident::group_failure_incidents;
use orbit_types::workflow::JobRunState;
use orbit_types::workflow::REVIEW_CONTRACT_VERSION;
use orbit_types::workflow::REVIEW_GATE_ARTIFACT;
use orbit_types::workflow::REVIEW_REPORT_ARTIFACT;
use orbit_types::workflow::REVIEW_REPORT_HISTORY_ARTIFACT;
use orbit_types::workflow::ReviewBudget;
use orbit_types::workflow::ReviewCertificate;
use orbit_types::workflow::ReviewReportHistory;
use orbit_types::workflow::ReviewTiming;
use orbit_types::workflow::ReviewVerdict;
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::HandoffArtifactRef;
use orbit_types::workflow::handoff::HandoffReview;
use orbit_types::workflow::handoff::HandoffReviewDisposition;
use orbit_types::workflow::handoff::HandoffReviewEvidence;
use orbit_types::workflow::handoff::HandoffValidationLog;
use orbit_types::workflow::handoff::LandingStartRequest;
use orbit_types::workflow::handoff::LandingStartState;
use orbit_types::workflow::handoff::TaskHandoff;
use rusqlite::Connection;
use rusqlite::types::Value;
use serde_json::json;
use sha2::Digest;
use sha2::Sha256;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::Barrier;
use std::time::Duration;
use std::time::Instant;
use tempfile::TempDir;

use support::create_params;

include!("allocation_admission.rs");

include!("audit_call_key.rs");

include!("audit_reservation_append.rs");

include!("audit_step.rs");

include!("audit_tool_call_index.rs");

include!("automation.rs");

include!("file_store.rs");

include!("friction_query_plan.rs");

include!("incident_cause.rs");

include!("incident_performance.rs");

include!("invocation_workspace_scope.rs");

include!("job_run_recency.rs");

include!("job_run_tasks.rs");

include!("migration_freeze.rs");

include!("provider_ledger.rs");

include!("provider_limit_observations.rs");

include!("publication.rs");

include!("resource_usage.rs");

include!("session_log.rs");

include!("store_readiness.rs");

include!("store_retention.rs");

include!("task_mutations.rs");

include!("task_reservation_scans.rs");

include!("task_registry_ledger.rs");

include!("v2_audit_presence.rs");

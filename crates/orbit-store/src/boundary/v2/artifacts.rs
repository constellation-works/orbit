use orbit_types::workflow::{
    REVIEW_REPORT_ARTIFACT, REVIEW_REPORT_HISTORY_ARTIFACT, ReviewReport, ReviewReportHistory,
    ReviewReportRevision,
};

use super::*;

impl TaskV2Store {
    pub(crate) fn get_task_artifacts(
        &self,
        id: &str,
    ) -> Result<Option<Vec<TaskArtifact>>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.ensure_recovered()?;
        let bundle = match self.bundle_store.read_bundle(id) {
            Ok(bundle) => bundle,
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => return Ok(None),
            Err(err) => return Err(err),
        };
        let Some(manifest) = bundle.artifact_manifest else {
            return Ok(Some(Vec::new()));
        };
        let bundle_dir = self.bundle_store.bundle_path(id)?;
        let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
        let mut artifacts = Vec::new();
        for file in manifest.files {
            // Absence is an error. Skipping the entry would change the result
            // count and the stable path order callers observe.
            let Some(content) =
                crate::driver::file::task_bundle::artifact_blob::read_contained_artifact_blob(
                    &artifacts_root,
                    &file.blob,
                )?
            else {
                return Err(OrbitError::Io(format!(
                    "artifact blob '{}' is missing",
                    artifacts_root.join(&file.blob).display()
                )));
            };
            artifacts.push(TaskArtifact {
                path: file.path,
                media_type: file.media_type,
                content,
                created_by: Some(file.created_by),
            });
        }
        artifacts.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(Some(artifacts))
    }

    pub(crate) fn get_task_artifact_manifest(
        &self,
        id: &str,
    ) -> Result<Option<Vec<ArtifactManifestFileV2>>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.ensure_recovered()?;
        // Only the manifest is returned, so read it alone: assembling the
        // whole bundle would parse the envelope, bodies, events and comments
        // on every call, which grows with the task's history.
        let manifest = match self.bundle_store.read_artifact_manifest(id) {
            Ok(manifest) => manifest,
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => return Ok(None),
            Err(err) => return Err(err),
        };
        let Some(manifest) = manifest else {
            return Ok(Some(Vec::new()));
        };
        let mut files = manifest.files;
        files.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(Some(files))
    }

    pub(crate) fn get_task_artifact(
        &self,
        id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        self.ensure_recovered()?;
        self.observe_task_artifact(id, path)
    }

    /// Read a pilot receipt's artifact from its canonical bundle without
    /// coordinating or recovering the partition.
    pub(crate) fn observe_task_artifact(
        &self,
        id: &str,
        path: &str,
    ) -> Result<Option<TaskArtifact>, OrbitError> {
        let path = normalize_v2_artifact_path(path)?;
        let bundle = match self.bundle_store.read_bundle(id) {
            Ok(bundle) => bundle,
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => return Ok(None),
            Err(err) => return Err(err),
        };
        let Some(manifest) = bundle.artifact_manifest else {
            return Ok(None);
        };
        let Some(file) = manifest.files.into_iter().find(|file| file.path == path) else {
            return Ok(None);
        };
        let bundle_dir = self.bundle_store.bundle_path(id)?;
        let Some(content) =
            crate::driver::file::task_bundle::artifact_blob::read_contained_artifact_blob(
                &bundle_dir.join(TASK_ARTIFACTS_DIR_NAME),
                &file.blob,
            )?
        else {
            return Ok(None);
        };
        Ok(Some(TaskArtifact {
            path: file.path,
            media_type: file.media_type,
            content,
            created_by: Some(file.created_by),
        }))
    }

    /// Read the blob `file` already describes, without a bundle read.
    ///
    /// Admission holds a listed row's manifest and only needs the one pilot
    /// receipt. Hashing every artifact in the bundle would repeat that work
    /// for each backlog task.
    pub(crate) fn read_manifest_artifact(
        &self,
        id: &str,
        file: &ArtifactManifestFileV2,
    ) -> Result<TaskArtifact, OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        file.validate()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        self.ensure_recovered()?;
        let content = self.bundle_store.read_manifest_blob(id, file)?;
        Ok(TaskArtifact {
            path: file.path.clone(),
            media_type: file.media_type.clone(),
            content,
            created_by: Some(file.created_by.clone()),
        })
    }

    pub(crate) fn upsert_task_artifacts(
        &self,
        id: &str,
        fields: &TaskArtifactUpdateParams,
    ) -> Result<(), OrbitError> {
        orbit_types::task::validate_orb_task_id(id)?;
        if fields.upsert_artifacts.is_empty() {
            return Ok(());
        }
        if fields.actor.trim().is_empty() {
            return Err(OrbitError::InvalidInput(
                "task actor must not be empty".to_string(),
            ));
        }

        use orbit_types::workflow::automation::{COVERAGE_ARTIFACT, CoverageEvidence};
        let mut artifacts = fields.upsert_artifacts.clone();
        for artifact in &mut artifacts {
            artifact.path = normalize_v2_artifact_path(&artifact.path)?;
            reject_reserved_artifact(&artifact.path, false)?;
            // Settlement reads these bytes only after the action stops, when
            // nobody can fix them; refusing here hands the submitter the
            // exact error while its run can still re-put the file.
            if artifact.path == COVERAGE_ARTIFACT {
                let invalid_coverage = |error| {
                    OrbitError::InvalidInput(format!(
                        "{COVERAGE_ARTIFACT} is not valid coverage evidence: {error}; \
                         correct the named field using the assigned task's evidence template \
                         (preserve its version and frozen identity), then re-put the corrected file"
                    ))
                };
                let mut decoder = serde_json::Deserializer::from_slice(&artifact.content);
                serde_path_to_error::deserialize::<_, CoverageEvidence>(&mut decoder)
                    .map_err(|error| invalid_coverage(error.to_string()))?;
                // Like from_slice, reject anything after the one JSON value.
                decoder
                    .end()
                    .map_err(|error| invalid_coverage(error.to_string()))?;
            }
        }
        if let Some(artifact) = artifacts.iter().find(|a| a.path == COVERAGE_ARTIFACT)
            && let Some(run_id) = &fields.owner_run_id
        {
            artifacts.push(coverage_witness(id, &artifact.content, run_id, None)?);
        }
        self.with_task_lock(id, || {
            let mut bundle = self.read_existing_bundle(id)?;
            let bundle_dir = self.bundle_store.bundle_path(id)?;
            let files_dir = bundle_dir
                .join(TASK_ARTIFACTS_DIR_NAME)
                .join(TASK_ARTIFACT_FILES_DIR_NAME);
            orbit_common::fs::io::create_private_dir_all(&files_dir)
                .map_err(|err| OrbitError::Io(err.to_string()))?;

            let mut by_path = bundle
                .artifact_manifest
                .take()
                .unwrap_or(ArtifactManifestV2 {
                    schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                    files: Vec::new(),
                })
                .files
                .into_iter()
                .map(|file| (file.path.clone(), file))
                .collect::<BTreeMap<_, _>>();

            let now = Utc::now();
            let mut artifacts = artifacts.clone();
            if let Some(history) =
                review_report_history(&bundle_dir, &by_path, &artifacts, &fields.actor, now, true)?
            {
                artifacts.push(history);
            }
            let artifacts_root = bundle_dir.join(TASK_ARTIFACTS_DIR_NAME);
            for artifact in &artifacts {
                let path = normalize_v2_artifact_path(&artifact.path)?;
                let sha256 = sha256_hex(&artifact.content);
                let blob = immutable_artifact_blob(&path, &sha256);
                let destination = artifacts_root.join(&blob);
                let write_blob = || {
                    atomic_write_bytes(&destination, &artifact.content)
                        .map_err(|err| OrbitError::from_write_io(&destination, err))
                };
                match crate::driver::file::task_bundle::artifact_blob::read_contained_artifact_blob(
                    &artifacts_root,
                    &blob,
                ) {
                    Ok(Some(existing)) if existing == artifact.content => {}
                    Ok(Some(_)) => {
                        return Err(OrbitError::Store(format!(
                            "artifact blob {} has unexpected content",
                            destination.display()
                        )));
                    }
                    // A missing blob is written. An escaping symlink is not a
                    // stored blob: replace the directory entry rather than
                    // comparing the outside target. `atomic_write_bytes`
                    // renames over that entry and does not follow it.
                    Ok(None) => write_blob()?,
                    Err(
                        crate::driver::file::task_bundle::artifact_blob::BlobReadError::OutsideRoot(
                            _,
                        ),
                    ) => {
                        write_blob()?;
                    }
                    Err(err) => return Err(err.into()),
                }
                by_path.insert(
                    path.clone(),
                    ArtifactManifestFileV2 {
                        origin: fields.origin.clone(),
                        writer: fields.writer,
                        path: path.clone(),
                        blob,
                        sha256,
                        media_type: artifact.media_type.clone(),
                        size_bytes: artifact.content.len() as u64,
                        created_by: fields.actor.clone(),
                        created_at: now,
                    },
                );
            }

            let manifest = ArtifactManifestV2 {
                schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                files: by_path.into_values().collect(),
            };
            self.bundle_store.rewrite_artifact_manifest(id, &manifest)?;
            let context_files = bundle.envelope.context_files.clone();
            let mut pending_events: Vec<TaskEventRowV2> = Vec::new();
            let creation_sealed_at = append_creation_grant(
                &mut bundle,
                &context_files,
                &[],
                &fields.actor,
                now,
                &mut pending_events,
            )?;
            stamp_pending_events(
                &mut bundle.events,
                &mut pending_events,
                fields.write_provenance.as_ref(),
            );
            self.bundle_store.append_events(id, &pending_events)?;
            bundle.envelope.updated_at = now;
            bundle.envelope.context_creation_sealed_at = creation_sealed_at;
            self.bundle_store.rewrite_envelope(id, &bundle.envelope)?;
            self.publish_task_index_and_lease_notices(&bundle.envelope, "task artifact update")?;
            Ok(())
        })
    }
}

/// The report history to write beside a before-PR review report this update
/// replaces [ORB-14192]: the held history with the new revision appended.
///
/// Both artifact writers call it — an ordinary update and a claimed worker's
/// evidence committed on the owner. It runs under the task lock and lands in
/// the same manifest rewrite as the report, so no accepted revision can be replaced before it is retained —
/// whether or not settlement ran in between — and a crash leaves either both
/// or neither. A report that does not parse carries no obligations and adds
/// no revision; settlement refuses it on its own. A held history this build
/// cannot read refuses the update rather than being overwritten.
///
/// With `reviewer_can_correct`, the report must also meet the record-id
/// contract [ORB-14370]: every required record carries a distinct stable id,
/// and no earlier revision's required record id of its attempt is dropped.
/// The reviewer's own put sets it — an ordinary update, or a claimed
/// reviewer's live update reaching the owner — because the refusal returns
/// to a reviewer that can still correct and resubmit the report. A claimed
/// worker's evidence or failure settlement runs after the reviewer stopped,
/// so it retains the revision and leaves any gap to settlement rather than
/// discarding the rest of the evidence.
pub(crate) fn review_report_history(
    bundle_dir: &Path,
    held: &BTreeMap<String, ArtifactManifestFileV2>,
    artifacts: &[TaskArtifact],
    actor: &str,
    now: chrono::DateTime<Utc>,
    reviewer_can_correct: bool,
) -> Result<Option<TaskArtifact>, OrbitError> {
    let Some(report) = artifacts.iter().rev().find(|artifact| {
        normalize_v2_artifact_path(&artifact.path).ok().as_deref() == Some(REVIEW_REPORT_ARTIFACT)
    }) else {
        return Ok(None);
    };
    let Ok(parsed) = ReviewReport::parse(&report.content) else {
        return Ok(None);
    };
    if reviewer_can_correct {
        ReviewReportHistory::check_required_record_ids(&parsed)?;
    }
    let mut history = match held.get(REVIEW_REPORT_HISTORY_ARTIFACT) {
        Some(file) => {
            let path = resolve_v2_artifact_file_path(bundle_dir, &file.blob)?.ok_or_else(|| {
                OrbitError::Store(format!(
                    "{REVIEW_REPORT_HISTORY_ARTIFACT} blob {} is missing",
                    file.blob
                ))
            })?;
            let content = fs::read(&path).map_err(|err| OrbitError::Io(err.to_string()))?;
            ReviewReportHistory::parse(&content)?
        }
        None => {
            // A report written before revision retention was introduced is
            // still an obligation source. Import the held report before
            // replacing it, in this same locked manifest rewrite. Otherwise
            // the first new-version put can erase a required failure before
            // settlement ever has a chance to observe it.
            let mut history = ReviewReportHistory::default();
            if let Some(file) = held.get(REVIEW_REPORT_ARTIFACT) {
                let path = resolve_v2_artifact_file_path(bundle_dir, &file.blob)?.ok_or_else(|| {
                    OrbitError::Store(format!(
                        "legacy {REVIEW_REPORT_ARTIFACT} blob {} is missing; refusing to replace evidence whose obligations cannot be established",
                        file.blob
                    ))
                })?;
                let content = fs::read(&path).map_err(|err| OrbitError::Io(err.to_string()))?;
                let legacy = ReviewReport::parse(&content).map_err(|error| {
                    OrbitError::Store(format!(
                        "legacy {REVIEW_REPORT_ARTIFACT} is unreadable; refusing to replace evidence whose obligations cannot be established: {error}"
                    ))
                })?;
                history.record(ReviewReportRevision {
                    attempt_id: legacy.attempt_id,
                    sha256: sha256_hex(&content),
                    observed_at: file.created_at,
                    recorded_by: file.created_by.clone(),
                    verdict: legacy.verdict,
                    validation: legacy.validation,
                    record_id_contract_checked: None,
                })?;
            }
            history
        }
    };
    // Name the dropped record while the reviewer can still correct it; at
    // settlement nobody could.
    if reviewer_can_correct {
        history.check_record_continuity(&parsed)?;
    }
    let recorded = history.record(ReviewReportRevision {
        attempt_id: parsed.attempt_id,
        sha256: sha256_hex(&report.content),
        observed_at: now,
        recorded_by: actor.to_string(),
        verdict: parsed.verdict,
        validation: parsed.validation,
        record_id_contract_checked: Some(reviewer_can_correct),
    })?;
    if !recorded {
        return Ok(None);
    }
    Ok(Some(TaskArtifact {
        path: REVIEW_REPORT_HISTORY_ARTIFACT.to_string(),
        media_type: "application/json".to_string(),
        content: serde_json::to_vec_pretty(&history)
            .map_err(|err| OrbitError::Store(err.to_string()))?,
        created_by: None,
    }))
}

fn immutable_artifact_blob(path: &str, sha256: &str) -> String {
    // Keep new blobs in the already-durable files directory. The path digest
    // distinguishes equal contents at different logical artifact paths.
    format!(
        "{TASK_ARTIFACT_FILES_DIR_NAME}/.blob-{}-{sha256}",
        sha256_hex(path.as_bytes())
    )
}

pub(crate) fn reject_reserved_artifact(path: &str, claimed: bool) -> Result<(), OrbitError> {
    use orbit_types::workflow::automation::EVIDENCE_AUTHORITY_ARTIFACT;
    if path == EVIDENCE_AUTHORITY_ARTIFACT {
        return Err(OrbitError::InvalidInput(if claimed {
            "automation evidence authority is reserved".into()
        } else {
            "automation evidence authority is reserved for the artifact store".into()
        }));
    }
    if path == REVIEW_REPORT_HISTORY_ARTIFACT {
        return Err(OrbitError::InvalidInput(if claimed {
            "review report history is reserved".into()
        } else {
            format!("{REVIEW_REPORT_HISTORY_ARTIFACT} is reserved for the artifact store")
        }));
    }
    Ok(())
}

pub(crate) fn coverage_witness(
    task_id: &str,
    content: &[u8],
    run_id: &str,
    claim: Option<orbit_types::workflow::automation::ClaimedSubmission>,
) -> Result<TaskArtifact, OrbitError> {
    use orbit_types::workflow::automation::{EVIDENCE_AUTHORITY_ARTIFACT, EvidenceSubmission};
    let witness = EvidenceSubmission {
        action_id: task_id.into(),
        evidence_digest: sha256_hex(content),
        run_id: run_id.into(),
        claim,
    };
    Ok(TaskArtifact {
        path: EVIDENCE_AUTHORITY_ARTIFACT.into(),
        media_type: "application/json".into(),
        content: serde_json::to_vec(&witness).map_err(|e| OrbitError::Store(e.to_string()))?,
        created_by: None,
    })
}

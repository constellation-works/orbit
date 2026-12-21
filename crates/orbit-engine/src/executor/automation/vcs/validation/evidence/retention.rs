//! Publish task-bound validation artifacts using a single destination for the whole operation.

use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_all;
use orbit_common::security::release::sha256_hex;
use orbit_types::workflow::handoff::HandoffArtifactRef;
use serde_json::{Value, json};

use super::{EvidencePort, MAX_BYTES, MAX_FILES};

// Worst-case JSON escaping and byte-array claim transport stay below the
// existing artifact/transport ceilings. No command can choose these limits.
const CHUNK_BYTES: usize = 16 * 1024;

enum Destination<'a> {
    Owner(&'a [String]),
    Claim(&'a str),
}

impl Destination<'_> {
    fn tasks(&self) -> impl Iterator<Item = &str> {
        let (tasks, claim) = match self {
            Self::Owner(tasks) => (*tasks, None),
            Self::Claim(task) => (&[][..], Some(*task)),
        };
        tasks.iter().map(String::as_str).chain(claim)
    }
}

pub(in crate::executor::automation::vcs) struct Retention<'a> {
    port: &'a dyn EvidencePort,
    destination: Destination<'a>,
    run_id: &'a str,
}

impl<'a> Retention<'a> {
    pub(in crate::executor::automation::vcs) fn owner(
        port: &'a dyn EvidencePort,
        task_ids: &'a [String],
        run_id: &'a str,
    ) -> Self {
        Self {
            port,
            destination: Destination::Owner(task_ids),
            run_id,
        }
    }

    pub(in crate::executor::automation::vcs) fn claim(
        port: &'a dyn EvidencePort,
        task_id: &'a str,
        run_id: &'a str,
    ) -> Self {
        Self {
            port,
            destination: Destination::Claim(task_id),
            run_id,
        }
    }

    fn validate_evidence(path: &str, bytes: &[u8]) -> Result<(), OrbitError> {
        orbit_types::task::validate_relative_artifact_path(path)?;
        if bytes.len() > MAX_BYTES {
            return Err(OrbitError::PolicyDenied(
                "command evidence artifact exceeds the fixed inline ceiling".into(),
            ));
        }
        Ok(())
    }

    /// Preserve an earlier canonical observation before replacement, including
    /// an absorbed delivery running on a claimed leaf.
    pub(in crate::executor::automation::vcs) fn attach_logs(
        &self,
        logs: &[(String, Vec<u8>)],
        previous: impl Fn(&str, &str) -> Result<Option<Vec<u8>>, OrbitError>,
    ) -> Result<Vec<HandoffArtifactRef>, OrbitError> {
        // Check before reading prior bytes or entering best-effort evidence
        // retention. A mismatched claim must refuse the whole operation.
        if let Destination::Claim(_) = self.destination {
            self.require_claim()?;
        }
        let mut references = Vec::new();
        for (path, content) in logs {
            let content = self.retain(path, content)?;
            let digest = sha256_hex(&content);
            for task_id in self.destination.tasks() {
                if let Some(bytes) = previous(task_id, path)?
                    && bytes != content
                {
                    let archive = format!(
                        "validation/{}/attempts/{}.json",
                        self.run_id,
                        sha256_hex(&bytes),
                    );
                    self.attach(task_id, &archive, bytes)?;
                }
                self.attach(task_id, path, content.clone())?;
            }
            references.push(HandoffArtifactRef {
                path: path.clone(),
                sha256: digest,
            });
        }
        Ok(references)
    }

    /// A claimed failure has its own log per attempt, with no archive lookup.
    pub(in crate::executor::automation::vcs) fn attach_log(
        &self,
        path: &str,
        content: &[u8],
    ) -> Result<(), OrbitError> {
        self.require_claim()?;
        self.port.attach_claim(path, self.retain(path, content)?)
    }

    /// Successful handoff logs carry no private evidence payload.
    pub(in crate::executor::automation::vcs) fn attach_handoff(
        &self,
        path: &str,
        bytes: Vec<u8>,
    ) -> Result<(), OrbitError> {
        self.require_claim()?;
        self.port.attach_claim(path, bytes)
    }

    fn require_claim(&self) -> Result<(), OrbitError> {
        match self.destination {
            Destination::Claim(task_id) => self.port.verify_claim(task_id, self.run_id),
            Destination::Owner(_) => Err(OrbitError::PolicyDenied(
                "claimed validation evidence requires a bound claim".into(),
            )),
        }
    }

    fn attach(&self, task_id: &str, path: &str, bytes: Vec<u8>) -> Result<(), OrbitError> {
        match self.destination {
            Destination::Claim(_) => self.port.attach_claim(path, bytes),
            Destination::Owner(_) => self.port.attach_task(task_id, self.run_id, path, bytes),
        }
    }

    /// Attach every chunk before publishing a manifest that names it. Any
    /// failed or unknown write leaves the evidence incomplete without a retry.
    fn retain(&self, log_path: &str, content: &[u8]) -> Result<Vec<u8>, OrbitError> {
        let run_id = self.run_id;
        let started = std::time::Instant::now();
        let mut had_evidence = false;
        let mut log: Value = serde_json::from_slice(content).map_err(|error| {
            OrbitError::Execution(format!("decode validation evidence: {error}"))
        })?;
        let provenance = json!({
            "run_id": run_id,
            "command": log["command"].as_str().map(redact_all),
            "command_sha256": log["command"].as_str().map(|command| sha256_hex(command.as_bytes())),
            "role": log.get("role").cloned().unwrap_or_else(|| json!("candidate")),
            "tested_head": log.get("tested_head").or_else(|| log.get("base_sha")),
            "validation_log": log_path,
        });
        if let Some(attempts) = log["timing"]["attempts"].as_array_mut() {
            for (attempt, value) in attempts.iter_mut().enumerate() {
                let evidence = &mut value["command_evidence"];
                if evidence["status"] != "captured" {
                    continue;
                }
                had_evidence = true;
                let invocation = evidence["invocation"].clone();
                let source_workspace = evidence["source_workspace"].clone();
                let mut captured_files = evidence["files"].clone();
                if let Some(files) = captured_files.as_array_mut() {
                    for file in files {
                        if let Some(fields) = file.as_object_mut() {
                            fields.remove("payload");
                            fields.remove("chunks");
                            fields.remove("manifests");
                        }
                        file["reported_complete"] = file["complete"].clone();
                        file["complete"] = json!(false);
                        file["raw_complete"] = json!(false);
                    }
                }
                let retained = self.retain_files(
                    evidence,
                    &provenance,
                    attempt,
                    &invocation,
                    &source_workspace,
                );
                if let Err(error) = retained {
                    // Unknown writes may already have stored a chunk. Never retry,
                    // publish a complete manifest, or alter the command verdict.
                    *evidence = json!({
                        "status": "attachment_unknown", "complete": false,
                        "invocation": invocation, "source_workspace": source_workspace,
                        "captured_files": captured_files, "reason": redact_all(&error.to_string()),
                    });
                }
            }
        }
        if had_evidence {
            log["timing"]["evidence_retention_ms"] = json!(started.elapsed().as_millis());
        }
        serde_json::to_vec(&log).map_err(|error| OrbitError::Execution(error.to_string()))
    }

    fn retain_files(
        &self,
        evidence: &mut Value,
        provenance: &Value,
        attempt: usize,
        invocation: &Value,
        source_workspace: &Value,
    ) -> Result<(), OrbitError> {
        if let Some(files) = evidence["files"].as_array_mut() {
            if files.is_empty() || files.len() > MAX_FILES {
                return Err(OrbitError::Execution(
                    "cached command evidence file count refused".into(),
                ));
            }
            let mut remaining = MAX_BYTES;
            for file in files {
                let payload = file
                    .as_object_mut()
                    .and_then(|file| file.remove("payload"))
                    .ok_or_else(|| {
                        OrbitError::Execution("command evidence payload unavailable".into())
                    })?;
                let text = payload.as_str().ok_or_else(|| {
                    OrbitError::Execution("command evidence payload is not text".into())
                })?;
                if text.len() > remaining
                    || file["retained_bytes"].as_u64() != Some(text.len() as u64)
                    || file["retained_sha256"] != sha256_hex(text.as_bytes())
                {
                    return Err(OrbitError::Execution(
                        "cached command evidence bytes/digest refused".into(),
                    ));
                }
                remaining -= text.len();

                file["chunks"] = self.attach_chunks(text)?;
                let mut manifests = Vec::new();
                for task_id in self.destination.tasks() {
                    let manifest = json!({
                        "schema_version": 1, "task_id": task_id,
                        "provenance": provenance, "invocation": invocation,
                        "source_workspace": source_workspace,
                        "attempt": attempt, "file": file,
                    });
                    let bytes = serde_json::to_vec(&manifest)
                        .map_err(|error| OrbitError::Execution(error.to_string()))?;
                    let digest = sha256_hex(&bytes);
                    let path =
                        format!("validation/{}/evidence/{digest}.manifest.json", self.run_id);
                    Self::validate_evidence(&path, &bytes)?;
                    self.attach(task_id, &path, bytes)?;
                    // Each task receives an exact task-bound manifest. The shared
                    // canonical log names the task and its durable path together.
                    manifests.push(json!({"task_id": task_id, "path": path, "sha256": digest}));
                }
                file["manifests"] = Value::Array(manifests);
            }
        }
        Ok(())
    }

    fn attach_chunks(&self, text: &str) -> Result<Value, OrbitError> {
        let mut offset = 0;
        let mut chunks = Vec::new();
        // At least one chunk also represents an empty, complete file.
        loop {
            let end = orbit_common::text::floor_char_boundary(
                text,
                (offset + CHUNK_BYTES).min(text.len()),
            );
            let data = &text[offset..end];
            let digest = sha256_hex(data.as_bytes());
            let chunk = json!({
                "schema_version": 1, "encoding": "utf-8", "offset": offset,
                "bytes": data.len(), "sha256": digest, "content": data,
            });
            let bytes = serde_json::to_vec(&chunk)
                .map_err(|error| OrbitError::Execution(error.to_string()))?;
            let artifact_digest = sha256_hex(&bytes);
            let path = format!("validation/{}/evidence/{artifact_digest}.json", self.run_id);
            Self::validate_evidence(&path, &bytes)?;
            for task_id in self.destination.tasks() {
                self.attach(task_id, &path, bytes.clone())?;
            }
            chunks.push(json!({
                "path": path, "offset": offset, "bytes": data.len(),
                "sha256": digest, "artifact_sha256": artifact_digest,
            }));
            offset = end;
            if offset == text.len() {
                return Ok(Value::Array(chunks));
            }
        }
    }
}

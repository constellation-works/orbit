//! CI waiter's dependency evidence payload, shared by filing and rerun recovery.

use serde_json::Value;

/// A parsed `orbit-dependency-evidence:` payload. The readers apply their own
/// requirements to the observed fields, including which legacy omissions to accept.
#[derive(Debug)]
// compat-until: 2027-01-03 (614745173, ORB-31998)
pub struct CiDependencyEvidenceRecord {
    pub schema_version: Option<u64>,
    pub kind: Option<String>,
    pub repository: CiDependencyEvidenceField<String>,
    pub run_id: CiDependencyEvidenceField<u64>,
    pub run_attempt: CiDependencyEvidenceField<u64>,
    pub head_sha: CiDependencyEvidenceField<String>,
    pub execution_contract: CiDependencyEvidenceField<String>,
    pub execution_sha: Option<String>,
    pub producer_sha: CiDependencyEvidenceField<String>,
    pub workflow_ref: CiDependencyEvidenceField<String>,
    pub source: CiDependencyEvidenceSource,
    pub dependencies: Option<Vec<CiDependencyEvidenceEntry>>,
    wire: Value,
}

impl CiDependencyEvidenceRecord {
    /// Decode once using the original JSON object semantics, including unknown
    /// keys and the last value of repeated keys. Missing or mistyped individual
    /// fields do not prevent consumers from inspecting the other observations.
    pub fn parse(payload: &str) -> Result<Self, serde_json::Error> {
        let wire: Value = serde_json::from_str(payload)?;
        Ok(Self {
            schema_version: wire["schema_version"].as_u64(),
            kind: wire["kind"].as_str().map(str::to_owned),
            repository: CiDependencyEvidenceField::string(&wire["repository"]),
            run_id: CiDependencyEvidenceField::decode(&wire["run_id"], Value::as_u64),
            run_attempt: CiDependencyEvidenceField::decode(&wire["run_attempt"], Value::as_u64),
            head_sha: CiDependencyEvidenceField::string(&wire["head_sha"]),
            execution_contract: CiDependencyEvidenceField::string(&wire["execution_contract"]),
            execution_sha: wire["execution_sha"].as_str().map(str::to_owned),
            producer_sha: CiDependencyEvidenceField::string(&wire["producer_sha"]),
            workflow_ref: CiDependencyEvidenceField::string(&wire["workflow_ref"]),
            source: CiDependencyEvidenceSource::decode(&wire["source"]),
            dependencies: wire["dependencies"].as_array().map(|entries| {
                entries
                    .iter()
                    .map(CiDependencyEvidenceEntry::decode)
                    .collect()
            }),
            wire,
        })
    }

    pub fn is_dependency_failure_v1(&self) -> bool {
        self.schema_version == Some(1) && self.kind.as_deref() == Some("dependency_failed")
    }

    /// Return the original JSON projection for the authenticated result.
    pub fn into_wire(self) -> Value {
        self.wire
    }
}

/// The waiter job and step. Legacy records may omit the whole source or any field.
#[derive(Debug)]
pub struct CiDependencyEvidenceSource {
    pub job_id: CiDependencyEvidenceField<u64>,
    pub job_key: Option<String>,
    pub job_name: CiDependencyEvidenceField<String>,
    pub step_name: CiDependencyEvidenceField<String>,
    pub step_number: CiDependencyEvidenceField<u64>,
}

impl CiDependencyEvidenceSource {
    fn decode(source: &Value) -> Self {
        Self {
            job_id: CiDependencyEvidenceField::decode(&source["job_id"], Value::as_u64),
            job_key: source["job_key"].as_str().map(str::to_owned),
            job_name: CiDependencyEvidenceField::string(&source["job_name"]),
            step_name: CiDependencyEvidenceField::string(&source["step_name"]),
            step_number: CiDependencyEvidenceField::decode(&source["step_number"], Value::as_u64),
        }
    }
}

/// An awaited job with optional outcome and step evidence.
#[derive(Debug)]
pub struct CiDependencyEvidenceEntry {
    pub job_id: Option<u64>,
    pub job_name: CiDependencyEvidenceField<String>,
    pub status: CiDependencyEvidenceField<String>,
    pub conclusion: CiDependencyEvidenceField<String>,
    /// Any non-null step payload denotes evidence about a step only.
    pub has_step_evidence: bool,
}

impl CiDependencyEvidenceEntry {
    fn decode(entry: &Value) -> Self {
        Self {
            job_id: entry["job_id"].as_u64(),
            job_name: CiDependencyEvidenceField::string(&entry["job_name"]),
            status: CiDependencyEvidenceField::string(&entry["status"]),
            conclusion: CiDependencyEvidenceField::string(&entry["conclusion"]),
            has_step_evidence: !entry["step"].is_null(),
        }
    }
}

/// Observation of a field that may also be compared with provider JSON.
#[derive(Debug)]
pub enum CiDependencyEvidenceField<T> {
    Absent,
    Known(T),
    Malformed(Value),
}

impl<T> CiDependencyEvidenceField<T> {
    fn decode(wire: &Value, parse: impl FnOnce(&Value) -> Option<T>) -> Self {
        if wire.is_null() {
            return Self::Absent;
        }
        match parse(wire) {
            Some(value) => Self::Known(value),
            None => Self::Malformed(wire.clone()),
        }
    }

    pub fn value(&self) -> Option<&T> {
        match self {
            Self::Known(value) => Some(value),
            Self::Absent | Self::Malformed(_) => None,
        }
    }

    /// Preserve JSON equality for provenance checks against the provider.
    /// JSON indexing equated missing fields with null and compared malformed
    /// values exactly, while typed readers ignore both.
    pub fn matches_json(&self, other: &Value) -> bool
    where
        Value: PartialEq<T>,
    {
        match self {
            Self::Absent => other.is_null(),
            Self::Known(value) => other == value,
            Self::Malformed(wire) => wire == other,
        }
    }
}

impl CiDependencyEvidenceField<String> {
    fn string(wire: &Value) -> Self {
        Self::decode(wire, |value| value.as_str().map(str::to_owned))
    }

    pub fn as_str(&self) -> Option<&str> {
        self.value().map(String::as_str)
    }
}

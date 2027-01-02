//! The task-owned filing evidence carried from CI intake through pilot admission.
//!
//! Legacy step input is deliberately lenient. Decode its fields once, then
//! validate only when admission reaches each field, preserving refusal order.
//! Raw values are kept only for the verbatim `ref_kinds` and `head_branches`
//! echoes.

use orbit_engine::DispatchError;
use orbit_types::workflow::{CiEvidenceId, CiFailureRow};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Number, Value, json};

/// A fixed filing row. Snapshot details admission does not interpret stay opaque.
#[derive(Clone, PartialEq, Serialize)]
pub(crate) struct CiSweepFilingSource {
    pub(crate) run_id: CiSweepFilingScalar,
    pub(crate) job_id: CiSweepFilingScalar,
    pub(crate) workflow: CiSweepFilingScalar,
    pub(crate) failed_jobs: Value,
    pub(crate) actual_checkout_shas: Value,
}

impl CiSweepFilingSource {
    /// Project a fresh collected finding into the durable filing receipt.
    pub(crate) fn from_failure(row: &CiFailureRow) -> Self {
        Self {
            run_id: CiSweepFilingScalar::from_id(row.run.run_id.as_ref()),
            job_id: CiSweepFilingScalar::from_id(row.job_id.as_ref()),
            workflow: row
                .run
                .workflow
                .as_ref()
                .map_or(CiSweepFilingScalar::Opaque(Value::Null), |workflow| {
                    CiSweepFilingScalar::Text(workflow.clone())
                }),
            failed_jobs: serde_json::json!(row.failed_jobs),
            actual_checkout_shas: serde_json::json!(row.run.actual_checkout_shas),
        }
    }
}

/// Source identifiers preserve GitHub's numeric and textual spellings.
#[derive(Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum CiSweepFilingScalar {
    Text(String),
    Number(Number),
    Opaque(Value),
}

impl CiSweepFilingScalar {
    fn from_id(id: Option<&CiEvidenceId>) -> Self {
        match id {
            Some(CiEvidenceId::Number(number)) => Self::Number(number.clone()),
            Some(CiEvidenceId::Text(text)) => Self::Text(text.clone()),
            None => Self::Opaque(Value::Null),
        }
    }

    pub(crate) fn display(&self) -> String {
        match self {
            Self::Text(text) => text.trim().to_string(),
            Self::Number(number) => number.to_string(),
            Self::Opaque(_) => String::new(),
        }
    }
}

#[derive(Clone)]
pub(crate) enum CiSweepFilingRunUrlsError {
    NotArray,
    NonStringItem,
}

/// A landed operator cover disproven by a checkout containing the fix.
#[derive(Clone)]
pub(crate) struct FailedOperatorCover {
    pub(crate) task_id: String,
    pub(crate) cover: String,
    pub(crate) landed_commit: String,
    pub(crate) failure_key: String,
}

impl Serialize for FailedOperatorCover {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut row = serializer.serialize_struct("FailedOperatorCover", 5)?;
        row.serialize_field("task_id", &self.task_id)?;
        row.serialize_field("cover", &self.cover)?;
        row.serialize_field("landed_commit", &self.landed_commit)?;
        row.serialize_field("reason", "cover_did_not_hold")?;
        row.serialize_field("failure_key", &self.failure_key)?;
        row.end()
    }
}

/// A filing's identities and source evidence; validation remains admission-owned.
///
/// Field order is the filed JSON's key order.
#[derive(Clone, Default, Serialize)]
pub(crate) struct CiSweepFilingEvidence {
    pub(crate) task_id: String,
    pub(crate) failure_key: String,
    pub(crate) cluster_key: String,
    pub(crate) workflow: String,
    pub(crate) job: String,
    pub(crate) step: String,
    pub(crate) jobs: Vec<String>,
    pub(crate) tested_commit: String,
    pub(crate) sources: Vec<CiSweepFilingSource>,
    /// Copied run identifiers; no admission decision interprets these values.
    pub(crate) run_ids: Vec<Value>,
    pub(crate) run_urls: Vec<String>,
    pub(crate) ref_kinds: CiSweepFilingRefKinds,
    /// Echoed without interpretation, including malformed legacy values.
    pub(crate) head_branches: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) runner_os: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) os_tags: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) failed_covers: Option<Vec<FailedOperatorCover>>,
    #[serde(skip)]
    pub(crate) run_urls_error: Option<CiSweepFilingRunUrlsError>,
}

impl CiSweepFilingEvidence {
    pub(crate) fn with_ref_kinds(kinds: Vec<String>) -> Self {
        Self {
            ref_kinds: CiSweepFilingRefKinds::decode_legacy(json!(kinds)),
            ..Self::default()
        }
    }

    /// Lenient decoder for persisted step inputs; it never refuses. Keys admission
    /// never reads (`cluster_key`, `jobs`, `sources`, `run_ids`) are ignored.
    fn decode_legacy(raw: Value) -> Self {
        let text = |key| {
            raw.get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let (run_urls, run_urls_error) = match raw.get("run_urls").and_then(Value::as_array) {
            None => (Vec::new(), Some(CiSweepFilingRunUrlsError::NotArray)),
            Some(items) => match items
                .iter()
                .map(|item| item.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
            {
                Some(items) => (items, None),
                None => (Vec::new(), Some(CiSweepFilingRunUrlsError::NonStringItem)),
            },
        };
        Self {
            task_id: text("task_id"),
            failure_key: text("failure_key"),
            workflow: text("workflow"),
            job: text("job"),
            step: text("step"),
            tested_commit: text("tested_commit"),
            run_urls,
            ref_kinds: CiSweepFilingRefKinds::decode_legacy(
                raw.get("ref_kinds").cloned().unwrap_or_else(|| json!([])),
            ),
            head_branches: raw
                .get("head_branches")
                .cloned()
                .unwrap_or_else(|| json!([])),
            run_urls_error,
            // Opaque augmentations the sweep adds after decoding; admission never reads them.
            ..Self::default()
        }
    }

    pub(crate) fn release_head_failure(&self) -> bool {
        self.ref_kinds.release && !self.ref_kinds.integration
    }

    pub(crate) fn ref_kinds_echo(&self) -> &Value {
        &self.ref_kinds.echo
    }

    pub(crate) fn required_task_id(&self, action: &str) -> Result<&str, DispatchError> {
        required_filing_text(&self.task_id, "task_id", action)
    }

    pub(crate) fn required_failure_key(&self, action: &str) -> Result<&str, DispatchError> {
        required_filing_text(&self.failure_key, "failure_key", action)
    }

    pub(crate) fn required_tested_commit(&self, action: &str) -> Result<&str, DispatchError> {
        required_filing_text(&self.tested_commit, "tested_commit", action)
    }

    pub(crate) fn required_workflow(&self, action: &str) -> Result<&str, DispatchError> {
        required_filing_text(&self.workflow, "workflow", action)
    }

    pub(crate) fn required_job(&self, action: &str) -> Result<&str, DispatchError> {
        required_filing_text(&self.job, "job", action)
    }

    pub(crate) fn required_step(&self, action: &str) -> Result<&str, DispatchError> {
        required_filing_text(&self.step, "step", action)
    }

    pub(crate) fn required_run_urls(&self, action: &str) -> Result<&[String], DispatchError> {
        match self.run_urls_error {
            None => Ok(&self.run_urls),
            Some(CiSweepFilingRunUrlsError::NotArray) => Err(DispatchError::action_failed(
                action,
                "`run_urls` must be an array",
            )),
            Some(CiSweepFilingRunUrlsError::NonStringItem) => Err(DispatchError::action_failed(
                action,
                "`run_urls` must contain only strings",
            )),
        }
    }
}

impl<'de> Deserialize<'de> for CiSweepFilingEvidence {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Self::decode_legacy(Value::deserialize(deserializer)?))
    }
}

/// The only ref-kind distinction admission needs, alongside its verbatim echo.
#[derive(Clone, Default)]
pub(crate) struct CiSweepFilingRefKinds {
    echo: Value,
    release: bool,
    integration: bool,
}

impl CiSweepFilingRefKinds {
    fn decode_legacy(echo: Value) -> Self {
        let kinds = echo.as_array();
        let release =
            kinds.is_some_and(|kinds| kinds.iter().any(|kind| kind.as_str() == Some("release")));
        let integration = kinds.is_some_and(|kinds| {
            kinds
                .iter()
                .any(|kind| kind.as_str() == Some("integration"))
        });
        Self {
            echo,
            release,
            integration,
        }
    }
}

impl Serialize for CiSweepFilingRefKinds {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.echo.serialize(serializer)
    }
}

fn required_filing_text<'a>(
    text: &'a str,
    field: &str,
    action: &str,
) -> Result<&'a str, DispatchError> {
    let text = text.trim();
    if text.is_empty() {
        Err(DispatchError::action_failed(
            action,
            format!("`{field}` must be a non-empty string"),
        ))
    } else {
        Ok(text)
    }
}

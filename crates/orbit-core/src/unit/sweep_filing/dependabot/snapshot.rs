//! The repository security snapshot a sweep files from, decoded once.
//!
//! The host collector produces one envelope: a flat Dependabot family at the
//! top level (the original shape) with Code scanning and secret scanning
//! nested under their own keys. Filing reads that envelope through these
//! types; the wire shape, its defaults and the accepted older shapes are
//! decided here and nowhere else. Individual alert and pull request rows stay
//! as collected.

use orbit_common::OrbitError;
use serde_json::{Value, json};

/// Newest snapshot schema this filer understands. An absent version is the
/// original unversioned snapshot, read as version 1.
const SUPPORTED_SCHEMA_VERSION: u64 = 2;

const CAPABILITY_UNAVAILABLE: &str = "capability_unavailable";

/// What a family's repository renders as when the snapshot names none.
pub(super) const UNKNOWN_REPOSITORY: &str = "unknown repository";

/// One `dependabot_snapshot` envelope.
pub(super) struct SecurityAlertFilingSnapshot {
    /// `repository.full_name`, when the snapshot names one as a string.
    pub(super) repository: Option<String>,
    /// The envelope's own `collection_status`, when present as a string.
    collection_status: Option<String>,
    /// The flat, top-level Dependabot family.
    pub(super) dependabot: SecurityAlertFamilySnapshot,
    pub(super) code_scanning: SecurityAlertFamilySnapshot,
    pub(super) secret_scanning: SecurityAlertFamilySnapshot,
    /// Open Dependabot pull request rows, as collected.
    pub(super) open_dependabot_pull_requests: Vec<Value>,
}

impl SecurityAlertFilingSnapshot {
    /// Decode the action input's `dependabot_snapshot`, refusing an absent or
    /// non-object snapshot and one newer than this filer supports.
    pub(super) fn from_input(input: &Value) -> Result<Self, OrbitError> {
        let snapshot = input.get("dependabot_snapshot").ok_or_else(|| {
            OrbitError::InvalidInput(
                "file_dependabot_alert_tasks requires the `dependabot_snapshot` produced by collect_dependabot_alerts"
                    .to_string(),
            )
        })?;
        let Some(envelope) = snapshot.as_object() else {
            return Err(OrbitError::InvalidInput(
                "dependabot_snapshot must be an object".to_string(),
            ));
        };
        let version = envelope
            .get("schema_version")
            .and_then(Value::as_u64)
            .unwrap_or(1);
        if version > SUPPORTED_SCHEMA_VERSION {
            return Err(OrbitError::InvalidInput(format!(
                "security-alert snapshot schema version {version} is newer than supported version {SUPPORTED_SCHEMA_VERSION}"
            )));
        }

        let dependabot = SecurityAlertFamilySnapshot::flat(snapshot);
        let open_dependabot_pull_requests = if dependabot.report.collected {
            array(snapshot, "open_dependabot_pull_requests")
        } else {
            Vec::new()
        };
        Ok(Self {
            repository: envelope
                .get("repository")
                .and_then(|repository| repository.get("full_name"))
                .and_then(Value::as_str)
                .map(str::to_string),
            collection_status: string(snapshot, "collection_status"),
            dependabot,
            code_scanning: SecurityAlertFamilySnapshot::nested(envelope.get("code_scanning")),
            secret_scanning: SecurityAlertFamilySnapshot::nested(envelope.get("secret_scanning")),
            open_dependabot_pull_requests,
        })
    }

    /// The repository name prose and coverage keys use.
    pub(super) fn repository_name(&self) -> &str {
        self.repository.as_deref().unwrap_or(UNKNOWN_REPOSITORY)
    }

    /// The envelope's collection status, or one inferred from the flat
    /// family for a snapshot that predates it.
    pub(super) fn collection_outcome(&self) -> &str {
        match &self.collection_status {
            Some(status) => status,
            None if self.dependabot.report.collected => "partially_collected",
            None => CAPABILITY_UNAVAILABLE,
        }
    }

    /// The three family reports, in report order.
    pub(super) fn family_reports(&self) -> [(&'static str, &SecurityAlertFamilyReport); 3] {
        [
            ("dependabot", &self.dependabot.report),
            ("code_scanning", &self.code_scanning.report),
            ("secret_scanning", &self.secret_scanning.report),
        ]
    }

    /// The strongest finding outcome any family reports.
    pub(super) fn overall_finding_outcome(&self) -> &'static str {
        let reports = self.family_reports();
        let reports_outcome =
            |outcome: &str| reports.iter().any(|(_, report)| report.outcome == outcome);
        if reports_outcome("open_alerts") {
            "open_alerts"
        } else if reports_outcome("no_open_alerts") {
            "no_open_alerts"
        } else {
            CAPABILITY_UNAVAILABLE
        }
    }
}

/// One alert family of the envelope.
pub(super) struct SecurityAlertFamilySnapshot {
    pub(super) report: SecurityAlertFamilyReport,
    /// Open alert rows of a collected family; empty for one not collected.
    pub(super) open_alerts: Vec<Value>,
    /// The family's collection bounds. `None` when the key is absent, which
    /// renders no bounds section; an explicit `null` is kept and rendered.
    pub(super) truncation: Option<Value>,
}

impl SecurityAlertFamilySnapshot {
    /// The top-level Dependabot family. Its collection is inferred from
    /// whether it collected and whether any query failed.
    fn flat(snapshot: &Value) -> Self {
        let collected = snapshot.get("collected").and_then(Value::as_bool) == Some(true);
        let has_query_errors = snapshot
            .get("query_errors")
            .and_then(Value::as_array)
            .is_some_and(|errors| !errors.is_empty());
        let collection = match (collected, has_query_errors) {
            (false, _) => CAPABILITY_UNAVAILABLE,
            (true, true) => "partially_collected",
            (true, false) => "fully_collected",
        };
        Self::decode(snapshot, collected, collection.to_string())
    }

    /// A nested family. An absent or non-object family reads as one whose
    /// capability was unavailable.
    fn nested(family: Option<&Value>) -> Self {
        let family = family.unwrap_or(&Value::Null);
        let collected = family.get("collected").and_then(Value::as_bool) == Some(true);
        let collection = string(family, "collection_status")
            .unwrap_or_else(|| CAPABILITY_UNAVAILABLE.to_string());
        Self::decode(family, collected, collection)
    }

    fn decode(family: &Value, collected: bool, collection: String) -> Self {
        Self {
            report: SecurityAlertFamilyReport {
                collected,
                collection,
                outcome: string(family, "outcome_hint")
                    .unwrap_or_else(|| CAPABILITY_UNAVAILABLE.to_string()),
                capability: family.get("capability").cloned().unwrap_or(Value::Null),
            },
            open_alerts: if collected {
                array(family, "open_alerts")
            } else {
                Vec::new()
            },
            truncation: family.get("truncation").cloned(),
        }
    }
}

/// The per-family outcome a sweep reports under `family_outcomes`.
pub(super) struct SecurityAlertFamilyReport {
    pub(super) collected: bool,
    pub(super) collection: String,
    pub(super) outcome: String,
    /// The family's capability payload, `null` when absent.
    pub(super) capability: Value,
}

impl SecurityAlertFamilyReport {
    pub(super) fn to_json(&self) -> Value {
        json!({
            "collected": self.collected,
            "collection": self.collection,
            "outcome": self.outcome,
            "capability": self.capability,
        })
    }
}

fn string(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn array(value: &Value, key: &str) -> Vec<Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

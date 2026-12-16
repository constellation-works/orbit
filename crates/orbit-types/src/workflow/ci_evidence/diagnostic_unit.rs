//! Job- and step-bound CI diagnostic units and their wire decoders.

use serde::de::Deserializer;
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{MAX_BOUND_FAILURE_REGIONS_BYTES, MAX_BOUND_RUNNER_COMMAND_BYTES};

const RUNNER_COMMAND_KIND: &str = "runner_command";

const RUNNER_FAILURE_REGIONS_KIND: &str = "runner_failure_regions";

const OUTPUT_BLOCK_CUT_MARKER: &str = "[... output block cut;";

literal_enum! {
    /// How collection attributed the bound diagnostic's log lines to the
    /// job's failed step.
    CiStepAttribution {
        /// Every line carried `gh`'s unattributed step label (`UNKNOWN STEP`).
        Unattributed => "unattributed",
    }
}

/// One retained original-source byte range in a `runner_failure_regions` unit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CiFailureRegionByteRange {
    /// Zero-based byte offset in the pre-redaction source log.
    pub start_byte: u64,
    /// End-exclusive byte offset in the pre-redaction source log.
    pub end_byte: u64,
    /// Original source bytes retained from this range.
    pub retained_source_bytes: u64,
    /// Original source bytes omitted from this range.
    pub omitted_bytes: u64,
}

impl CiFailureRegionByteRange {
    /// The byte range as a JSON object in wire key order.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut entry = Map::new();
        entry.insert("start_byte".into(), Value::from(self.start_byte));
        entry.insert("end_byte".into(), Value::from(self.end_byte));
        entry.insert(
            "retained_source_bytes".into(),
            Value::from(self.retained_source_bytes),
        );
        entry.insert("omitted_bytes".into(), Value::from(self.omitted_bytes));
        Value::Object(entry)
    }
}

/// A complete runner command (`kind: "runner_command"`, `complete: true`)
/// bound to one failed job and one failed step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundCiRunnerCommand {
    /// Bound numeric job ID.
    pub job_id: u64,
    /// Bound failed step name.
    pub step: String,
    /// ANSI-stripped command text (non-empty, at most [`MAX_BOUND_RUNNER_COMMAND_BYTES`]).
    pub text: String,
    /// Byte length written at collection. `None` only when decoded from a
    /// snapshot that omitted `returned_bytes`.
    pub returned_bytes: Option<u64>,
    /// Optional step-attribution marker (omitted when named or raw fallback).
    pub step_attribution: Option<CiStepAttribution>,
}

/// Retained failure regions (`kind: "runner_failure_regions"`,
/// `complete: false`, `command_complete: true`, `selection_complete: true`)
/// bound to one failed job and one failed step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundCiFailureRegions {
    /// Bound numeric job ID.
    pub job_id: u64,
    /// Bound failed step name.
    pub step: String,
    /// Selected failure-region text (non-empty, at most [`MAX_BOUND_FAILURE_REGIONS_BYTES`]).
    pub text: String,
    /// Byte length of `text` (`returned_bytes == text.len()`).
    pub returned_bytes: u64,
    /// Total scanned command bytes (`retained_source_bytes + omitted_bytes`).
    pub command_bytes: u64,
    /// Source bytes retained (`> 0`).
    pub retained_source_bytes: u64,
    /// Source bytes omitted (`> 0`).
    pub omitted_bytes: u64,
    /// Assertion payload bytes omitted (`<= omitted_bytes`).
    pub assertion_payload_omitted_bytes: u64,
    /// Count of recognized failure anchors (`> 0`).
    pub failure_anchor_count: u64,
    /// Original pre-redaction byte ranges when supplied by nextest region extraction.
    pub byte_ranges: Option<Vec<CiFailureRegionByteRange>>,
    /// Optional step-attribution marker (omitted when named or raw fallback).
    pub step_attribution: Option<CiStepAttribution>,
}

impl BoundCiFailureRegions {
    /// Whether any retained output block was cut short of its end.
    #[must_use]
    pub fn has_cut_block(&self) -> bool {
        self.text.contains(OUTPUT_BLOCK_CUT_MARKER)
    }
}

/// A CI log diagnostic bound to one failed job and one failed step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundCiDiagnosticUnit {
    /// A complete runner command (`kind: "runner_command"`).
    RunnerCommand(BoundCiRunnerCommand),
    /// Retained failure regions from a completely scanned command
    /// (`kind: "runner_failure_regions"`).
    FailureRegions(BoundCiFailureRegions),
}

impl BoundCiDiagnosticUnit {
    /// Construct a bound complete runner-command diagnostic unit.
    ///
    /// Returns `None` when `step` or `text` is blank, or when `text` exceeds
    /// [`MAX_BOUND_RUNNER_COMMAND_BYTES`].
    #[must_use]
    pub fn runner_command(
        job_id: u64,
        step: impl Into<String>,
        text: impl Into<String>,
    ) -> Option<Self> {
        let step = step.into();
        let text = text.into();
        if step.trim().is_empty()
            || text.trim().is_empty()
            || text.len() > MAX_BOUND_RUNNER_COMMAND_BYTES
        {
            return None;
        }
        let returned_bytes = text.len() as u64;
        Some(Self::RunnerCommand(BoundCiRunnerCommand {
            job_id,
            step,
            text,
            returned_bytes: Some(returned_bytes),
            step_attribution: None,
        }))
    }

    /// Bind an unbound `failure_regions` JSON object from the log reader to
    /// one failed job and step, validating completeness and omission
    /// accounting.
    #[must_use]
    pub fn from_raw_failure_regions(
        raw: &Value,
        job_id: u64,
        step: impl Into<String>,
    ) -> Option<Self> {
        if !raw.is_object() {
            return None;
        }
        let parsed = WireRawFailureRegions::deserialize(raw).ok()?;
        let regions = parsed.regions.into_bound(job_id, step.into(), None).ok()?;
        Some(Self::FailureRegions(regions))
    }

    fn try_from_wire(value: &Value) -> Result<Self, &'static str> {
        if !value.is_object() {
            return Err("bound diagnostic unit must be a JSON object");
        }
        let parsed = WireBoundDiagnosticUnit::deserialize(value)
            .map_err(|_| "invalid bound diagnostic unit")?;
        match parsed {
            WireBoundDiagnosticUnit::RunnerCommand {
                complete,
                text,
                returned_bytes,
                step_attribution,
                job_id,
                step,
            } => {
                if !complete {
                    return Err("runner_command diagnostic unit must have complete=true");
                }
                if step.trim().is_empty() {
                    return Err("diagnostic unit step must be non-empty");
                }
                if text.trim().is_empty() || text.len() > MAX_BOUND_RUNNER_COMMAND_BYTES {
                    return Err("runner_command text must be non-empty and within 256 KiB");
                }
                Ok(Self::RunnerCommand(BoundCiRunnerCommand {
                    job_id,
                    step,
                    text,
                    returned_bytes,
                    step_attribution,
                }))
            }
            WireBoundDiagnosticUnit::RunnerFailureRegions {
                regions,
                step_attribution,
                job_id,
                step,
            } => regions
                .into_bound(job_id, step, step_attribution)
                .map(Self::FailureRegions),
        }
    }

    /// Decode a snapshot failure row's `diagnostic_unit` value once at filing
    /// intake, distinguishing absent units, valid bound units, malformed
    /// `runner_failure_regions`, and other invalid values.
    #[must_use]
    pub fn decode_snapshot(value: Option<&Value>) -> DecodedCiDiagnosticUnit {
        let Some(value) = value else {
            return DecodedCiDiagnosticUnit::Absent;
        };
        if value.is_null() {
            return DecodedCiDiagnosticUnit::Absent;
        }
        if !value.is_object() {
            return DecodedCiDiagnosticUnit::Invalid;
        }
        let is_regions = WireDiagnosticKindProbe::deserialize(value)
            .ok()
            .and_then(|probe| probe.unit_kind)
            .is_some();
        match Self::try_from_wire(value) {
            Ok(unit) => DecodedCiDiagnosticUnit::Bound(unit),
            Err(_) if is_regions => DecodedCiDiagnosticUnit::InvalidFailureRegions,
            Err(_) => DecodedCiDiagnosticUnit::Invalid,
        }
    }

    /// Record step attribution on this bound unit.
    #[must_use]
    pub fn with_step_attribution(mut self, attribution: CiStepAttribution) -> Self {
        match &mut self {
            Self::RunnerCommand(command) => command.step_attribution = Some(attribution),
            Self::FailureRegions(regions) => regions.step_attribution = Some(attribution),
        }
        self
    }

    /// Bound numeric job ID.
    #[must_use]
    pub fn job_id(&self) -> u64 {
        match self {
            Self::RunnerCommand(command) => command.job_id,
            Self::FailureRegions(regions) => regions.job_id,
        }
    }

    /// Bound failed step name.
    #[must_use]
    pub fn step(&self) -> &str {
        match self {
            Self::RunnerCommand(command) => &command.step,
            Self::FailureRegions(regions) => &regions.step,
        }
    }

    /// Selected diagnostic text.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::RunnerCommand(command) => &command.text,
            Self::FailureRegions(regions) => &regions.text,
        }
    }

    /// Recorded step attribution, when present.
    #[must_use]
    pub fn step_attribution(&self) -> Option<&CiStepAttribution> {
        match self {
            Self::RunnerCommand(command) => command.step_attribution.as_ref(),
            Self::FailureRegions(regions) => regions.step_attribution.as_ref(),
        }
    }

    /// Whether this diagnostic is bound to the exact job ID and step name.
    #[must_use]
    pub fn matches_binding(&self, job_id: u64, step: &str) -> bool {
        self.job_id() == job_id && self.step() == step
    }

    /// Borrow the failure-regions payload when this unit is
    /// [`Self::FailureRegions`].
    #[must_use]
    pub fn as_failure_regions(&self) -> Option<&BoundCiFailureRegions> {
        match self {
            Self::RunnerCommand(_) => None,
            Self::FailureRegions(regions) => Some(regions),
        }
    }

    /// The unit as a JSON object in wire key order.
    #[must_use]
    pub fn to_json(&self) -> Value {
        let mut entry = Map::new();
        match self {
            Self::RunnerCommand(command) => {
                entry.insert("kind".into(), Value::from(RUNNER_COMMAND_KIND));
                entry.insert("complete".into(), Value::Bool(true));
                entry.insert("text".into(), Value::from(command.text.as_str()));
                if let Some(returned_bytes) = command.returned_bytes {
                    entry.insert("returned_bytes".into(), Value::from(returned_bytes));
                }
                if let Some(attribution) = &command.step_attribution {
                    entry.insert("step_attribution".into(), Value::from(attribution.as_str()));
                }
                entry.insert("job_id".into(), Value::from(command.job_id));
                entry.insert("step".into(), Value::from(command.step.as_str()));
            }
            Self::FailureRegions(regions) => {
                entry.insert("kind".into(), Value::from(RUNNER_FAILURE_REGIONS_KIND));
                entry.insert("complete".into(), Value::Bool(false));
                entry.insert("command_complete".into(), Value::Bool(true));
                entry.insert("selection_complete".into(), Value::Bool(true));
                entry.insert("text".into(), Value::from(regions.text.as_str()));
                entry.insert("returned_bytes".into(), Value::from(regions.returned_bytes));
                entry.insert("command_bytes".into(), Value::from(regions.command_bytes));
                entry.insert(
                    "retained_source_bytes".into(),
                    Value::from(regions.retained_source_bytes),
                );
                entry.insert("omitted_bytes".into(), Value::from(regions.omitted_bytes));
                entry.insert(
                    "assertion_payload_omitted_bytes".into(),
                    Value::from(regions.assertion_payload_omitted_bytes),
                );
                entry.insert(
                    "failure_anchor_count".into(),
                    Value::from(regions.failure_anchor_count),
                );
                if let Some(byte_ranges) = &regions.byte_ranges {
                    entry.insert(
                        "byte_ranges".into(),
                        Value::Array(
                            byte_ranges
                                .iter()
                                .map(CiFailureRegionByteRange::to_json)
                                .collect(),
                        ),
                    );
                }
                if let Some(attribution) = &regions.step_attribution {
                    entry.insert("step_attribution".into(), Value::from(attribution.as_str()));
                }
                entry.insert("job_id".into(), Value::from(regions.job_id));
                entry.insert("step".into(), Value::from(regions.step.as_str()));
            }
        }
        Value::Object(entry)
    }
}

impl Serialize for BoundCiDiagnosticUnit {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for BoundCiDiagnosticUnit {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Self::try_from_wire(&value).map_err(serde::de::Error::custom)
    }
}

/// Result of decoding one snapshot failure row's `diagnostic_unit` field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecodedCiDiagnosticUnit {
    /// Absent key or explicit `null` (legacy snapshots and runs where no unit
    /// was bound).
    Absent,
    /// A structurally valid, self-consistent bound diagnostic unit.
    Bound(BoundCiDiagnosticUnit),
    /// A `runner_failure_regions` payload that failed completeness, omission
    /// accounting, size, text, or binding-field validation.
    InvalidFailureRegions,
    /// Any other malformed or non-actionable `diagnostic_unit` value.
    Invalid,
}

impl DecodedCiDiagnosticUnit {
    /// The decoded bound unit, when valid.
    #[must_use]
    pub fn as_bound(&self) -> Option<&BoundCiDiagnosticUnit> {
        match self {
            Self::Bound(unit) => Some(unit),
            Self::Absent | Self::InvalidFailureRegions | Self::Invalid => None,
        }
    }

    /// Whether the snapshot carried a `runner_failure_regions` diagnostic unit
    /// (valid or malformed), so invalid regions cannot silently fall back to
    /// an untruncated display excerpt.
    #[must_use]
    pub fn is_failure_regions(&self) -> bool {
        matches!(
            self,
            Self::Bound(BoundCiDiagnosticUnit::FailureRegions(_)) | Self::InvalidFailureRegions
        )
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WireFailureRegionsTag {
    RunnerFailureRegions,
}

#[derive(Deserialize)]
struct WireDiagnosticKindProbe {
    #[serde(default, rename = "kind")]
    unit_kind: Option<WireFailureRegionsTag>,
}

#[derive(Deserialize)]
struct WireRawFailureRegions {
    #[serde(rename = "kind")]
    _unit_kind: WireFailureRegionsTag,
    #[serde(flatten)]
    regions: WireFailureRegionsFields,
}

#[derive(Deserialize)]
struct WireFailureRegionsFields {
    complete: bool,
    command_complete: bool,
    selection_complete: bool,
    text: String,
    returned_bytes: u64,
    command_bytes: u64,
    retained_source_bytes: u64,
    omitted_bytes: u64,
    assertion_payload_omitted_bytes: u64,
    failure_anchor_count: u64,
    #[serde(default)]
    byte_ranges: Option<Vec<CiFailureRegionByteRange>>,
}

impl WireFailureRegionsFields {
    fn into_bound(
        self,
        job_id: u64,
        step: String,
        step_attribution: Option<CiStepAttribution>,
    ) -> Result<BoundCiFailureRegions, &'static str> {
        if self.complete {
            return Err("failure regions must have complete=false");
        }
        if !self.command_complete || !self.selection_complete {
            return Err(
                "failure regions must have command_complete=true and selection_complete=true",
            );
        }
        if step.trim().is_empty() {
            return Err("diagnostic unit step must be non-empty");
        }
        if self.text.trim().is_empty() || self.text.len() > MAX_BOUND_FAILURE_REGIONS_BYTES {
            return Err("failure regions text must be non-empty and within 64 KiB");
        }
        if self.returned_bytes != self.text.len() as u64 {
            return Err("failure regions returned_bytes must match text length");
        }
        if self.retained_source_bytes == 0 || self.omitted_bytes == 0 {
            return Err("failure regions must retain and omit nonzero source bytes");
        }
        if self.retained_source_bytes.checked_add(self.omitted_bytes) != Some(self.command_bytes) {
            return Err("failure regions retained and omitted bytes must sum to command_bytes");
        }
        if self.assertion_payload_omitted_bytes > self.omitted_bytes {
            return Err("assertion_payload_omitted_bytes cannot exceed omitted_bytes");
        }
        if self.failure_anchor_count == 0 {
            return Err("failure regions must retain at least one failure anchor");
        }
        Ok(BoundCiFailureRegions {
            job_id,
            step,
            text: self.text,
            returned_bytes: self.returned_bytes,
            command_bytes: self.command_bytes,
            retained_source_bytes: self.retained_source_bytes,
            omitted_bytes: self.omitted_bytes,
            assertion_payload_omitted_bytes: self.assertion_payload_omitted_bytes,
            failure_anchor_count: self.failure_anchor_count,
            byte_ranges: self.byte_ranges,
            step_attribution,
        })
    }
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum WireBoundDiagnosticUnit {
    RunnerCommand {
        complete: bool,
        text: String,
        #[serde(default)]
        returned_bytes: Option<u64>,
        #[serde(default)]
        step_attribution: Option<CiStepAttribution>,
        job_id: u64,
        step: String,
    },
    RunnerFailureRegions {
        #[serde(flatten)]
        regions: WireFailureRegionsFields,
        #[serde(default)]
        step_attribution: Option<CiStepAttribution>,
        job_id: u64,
        step: String,
    },
}

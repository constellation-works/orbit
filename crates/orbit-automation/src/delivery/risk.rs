//! Deterministic path-based security risk classification for frozen deliveries.
//!
//! Trust boundaries always take precedence over explicit low-risk allowlists,
//! and any path matching neither fails closed as [`SecurityBoundary::Unmapped`].
//! Built-in matchers are compiled once per process so low-risk batches incur
//! minimal classification overhead.

use orbit_common::fs::path_filter::PathFilter;
use orbit_types::workflow::automation::{
    BatchSecurityScope, CommitSecurityCoverage, Delivery, DeliveryRiskClassification,
    SecurityBoundary, SecurityRiskLevel, SecurityRiskPolicy, UNATTRIBUTED_MANUAL_COMMIT,
};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use crate::AutomationError;

const AUTHORITY_PATTERNS: &[&str] = &[
    "**/auth/**",
    "**/*auth*",
    "**/*auth*/**",
    "**/rbac/**",
    "**/*rbac*",
    "**/*rbac*/**",
    "**/permission*/**",
    "**/*permission*",
    "**/role*/**",
    "**/*role*",
    "**/room*/**",
    "**/*room*",
    "**/policy/**",
    "**/*policy*",
    "**/*policy*/**",
    "**/governance/**",
    "**/access*/**",
    "**/*access*",
    "**/*acl*",
    "**/claim/**",
    "**/*claim*",
    "**/*claim*/**",
    "**/grant*/**",
    "**/*grant*",
    "**/approval*/**",
    "**/*approval*",
    "**/ownership*",
    "**/session*/**",
    "**/*session*",
];

const SECRET_HANDLING_PATTERNS: &[&str] = &[
    "**/secrets/**",
    "**/*secret*",
    "**/*secret*/**",
    "**/tokens/**",
    "**/*token*",
    "**/*token*/**",
    "**/credentials/**",
    "**/*credential*",
    "**/*credential*/**",
    "**/redaction/**",
    "**/*redact*",
    "**/*redact*/**",
    "**/*password*",
    "**/*passwd*",
    "**/*apikey*",
    "**/*api_key*",
    "**/.env*",
    "**/env.rs",
    "**/environment.rs",
    "**/*env_pass*",
    // Shipped procedures and operational playbooks that may handle tokens/credentials.
    "**/skills/**",
    "**/runbooks/**",
    "**/procedures/**",
    "**/assets/auto_tasks/**",
    "**/assets/activities/**",
    "**/assets/routines/**",
];

const INSTALLER_PATTERNS: &[&str] = &[
    "**/install*/**",
    "**/*install*",
    "**/update*/**",
    "**/*update*",
    "**/upgrade*/**",
    "**/*upgrade*",
    "**/release/**",
    "**/releasing.md",
    "**/packaging/**",
    "**/homebrew/**",
    "**/formula/**",
    "**/.github/workflows/**",
    "**/.github/actions/**",
    "**/*checksum*",
    "**/*provenance*",
    "**/*sbom*",
    "**/*signing*",
    "**/cargo.lock",
    "**/package-lock.json",
    "**/pnpm-lock.yaml",
    "**/yarn.lock",
    "**/dockerfile*",
    "**/makefile",
];

const COMMAND_EXECUTION_PATTERNS: &[&str] = &[
    "**/exec/**",
    "**/*exec*",
    "**/*exec*/**",
    "**/*spawn*",
    "**/*subprocess*",
    "**/*process*",
    "**/*command*",
    "**/*shell*",
    "**/*argv*",
    "**/sandbox/**",
    "**/*sandbox*",
    "**/*sandbox*/**",
    "**/*landlock*",
    "**/*supervise*",
    "**/*supervise*/**",
    "**/cli_runner/**",
    "**/*runner*",
    "**/*.sh",
    "**/*.bash",
    "**/*.zsh",
    "**/*.ps1",
];

const GENERATED_CONTEXT_PATTERNS: &[&str] = &[
    "**/context/**",
    "**/*context*",
    "**/*context*/**",
    "**/prompts/**",
    "**/*prompt*",
    "**/templates/**",
    "**/*template*",
    "**/agents.md",
    "**/claude.md",
    "**/.agents/**",
    "**/.claude/**",
    "**/skills/**",
    "**/instructions/**",
    "**/directives/**",
    "**/canon/**",
    "**/standards/**",
    "**/*brief*",
    "**/memory/**",
    "**/memories/**",
    "**/*render*",
    "**/assets/auto_tasks/**",
    "**/assets/activities/**",
    "**/assets/routines/**",
];

const DEFAULT_LOW_RISK_PATTERNS: &[&str] = &[
    "**/readme.md",
    "**/changelog.md",
    "**/license*",
    "docs/**",
    "!docs/standards/**",
    "website/**",
    "**/*.css",
    "**/*.svg",
    "**/*.png",
    "**/*.jpg",
    "**/*.jpeg",
    "**/*.gif",
    "**/*.ico",
    "**/*.txt",
    "**/benches/**",
];

/// Compiled built-in matchers cached once per process.
struct BuiltinMatchers {
    boundaries: BTreeMap<SecurityBoundary, PathFilter>,
    low_risk: PathFilter,
}

/// Compiled risk classifier combining built-in trust boundaries with optional
/// workspace policy extensions.
pub struct SecurityRiskClassifier {
    builtin: &'static BuiltinMatchers,
    extra_boundaries: BTreeMap<SecurityBoundary, PathFilter>,
    extra_low_risk: Option<PathFilter>,
}

impl SecurityRiskClassifier {
    /// Compile a classifier for `policy`, rejecting invalid relative globs.
    pub fn compile(policy: Option<&SecurityRiskPolicy>) -> Result<Self, AutomationError> {
        let builtin = builtin_matchers()?;
        let mut extra_boundaries = BTreeMap::new();
        let mut extra_low_risk = None;

        if let Some(policy) = policy {
            policy.validate().map_err(orbit_common::OrbitError::from)?;

            for (boundary, patterns) in &policy.boundaries {
                if patterns.is_empty() {
                    continue;
                }
                let lowered = patterns
                    .iter()
                    .map(|p| p.trim().to_ascii_lowercase())
                    .collect::<Vec<_>>();
                let filter =
                    PathFilter::new(&format!("security_policy.boundaries.{boundary}"), &lowered)?;
                extra_boundaries.insert(*boundary, filter);
            }

            if !policy.low_risk_paths.is_empty() {
                let lowered = policy
                    .low_risk_paths
                    .iter()
                    .map(|p| p.trim().to_ascii_lowercase())
                    .collect::<Vec<_>>();
                extra_low_risk = Some(PathFilter::new("security_policy.low_risk_paths", &lowered)?);
            }
        }

        Ok(Self {
            builtin,
            extra_boundaries,
            extra_low_risk,
        })
    }

    /// Classify one changed path.
    ///
    /// Returns matched named trust boundaries (empty when none matched) and
    /// whether the path matched an explicit low-risk allowlist.
    #[must_use]
    pub fn classify_path(&self, path: &str) -> (Vec<SecurityBoundary>, bool) {
        let normalized = path.trim().replace('\\', "/").to_ascii_lowercase();
        if normalized.is_empty() {
            return (Vec::new(), false);
        }

        let builtin = self.builtin;
        let mut matched = Vec::new();
        for &boundary in SecurityBoundary::NAMED {
            let hits_builtin = builtin
                .boundaries
                .get(&boundary)
                .is_some_and(|filter| filter.matches(&normalized));
            let hits_extra = self
                .extra_boundaries
                .get(&boundary)
                .is_some_and(|filter| filter.matches(&normalized));
            if hits_builtin || hits_extra {
                matched.push(boundary);
            }
        }

        if !matched.is_empty() {
            return (matched, false);
        }

        let is_low_risk = builtin.low_risk.matches(&normalized)
            || self
                .extra_low_risk
                .as_ref()
                .is_some_and(|filter| filter.matches(&normalized));

        (Vec::new(), is_low_risk)
    }

    /// Classify one delivery from its verified `--no-renames` changed paths.
    ///
    /// Missing or empty changed paths fail closed as [`SecurityRiskLevel::Unmapped`]
    /// so an omitted diff can never downgrade a change to low risk.
    #[must_use]
    pub fn classify_delivery(
        &self,
        delivery: &Delivery,
        changed_paths: Option<&[String]>,
    ) -> DeliveryRiskClassification {
        let mut boundaries = BTreeSet::new();
        let mut boundary_paths: BTreeMap<SecurityBoundary, BTreeSet<String>> = BTreeMap::new();
        let mut unmapped_paths = BTreeSet::new();

        let paths = changed_paths.unwrap_or(&[]);
        if paths.is_empty() {
            // Fail closed: a tree-changing delivery whose paths were unavailable
            // cannot be marked low risk.
            boundaries.insert(SecurityBoundary::Unmapped);
            return DeliveryRiskClassification {
                delivery: delivery.key.clone(),
                commits: delivery.commits.clone(),
                before: delivery.before.clone(),
                after: delivery.after.clone(),
                risk: SecurityRiskLevel::Unmapped,
                boundaries: boundaries.into_iter().collect(),
                boundary_paths: BTreeMap::new(),
                unmapped_paths: Vec::new(),
                unattributed: delivery.unattributed.clone(),
            };
        }

        for path in paths {
            let (matched, is_low_risk) = self.classify_path(path);
            if !matched.is_empty() {
                for boundary in matched {
                    boundaries.insert(boundary);
                    boundary_paths
                        .entry(boundary)
                        .or_default()
                        .insert(path.clone());
                }
            } else if !is_low_risk {
                boundaries.insert(SecurityBoundary::Unmapped);
                boundary_paths
                    .entry(SecurityBoundary::Unmapped)
                    .or_default()
                    .insert(path.clone());
                unmapped_paths.insert(path.clone());
            }
        }

        let risk = if boundaries
            .iter()
            .any(|boundary| *boundary != SecurityBoundary::Unmapped)
        {
            SecurityRiskLevel::TrustBoundary
        } else if boundaries.contains(&SecurityBoundary::Unmapped) {
            SecurityRiskLevel::Unmapped
        } else {
            SecurityRiskLevel::LowRisk
        };

        DeliveryRiskClassification {
            delivery: delivery.key.clone(),
            commits: delivery.commits.clone(),
            before: delivery.before.clone(),
            after: delivery.after.clone(),
            risk,
            boundaries: boundaries.into_iter().collect(),
            boundary_paths: boundary_paths
                .into_iter()
                .map(|(boundary, set)| (boundary, set.into_iter().collect()))
                .collect(),
            unmapped_paths: unmapped_paths.into_iter().collect(),
            unattributed: delivery.unattributed.clone(),
        }
    }
}

fn builtin_matchers() -> Result<&'static BuiltinMatchers, AutomationError> {
    static BUILTIN: OnceLock<Result<BuiltinMatchers, String>> = OnceLock::new();
    BUILTIN
        .get_or_init(|| {
            let mut boundaries = BTreeMap::new();
            for (boundary, patterns) in [
                (SecurityBoundary::Authority, AUTHORITY_PATTERNS),
                (SecurityBoundary::SecretHandling, SECRET_HANDLING_PATTERNS),
                (SecurityBoundary::Installers, INSTALLER_PATTERNS),
                (
                    SecurityBoundary::CommandExecution,
                    COMMAND_EXECUTION_PATTERNS,
                ),
                (
                    SecurityBoundary::GeneratedContext,
                    GENERATED_CONTEXT_PATTERNS,
                ),
            ] {
                let owned = patterns
                    .iter()
                    .map(|p| (*p).to_string())
                    .collect::<Vec<_>>();
                let filter = PathFilter::new(boundary.as_str(), &owned).map_err(|error| {
                    format!("built-in security boundary patterns invalid: {error}")
                })?;
                boundaries.insert(boundary, filter);
            }
            let low_risk_owned = DEFAULT_LOW_RISK_PATTERNS
                .iter()
                .map(|p| (*p).to_string())
                .collect::<Vec<_>>();
            let low_risk = PathFilter::new("security_policy.default_low_risk", &low_risk_owned)
                .map_err(|error| format!("built-in low-risk patterns invalid: {error}"))?;
            Ok(BuiltinMatchers {
                boundaries,
                low_risk,
            })
        })
        .as_ref()
        .map_err(|error| AutomationError::Evidence(error.clone()))
}

/// Validate a trigger's optional security policy globs before evaluating.
pub fn validate_policy(policy: Option<&SecurityRiskPolicy>) -> Result<(), AutomationError> {
    SecurityRiskClassifier::compile(policy).map(|_| ())
}

/// Build the frozen [`BatchSecurityScope`] for a candidate prefix of deliveries
/// and commits. Any delivery or commit missing a persisted classification fails
/// closed as [`SecurityRiskLevel::Unmapped`].
#[must_use]
pub(super) fn build_batch_scope(
    deliveries: &[Delivery],
    commits: &[String],
    classifications: &BTreeMap<String, DeliveryRiskClassification>,
) -> BatchSecurityScope {
    let mut delivery_records = Vec::with_capacity(deliveries.len());
    let mut affected = BTreeSet::new();
    let mut risk_level = SecurityRiskLevel::LowRisk;
    let mut commit_lookup: BTreeMap<&str, &DeliveryRiskClassification> = BTreeMap::new();

    for delivery in deliveries {
        let classified = classifications
            .get(&delivery.key)
            .cloned()
            .unwrap_or_else(|| DeliveryRiskClassification {
                delivery: delivery.key.clone(),
                commits: delivery.commits.clone(),
                before: delivery.before.clone(),
                after: delivery.after.clone(),
                risk: SecurityRiskLevel::Unmapped,
                boundaries: vec![SecurityBoundary::Unmapped],
                boundary_paths: BTreeMap::new(),
                unmapped_paths: Vec::new(),
                unattributed: delivery.unattributed.clone(),
            });
        risk_level = risk_level.max(classified.risk);
        for boundary in &classified.boundaries {
            affected.insert(*boundary);
        }
        delivery_records.push(classified);
    }

    for record in &delivery_records {
        for sha in &record.commits {
            commit_lookup.insert(sha.as_str(), record);
        }
    }

    let mut commit_records = Vec::with_capacity(commits.len());
    for sha in commits {
        if let Some(record) = commit_lookup.get(sha.as_str()) {
            commit_records.push(CommitSecurityCoverage {
                commit: sha.clone(),
                delivery: record.delivery.clone(),
                risk: record.risk,
                boundaries: record.boundaries.clone(),
                unattributed: record.unattributed.clone(),
            });
        } else {
            // An unattributed commit inside the frozen range that belonged to
            // no delivery fails closed so it cannot evade security coverage.
            affected.insert(SecurityBoundary::Unmapped);
            risk_level = risk_level.max(SecurityRiskLevel::Unmapped);
            commit_records.push(CommitSecurityCoverage {
                commit: sha.clone(),
                delivery: format!("commit:unattributed:{sha}"),
                risk: SecurityRiskLevel::Unmapped,
                boundaries: vec![SecurityBoundary::Unmapped],
                unattributed: Some(UNATTRIBUTED_MANUAL_COMMIT.into()),
            });
        }
    }

    BatchSecurityScope {
        risk_level,
        affected_boundaries: affected.into_iter().collect(),
        deliveries: delivery_records,
        commits: commit_records,
    }
}

use orbit_common::OrbitError;
use orbit_common::protocol::yaml::parse_policy_resource;
use orbit_store::{FileStore, PolicyDefDirs};
use orbit_types::policy::{
    DEFAULT_POLICY_NAME, PolicyDef, PolicyTimestamp, RuleOverlap, STOCK_DOTENV_SIDECAR_ANNOTATION,
    modify_deny_overlaps_exception, normalize_policy_rule,
};
use orbit_types::resource::ResourceKind;
use std::time::SystemTime;

pub(crate) const DEFAULT_POLICY_FILES: &[(&str, &str)] = &[(
    DEFAULT_POLICY_NAME,
    include_str!("../../assets/policies/default.yaml"),
)];

pub(crate) struct PolicySeedOutcome {
    pub(crate) refreshed: usize,
    pub(crate) warnings: Vec<String>,
}

#[derive(Clone, Copy)]
enum RuleSection {
    DenyRead,
    DenyModify,
}

impl RuleSection {
    fn label(self) -> &'static str {
        match self {
            Self::DenyRead => "denyRead",
            Self::DenyModify => "denyModify",
        }
    }

    fn rules_mut(self, policy: &mut PolicyDef) -> &mut Vec<String> {
        match self {
            Self::DenyRead => &mut policy.deny_read,
            Self::DenyModify => &mut policy.deny_modify,
        }
    }
}

pub(crate) fn seed_default_policies(
    store: &FileStore<PolicyDefDirs>,
    overwrite: bool,
) -> Result<PolicySeedOutcome, OrbitError> {
    store.write(|tx| {
        let store = tx.policy_def();
        seed_in(&store, overwrite)
    })
}

fn seed_in(
    store: &orbit_store::PolicyDefRepository<'_, orbit_store::FileTx<'_, PolicyDefDirs>>,
    overwrite: bool,
) -> Result<PolicySeedOutcome, OrbitError> {
    let now = PolicyTimestamp::try_from(SystemTime::now())?;
    let mut refreshed = 0;
    let mut warnings = Vec::new();
    for (name, raw) in DEFAULT_POLICY_FILES {
        let shipped = parse_default_policy(name, raw, now)?;
        match store.get(name)? {
            Some(existing) if !overwrite => {
                let exact_older_stock = shipped.skip_rustdoc_env_pages
                    && !existing.skip_rustdoc_env_pages
                    && store.primary_matches_unannotated_render(&existing)?;
                let (merged, policy_warnings) =
                    merge_shipped_policy_defaults(existing, exact_older_stock, &shipped, now);
                for warning in &policy_warnings {
                    tracing::warn!(
                        target: "orbit.core.bootstrap",
                        policy = %name,
                        "{warning}"
                    );
                }
                warnings.extend(policy_warnings);
                if let Some(merged) = merged {
                    // A merge rewrite strips YAML comments (and empty
                    // `annotations: {}`). `primary_matches_unannotated_render`
                    // also matches any canonical unannotated file, including
                    // one with custom rules, profiles, a custom description,
                    // or reordered rules. Either kind of non-stock rewrite
                    // must record `orbit.stock-dotenv-sidecars: "0"` when the
                    // key is absent, or a later run can turn the exception on.
                    // An exact older stock file whose merged body matches the
                    // shipped default keeps the upgrade path and is not stamped.
                    let stock_upgrade_candidate =
                        exact_older_stock && shipped_content_matches(&merged, &shipped);
                    let fallback_annotations = if shipped.skip_rustdoc_env_pages
                        && !merged.skip_rustdoc_env_pages
                        && !stock_upgrade_candidate
                    {
                        &[(STOCK_DOTENV_SIDECAR_ANNOTATION, "0")][..]
                    } else {
                        &[]
                    };
                    store.put_preserving_metadata(&merged, fallback_annotations)?;
                    refreshed += 1;
                }
            }
            _ => {
                store.put(&shipped)?;
                refreshed += 1;
            }
        }
    }
    Ok(PolicySeedOutcome {
        refreshed,
        warnings,
    })
}

/// Additive merge of shipped deny rules and modify exceptions into an existing
/// default policy.
///
/// Operator-added rules and profile bodies stay in place. The stock rustdoc
/// `Env` exception is switched on only when the on-disk file is byte-for-byte
/// what an older Orbit wrote and the policy body matches the shipped default.
/// Shipped `!` modify exceptions that an
/// operator-authored deny rule covers, overlaps, or may overlap are skipped
/// with a warning; missing shipped rules that fail validation against an
/// operator profile are also skipped with a warning so other valid shipped
/// rules are still added.
fn merge_shipped_policy_defaults(
    mut existing: PolicyDef,
    exact_older_stock: bool,
    shipped: &PolicyDef,
    now: PolicyTimestamp,
) -> (Option<PolicyDef>, Vec<String>) {
    if exact_older_stock && shipped_content_matches(&existing, shipped) {
        existing.skip_rustdoc_env_pages = true;
        existing.updated_at = Some(now);
        if existing.validate().is_ok() {
            return (Some(existing), Vec::new());
        }
    }

    let mut warnings = Vec::new();
    let deny_read_changed = merge_rule_list(
        &mut existing,
        RuleSection::DenyRead,
        &shipped.deny_read,
        &[],
        &mut warnings,
    );
    let own_modify_denies = operator_modify_denies(&existing.deny_modify, &shipped.deny_modify);
    let deny_modify_changed = merge_rule_list(
        &mut existing,
        RuleSection::DenyModify,
        &shipped.deny_modify,
        &own_modify_denies,
        &mut warnings,
    );
    if !deny_read_changed && !deny_modify_changed {
        return (None, warnings);
    }
    existing.updated_at = Some(now);
    (Some(existing), warnings)
}

/// Deny lists, profiles and description of the shipped default.
///
/// Deny-list order counts. A reordered rule list is not the shipped body.
fn shipped_content_matches(policy: &PolicyDef, shipped: &PolicyDef) -> bool {
    policy.deny_read == shipped.deny_read
        && policy.deny_modify == shipped.deny_modify
        && policy.fs_profiles == shipped.fs_profiles
        && policy.description == shipped.description
}

fn operator_modify_denies(existing: &[String], shipped: &[String]) -> Vec<String> {
    let shipped_normalized: Vec<Option<String>> = shipped
        .iter()
        .map(|rule| normalize_policy_rule(rule).ok())
        .collect();
    let mut own = Vec::new();
    let mut max_shipped_pos: Option<usize> = None;
    for rule in existing {
        let normalized = normalize_policy_rule(rule).ok();
        let shipped_pos = normalized.as_deref().and_then(|norm| {
            shipped_normalized
                .iter()
                .position(|item| item.as_deref() == Some(norm))
        });
        if !rule.trim().starts_with('!') {
            let reordered_shipped = shipped_pos
                .zip(max_shipped_pos)
                .is_some_and(|(pos, seen_later)| pos < seen_later);
            if shipped_pos.is_none() || reordered_shipped {
                own.push(rule.clone());
            }
        }
        if let Some(pos) = shipped_pos {
            max_shipped_pos = Some(max_shipped_pos.map_or(pos, |cur| cur.max(pos)));
        }
    }
    own
}

fn merge_rule_list(
    policy: &mut PolicyDef,
    section: RuleSection,
    shipped: &[String],
    own_modify_denies: &[String],
    warnings: &mut Vec<String>,
) -> bool {
    let mut changed = false;
    let mut cursor = 0usize;
    for rule in shipped {
        let normalized_shipped = normalize_policy_rule(rule).ok();
        let existing_pos = section.rules_mut(policy).iter().position(|item| {
            item == rule
                || normalized_shipped.as_deref().is_some_and(|want| {
                    normalize_policy_rule(item)
                        .ok()
                        .is_some_and(|have| have == want)
                })
        });
        if let Some(pos) = existing_pos {
            cursor = pos + 1;
            continue;
        }
        if matches!(section, RuleSection::DenyModify)
            && rule.trim().starts_with('!')
            && let Some(warning) = blocking_own_deny_warning(own_modify_denies, rule)
        {
            warnings.push(warning);
            continue;
        }
        section.rules_mut(policy).insert(cursor, rule.clone());
        match policy.validate() {
            Ok(()) => {
                cursor += 1;
                changed = true;
            }
            Err(error) => {
                section.rules_mut(policy).remove(cursor);
                warnings.push(format!(
                    "skipped shipped {} rule `{}` while merging default policy: {}",
                    section.label(),
                    rule,
                    error
                ));
            }
        }
    }
    changed
}

fn blocking_own_deny_warning(own_modify_denies: &[String], exception: &str) -> Option<String> {
    for deny in own_modify_denies {
        match modify_deny_overlaps_exception(deny, exception) {
            RuleOverlap::Disjoint => {}
            RuleOverlap::Overlaps => {
                return Some(format!(
                    "skipped shipped denyModify exception `{exception}` while merging default policy: \
                     operator deny rule `{deny}` covers or overlaps it"
                ));
            }
            RuleOverlap::Uncertain => {
                return Some(format!(
                    "skipped shipped denyModify exception `{exception}` while merging default policy: \
                     cannot prove operator deny rule `{deny}` is disjoint from it"
                ));
            }
        }
    }
    None
}

fn parse_default_policy(
    name: &str,
    raw: &str,
    now: PolicyTimestamp,
) -> Result<PolicyDef, OrbitError> {
    let resource = parse_policy_resource(raw, &format!("default policy '{name}'"))?;
    if resource.kind != ResourceKind::Policy {
        return Err(OrbitError::InvalidInput(format!(
            "invalid default policy '{name}': expected kind Policy, found {}",
            resource.kind
        )));
    }
    if resource.metadata.name != name {
        return Err(OrbitError::InvalidInput(format!(
            "default policy file key '{}' does not match metadata.name '{}'",
            name, resource.metadata.name
        )));
    }

    let mut def = PolicyDef::from_resource(resource, true);
    def.created_at.get_or_insert(now);
    def.updated_at.get_or_insert(now);
    def.validate()?;
    Ok(def)
}

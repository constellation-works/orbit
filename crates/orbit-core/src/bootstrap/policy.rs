use orbit_common::OrbitError;
use orbit_common::protocol::yaml::parse_policy_resource;
use orbit_store::{FileStore, PolicyDefDirs};
use orbit_types::policy::{DEFAULT_POLICY_NAME, PolicyDef, PolicyTimestamp};
use orbit_types::resource::ResourceKind;
use std::time::SystemTime;

pub(crate) const DEFAULT_POLICY_FILES: &[(&str, &str)] = &[(
    DEFAULT_POLICY_NAME,
    include_str!("../../assets/policies/default.yaml"),
)];

pub(crate) fn seed_default_policies(
    store: &FileStore<PolicyDefDirs>,
    overwrite: bool,
) -> Result<usize, OrbitError> {
    store.write(|tx| {
        let store = tx.policy_def();
        seed_in(&store, overwrite)
    })
}

fn seed_in(
    store: &orbit_store::PolicyDefRepository<'_, orbit_store::FileTx<'_, PolicyDefDirs>>,
    overwrite: bool,
) -> Result<usize, OrbitError> {
    let now = PolicyTimestamp::try_from(SystemTime::now())?;
    let mut count = 0;
    for (name, raw) in DEFAULT_POLICY_FILES {
        let shipped = parse_default_policy(name, raw, now)?;
        match store.get(name)? {
            Some(existing) if !overwrite => {
                let exact_older_stock = shipped.skip_rustdoc_env_pages
                    && !existing.skip_rustdoc_env_pages
                    && store.primary_matches_unannotated_render(&existing)?;
                if let Some(merged) =
                    merge_shipped_policy_defaults(existing, exact_older_stock, &shipped, now)
                {
                    store.put(&merged)?;
                    count += 1;
                }
            }
            _ => {
                store.put(&shipped)?;
                count += 1;
            }
        }
    }
    Ok(count)
}

/// Additive merge of shipped deny rules into an existing default policy.
///
/// Operator-added rules and profile bodies stay in place, matching friction
/// `tags.yaml` merge. The stock rustdoc `Env` exception is switched on only
/// when the on-disk file is byte-for-byte what an older Orbit wrote (so any
/// comment, label, custom rule, or explicit `"0"` opt-out stays untouched).
/// Returns `None` when there is nothing to add, or when the merge would not
/// validate (a customized deny list that cannot accept a new exception).
fn merge_shipped_policy_defaults(
    mut existing: PolicyDef,
    exact_older_stock: bool,
    shipped: &PolicyDef,
    now: PolicyTimestamp,
) -> Option<PolicyDef> {
    if exact_older_stock
        && existing.deny_read == shipped.deny_read
        && existing.deny_modify == shipped.deny_modify
        && existing.fs_profiles == shipped.fs_profiles
        && existing.description == shipped.description
    {
        existing.skip_rustdoc_env_pages = true;
        existing.updated_at = Some(now);
        existing.validate().ok()?;
        return Some(existing);
    }
    let deny_read_changed = insert_missing_rules(&mut existing.deny_read, &shipped.deny_read);
    let deny_modify_changed = insert_missing_rules(&mut existing.deny_modify, &shipped.deny_modify);
    if !deny_read_changed && !deny_modify_changed {
        return None;
    }
    existing.updated_at = Some(now);
    existing.validate().ok()?;
    Some(existing)
}

fn insert_missing_rules(existing: &mut Vec<String>, shipped: &[String]) -> bool {
    let mut changed = false;
    let mut cursor = 0usize;
    for rule in shipped {
        if let Some(pos) = existing.iter().position(|item| item == rule) {
            cursor = pos + 1;
            continue;
        }
        existing.insert(cursor, rule.clone());
        cursor += 1;
        changed = true;
    }
    changed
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

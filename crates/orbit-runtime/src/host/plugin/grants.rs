//! The authorization witness that makes a plugin's recorded grants
//! tamper-evident [ORB-12778].
//!
//! `orbit plugin enable --grant …` is the only source of a plugin's authority
//! (design `docs/design/plugins/2_design.md` §4.1), but the grant set it
//! records lives in the `plugins` row of `orbit.db`, and a backend holding
//! `orbit_tools` can write that file — ORB-12777 confined the sandbox to named
//! paths and the store is necessarily one of them, because the child cannot
//! run `orbit tool run` without it. A plugin could therefore `UPDATE plugins
//! SET grants_json='[…,"unsandboxed"]'` and be registered unconfined at the
//! next load.
//!
//! So the authorizing command also writes an integrity value over the grant
//! set to `<global_root>/plugins/.grants/<ns>.json`, and the loader refuses a
//! row whose grants do not match it. The two halves sit on opposite sides of a
//! boundary the kernel already enforces: `plugins/` is read-only to a confined
//! backend, `orbit.db` is not.
//!
//! The value is a plain digest, not a MAC. A keyed value would need a secret
//! the child cannot read, and the `orbit_tools` read grant was the whole global
//! root when this was designed — a key kept there was a key the child could
//! read and then forge with. What bounds the attacker here is the write
//! boundary, not a secret. The witness directory is unreadable to a confined
//! backend today (each is granted only its own witness, which it needs to
//! verify its own row), but that is defence in depth: it keeps one plugin from
//! reading what another was authorized for, and the digest is still not a
//! secret [ORB-12798].
//!
//! # What the witness binds, and what binds the rest of the row
//!
//! The digest covers exactly three row fields: `name`, `enabled` and
//! `grants_json`. Every other field of the `plugins` row is as writable as
//! those, so each is held by something else, and the reader should not assume
//! the witness covers it:
//!
//! - `install_path` — **not** in the witness. It is bound structurally by
//!   [`verify_install_path`]: the loader refuses a row whose path does not
//!   resolve beneath `<global_root>/plugins/<name>/`, the directory the
//!   confined backend cannot write, before it reads anything from that path
//!   [ORB-12785], and so does every lifecycle verb that would read or delete
//!   that tree [ORB-12800]. Without this, a row could keep its authorized
//!   grant names and point them at a tree the backend wrote under one of its
//!   own write roots, and the witness would still match.
//! - `manifest_digest` — **not** in the witness, deliberately: grants survive
//!   `orbit plugin add` of a newer version only when its permission requests
//!   did not widen; a widening revokes the witness and requires re-consent.
//!   Binding the digest here would refuse every safe upgrade. The digest is
//!   only meaningful *because* `install_path` is bound:
//!   the loader compares it against the bytes at a path the attacker cannot
//!   populate. It covers `plugin.yaml` alone; the files digest below covers
//!   the rest of the folder (§4.1).
//! - `version` — **not** in the witness, for the same upgrade reason; it names
//!   the install directory and is reported, never trusted.
//! - `first_party` — **not** in the witness. `first_party_row_mismatch` in the
//!   loader refuses a `true` row for a manifest that does not claim
//!   `origin: orbit`, and the validator names tools from the manifest.
//! - `source`, `certified_orbit_version`, timestamps — informational.
//!
//! # Files
//!
//! The witness carries one digest over every file in the plugin's folder and
//! one per program it runs from outside that folder ([`super::content`]). They
//! sit beside `grants_digest`, not inside it, because an install that asks
//! for no more permissions records its new files without re-authorizing the
//! grant set, which it read from the row and cannot vouch for. A witness
//! written before Orbit recorded files has neither, and its plugin runs
//! unchecked until the next enable, install or upgrade.
//!
//! # Resolved programs
//!
//! The witness also carries the canonical path each `requires.programs`
//! entry resolved to when the operator enabled the plugin. Those paths are
//! the consent itself, not a claim checked against the row, so they are not
//! in the digest: they live only in this host-owned file, which a confined
//! backend cannot write, and the sandbox grants them read and execute
//! whatever `PATH` the spawning caller has. Explicit follow consent also
//! records one link whose validated target the host may refresh and audit.
//!
//! # Page actions
//!
//! The witness binds each approved page and action verb to the manifest,
//! the page bundle and the action's resolved schemas (plugin-pages design
//! §1). The dashboard checks that binding against the loaded content on
//! every action. Ordinary grants have their own digest and can survive a
//! replacement that requires fresh page-action consent (STD-05 §R21).

use orbit_common::OrbitError;
use orbit_store::Store;
use orbit_store::contract::{AuditEventInsertParams, AuditInvocationFields};
use orbit_tools::plugin::{
    LoadedPlugin, LoadedPluginPage, PluginBackendSpec, PluginProgramGrantStore,
    PluginProgramGrants, PluginSandboxProfile, ResolvedPluginTool, physical_with_missing_tail,
};
use orbit_types::identity::lower_hex;
use orbit_types::plugin::{
    InstalledPlugin, RenderedShellArg, escape_terminal_control, is_valid_namespace,
    render_shell_arg,
};
use orbit_types::telemetry::AuditEventStatus;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::content::{PluginContentConsent, PluginFilesConsent};
use super::paths::{plugin_install_root, plugin_namespace_dir};
use super::witness_file::{
    GRANT_WITNESS_DIR, WritableWitnessDirectories, check_witness_directories, read_witness_text,
    remove_witness, write_witness_text,
};

/// Reserved leaf for invalid row names. A leading dot cannot be a valid
/// namespace, which must start with a lowercase letter.
const INVALID_GRANT_WITNESS_FILE: &str = ".invalid.json";

/// Domain separator, so the preimage of one Orbit record is never the preimage
/// of another. Bumping it invalidates every witness, which fails closed.
const GRANT_DIGEST_DOMAIN: &str = "orbit.plugin.grants.v1";

const PAGE_ACTION_DIGEST_DOMAIN: &str = "orbit.plugin.page-action.v1";

const WITNESS_SCHEMA_VERSION: u32 = 1;

/// What `orbit plugin enable` authorized for one plugin, as the loader checks
/// it back. Written outside `orbit.db` on purpose; see the module docs.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct GrantAuthorization {
    schema_version: u32,
    plugin: String,
    /// [`plugin_grants_digest`] over the authorized set.
    grants_digest: String,
    authorized_at: String,
    #[serde(flatten)]
    program_grants: PluginProgramGrants,
    // A separate field lets old name-only witnesses keep ordinary grants
    // while requiring fresh page-action consent.
    #[serde(default, skip_serializing_if = "PageActionConsent::is_empty")]
    page_action_consent: PageActionConsent,
    #[serde(flatten)]
    content: PluginContentConsent,
}

/// Content digest for each approved page ID and action verb.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PageActionConsent(BTreeMap<String, BTreeMap<String, String>>);

impl PageActionConsent {
    /// Capture the approved content from the same load the enabling command
    /// reviewed. Pages without a readable bundle confer no authority.
    pub fn from_plugin(plugin: &LoadedPlugin) -> Self {
        let Some(web) = &plugin.manifest.spec.web else {
            return Self::default();
        };
        Self(
            web.declared_actions()
                .into_iter()
                .filter_map(|(id, verbs)| {
                    let page = plugin.pages.iter().find(|page| page.id == id)?;
                    let bundle_digest = page.digest()?;
                    let actions = plugin
                        .tools
                        .iter()
                        .filter(|tool| verbs.contains(&tool.verb))
                        .map(|tool| {
                            (
                                tool.verb.clone(),
                                page_action_content_digest(
                                    &plugin.manifest_digest,
                                    bundle_digest,
                                    tool,
                                ),
                            )
                        })
                        .collect();
                    Some((id, actions))
                })
                .collect(),
        )
    }

    /// Require the loaded definition to match both today's installed row
    /// and the content covered by the operator's consent.
    pub fn allows_action(
        &self,
        installed: &InstalledPlugin,
        plugin: &LoadedPlugin,
        page: &LoadedPluginPage,
        tool: &ResolvedPluginTool,
    ) -> bool {
        let Some(approved) = self
            .0
            .get(&page.id)
            .and_then(|actions| actions.get(&tool.verb))
        else {
            return false;
        };
        let Some(bundle_digest) = page.digest() else {
            return false;
        };
        installed.manifest_digest == plugin.manifest_digest
            && installed.page_digests.get(&page.id).map(String::as_str) == Some(bundle_digest)
            && *approved == page_action_content_digest(&plugin.manifest_digest, bundle_digest, tool)
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Refresh a followed executable using the same namespace lock as enable,
/// disable and replacement. Only the canonical targets can change here.
pub(super) struct HostProgramGrants {
    pub(super) store: Store,
}

impl HostProgramGrants {
    fn audit_changes(
        &self,
        spec: &PluginBackendSpec,
        previous: &BTreeMap<String, PathBuf>,
        current: &BTreeMap<String, PathBuf>,
    ) -> Result<(), OrbitError> {
        self.store.write(|tx| {
            for (program, new_path) in current {
                let Some(old_path) = previous.get(program).filter(|old| *old != new_path) else {
                    continue;
                };
                let params = AuditEventInsertParams {
                    target_type: Some("plugin".to_string()),
                    target_id: Some(spec.provenance.name.clone()),
                    role: "system".to_string(),
                    status: AuditEventStatus::Success,
                    exit_code: 0,
                    duration_ms: 0,
                    working_directory: ".".to_string(),
                    arguments_json: Some(
                        serde_json::json!({
                            "plugin": spec.provenance.name,
                            "program": program,
                            "old_path": old_path.to_string_lossy(),
                            "new_path": new_path.to_string_lossy(),
                        })
                        .to_string(),
                    ),
                    ..AuditEventInsertParams::unattributed(
                        orbit_common::observability::audit_id::audit_execution_id("plugin-program"),
                        "plugin.program_follow",
                    )
                };
                tx.audit_event().insert_with_invocation(
                    &params,
                    AuditInvocationFields {
                        plugin: Some(&spec.provenance),
                        ..Default::default()
                    },
                )?;
            }
            Ok(())
        })
    }
}

impl PluginProgramGrantStore for HostProgramGrants {
    fn refresh(
        &self,
        spec: &PluginBackendSpec,
        profile: &PluginSandboxProfile,
    ) -> Result<BTreeMap<String, PathBuf>, OrbitError> {
        let name = &spec.provenance.name;
        let path = plugin_grant_witness_path(&spec.global_root, name);
        check_witness_directories(&spec.global_root)?;
        let _lock = orbit_common::fs::io::acquire_exclusive_file_lock(
            &path.with_extension("lock"),
            "plugin namespace",
            orbit_common::fs::io::FileLockOptions::default(),
        )
        .map_err(|error| OrbitError::Io(format!("lock plugin '{name}': {error}")))?;
        let refuse = || {
            OrbitError::PolicyDenied(format!(
                "plugin '{name}' program consent changed; reload Orbit or run `orbit plugin enable {name}` to review its grants"
            ))
        };
        let installed = self.store.read()?.plugin().get(name)?.ok_or_else(refuse)?;
        let mut witness = read_witness(&spec.global_root, name).ok_or_else(refuse)?;
        if !installed.enabled
            || installed.manifest_digest != spec.provenance.manifest_digest
            || verify_install_path(&spec.global_root, &installed).is_err()
            || Path::new(&installed.install_path)
                .canonicalize()
                .ok()
                .as_ref()
                != Some(&spec.plugin_root)
            || witness.grants_digest != plugin_grants_digest(name, true, &installed.grants)
            || witness.grants_digest != plugin_grants_digest(name, true, &spec.provenance.grants)
            || !spec.matches_program_grants(&witness.program_grants)
        {
            return Err(refuse());
        }
        let paths = spec.resolve_followed_programs(profile, &witness.program_grants)?;
        if paths != witness.program_grants.programs {
            self.audit_changes(spec, &witness.program_grants.programs, &paths)?;
            witness
                .content
                .follow_programs(&witness.program_grants.programs, &paths);
            witness.program_grants.programs.clone_from(&paths);
            write_witness(&spec.global_root, &path, &witness)?;
        }
        spec.publish_program_paths(&paths)?;
        Ok(paths)
    }
}

fn page_action_content_digest(
    manifest_digest: &str,
    bundle_digest: &str,
    tool: &ResolvedPluginTool,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(PAGE_ACTION_DIGEST_DOMAIN);
    hasher.update(b"\n");
    hasher.update(manifest_digest);
    hasher.update(b"\n");
    hasher.update(bundle_digest);
    // The manifest records schema references. Hash the resolved documents
    // too, since a referenced file can change under the same manifest.
    hasher.update(b"\n");
    hasher.update(tool.input_schema.to_string());
    hasher.update(b"\n");
    if let Some(output_schema) = &tool.output_schema {
        hasher.update(output_schema.schema().to_string());
    }
    lower_hex(hasher.finalize())
}

/// Where the witness for `name` lives.
///
/// Only a valid plugin namespace becomes a path component. Invalid names map
/// to a reserved leaf that cannot collide with a valid namespace; callers that
/// write or verify witnesses reject invalid names before using this path.
pub fn plugin_grant_witness_path(global_root: &Path, name: &str) -> PathBuf {
    let file_name = if is_valid_namespace(name) {
        format!("{name}.json")
    } else {
        INVALID_GRANT_WITNESS_FILE.to_string()
    };
    plugin_install_root(global_root)
        .join(GRANT_WITNESS_DIR)
        .join(file_name)
}

/// The integrity value over one authorized grant set.
///
/// Keyed on the namespace and the enable flag as well as the grants, so a
/// witness cannot be replayed onto another plugin or used to flip a disabled
/// plugin back on. Deliberately *not* keyed on the version or the manifest
/// digest: grants legitimately survive a safe `orbit plugin add` of a newer
/// version whose permission requests did not widen, and binding either would
/// refuse every upgraded plugin.
///
/// Grants are sorted and deduplicated first, so the value states which grants
/// were authorized and nothing about the order they were recorded in.
///
/// A path-scoped grant carries its roots in the string it is recorded as
/// (`fs=/srv/data,/srv/cache`), so the roots are inside the digest without
/// this function knowing the grammar: re-scoping a plugin changes its
/// recorded set, which revokes the witness and requires fresh consent, and a
/// backend that widened its own roots in the row is refused at the next load
/// exactly as one that added a grant is [ORB-12840].
pub fn plugin_grants_digest(name: &str, enabled: bool, grants: &[String]) -> String {
    let mut canonical: Vec<&str> = grants.iter().map(String::as_str).collect();
    canonical.sort_unstable();
    canonical.dedup();
    let mut hasher = Sha256::new();
    hasher.update(GRANT_DIGEST_DOMAIN.as_bytes());
    hasher.update(b"\n");
    hasher.update(name.as_bytes());
    hasher.update(b"\n");
    hasher.update(if enabled {
        b"enabled" as &[u8]
    } else {
        b"disabled"
    });
    for grant in canonical {
        hasher.update(b"\n");
        hasher.update(grant.as_bytes());
    }
    lower_hex(hasher.finalize())
}

/// Record the grant set an operator just authorized.
///
/// Called after the `plugins` row is written, so a failure here leaves a row
/// whose witness is stale and whose plugin is therefore refused — the error is
/// propagated to the operator rather than swallowed, because the alternative is
/// a plugin that silently will not load.
pub fn record_authorized_grants(
    global_root: &Path,
    name: &str,
    enabled: bool,
    grants: &[String],
) -> Result<(), OrbitError> {
    record_authorization(
        global_root,
        name,
        enabled,
        grants,
        &PluginProgramGrants::default(),
        &PageActionConsent::default(),
        &PluginContentConsent::default(),
    )
}

/// [`record_authorized_grants`], plus the program paths this consent
/// resolved `requires.programs` to, the page actions it consented to and the
/// code it covers (module docs).
pub fn record_authorization(
    global_root: &Path,
    name: &str,
    enabled: bool,
    grants: &[String],
    programs: &PluginProgramGrants,
    page_action_consent: &PageActionConsent,
    content: &PluginContentConsent,
) -> Result<(), OrbitError> {
    if !is_valid_namespace(name) {
        return Err(OrbitError::Execution(format!(
            "cannot record grant authorization for invalid plugin namespace '{name}'"
        )));
    }
    let path = plugin_grant_witness_path(global_root, name);
    let witness = GrantAuthorization {
        schema_version: WITNESS_SCHEMA_VERSION,
        plugin: name.to_string(),
        grants_digest: plugin_grants_digest(name, enabled, grants),
        authorized_at: chrono::Utc::now().to_rfc3339(),
        program_grants: programs.clone(),
        page_action_consent: page_action_consent.clone(),
        content: content.clone(),
    };
    write_witness(global_root, &path, &witness)
}

/// Record the files an install, an upgrade or Orbit's own manifest migration
/// just put in the plugin's folder, and nothing else: `grants_digest` stays
/// what an operator authorized, never what the row claims now. Without a
/// readable witness there is no grant to bind, and the row is refused anyway.
pub fn record_installed_files(
    global_root: &Path,
    name: &str,
    files: PluginFilesConsent,
) -> Result<(), OrbitError> {
    let Some(mut witness) = read_witness(global_root, name) else {
        return Ok(());
    };
    witness.content.files = Some(files);
    write_witness(
        global_root,
        &plugin_grant_witness_path(global_root, name),
        &witness,
    )
}

/// What the readable witness for `name` records about the code its grant
/// covers; `None` when there is no such witness.
pub fn recorded_content(global_root: &Path, name: &str) -> Option<PluginContentConsent> {
    read_witness(global_root, name).map(|witness| witness.content)
}

fn write_witness(
    global_root: &Path,
    path: &Path,
    witness: &GrantAuthorization,
) -> Result<(), OrbitError> {
    let body = serde_json::to_string_pretty(witness).map_err(|error| {
        OrbitError::Execution(format!("serialize grant authorization: {error}"))
    })?;
    write_witness_text(global_root, path, &format!("{body}\n"))
}

/// The program paths the last enabling command recorded for `name`, empty
/// when there is no readable witness written for it.
///
/// Read without judging the grant set: a row whose grants do not match its
/// witness is refused whole by the loader, so no backend is built from it.
pub fn recorded_program_grants(global_root: &Path, name: &str) -> PluginProgramGrants {
    read_witness(global_root, name)
        .map(|witness| witness.program_grants)
        .unwrap_or_default()
}

/// The bound page actions the last CLI enable recorded for `name`. A host
/// toggle can carry this consent forward without binding it to new content.
pub fn recorded_page_actions(global_root: &Path, name: &str) -> PageActionConsent {
    read_witness(global_root, name)
        .map(|witness| witness.page_action_consent)
        .unwrap_or_default()
}

/// Content-bound page-action consent for an enabled row whose ordinary
/// grants still match the witness. Use `allows_action` to check loaded content.
pub fn witnessed_page_actions(
    global_root: &Path,
    installed: &InstalledPlugin,
) -> PageActionConsent {
    if !installed.enabled {
        return PageActionConsent::default();
    }
    read_witness(global_root, &installed.name)
        .filter(|witness| {
            witness.grants_digest
                == plugin_grants_digest(&installed.name, installed.enabled, &installed.grants)
        })
        .map(|witness| witness.page_action_consent)
        .unwrap_or_default()
}

/// The readable witness written for `name`, at this schema.
fn read_witness(global_root: &Path, name: &str) -> Option<GrantAuthorization> {
    if !is_valid_namespace(name) {
        return None;
    }
    read_witness_text(global_root, &plugin_grant_witness_path(global_root, name))
        .ok()
        .and_then(|raw| serde_json::from_str::<GrantAuthorization>(&raw).ok())
        .filter(|witness| {
            witness.schema_version == WITNESS_SCHEMA_VERSION && witness.plugin == name
        })
}

/// Program paths from a readable witness matching the current row's consent.
/// `Some(empty)` still means a grant decision was recorded for a plugin that
/// requests no programs; `None` requires explicit CLI consent.
pub fn witnessed_program_grants(
    global_root: &Path,
    installed: &InstalledPlugin,
) -> Option<PluginProgramGrants> {
    read_witness(global_root, &installed.name)
        .filter(|witness| {
            witness.grants_digest
                == plugin_grants_digest(&installed.name, installed.enabled, &installed.grants)
        })
        .map(|witness| witness.program_grants)
}

/// The programs `name` may spawn from a call no agent chose — a
/// deterministic `plugin.tool_call` step — read back now rather than taken
/// from the registry the runtime built at load [ORB-13270].
///
/// The row is read again and must still be enabled and hold the grant set its
/// witness authorizes ([`verify_recorded_grants`]), so a plugin disabled,
/// re-scoped or tampered with since load grants nothing. An enabled row with
/// no witness is refused, even when it holds no grants. `Err` is the
/// diagnostic the refusal names.
pub fn call_time_program_grants(
    global_root: &Path,
    name: &str,
    installed: Option<&InstalledPlugin>,
) -> Result<PluginProgramGrants, String> {
    let Some(installed) = installed.filter(|installed| installed.name == name) else {
        return Err(format!(
            "plugin '{name}' is no longer installed on this host"
        ));
    };
    if !installed.enabled {
        return Err(format!(
            "plugin '{name}' has been disabled since this runtime loaded it"
        ));
    }
    verify_recorded_grants(global_root, installed)?;
    Ok(witnessed_program_grants(global_root, installed).unwrap_or_default())
}

/// Drop the witness when the install goes away, so a later reinstall of the
/// same namespace starts with no authority rather than the old one.
pub fn forget_authorized_grants(global_root: &Path, name: &str) {
    if !is_valid_namespace(name) {
        return;
    }
    let path = plugin_grant_witness_path(global_root, name);
    if let Err(error) = remove_witness(global_root, &path) {
        tracing::warn!(
            target: "orbit.core.plugin",
            plugin = %name,
            path = %path.display(),
            "could not remove the grant authorization record: {error}",
        );
    }
}

/// Check one enabled row's grants against what was authorized.
///
/// `Err` is the operator-facing diagnostic: what was found, and the command
/// that re-authorizes it. The caller refuses the plugin and audits the
/// refusal; this function never decides to trust a row it cannot verify.
///
/// Every enabled row requires a witness, including rows with no grants.
/// Re-enable legacy installations to record operator consent.
pub fn verify_recorded_grants(
    global_root: &Path,
    installed: &InstalledPlugin,
) -> Result<(), String> {
    if !is_valid_namespace(&installed.name) {
        return Err(invalid_namespace_install_message(installed));
    }
    let path = plugin_grant_witness_path(global_root, &installed.name);
    let expected = plugin_grants_digest(&installed.name, installed.enabled, &installed.grants);
    let raw = match read_witness_text(global_root, &path) {
        Ok(raw) => raw,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(unauthorized_message(
                installed,
                &format!(
                    "no authorization record exists at {} (this host has not recorded them, or \
                     the record was removed)",
                    path.display()
                ),
            ));
        }
        // Enabling again meets the same check, so only the repair is named.
        Err(error) if WritableWitnessDirectories::caused(&error) => {
            return Err(format!(
                "plugin '{}' is refused: this Orbit will not trust its authorization record while \
                 other users can write beside it. {error}",
                installed.name
            ));
        }
        Err(error) => {
            return Err(unauthorized_message(
                installed,
                &format!(
                    "its authorization record at {} is unreadable: {error}",
                    path.display()
                ),
            ));
        }
    };
    let witness: GrantAuthorization = serde_json::from_str(&raw).map_err(|error| {
        unauthorized_message(
            installed,
            &format!(
                "its authorization record at {} does not parse: {error}",
                path.display()
            ),
        )
    })?;
    if witness.schema_version != WITNESS_SCHEMA_VERSION {
        return Err(unauthorized_message(
            installed,
            &format!(
                "its authorization record at {} is schema {} and this Orbit reads schema \
                 {WITNESS_SCHEMA_VERSION}",
                path.display(),
                witness.schema_version
            ),
        ));
    }
    if witness.plugin != installed.name {
        return Err(unauthorized_message(
            installed,
            &format!(
                "its authorization record at {} was written for '{}'",
                path.display(),
                witness.plugin
            ),
        ));
    }
    if witness.grants_digest != expected {
        return Err(unauthorized_message(
            installed,
            "its recorded grants do not match the set this host authorized",
        ));
    }
    Ok(())
}

/// Check that one row's `install_path` is a tree this host installed.
///
/// The witness does not cover the path (module docs), so this is what stops a
/// row-writing backend from pointing its authorized grant names at a tree of
/// its own: the namespace must be valid, its directory must resolve strictly
/// beneath `<global_root>/plugins`, and the recorded path must resolve strictly
/// beneath `<global_root>/plugins/<name>/`, which is read-only to a confined
/// backend. Resolution is physical when the path exists — a `..` or a link
/// cannot place a path beneath a directory it does not live under — and lexical
/// when it does not, so a vanished install is still reported as vanished by the
/// loader rather than as relocated.
///
/// Every consumer that reads or writes the recorded tree holds it to this
/// check, not only the loader: `orbit plugin enable`, `disable` and `remove`
/// refuse a row that fails it rather than seeding from, unlinking by, or
/// deleting a path this host did not install [ORB-12800].
///
/// An invalid plugin namespace is refused before resolving any path, so a
/// crafted `name` such as `../outside` cannot widen the expected root.
///
/// `Err` is the operator-facing diagnostic naming the recorded and the
/// expected path. Like [`verify_recorded_grants`], the caller refuses the
/// plugin and audits the refusal.
pub fn verify_install_path(global_root: &Path, installed: &InstalledPlugin) -> Result<(), String> {
    if !is_valid_namespace(&installed.name) {
        return Err(invalid_namespace_install_message(installed));
    }
    let install_root = plugin_install_root(global_root);
    let expected = plugin_namespace_dir(global_root, &installed.name);
    let recorded = Path::new(&installed.install_path);
    // A relative path would resolve against whatever the current directory
    // happens to be; `orbit plugin add` never records one.
    if !recorded.is_absolute() {
        return Err(relocated_message(installed, &expected));
    }
    let resolved = physical_with_missing_tail(recorded);
    let canonical_install_root = physical_with_missing_tail(&install_root);
    let root = physical_with_missing_tail(&expected);
    if root == canonical_install_root
        || !root.starts_with(&canonical_install_root)
        || resolved == root
        || !resolved.starts_with(&root)
    {
        return Err(relocated_message(installed, &expected));
    }
    Ok(())
}

fn invalid_namespace_install_message(installed: &InstalledPlugin) -> String {
    // This branch runs precisely because the name is not a valid namespace,
    // so both fields are attacker-controlled text from a tampered row:
    // shell-quote the name in the rendered command (STD-05@3 §R28), keep
    // `--` ahead of it so even a quoted leading-dash value is parsed as the
    // positional, and escape terminal control characters in everything
    // displayed. A name with control characters cannot be quoted as one
    // literal shell word, so the command names `<name>` and the escaped
    // form is presented separately.
    let display_name = escape_terminal_control(&installed.name);
    let displayed_path = escape_terminal_control(&installed.install_path);
    let (command_name, control_note) = match render_shell_arg(&installed.name) {
        RenderedShellArg::Quoted(quoted) => (quoted.into_owned(), String::new()),
        RenderedShellArg::Separated(escaped) => (
            "<name>".to_string(),
            format!(" (the recorded plugin name contains terminal control characters: {escaped})"),
        ),
    };
    format!(
        "plugin '{display_name}' is refused: its plugin namespace is invalid, so this Orbit will \
         not read or trust its recorded install path {displayed_path}, and no plugin command will \
         write to or delete anything under its recorded path. Run `orbit plugin remove --yes \
         --record-only -- {command_name}` to drop this host's record of it without touching the \
         recorded path.{control_note}"
    )
}

/// The install-path counterpart of [`unauthorized_message`]: what the row
/// records, where this host installs, and the commands that settle it.
///
/// The remediation it names has to be a command that does not itself follow
/// the recorded path: `orbit plugin remove <ns>` deletes the recorded tree, so
/// recommending it would turn this diagnostic into the deletion of whatever
/// the row points at. `--record-only` is the verb that drops Orbit's record of
/// the plugin and leaves the recorded path alone [ORB-12800].
fn relocated_message(installed: &InstalledPlugin, expected: &Path) -> String {
    format!(
        "plugin '{}' is refused: its recorded install path {} does not resolve beneath {}, the \
         only place this host installs it; grants apply only to a tree `orbit plugin add` placed \
         there, so this Orbit will not run the plugin from the recorded path, and no plugin \
         command will write to or delete anything under it. Reinstall it with `orbit plugin add`, \
         or run `orbit plugin remove {} --yes --record-only` to drop this host's record of it \
         without touching the recorded path.",
        installed.name,
        escape_terminal_control(&installed.install_path),
        expected.display(),
        installed.name,
    )
}

/// One message, naming what is wrong, what the row currently claims, and the
/// command that settles it — the caller reports it as this plugin's single
/// diagnostic and as the audit row's error.
fn unauthorized_message(installed: &InstalledPlugin, reason: &str) -> String {
    let claimed = if installed.grants.is_empty() {
        "no grants".to_string()
    } else {
        installed
            .grants
            .iter()
            .map(|grant| format!("`{}`", escape_terminal_control(grant)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let reason = escape_terminal_control(reason);
    format!(
        "plugin '{}' is refused: {reason}. The stored record claims {claimed}; grants are only \
         authority when `orbit plugin enable` recorded them, so this Orbit will not register the \
         plugin with them. Run `orbit plugin enable {} --grant <grants>` to authorize the set you \
         intend, or `orbit plugin remove {}` if you did not install it.",
        installed.name, installed.name, installed.name,
    )
}

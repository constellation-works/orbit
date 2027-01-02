//! Standing health of the *definition artifacts* a workspace accumulates —
//! skills, jobs, activities, auto-tasks, and routines [ORB-10800].
//!
//! `orbit doctor` already diagnoses infrastructure (config, database, disk,
//! indexes, locks, runs). This module supplies the missing half: the
//! definitions themselves and their provider discovery links.
//!
//! - **Faulty** — the file fails to parse or validate, so its definition is
//!   absent at dispatch time even though the file is still on disk.
//! - **Residual** — an on-disk skill directory has no `SKILL.md` entry point,
//!   so it cannot load but still occupies the catalog.
//! - **Deprecated** — the managed manifest proves Orbit wrote this file for a
//!   default that the running binary no longer ships. A routine is also
//!   deprecated when its content matches a retired template and the manifest
//!   never recorded it: reconciliation retires that file by content, so
//!   reporting the catalog healthy would contradict it [DANI-10502]. A
//!   demoted auto-task default is not deprecated: its copy is kept as a
//!   workspace-local definition.
//! - **Stale** — the file is a managed copy of an *older* release of a default
//!   this binary still ships, or an untracked file colliding with a bundled
//!   default name. An auto-task file that differs from its bundled body only
//!   in operator settings is stale too: `orbit workspace sync` moves the
//!   settings into the settings table and manages the body again.
//! - **Forked** — an auto-task file edited away from its bundled body in a
//!   body field (description, criteria, …). It is preserved as authored but
//!   no longer receives upstream template changes; the finding names the
//!   differing fields.
//! - **Missing** — the managed catalog was previously reconciled, and a primary
//!   shipped default this binary still embeds is absent from disk. Warm opens
//!   skip reconciliation when the defaults stamp matches, so this state can
//!   persist until `orbit init` or `orbit workspace sync` restores the file.
//!   A default the manifest records as operator-deleted (`orbit auto-task
//!   delete`) is an opt-out, reported neither missing nor stale.
//! - **Dangling link** — a symlink directly under a provider discovery root
//!   beside the selected global root points to a missing target. Ownership is
//!   unknown, so diagnosis warns and leaves repair to the operator.
//!
//! Provenance judgements are made from the per-kind managed manifest written by
//! `crate::unit::managed_asset::reconcile_managed_assets`. Residual
//! skill directories are discovered directly from the catalog layout because a deleted
//! entry point cannot be represented by a successfully loaded skill. That
//! matters for correctness as well as safety: precedence differs across kinds —
//! skills merge workspace-over-global while activities keep shipped defaults
//! authoritative over workspace copies — so a rule phrased in terms of "which
//! copy wins" would misreport at least one kind. Provenance is a property of
//! the file Orbit wrote, in the directory Orbit wrote it to, and is unaffected
//! by which copy a loader later prefers.
//!
//! Repair ([`remove_stale_definition_artifacts`]) is deliberately
//! narrower than diagnosis: only a *deprecated* artifact whose digest still
//! proves Orbit wrote it is removed. A locally modified one is preserved
//! outside the active catalog exactly as init-time reconciliation does, and a
//! faulty user-authored file is never touched.

use orbit_common::OrbitError;
use orbit_common::fs::io::with_exclusive_file_lock;
use orbit_common::security::release::sha256_hex;
use orbit_config::DEMOTED_DEFAULT_AUTO_TASKS;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::diagnostic as artifact_diagnostic;
use crate::app::auto_task::loader::{AutoTasksDirectoryError, validated_auto_tasks_dir};
use crate::app::auto_task::{
    DEFAULT_AUTO_TASK_FILES, REFERENCE_AUTO_TASK_FILES, auto_tasks_dir, cursor_state_path,
    render_default_auto_task,
};
use crate::app::routine::DEFAULT_ROUTINE_FILES;
use crate::app::routine::is_orbit_written_routine;
use crate::app::run::DEFAULT_JOB_FILES;
use crate::app::skill::{
    DEFAULT_SKILL_FILES, dangling_client_skill_links, inject_skill_template_tokens,
    skill_link_remediation, skill_link_roots,
};
use crate::runtime::Base;
use crate::runtime::Host;
use crate::runtime::assets::DEFAULT_ACTIVITY_FILES;
use crate::unit::managed_asset::write_managed_asset_manifest;
use crate::unit::managed_asset::{
    ConfinedAssetPath, MANAGED_ASSET_MANIFEST_FILE, ManagedAssetLayout,
    load_managed_asset_manifest, preserve_modified_retired_asset, resolve_confined_asset_path,
    routines_lock_target,
};
#[cfg(feature = "test-support")]
use crate::unit::managed_asset::{after_auto_task_manifest_read, after_routine_retire_read};
use crate::unit::seeding_policy::SeedingPolicyExclusions;
use crate::unit::seeding_policy::runtime_seeding_policies;

/// The five definition-artifact kinds Orbit ships defaults for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactKind {
    Skill,
    Job,
    Activity,
    AutoTask,
    Routine,
}

impl ArtifactKind {
    /// Stable identifier used in doctor check names and operator messages.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Skill => "skills",
            Self::Job => "jobs",
            Self::Activity => "activities",
            Self::AutoTask => "auto-tasks",
            Self::Routine => "routines",
        }
    }

    /// Singular noun for a single artifact of this kind.
    pub fn singular(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Job => "job",
            Self::Activity => "activity",
            Self::AutoTask => "auto-task",
            Self::Routine => "routine",
        }
    }

    /// The `assetKind` recorded in this kind's managed manifest.
    pub(in crate::app::doctor) fn asset_kind(self) -> &'static str {
        match self {
            Self::Skill => "skill",
            Self::Job => "job",
            Self::Activity => "activity",
            Self::AutoTask => "auto_task",
            Self::Routine => "routine",
        }
    }

    pub(in crate::app::doctor) fn layout(self) -> ManagedAssetLayout {
        match self {
            Self::Skill => ManagedAssetLayout::RelativePath,
            _ => ManagedAssetLayout::YamlStem,
        }
    }
}

/// Why an artifact is not healthy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactCondition {
    /// Fails to parse or validate — absent at dispatch time.
    Faulty,
    /// A skill directory remains on disk without its `SKILL.md` entry point.
    Residual,
    /// A managed default this binary no longer ships.
    Deprecated,
    /// Drifted from the current release, or colliding with a bundled name.
    Stale,
    /// An auto-task body edited away from its bundled default.
    Forked,
    /// A primary shipped default this binary still embeds is not on disk.
    Missing,
    /// A provider discovery symlink points to a missing target.
    DanglingLink,
}

impl ArtifactCondition {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Faulty => "faulty",
            Self::Residual => "residual",
            Self::Deprecated => "deprecated",
            Self::Stale => "stale",
            Self::Forked => "forked",
            Self::Missing => "missing",
            Self::DanglingLink => "dangling link",
        }
    }
}

/// What the managed manifest proves about who wrote an artifact's content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtifactProvenance {
    /// The recorded digest matches the file: Orbit wrote exactly this content.
    OrbitWritten,
    /// Tracked by the manifest, but edited since Orbit wrote it.
    LocallyModified,
    /// No managed provenance at all — authored in this workspace.
    UserAuthored,
}

impl ArtifactProvenance {
    /// Whether a deprecated finding's detail may describe this artifact as
    /// Orbit's own, unmodified content. `OrbitWritten` also covers a routine
    /// recognized by shape rather than by digest (an operator's lifecycle
    /// edit), so this alone does not license `--fix-stale-artifacts` to
    /// delete the file outright: `retire_catalog` independently re-checks
    /// the digest and deletes only a byte-exact match, preserving a copy
    /// under `.retired-managed/` for anything else — exactly as `workspace
    /// sync` does.
    pub(in crate::app::doctor) fn is_removable(self) -> bool {
        matches!(self, Self::OrbitWritten)
    }
}

/// One unhealthy artifact.
#[derive(Debug, Clone)]
pub struct ArtifactFinding {
    pub kind: ArtifactKind,
    /// Manifest key / definition name.
    pub name: String,
    pub path: PathBuf,
    pub condition: ArtifactCondition,
    pub provenance: ArtifactProvenance,
    /// Human-readable specifics.
    pub detail: String,
    /// The exact repair command or manual step for this finding.
    pub remediation: String,
}

impl ArtifactFinding {
    /// A shipped default that no longer loads is a broken install rather than
    /// a workspace authoring mistake, and is the only artifact fault that
    /// escalates `orbit doctor` to a nonzero exit. That includes a managed
    /// file that is simply gone: dispatch cannot load what is not on disk.
    pub fn is_unloadable_shipped_default(&self) -> bool {
        match self.condition {
            ArtifactCondition::Faulty => self.provenance != ArtifactProvenance::UserAuthored,
            ArtifactCondition::Missing => true,
            ArtifactCondition::Residual
            | ArtifactCondition::Deprecated
            | ArtifactCondition::Stale
            | ArtifactCondition::Forked
            | ArtifactCondition::DanglingLink => false,
        }
    }
}

/// Per-kind diagnosis: what was inspected and what came back unhealthy.
#[derive(Debug, Clone)]
pub struct ArtifactHealth {
    pub kind: ArtifactKind,
    /// Artifact catalog entries inspected for this kind.
    pub scanned: usize,
    /// Unhealthy artifacts, deterministically ordered.
    pub findings: Vec<ArtifactFinding>,
}

/// One kind's managed directory plus the assets this binary currently ships
/// for it.
pub(in crate::app::doctor) struct ManagedCatalog {
    pub(in crate::app::doctor) kind: ArtifactKind,
    pub(in crate::app::doctor) dir: PathBuf,
    /// Manifest key → rendered content, when this binary can reproduce what it
    /// would write here. `None` for routines: their rendered form pins a host
    /// identity that higher-level composition owns and that core deliberately
    /// never resolves on its own, so content drift is not decidable here (name
    /// retirement and collisions still are).
    pub(in crate::app::doctor) embedded: Option<BTreeMap<String, String>>,
    /// Manifest keys this binary ships and the workspace seeding policy
    /// seeds, always known.
    pub(in crate::app::doctor) shipped: BTreeSet<String>,
    /// Shipped defaults the workspace seeding policy leaves out. They are
    /// never missing, and a tracked copy is retired as a dropped default is.
    pub(in crate::app::doctor) left_out: BTreeSet<String>,
    /// Defaults a release demoted to workspace-local: a tracked copy is kept,
    /// never deprecated, and `orbit workspace sync` drops its provenance.
    pub(in crate::app::doctor) kept: BTreeSet<String>,
}

impl ManagedCatalog {
    fn rendered(
        kind: ArtifactKind,
        dir: PathBuf,
        assets: impl IntoIterator<Item = (String, String)>,
    ) -> Self {
        let embedded: BTreeMap<String, String> = assets.into_iter().collect();
        let shipped = embedded.keys().cloned().collect();
        Self {
            kind,
            dir,
            embedded: Some(embedded),
            shipped,
            left_out: BTreeSet::new(),
            kept: BTreeSet::new(),
        }
    }

    fn names_only(
        kind: ArtifactKind,
        dir: PathBuf,
        names: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            kind,
            dir,
            embedded: None,
            shipped: names.into_iter().collect(),
            left_out: BTreeSet::new(),
            kept: BTreeSet::new(),
        }
    }

    /// Add bundled reference copies this binary can reproduce but does not
    /// ship: a local copy is diagnosed against them, yet a missing one is not
    /// a fault, so they stay out of `shipped`.
    fn with_references(mut self, references: impl IntoIterator<Item = (String, String)>) -> Self {
        if let Some(embedded) = self.embedded.as_mut() {
            embedded.extend(references);
        }
        self
    }

    pub(in crate::app::doctor) fn path_of(&self, name: &str) -> PathBuf {
        self.dir.join(self.kind.layout().relative_path(name))
    }

    /// Drop the defaults a seeding policy leaves out from what this catalog
    /// counts as shipped.
    fn leaving_out(mut self, left_out: BTreeSet<String>) -> Self {
        self.shipped.retain(|name| !left_out.contains(name));
        if let Some(embedded) = self.embedded.as_mut() {
            embedded.retain(|name, _| !left_out.contains(name));
        }
        self.left_out = left_out;
        self
    }

    /// Keep tracked copies of the demoted defaults `kept` out of retirement.
    fn keeping<'a>(mut self, kept: impl IntoIterator<Item = &'a str>) -> Self {
        self.kept = kept.into_iter().map(str::to_string).collect();
        self
    }
}

/// Diagnose every definition-artifact kind. Probe failures degrade into
/// findings rather than aborting the pass, mirroring `orbit doctor`'s
/// contract that one broken subsystem never hides the rest.
pub fn inspect_definition_artifacts(rt: &Host) -> Result<Vec<ArtifactHealth>, OrbitError> {
    let mut report = Vec::new();
    for mut catalog in managed_catalogs(rt.base()) {
        let mut health = artifact_diagnostic::diagnose_catalog(rt, &catalog);
        health
            .findings
            .extend(artifact_diagnostic::diagnose_workspace_catalog_copies(
                rt.base(),
                catalog.kind,
            ));
        if catalog.kind == ArtifactKind::AutoTask
            && rt.base().local_root() != rt.base().shared_root()
        {
            // Both catalogs can supply an inspected definition. Diagnose
            // each with its own settings and manifest, retaining local
            // candidate faults as well as faults in the shared catalog.
            catalog.dir = auto_tasks_dir(&rt.base().shared_root());
            let shared = artifact_diagnostic::diagnose_catalog(rt, &catalog);
            health.scanned += shared.scanned;
            health.findings.extend(shared.findings);
        }
        if catalog.kind == ArtifactKind::Skill
            && let Some(base) = rt.base().global_root().parent()
        {
            let roots = skill_link_roots(base);
            let links = match dangling_client_skill_links(&roots) {
                Ok(links) => links,
                Err(error) => {
                    health.findings.push(ArtifactFinding {
                        kind: ArtifactKind::Skill,
                        name: "provider discovery links".to_string(),
                        path: base.to_path_buf(),
                        condition: ArtifactCondition::Faulty,
                        provenance: ArtifactProvenance::UserAuthored,
                        detail: format!("cannot inspect provider skill links: {error}"),
                        remediation: format!(
                            "Check access to the skill discovery roots beside `{}`, then rerun `orbit doctor`.",
                            base.display(),
                        ),
                    });
                    Vec::new()
                }
            };
            for path in links {
                let name = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("?")
                    .to_string();
                let detail = format!("dangling skill link at {} (target missing)", path.display());
                let remediation = skill_link_remediation(&path);
                health.findings.push(ArtifactFinding {
                    kind: ArtifactKind::Skill,
                    name,
                    path,
                    condition: ArtifactCondition::DanglingLink,
                    provenance: ArtifactProvenance::UserAuthored,
                    detail,
                    remediation,
                });
            }
        }
        report.push(health);
    }
    Ok(report)
}

/// Retire deprecated managed artifacts: delete the ones whose recorded
/// digest proves Orbit wrote them, preserve locally modified ones outside
/// the active catalog, and leave everything else — faulty, stale, and
/// user-authored files alike — exactly as found.
///
/// Returns the number of artifacts removed from the active catalog.
pub fn remove_stale_definition_artifacts(rt: &Base) -> Result<usize, OrbitError> {
    let mut removed = 0usize;
    for mut catalog in managed_catalogs(rt) {
        if catalog.kind == ArtifactKind::AutoTask {
            // Hold the shared catalog's owning cursor sidecar across the
            // manifest read, definition retirement and manifest persistence so
            // overlapping deletes, restores and syncs cannot lose an opt-out
            // or provenance update (matches `workspace sync` and CRUD).
            //
            // The local catalog is validated before any manifest is read, in a
            // primary checkout and a linked worktree alike: a catalog redirected
            // outside its Orbit directory must not be retired through its link.
            // In a linked worktree the shared catalog is validated the same way.
            // Absent catalogs resolve to `None` and contribute nothing.
            //
            // When neither the local nor the shared catalog has a managed
            // manifest, retirement is a no-op for both, so do not require the
            // sidecar: an unavailable or contended cursor must not abort
            // retirement of the catalogs that follow. This presence check
            // only decides whether the lock is needed; whenever a manifest
            // is present, `retire_catalog` re-reads it under the lock and
            // that locked read stays authoritative.
            let local_dir = resolve_local_auto_tasks_dir(rt)?;
            let shared_dir = resolve_shared_auto_tasks_dir(rt, local_dir.as_deref())?;
            let catalog_dirs: Vec<PathBuf> =
                local_dir.iter().chain(shared_dir.iter()).cloned().collect();
            if catalog_dirs
                .iter()
                .any(|dir| managed_manifest_present(&catalog, dir))
            {
                let state_path = cursor_state_path(&rt.shared_root().join("state"));
                removed += with_exclusive_file_lock(&state_path, "auto-task cursor", || {
                    // Re-validate both roots under the lock: the locked pass is
                    // the one that reads, retires and rewrites each manifest.
                    let locked_local_dir = resolve_local_auto_tasks_dir(rt)?;
                    let locked_shared_dir =
                        resolve_shared_auto_tasks_dir(rt, locked_local_dir.as_deref())?;
                    let mut count = 0usize;
                    for dir in locked_local_dir.into_iter().chain(locked_shared_dir) {
                        catalog.dir = dir;
                        count += retire_catalog(&catalog)?;
                    }
                    Ok::<_, OrbitError>(count)
                })?;
            }
        } else if catalog.kind == ArtifactKind::Routine {
            // Hold the workspace's advisory routines lock across the manifest
            // read, definition retirement and manifest persistence so
            // overlapping routine edits and `workspace sync` runs cannot lose
            // edits or provenance.
            //
            // When the routines catalog has no managed manifest, retirement is
            // a no-op, so do not require or create the lock file (matches the
            // auto-task branch). Whenever a manifest is present, or fails to
            // load, `retire_catalog` re-reads it under the lock so that locked
            // read stays authoritative.
            if managed_manifest_present(&catalog, &catalog.dir) {
                let lock_target = routines_lock_target(&rt.shared_root());
                removed += with_exclusive_file_lock(&lock_target, "routines", || {
                    retire_catalog(&catalog)
                })?;
            }
        } else {
            removed += retire_catalog(&catalog)?;
        }
    }
    Ok(removed)
}

/// Validate the local auto-task catalog root before reading its manifest or
/// retiring definitions, in a primary checkout as well as a linked worktree.
///
/// An absent local catalog returns `Ok(None)`; any refused root fails closed
/// with `InvalidInput`, as the shared catalog does.
fn resolve_local_auto_tasks_dir(rt: &Base) -> Result<Option<PathBuf>, OrbitError> {
    validated_catalog_dir(&rt.local_root())
}

/// Validate the shared auto-task catalog root for linked worktrees before
/// reading its manifest or retiring definitions.
///
/// A shared catalog that resolves to the local one is skipped, so it is never
/// retired twice. An absent shared catalog returns `Ok(None)` so ordinary
/// retirement keeps proceeding; any refused root fails closed with
/// `InvalidInput`.
fn resolve_shared_auto_tasks_dir(
    rt: &Base,
    local_dir: Option<&Path>,
) -> Result<Option<PathBuf>, OrbitError> {
    if rt.local_root() == rt.shared_root() {
        return Ok(None);
    }
    let shared = validated_catalog_dir(&rt.shared_root())?;
    Ok(shared.filter(|dir| Some(dir.as_path()) != local_dir))
}

/// Validate one Orbit directory's auto-task catalog: `Ok(None)` when absent,
/// `InvalidInput` when refused.
fn validated_catalog_dir(orbit_dir: &Path) -> Result<Option<PathBuf>, OrbitError> {
    match validated_auto_tasks_dir(orbit_dir) {
        Ok(dir) => Ok(Some(dir)),
        Err(AutoTasksDirectoryError::Missing) => Ok(None),
        Err(AutoTasksDirectoryError::Invalid(message)) => Err(OrbitError::InvalidInput(message)),
    }
}

/// Whether the catalog directory holds a managed manifest.
///
/// A manifest that fails to load counts as present, so the locked
/// retirement pass surfaces the load error instead of silently skipping a
/// catalog whose provenance cannot be read.
fn managed_manifest_present(catalog: &ManagedCatalog, dir: &Path) -> bool {
    match load_managed_asset_manifest(
        &dir.join(MANAGED_ASSET_MANIFEST_FILE),
        catalog.kind.asset_kind(),
        catalog.kind.layout(),
    ) {
        Ok(Some(_)) => true,
        Ok(None) => false,
        Err(_) => true,
    }
}

/// Command that refreshes the catalog containing this artifact kind.
pub(in crate::app::doctor) fn init_command(kind: ArtifactKind) -> &'static str {
    match kind {
        ArtifactKind::Skill | ArtifactKind::Job | ArtifactKind::Activity => "orbit init",
        ArtifactKind::AutoTask | ArtifactKind::Routine => "orbit workspace sync",
    }
}

/// The base branch shipped auto-tasks in this runtime's catalogs are
/// judged against: the registered base branch of the workspace whose
/// catalog is being read.
///
/// A bound runtime already carries that branch. An unbound runtime — for
/// example `orbit doctor --root <workspace>` run from outside the
/// checkout, where root resolution supplies no binding — recovers it from
/// the registry entry whose checkout claims this runtime's shared or
/// local root as its orbit dir, when every such entry agrees on the
/// branch. Anything else keeps the `[workflow] base_branch` fallback.
pub(in crate::app::doctor) fn catalog_auto_task_base_branch(runtime: &Base) -> String {
    if runtime.workspace_runtime_binding().is_some() {
        return runtime.workspace_base_branch().to_string();
    }
    let registered_branch = (|| {
        let path = orbit_registry::workspace_registry::registry_path_for(&runtime.global_root());
        let load = orbit_registry::workspace_registry::load_registry_from_read_only(&path).ok()?;
        let candidates = [
            runtime.shared_root(),
            runtime.local_root(),
            runtime.paths().local_dir.clone(),
        ];
        let canonical = |path: &Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        let mut branches = BTreeSet::new();
        for (workspace, checkout) in
            orbit_registry::workspace_registry::local_workspaces(&load.registry)
        {
            if candidates
                .iter()
                .any(|candidate| canonical(candidate) == canonical(&checkout.orbit_dir))
            {
                branches.insert(workspace.base_branch.clone());
            }
        }
        (branches.len() == 1).then(|| branches.into_iter().next())?
    })();
    registered_branch.unwrap_or_else(|| runtime.workspace_base_branch().to_string())
}

/// Every managed catalog for this runtime, in doctor display order.
fn managed_catalogs(runtime: &Base) -> Vec<ManagedCatalog> {
    let global_root = runtime.global_root();
    let local_dir = runtime.paths().local_dir.clone();
    // An unreadable policy is a config fault the config check reports; the
    // artifact pass judges the catalog as the default policy would.
    let left_out = runtime_seeding_policies(runtime)
        .map(|policies| SeedingPolicyExclusions::of(&policies))
        .unwrap_or_default();
    let auto_task_base_branch = catalog_auto_task_base_branch(runtime);
    let owned = |assets: &[(&str, &str)]| -> Vec<(String, String)> {
        assets
            .iter()
            .map(|(name, content)| ((*name).to_string(), (*content).to_string()))
            .collect()
    };

    vec![
        ManagedCatalog::rendered(
            ArtifactKind::Skill,
            global_root.join("skills"),
            DEFAULT_SKILL_FILES.iter().map(|(name, content)| {
                (
                    (*name).to_string(),
                    inject_skill_template_tokens(content, &global_root),
                )
            }),
        ),
        ManagedCatalog::rendered(
            ArtifactKind::Job,
            global_root.join("resources/jobs"),
            owned(DEFAULT_JOB_FILES),
        ),
        ManagedCatalog::rendered(
            ArtifactKind::Activity,
            global_root.join("resources/activities"),
            owned(DEFAULT_ACTIVITY_FILES),
        ),
        ManagedCatalog::rendered(
            ArtifactKind::AutoTask,
            auto_tasks_dir(&local_dir),
            DEFAULT_AUTO_TASK_FILES.iter().map(|(name, content)| {
                (
                    (*name).to_string(),
                    render_default_auto_task(content, &auto_task_base_branch).into_owned(),
                )
            }),
        )
        // A kept demoted default is not seeded, but its local copy is still
        // diagnosed against the bundled reference body (stale contract).
        .with_references(REFERENCE_AUTO_TASK_FILES.iter().map(|(name, content)| {
            (
                (*name).to_string(),
                render_default_auto_task(content, &auto_task_base_branch).into_owned(),
            )
        }))
        .leaving_out(left_out.auto_task_set())
        .keeping(DEMOTED_DEFAULT_AUTO_TASKS.iter().copied()),
        // Routines are loaded and reconciled from the shared catalog. A linked
        // worktree's `local_dir` is its own `.orbit` and must not hide a fault
        // in the catalog the loader and sweep read. Auto-task writes stay
        // local; inspection and deprecated-artifact retirement also cover the
        // shared fallback catalog in linked worktrees.
        ManagedCatalog::names_only(
            ArtifactKind::Routine,
            runtime.shared_root().join("routines"),
            DEFAULT_ROUTINE_FILES
                .iter()
                .map(|(name, _)| (*name).to_string()),
        )
        .leaving_out(left_out.routine_set()),
    ]
}

/// Read one artifact file, treating an unreadable file as absent.
pub(in crate::app::doctor) fn read_artifact(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// Classify a file's provenance against the manifest digest recorded for it.
///
/// Routines get the same shape-aware answer `orbit workspace sync` gives: an
/// operator's `enabled` opt-in or a dropped `hosts:` key on a template Orbit
/// shipped is still Orbit-written, so the two surfaces never disagree about
/// whether a retired default is safe to delete.
pub(in crate::app::doctor) fn provenance(
    kind: ArtifactKind,
    name: &str,
    tracked: Option<&String>,
    on_disk: &str,
) -> ArtifactProvenance {
    match tracked {
        Some(digest) if *digest == sha256_hex(on_disk.as_bytes()) => {
            ArtifactProvenance::OrbitWritten
        }
        Some(digest)
            if kind == ArtifactKind::Routine && is_orbit_written_routine(name, digest, on_disk) =>
        {
            ArtifactProvenance::OrbitWritten
        }
        Some(_) => ArtifactProvenance::LocallyModified,
        None => ArtifactProvenance::UserAuthored,
    }
}

/// Retire one catalog's deprecated managed artifacts and drop them from its
/// manifest. Returns how many left the active catalog.
fn retire_catalog(catalog: &ManagedCatalog) -> Result<usize, OrbitError> {
    let kind = catalog.kind;
    let manifest_path = catalog.dir.join(MANAGED_ASSET_MANIFEST_FILE);
    let Some(manifest) =
        load_managed_asset_manifest(&manifest_path, kind.asset_kind(), kind.layout())?
    else {
        return Ok(0);
    };
    #[cfg(feature = "test-support")]
    if kind == ArtifactKind::AutoTask {
        after_auto_task_manifest_read();
    }

    let mut retired = 0usize;
    let mut settled = Vec::new();
    for (name, digest) in &manifest.assets {
        if catalog.shipped.contains(name) || catalog.kept.contains(name) {
            continue;
        }
        let relative = kind.layout().relative_path(name);
        let path = match resolve_confined_asset_path(&catalog.dir, &relative)? {
            ConfinedAssetPath::File(path) => path,
            ConfinedAssetPath::Missing => {
                // Already gone: drop the manifest entry so the next pass is clean.
                settled.push(name.clone());
                continue;
            }
            ConfinedAssetPath::Unsafe(path) => {
                tracing::warn!(
                    target: "orbit.core.artifact_health",
                    artifact_kind = kind.singular(),
                    artifact = name.as_str(),
                    path = %path.display(),
                    "skipped deprecated artifact retirement: linked or non-file path component"
                );
                continue;
            }
        };
        let on_disk = std::fs::read_to_string(&path).map_err(|error| {
            OrbitError::Io(format!(
                "read deprecated {} '{}': {error}",
                kind.singular(),
                path.display()
            ))
        })?;
        #[cfg(feature = "test-support")]
        if kind == ArtifactKind::Routine {
            after_routine_retire_read();
        }
        // Deletion outright requires an exact digest match, the same
        // `byte_exact` test `reconcile_default_routines` applies: a routine
        // recognized as Orbit-written by shape rather than by digest (an
        // operator's lifecycle edit) is not byte-for-byte what Orbit wrote,
        // so it is preserved here exactly as `workspace sync` preserves it —
        // `is_removable()` alone does not license the delete.
        if sha256_hex(on_disk.as_bytes()) == *digest {
            std::fs::remove_file(&path).map_err(|error| {
                OrbitError::Io(format!(
                    "retire deprecated {} '{}': {error}",
                    kind.singular(),
                    path.display()
                ))
            })?;
        } else {
            let preserved = preserve_modified_retired_asset(
                &catalog.dir,
                kind.asset_kind(),
                kind.layout(),
                name,
                &path,
            )?;
            tracing::warn!(
                target: "orbit.core.artifact_health",
                artifact_kind = kind.singular(),
                artifact = name.as_str(),
                preserved = %preserved.display(),
                "deprecated artifact differs from the bytes Orbit wrote and was preserved outside the active catalog"
            );
        }
        settled.push(name.clone());
        retired += 1;
    }

    if !settled.is_empty() {
        let mut next = manifest.clone();
        for name in &settled {
            next.assets.remove(name);
        }
        write_managed_asset_manifest(&manifest_path, &next)?;
    }
    Ok(retired)
}

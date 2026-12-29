//! The digests that bind a grant to the code it was given for (STD-05 §R21).
//!
//! A grant covers the plugin's whole folder: the enabling, installing or
//! upgrading command records one digest over every file in it, and Orbit
//! compares the folder with that digest when it loads the plugin and again
//! before each call. The folder may only change through those commands.
//!
//! Programs outside the folder (`requires.programs`, or a backend command
//! given as an absolute path) belong to the operator, who updates them with
//! their own tools. Their digests are recorded too, but a difference is only
//! reported by the doctor; the plugin keeps running.
//!
//! The digests live in the grant witness, not in `orbit.db`: a confined
//! backend can never write the witness (see [`super::grants`]).

use orbit_common::OrbitError;
use orbit_tools::plugin::{
    LoadedPlugin, PluginBackendSpec, PluginFileGuard, PluginProgramGrants, PluginProgramStatus,
    manifest_digest, plugin_program_digest, plugin_tree_digest,
};
use orbit_types::plugin::{
    InstalledPlugin, MANIFEST_FILE_NAME, escape_terminal_control, posix_shell_word,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::grants::{recorded_content, verify_install_path, verify_recorded_grants};

/// The digest of a plugin's folder, and whether an operator granted it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginFilesConsent {
    pub digest: String,
    /// `false` after an install or upgrade that still needs `orbit plugin
    /// enable`: the files are known, and nothing may run them yet.
    pub granted: bool,
}

/// What the grant witness records about the code a grant covers. Both parts
/// are empty in a witness written before Orbit recorded them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginContentConsent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<PluginFilesConsent>,
    /// Digest of each consented program outside the folder, by its path.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub program_digests: BTreeMap<PathBuf, String>,
}

impl PluginContentConsent {
    /// Grant `files`, the digest of `plugin`'s folder, and the programs it
    /// runs from outside that folder as they are now.
    pub fn granting(files: String, plugin: &LoadedPlugin, programs: &PluginProgramGrants) -> Self {
        let program_digests = outside_programs(plugin, programs)
            .into_iter()
            // A program that cannot be read has no digest to record; the
            // doctor names it.
            .filter_map(|path| {
                let digest = plugin_program_digest(&path).ok()?;
                Some((path, digest))
            })
            .collect();
        Self {
            files: Some(PluginFilesConsent {
                digest: files,
                granted: true,
            }),
            program_digests,
        }
    }

    /// Move the recorded digests of followed programs to their new targets.
    pub(super) fn follow_programs(
        &mut self,
        previous: &BTreeMap<String, PathBuf>,
        current: &BTreeMap<String, PathBuf>,
    ) {
        for (program, path) in current {
            let Some(old) = previous.get(program).filter(|old| *old != path) else {
                continue;
            };
            if !current.values().any(|kept| kept == old) {
                self.program_digests.remove(old);
            }
            if let Ok(digest) = plugin_program_digest(path) {
                self.program_digests.insert(path.clone(), digest);
            }
        }
    }
}

/// The call-time half of the check: reads the witness again, so a runtime
/// that loaded the plugin long ago follows an upgrade or a revoked grant.
pub(super) struct InstalledFileGuard;

impl PluginFileGuard for InstalledFileGuard {
    fn verify(&self, spec: &PluginBackendSpec) -> Result<Option<String>, OrbitError> {
        let name = &spec.provenance.name;
        let refuse = |reason: String| {
            OrbitError::PolicyDenied(format!(
                "plugin '{name}' is inactive: {reason}. Run `orbit plugin doctor` for the step \
                 that makes it active"
            ))
        };
        let content = recorded_content(&spec.global_root, name)
            .ok_or_else(|| refuse("its authorization record is missing or unreadable".into()))?;
        check_files(name, &spec.plugin_root, content).map_err(refuse)
    }
}

/// Canonicalize `path`, keeping it as written when resolution fails so
/// callers still inspect or report missing, dangling, or unreadable entries.
fn resolve_or_keep(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// The programs `plugin` runs that are not files of its own folder.
fn outside_programs(plugin: &LoadedPlugin, programs: &PluginProgramGrants) -> BTreeSet<PathBuf> {
    programs
        .programs
        .values()
        .chain([&plugin.backend_command])
        .filter(|path| !path.starts_with(&plugin.root))
        // A backend command may be a link; its content is what runs.
        // Keep unreadable paths so the doctor reports them instead of dropping them.
        .map(|path| resolve_or_keep(path))
        .collect()
}

/// Whether every outside reference to `path` is a followed program that would
/// now run another file the sandbox grants and Orbit can read.
///
/// An auto-updated CLI routinely moves its symlink to a new version and removes
/// the old executable before the plugin runs again; the next call refreshes the
/// witness. `inspected` holds what each program would run, so a successor is
/// read only after it passed the checks a call makes.
fn is_superseded_followed_program(
    path: &Path,
    plugin: &LoadedPlugin,
    programs: &PluginProgramGrants,
    inspected: &[PluginProgramStatus],
) -> bool {
    if !plugin.backend_command.starts_with(&plugin.root)
        && resolve_or_keep(&plugin.backend_command) == path
    {
        return false;
    }
    let mut references = programs
        .programs
        .iter()
        .filter(|(_, recorded)| {
            !recorded.starts_with(&plugin.root) && resolve_or_keep(recorded) == path
        })
        .peekable();
    references.peek().is_some()
        && references.all(|(name, _)| {
            inspected
                .iter()
                .find(|status| status.name == *name)
                .filter(|status| status.follow_link.is_some() && status.granted())
                .and_then(|status| status.path.as_deref())
                .is_some_and(|current| current != path && plugin_program_digest(current).is_ok())
        })
}

/// Compare an enabled row's folder with the digest it was granted with.
///
/// Runs after the grant and path checks, so the witness is readable and the
/// folder is this host's install. `Err` is the operator-facing diagnostic.
pub(super) fn verify_installed_files(
    global_root: &Path,
    installed: &InstalledPlugin,
) -> Result<(), String> {
    let root = Path::new(&installed.install_path);
    let content = recorded_content(global_root, &installed.name).unwrap_or_default();
    check_files(&installed.name, root, content).map_err(|reason| {
        // `enable` grants the files as they are, but it does not replace the
        // recorded manifest digest, which only an install does.
        let manifest_changed = std::fs::read(root.join(MANIFEST_FILE_NAME)).map_or(true, |raw| {
            manifest_digest(&raw) != installed.manifest_digest
        });
        let name = &installed.name;
        let remedy = if manifest_changed {
            format!(
                "Reinstall it from a source you trust with `orbit plugin add <source> --force`, \
                 then run `orbit plugin enable {name}`."
            )
        } else {
            format!(
                "If you made this change, review the files and run `orbit plugin enable {name}` \
                 to grant them; otherwise reinstall it from a source you trust with `orbit \
                 plugin add <source> --force`."
            )
        };
        format!("plugin '{name}' is refused: {reason}. {remedy}")
    })?;
    Ok(())
}

/// The digest `root` was granted with when it still matches, `None` when the
/// grant recorded no digest, and otherwise why its files may not run.
fn check_files(
    name: &str,
    root: &Path,
    content: PluginContentConsent,
) -> Result<Option<String>, String> {
    let Some(files) = content.files else {
        return Ok(None);
    };
    let current = plugin_tree_digest(root).map_err(|error| {
        format!(
            "its files at {} cannot be compared with the stored digest {}: {error}",
            root.display(),
            files.digest
        )
    })?;
    if current != files.digest {
        return Err(format!(
            "its files changed outside `orbit plugin add` and `orbit plugin upgrade`; the digest \
             {current} of the files at {} does not match the stored digest {}",
            root.display(),
            files.digest
        ));
    }
    if !files.granted {
        return Err(format!(
            "its files changed in an upgrade that needs a new grant; run `orbit plugin enable \
             {name}` to review it"
        ));
    }
    Ok(Some(current))
}

/// The command that records the followed programs again. It names every one,
/// because `enable` pins each program it is not told to follow.
fn follow_command(name: &str, inspected: &[PluginProgramStatus]) -> String {
    let mut command = format!("orbit plugin enable {name}");
    for status in inspected
        .iter()
        .filter(|status| status.follow_link.is_some())
    {
        let program = posix_shell_word(&status.name).unwrap_or("<program>".into());
        command.push_str(&format!(" --follow {program}"));
    }
    command
}

/// What the doctor reports about the code one enabled plugin's grant covers,
/// each entry naming the step that settles it. A row that is refused at load
/// has its own finding and yields nothing here. `inspected` is what each of
/// `programs` would run now.
pub fn plugin_content_findings(
    global_root: &Path,
    installed: &InstalledPlugin,
    plugin: &LoadedPlugin,
    programs: &PluginProgramGrants,
    inspected: &[PluginProgramStatus],
) -> Vec<String> {
    if !installed.enabled
        || verify_recorded_grants(global_root, installed).is_err()
        || verify_install_path(global_root, installed).is_err()
    {
        return Vec::new();
    }
    let name = &installed.name;
    let content = recorded_content(global_root, name).unwrap_or_default();
    let mut findings: Vec<String> = inspected
        .iter()
        .filter(|status| status.follow_link.is_some())
        .filter_map(|status| {
            if let Some(problem) = &status.problem {
                return Some(problem.clone());
            }
            let path = status.path.as_deref()?;
            plugin_program_digest(path).err().map(|error| {
                let fix = if error.kind() == std::io::ErrorKind::PermissionDenied {
                    "give read access only to the user that runs Orbit"
                } else {
                    "fix the read error"
                };
                format!(
                    "plugin '{name}' cannot read followed program '{}' at {}: {error}. Check that \
                     it is the program you expect and {fix}, then run `{}` to record it",
                    escape_terminal_control(&status.name),
                    escape_terminal_control(&path.to_string_lossy()),
                    follow_command(name, inspected),
                )
            })
        })
        .collect();
    if content.files.is_none() {
        findings.push(format!(
            "plugin '{name}' was granted before Orbit recorded a digest of its files, so Orbit \
             cannot tell whether they changed; it keeps running. Run `orbit plugin enable \
             {name}` to grant the files it has now; its recorded permissions stay as they are"
        ));
        return findings;
    }
    findings.extend(
        outside_programs(plugin, programs)
            .into_iter()
            .filter_map(|path| {
                let recorded = content.program_digests.get(&path);
                let shown = path.to_string_lossy();
                let shown = escape_terminal_control(&shown);
                match (plugin_program_digest(&path), recorded) {
                    (Ok(current), Some(recorded)) if current == *recorded => None,
                    (Ok(current), Some(recorded)) => Some(format!(
                        "plugin '{name}' runs {shown}, which changed after it was granted: its \
                     digest was {recorded} and is now {current}; the plugin keeps running it. \
                     If you updated it, run `orbit plugin enable {name}` to record the new one"
                    )),
                    (Ok(_), None) => Some(format!(
                        "plugin '{name}' runs {shown}, but its grant records no digest of that \
                     program; the plugin keeps running it. Run `orbit plugin enable {name}` to \
                     record one"
                    )),
                    // An unchanged followed program is reported above.
                    (Err(_), _)
                        if inspected.iter().any(|status| {
                            status.follow_link.is_some() && status.path.as_ref() == Some(&path)
                        }) || is_superseded_followed_program(
                            &path, plugin, programs, inspected,
                        ) =>
                    {
                        None
                    }
                    (Err(error), _) => Some(format!(
                        "plugin '{name}' runs {shown}, which Orbit cannot read to compare with its \
                     grant: {error}"
                    )),
                }
            }),
    );
    findings
}

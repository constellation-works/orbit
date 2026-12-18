use super::*;
use crate::github_run_log_cache::GITHUB_RUN_LOG_CACHE_DIR;

/// Host ceiling on `spec.backend.timeout_ms`.
pub const PLUGIN_TIMEOUT_CEILING_MS: u64 = 300_000;

/// Store directories under Orbit's global root that a confined `orbit tool
/// run` appends to. This is the same inventory the agent sandbox grants a
/// nested Orbit process (`orbit-core`'s `append_linux_runtime_write_roots`),
/// and it is deliberately *not* the root itself: `bin/orbit` is executed
/// unconfined by the scheduler and every worker, `plugins/` records what each
/// plugin is allowed to do, and `config.toml`, `mcp-callers.toml` and
/// `clock.toml` are host configuration. Those stay readable and unwritable
/// [ORB-12777].
pub(super) const ORBIT_TOOLS_GLOBAL_WRITE_DIRS: &[&str] = &["state/logs", "state/audit", "tasks"];

/// Individual files under the global root the child opens for writing: the
/// audit/task store's WAL file set, and the executable-generation locks every
/// `orbit` process pins before it bootstraps.
///
/// Each is granted only when it already exists as a regular file. A Landlock
/// rule binds an inode, so a name that is not there yet cannot be granted —
/// and materialising one here would be a write no grant made. Before a
/// confined spawn, the host pins `orbit.db` (and `semantic.db` when that file
/// is named) so a missing WAL sidecar is created outside the sandbox and is
/// not unlinked for the child's life. Generation locks are already pinned by
/// the spawning process.
pub(super) const ORBIT_TOOLS_GLOBAL_WRITE_FILES: &[&str] = &[
    "orbit.db",
    "orbit.db-wal",
    "orbit.db-shm",
    ".generation.lock",
    ".generation-admission.lock",
];

/// The product-identity marker file Orbit reads in an Orbit root and in every
/// physical ancestor of one before it opens state (`orbit-core`'s
/// `application::workspace::product_profile`). Named here because a confined
/// `orbit tool run` performs that check too: the sandbox grants the child read
/// on each marker that exists above its roots, and nothing else there.
pub const ORBIT_PRODUCT_MARKER: &str = ".orbit-product";

/// Host-owned trees beneath the global root that no plugin child may read,
/// whatever else it was granted.
///
/// `state/plugin-callbacks/` holds the live callback credentials: a plugin
/// that could read the directory could present another plugin's token, and
/// one that could list it could enumerate every backend running on the host.
/// A confined child is granted its *own* record as a single file instead
/// ([`PluginSandboxProfile::with_callback_session`]), which is what lets the
/// child check that the credential descriptor it inherited really is the
/// record the host wrote for it. `plugins/.grants/` holds the
/// grant witnesses that decide what each plugin is authorized to do; those are
/// the host's answer, never a plugin's input, and the child is likewise
/// granted only its own ([`plugin_grant_witness_relative`]) so it can verify
/// its own row and read nothing about any other plugin [ORB-12798].
///
/// `state/plugins/` holds every plugin's `{{plugin_state}}`, the one place
/// the standard gives a plugin for durable state — including a credential it
/// must keep, such as an OAuth refresh token. Another plugin reading it could
/// act as that plugin, so the tree is denied and the child is granted back
/// only its own `state/plugins/<ns>` ([`PluginBackendSpec::state_dir`]).
///
/// [`PLUGIN_SECRET_STORE_DIR`] holds the values operators set with `orbit
/// plugin secret set`. Nothing in it is granted back, not even a plugin's own
/// file: the host reads a value and hands it to the backend, so a plugin child
/// never needs the store itself.
///
/// [`DECISION_CHANNEL_STORE_DIR`] holds every decision channel's token key,
/// the same value the bound plugin receives as its `channel_key` secret. It
/// is denied whole, staged writes included, and nothing in it is granted
/// back: a channel's key reaches its bound plugin only through
/// `context.secrets`.
///
/// [`GITHUB_RUN_LOG_CACHE_DIR`] is the broker's cache of completed GitHub run
/// logs. An agent reads one only through the bounded, redacted
/// `github.run.logs` response, so the agent sandbox masks it (`orbit-runtime`'s
/// `plugin_masked_trees`). A plugin granted `orbit_tools` or a `$ORBIT_ROOT`
/// read holds the whole global root, so the cache is denied whole here as
/// well, with nothing granted back [ORB-25955].
pub(super) const PLUGIN_GLOBAL_READ_DENY_DIRS: &[&str] = &[
    // Only the owner resolves roles. Backends receive the selected bytes in context.
    "protected",
    "state/plugin-callbacks",
    "plugins/.grants",
    "state/plugins",
    PLUGIN_SECRET_STORE_DIR,
    DECISION_CHANNEL_STORE_DIR,
    GITHUB_RUN_LOG_CACHE_DIR,
];

/// The host-owned secret store, relative to the global root (`orbit-core`'s
/// `runtime::plugin::secrets`). Named here because the sandbox decides who may
/// read it: no plugin child, whatever it was granted.
pub const PLUGIN_SECRET_STORE_DIR: &str = "state/plugin-secrets";

/// Core's decision-channel store, relative to the global root (`orbit-core`'s
/// `app::task::decision_channel`). It mirrors every channel's token
/// key, so no plugin child may read it and an agent sandbox masks it.
pub const DECISION_CHANNEL_STORE_DIR: &str = "state/decision-channels";

/// Host-owned directory beside the namespace install directories, holding one
/// grant-authorization witness per plugin (`orbit-core`'s `runtime::plugin::grants`).
/// Named here because the sandbox decides who may read it.
pub const PLUGIN_GRANT_WITNESS_DIR: &str = ".grants";

/// Host-owned directory beside the grant witnesses, holding one link per
/// granted `requires.programs` name in each plugin's subdirectory. Each link
/// points at the recorded executable, so a child's `PATH` can resolve the
/// declared name whatever the symlink layout on the operator's `PATH` was.
/// The plugin is granted read on it and never write, so it cannot re-point a
/// granted name; only the host writes these links.
const PLUGIN_PROGRAM_LINK_DIR: &str = ".programs";

/// The same narrowing for the workspace's `.orbit/`: the stores a callback
/// writes, never `plugins.yaml` (the install pin), `routines/`, `auto_tasks/`
/// or `config.toml`.
pub(super) const ORBIT_TOOLS_WORKSPACE_WRITE_DIRS: &[&str] = &[
    "tasks",
    "frictions",
    "state/audit",
    "state/logs",
    "state/job-runs",
];

/// The workspace lexical index's WAL file set, granted on the same terms as
/// [`ORBIT_TOOLS_GLOBAL_WRITE_FILES`]. Callback session files live at
/// `state/plugin-callbacks/` under the global root, which is absent from
/// both write inventories: the host writes them, and the child must not.
pub(super) const ORBIT_TOOLS_WORKSPACE_WRITE_FILES: &[&str] = &[
    "state/semantic.db",
    "state/semantic.db-wal",
    "state/semantic.db-shm",
];

/// The effective `[plugins.<ns>]` section: what the operator configured over
/// the manifest's declared defaults, checked against the plugin's own schema
/// before the host built this spec (§1).
///
/// A section may hold credentials — a plugin that talks to a paid API is
/// configured with its token like any other key — so it reaches the backend
/// process and nothing else. `Debug` prints the key names and never a value,
/// which keeps the section out of a log line that formats a spec, and no
/// caller formats it by hand.
#[derive(Clone, PartialEq)]
pub struct PluginConfigSection(Value);

impl PluginConfigSection {
    /// Wrap an already-resolved section. The host resolves it once, so both
    /// dispatch surfaces read the same object.
    pub fn new(section: Value) -> Self {
        Self(section)
    }

    /// The section as the backend receives it, with every JSON type intact.
    pub fn as_value(&self) -> &Value {
        &self.0
    }

    /// The declared keys, in section order. Values are deliberately absent.
    pub fn keys(&self) -> Vec<&str> {
        self.0
            .as_object()
            .map(|values| values.keys().map(String::as_str).collect())
            .unwrap_or_default()
    }

    /// The same section rendered for `{{config.<key>}}`, where a template can
    /// only interpolate text: strings as themselves, every other JSON scalar
    /// as its JSON form.
    pub fn rendered_values(&self) -> BTreeMap<String, String> {
        self.0
            .as_object()
            .map(|values| {
                values
                    .iter()
                    .map(|(key, value)| {
                        let rendered = match value {
                            Value::String(text) => text.clone(),
                            other => other.to_string(),
                        };
                        (key.clone(), rendered)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

impl Default for PluginConfigSection {
    /// A plugin that declares no keys and is configured with none still has a
    /// section: an empty object, so a backend reads `context.config` the same
    /// way whether or not the operator wrote a `[plugins.<ns>]` table.
    fn default() -> Self {
        Self(Value::Object(serde_json::Map::new()))
    }
}

impl fmt::Debug for PluginConfigSection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("PluginConfigSection")
            .field(&self.keys())
            .finish()
    }
}

/// One declared secret as a backend receives it: the value and the opaque
/// version it was stored at (design §3, "Plugin secrets").
///
/// `Debug` never prints the value, so a delivered secret cannot reach a log
/// line through a formatted struct.
#[derive(Clone, PartialEq, Eq)]
pub struct DeliveredPluginSecret {
    pub value: String,
    pub version: String,
}

impl fmt::Debug for DeliveredPluginSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeliveredPluginSecret")
            .field("value", &"<redacted>")
            .field("version", &self.version)
            .finish()
    }
}

/// Where the values behind a plugin's declared secrets are read from, and
/// where a backend's rotation is written back.
///
/// The host implements it over its own secret store, and `orbit plugin test`
/// over the fixture secrets a golden supplies, so a conformance run never
/// reads a real host secret. It is asked once per call: a value the operator
/// set since the last call is what the next call carries, `mcp` included.
pub trait PluginSecretSource: Send + Sync {
    /// The value and version of each of `names` that is set. An unset name is
    /// absent from the map, not an error.
    fn read(&self, names: &[String])
    -> Result<BTreeMap<String, DeliveredPluginSecret>, OrbitError>;

    /// Store `value` as `name` only if it is still at `expected_version`
    /// (`None`: only while it is unset) — a backend's `secret_updates`
    /// entry. The check and the write must be one step, so of two updates
    /// expecting the same version exactly one is applied.
    ///
    /// The default stores nothing: a source that is not the host's store,
    /// such as a conformance run's fixtures, refuses every update.
    fn compare_and_swap(
        &self,
        name: &str,
        value: &str,
        expected_version: Option<&str>,
    ) -> Result<PluginSecretRotation, OrbitError> {
        let _ = (name, value, expected_version);
        Ok(PluginSecretRotation::Unsupported)
    }
}

/// The outcome of [`PluginSecretSource::compare_and_swap`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginSecretRotation {
    /// The expectation held and the new value is stored at `version`.
    Applied { version: String },
    /// The stored version is not the expected one; nothing was stored.
    Stale,
    /// This source does not store updates; nothing was stored.
    Unsupported,
}

/// The plugin's declared secret names and the source their values come from.
///
/// Delivery is bounded here rather than trusted to the source: whatever a
/// source returns, a call carries only names the plugin's own manifest
/// declares, and a backend may rotate only the ones it declares `rotatable`.
/// `Debug` names the declared secrets and never a value.
#[derive(Clone, Default)]
pub struct PluginSecretDelivery {
    declared: Vec<String>,
    rotatable: Vec<String>,
    source: Option<Arc<dyn PluginSecretSource>>,
}

impl PluginSecretDelivery {
    /// Deliver `declared` from `source`. None is rotatable until
    /// [`Self::with_rotatable`] names them.
    pub fn new(declared: Vec<String>, source: Arc<dyn PluginSecretSource>) -> Self {
        Self {
            declared,
            rotatable: Vec::new(),
            source: Some(source),
        }
    }

    /// The declared names the manifest marks `rotatable: true`: the only ones
    /// a backend's `secret_updates` may replace.
    pub fn with_rotatable(mut self, rotatable: Vec<String>) -> Self {
        self.rotatable = rotatable;
        self
    }

    /// The manifest's `spec.secrets` names.
    pub fn declared(&self) -> &[String] {
        &self.declared
    }

    /// Whether the manifest declares `name`.
    pub fn declares(&self, name: &str) -> bool {
        self.declared.iter().any(|declared| declared == name)
    }

    /// Whether the manifest declares `name` and marks it `rotatable`.
    pub(crate) fn is_rotatable(&self, name: &str) -> bool {
        self.declares(name) && self.rotatable.iter().any(|rotatable| rotatable == name)
    }

    /// Apply one backend update through the source's compare-and-swap. The
    /// caller has already checked that `name` is rotatable.
    pub fn compare_and_swap(
        &self,
        name: &str,
        value: &str,
        expected_version: Option<&str>,
    ) -> Result<PluginSecretRotation, OrbitError> {
        match &self.source {
            Some(source) => source.compare_and_swap(name, value, expected_version),
            None => Ok(PluginSecretRotation::Unsupported),
        }
    }

    /// What one call carries: each declared secret that is set, by name.
    /// `None` when the plugin declares no secrets, so its request has no
    /// `secrets` object at all.
    pub fn resolve(&self) -> Result<Option<BTreeMap<String, DeliveredPluginSecret>>, OrbitError> {
        if self.declared.is_empty() {
            return Ok(None);
        }
        let Some(source) = &self.source else {
            return Ok(Some(BTreeMap::new()));
        };
        let mut secrets = source.read(&self.declared)?;
        secrets.retain(|name, _| self.declared.contains(name));
        Ok(Some(secrets))
    }
}

impl PartialEq for PluginSecretDelivery {
    fn eq(&self, other: &Self) -> bool {
        self.declared == other.declared
            && self.rotatable == other.rotatable
            && match (&self.source, &other.source) {
                (None, None) => true,
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                _ => false,
            }
    }
}

impl fmt::Debug for PluginSecretDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PluginSecretDelivery")
            .field("declared", &self.declared)
            .field("rotatable", &self.rotatable)
            .finish_non_exhaustive()
    }
}

/// The per-plugin facts a backend needs to run one of its tools.
#[derive(Debug, Clone, PartialEq)]
pub struct PluginBackendSpec {
    pub provenance: PluginProvenance,
    pub plugin_root: PathBuf,
    /// `ORBIT_PLUGIN_STATE`: the host's per-plugin state directory.
    pub state_dir: PathBuf,
    /// Orbit's own global root. A backend granted `orbit_tools` calls
    /// `orbit tool run`, which reads this root and the workspace's `.orbit/`
    /// and appends to some of the stores beneath them, so the sandbox opens
    /// them for that grant and for no other — the roots read-only, the stores
    /// by name (see `ORBIT_TOOLS_GLOBAL_WRITE_DIRS`).
    pub global_root: PathBuf,
    /// The resolved backend program and its fixed arguments.
    pub command: PathBuf,
    pub args: Vec<String>,
    pub timeout_ms: Option<u64>,
    pub sandbox: PluginSandbox,
    /// The manifest's requests; every one of them the host has granted.
    pub permissions: PluginPermissions,
    /// `spec.requires.programs`: what the backend declares it spawns.
    pub programs: Vec<String>,
    /// The canonical path each declared program resolved to when the
    /// operator consented, keyed by the declared name. The sandbox grants
    /// these read and execute whatever `PATH` the spawning caller has; a
    /// declared name with no entry here gets no grant (design §4.3).
    pub program_paths: BTreeMap<String, PathBuf>,
    /// Only these named PATH symlinks can supply a replacement program.
    pub followed_programs: BTreeMap<String, PathBuf>,
    /// The host store for installed plugins that follow an executable link.
    pub program_grant_store: ProgramGrantStore,
    /// The effective `[plugins.<ns>]` section. One resolution serves the
    /// backend's own view of its configuration — `context.config` on both
    /// dispatch surfaces — and the manifest's `{{config.<key>}}` templates,
    /// so the two cannot disagree.
    pub config: PluginConfigSection,
    /// The grants recorded at enable time, with the roots `fs` was scoped to
    /// when the operator named them.
    pub grants: PluginGrantSet,
    /// `spec.secrets`, read per call and carried in the request itself —
    /// `context.secrets` for `exec`, `_meta.orbit.secrets` for `mcp` — never
    /// in the child's environment or argv. No grant is needed: a plugin
    /// always receives its own declared secrets and nothing else.
    pub secrets: PluginSecretDelivery,
}

/// Manifest-declared filesystem roots after template rendering and resolution
/// against the plugin install directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedFsRoots {
    pub read: Vec<PathBuf>,
    pub write: Vec<PathBuf>,
    pub write_files: Vec<PathBuf>,
}

/// One filesystem root the sandbox will actually open, beside the manifest
/// entry it serves so a refusal can name what was asked for.
pub(super) struct EffectiveRoot {
    pub(super) path: PathBuf,
    pub(super) field: String,
    pub(super) declared: String,
}

/// A manifest root the operator's grant left out entirely.
///
/// The plugin will fail to reach it at run time, which is the intended
/// outcome of scoping a grant — but it is also the shape of an honest
/// mistake, so every surface that can name it does: a log line at call time
/// and an `orbit plugin doctor` row before the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DroppedFsRoot {
    /// `spec.permissions.fs.write[1]`.
    pub field: String,
    /// The root as the manifest declares it, before rendering.
    pub declared: String,
}

/// Every regular-file product marker ([`ORBIT_PRODUCT_MARKER`]) in a physical
/// ancestor of `roots`, excluding each root's own, in the order Orbit's
/// product check visits them. A confined `orbit` needs read on exactly these
/// files to open state beneath `roots`. A missing or non-file marker is left
/// off: the check either skips it or refuses on its own, and a Landlock rule
/// cannot bind a name that does not exist.
pub fn orbit_product_markers_above_roots(roots: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut markers = Vec::new();
    for root in roots {
        let physical = physical_with_missing_tail(&root);
        for ancestor in physical.ancestors().skip(1) {
            let marker = ancestor.join(ORBIT_PRODUCT_MARKER);
            let is_file = std::fs::symlink_metadata(&marker)
                .map(|metadata| metadata.file_type().is_file())
                .unwrap_or(false);
            if is_file && !markers.contains(&marker) {
                markers.push(marker);
            }
        }
    }
    markers
}

/// Where `plugin`'s witness sits, relative to the global root.
pub(crate) fn plugin_grant_witness_relative(plugin: &str) -> PathBuf {
    Path::new("plugins")
        .join(PLUGIN_GRANT_WITNESS_DIR)
        .join(format!("{plugin}.json"))
}

/// Where `plugin`'s program links sit, relative to the global root.
pub(crate) fn plugin_program_links_relative(plugin: &str) -> PathBuf {
    Path::new("plugins")
        .join(PLUGIN_PROGRAM_LINK_DIR)
        .join(plugin)
}

/// Render the filesystem permission lists through one path-resolution rule.
///
/// Relative roots belong to the plugin that declared them, so every phase
/// resolves them against `plugin_root`; they must never inherit the host
/// process's current working directory.
pub fn render_fs_roots(
    spec: &PluginBackendSpec,
    vars: &PluginTemplateVars,
) -> Result<RenderedFsRoots, PluginManifestError> {
    Ok(RenderedFsRoots {
        read: render_root_list(
            &spec.permissions.fs.read,
            vars,
            &spec.plugin_root,
            "spec.permissions.fs.read",
        )?,
        write: render_root_list(
            &spec.permissions.fs.write,
            vars,
            &spec.plugin_root,
            "spec.permissions.fs.write",
        )?,
        write_files: render_root_list(
            &spec.permissions.fs.write_files,
            vars,
            &spec.plugin_root,
            "spec.permissions.fs.write_files",
        )?,
    })
}

/// Render one list of declared roots under the rule [`render_fs_roots`]
/// documents.
///
/// Shared with the operator's `--grant fs=<root>,…` list, which is written in
/// the same template language as the manifest and must resolve identically:
/// the profile compiler compares the two path sets, and a root that resolved
/// one way on the request side and another on the grant side would compare as
/// disjoint and silently drop the access the operator meant to allow.
pub(super) fn render_root_list(
    declared: &[String],
    vars: &PluginTemplateVars,
    plugin_root: &Path,
    field: &str,
) -> Result<Vec<PathBuf>, PluginManifestError> {
    declared
        .iter()
        .enumerate()
        .map(|(index, declared)| {
            let rendered = render_template(declared, vars, &format!("{field}[{index}]"))?;
            let path = PathBuf::from(rendered);
            Ok(if path.is_absolute() {
                path
            } else {
                plugin_root.join(path)
            })
        })
        .collect()
}

/// Narrow the manifest's rendered request to what the operator granted.
///
/// `granted` is `None` for the manifest-request shorthand (`--grant fs`), and
/// the request passes through unchanged — the behaviour every recorded `fs`
/// grant had before roots existed. When the operator named roots, each
/// requested root is kept only where it overlaps one of them, and the
/// *narrower* side of the overlap is what the profile gets: a request for
/// `{{workspace}}` under a grant of `{{workspace}}/.orbit-graph` opens the one
/// directory, never the workspace (design §4.3).
///
/// A requested root that overlaps nothing granted is dropped with a
/// diagnostic rather than refused. The manifest asked for more than this host
/// allows, which is the operator's decision working as intended; refusing
/// would make a narrower grant equivalent to no grant, and the plugin would
/// be unusable exactly when the operator scoped it most carefully.
pub(super) fn scope_fs_roots(
    requested: &[PathBuf],
    declared: &[String],
    granted: Option<&[PathBuf]>,
    field: &str,
    dropped: &mut Vec<DroppedFsRoot>,
) -> Vec<EffectiveRoot> {
    let mut effective: Vec<EffectiveRoot> = Vec::new();
    let mut push = |path: PathBuf, index: usize| {
        if effective.iter().any(|root| root.path == path) {
            return;
        }
        effective.push(EffectiveRoot {
            path,
            field: format!("{field}[{index}]"),
            declared: declared.get(index).cloned().unwrap_or_default(),
        });
    };
    for (index, request) in requested.iter().enumerate() {
        let Some(granted) = granted else {
            push(request.clone(), index);
            continue;
        };
        let mut overlapped = false;
        for allowed in granted {
            if let Some(intersection) = root_intersection(request, allowed) {
                overlapped = true;
                push(intersection, index);
            }
        }
        if !overlapped {
            dropped.push(DroppedFsRoot {
                field: format!("{field}[{index}]"),
                declared: declared.get(index).cloned().unwrap_or_default(),
            });
        }
    }
    effective
}

/// Exact files can be covered by a directory grant or the identical file;
/// a grant naming something below a requested file never opens that child.
pub(super) fn scope_fs_files(
    requested: &[PathBuf],
    declared: &[String],
    granted: Option<&[PathBuf]>,
    field: &str,
    dropped: &mut Vec<DroppedFsRoot>,
) -> Vec<EffectiveRoot> {
    let mut effective = Vec::new();
    for (index, path) in requested.iter().enumerate() {
        let physical = physical_with_missing_tail(path);
        let covered = granted.is_none_or(|roots| {
            roots
                .iter()
                .any(|root| physical.starts_with(physical_with_missing_tail(root)))
        });
        let field = format!("{field}[{index}]");
        let declared = declared.get(index).cloned().unwrap_or_default();
        if covered {
            if !effective
                .iter()
                .any(|root: &EffectiveRoot| root.path == *path)
            {
                effective.push(EffectiveRoot {
                    path: path.clone(),
                    field,
                    declared,
                });
            }
        } else {
            dropped.push(DroppedFsRoot { field, declared });
        }
    }
    effective
}

/// The narrower of two roots when one contains the other, or `None` when they
/// are disjoint.
///
/// Both sides are resolved the way the sandbox compiles its rules before they
/// are compared, so a symlink cannot make a granted root appear to contain a
/// request it does not ([`physical_with_missing_tail`]). The *unresolved*
/// winner is returned: it resolves to the same place, and keeping the path the
/// operator or manifest wrote keeps the profile readable in a diagnostic.
fn root_intersection(requested: &Path, granted: &Path) -> Option<PathBuf> {
    let request = physical_with_missing_tail(requested);
    let allowed = physical_with_missing_tail(granted);
    if request == allowed || request.starts_with(&allowed) {
        Some(requested.to_path_buf())
    } else if allowed.starts_with(&request) {
        Some(granted.to_path_buf())
    } else {
        None
    }
}

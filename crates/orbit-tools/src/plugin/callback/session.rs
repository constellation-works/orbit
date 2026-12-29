use orbit_common::security::child_env::upsert_env;

use super::*;

/// Informational namespace the backend already carries. Not the gate.
pub use orbit_common::env_vars::ORBIT_PLUGIN as ORBIT_PLUGIN_ENV;
/// Backend marker, accepted only as evidence to refuse a caller without the
/// host-issued descriptor. Older hosts stamped their retired token here;
/// current hosts stamp a non-secret marker that never authorizes a callback.
pub use orbit_common::env_vars::ORBIT_PLUGIN_CALLBACK as ORBIT_PLUGIN_CALLBACK_ENV;
/// Names the callback descriptor when it is not `PLUGIN_CALLBACK_FD`.
///
/// Stamped by the host as information and as the seam a test uses; it is not
/// the gate. A child that rewrites or drops it only changes which number is
/// inspected, and a number holding anything but this host's own session
/// record is no credential at all.
pub use orbit_common::env_vars::ORBIT_PLUGIN_CALLBACK_FD as ORBIT_PLUGIN_CALLBACK_FD_ENV;

/// The descriptor the host maps the session record onto in a backend child.
///
/// Fixed, so a backend written in any language reads its credential the same
/// way and a descendant inherits it without being told. A shell backend must
/// therefore leave it alone: `exec 3<&-` throws the plugin's identity away
/// and every callback the child or its descendants make is refused.
pub(crate) const PLUGIN_CALLBACK_FD: i32 = 3;

pub(super) const SESSION_DIR: &str = "state/plugin-callbacks";

pub(super) const TOKEN_BYTES: usize = 32;

pub(super) const TOKEN_HEX_LEN: usize = TOKEN_BYTES * 2;

/// Random bytes in a session's report scope: enough that two sessions never
/// share one.
pub(super) const REPORT_SCOPE_BYTES: usize = 8;

/// Most a session record may occupy. Records are a few hundred bytes of JSON;
/// the cap bounds what an arbitrary descriptor on the callback number can make
/// this process read before it is rejected. Both readers (descriptor and
/// ancestry) refuse a longer record, and every writer refuses one that could
/// grow past it once its process identity is bound.
pub(super) const MAX_SESSION_BYTES: usize = 8 * 1024;

/// The record schema this host writes. A record serializes the plugin's
/// `plugin`, `version` and `manifest_digest`; the `effective_tools` ceiling
/// fixed at mint; its own `token`, which names the file so a child can check
/// that the descriptor it holds is the record the host wrote for it; the
/// child's `pid` and `starttime`, zero until it is bound; the sandbox
/// `workspace_root` and whether the child ran `unconfined`; and, when known,
/// the `spawning_caller` (workspace id, writer label and decision-apply
/// provenance, all provenance only); `SessionRecord` is the shape.
///
/// Records carry their ceiling from version 2 on and their token from
/// version 3 on. A record this host cannot read states no ceiling it can
/// trust, so it is refused rather than read as an unbounded session: these
/// files live only as long as the child they identify, and refusing a
/// leftover from an older host is the fail-closed half of the choice. The
/// other half is the janitor's: a record this host cannot read is counted
/// stale by `orbit plugin doctor` and swept when the next backend starts, so
/// refusing it never leaves an orphan no surface mentions [ORB-12879].
pub(super) const SESSION_SCHEMA_VERSION: u32 = 5;

/// The previous schema, still read so callbacks from backends a pre-upgrade
/// host started keep resolving. Versions 4 and 5 were the numbers of the
/// retired application-consent records; members of that era that the current
/// record no longer declares (such as an `application` invocation) are
/// ignored on read and grant nothing, so such a record authorizes exactly its
/// `effective_tools` ceiling, like any current one.
pub(super) const PREVIOUS_SESSION_SCHEMA_VERSION: u32 = 4;

/// Live callback session the host minted for one backend child.
#[derive(Debug)]
pub struct PluginCallbackSession {
    path: PathBuf,
    record: SessionRecord,
    /// The host's own read handle on the record, opened at mint time and
    /// handed to the child as [`PLUGIN_CALLBACK_FD`]. Held for the session's
    /// life because that is the child's life: the `mcp` backend keeps one per
    /// live server, and the `exec` backend one per call.
    #[cfg_attr(not(unix), allow(dead_code))]
    credential: File,
    /// The route the child's host-run tool calls and pre-commit run-binding
    /// rechecks reach the host by ([`Self::open_host_route`]).
    #[cfg(unix)]
    host_route: Option<super::host_route::HostRoute>,
    /// Per-route bound invocation slot for pre-commit authorization rechecks
    /// (`Some` when this session serves a bound plugin call).
    bound_invocation: Option<std::sync::Arc<std::sync::Mutex<super::recheck::BoundInvocationSlot>>>,
}

impl PluginCallbackSession {
    /// The host-provided writer label, or a canonical agent identity.
    pub(crate) fn spawning_writer(ctx: &crate::ToolContext) -> Option<String> {
        ctx.trusted_actor_label.clone().or_else(|| {
            orbit_types::identity::require_canonical_agent_family(
                ctx.agent_name.as_deref(),
                ctx.model_name.as_deref(),
            )
            .ok()
            .flatten()
        })
    }

    /// Arm a long-lived session's host route with `invocation` for the
    /// duration of one `tools/call`; dropping the returned guard marks that
    /// invocation ended.
    pub(crate) fn arm_bound_invocation(
        &self,
        invocation: Option<&orbit_types::workflow::BoundRunInvocation>,
    ) -> Option<super::recheck::BoundInvocationGuard> {
        let invocation = invocation?;
        let slot = self.bound_invocation.as_ref()?;
        Some(super::recheck::BoundInvocationGuard::arm(
            std::sync::Arc::clone(slot),
            invocation.clone(),
        ))
    }

    /// The open descriptors the child must receive, at the numbers it reads
    /// them from: its credential, and its route to the host when
    /// [`Self::open_host_route`] opened one. Borrowed: this session owns them.
    /// Empty where no descriptor is inherited.
    pub(crate) fn inherited_fds(&self) -> Vec<orbit_exec::InheritedFd<'_>> {
        #[cfg(unix)]
        {
            use std::os::fd::AsFd;

            let route = self.host_route_fd().map(|source| orbit_exec::InheritedFd {
                source,
                target: super::PLUGIN_HOST_ROUTE_FD,
            });
            let credential = orbit_exec::InheritedFd {
                source: self.credential.as_fd(),
                target: PLUGIN_CALLBACK_FD,
            };
            std::iter::once(credential).chain(route).collect()
        }
        #[cfg(not(unix))]
        Vec::new()
    }

    /// The host descriptor the child must receive as
    /// `super::PLUGIN_HOST_ROUTE_FD`, when `Self::open_host_route` opened
    /// one. Borrowed: this session owns it.
    #[cfg(unix)]
    pub fn host_route_fd(&self) -> Option<std::os::fd::BorrowedFd<'_>> {
        self.host_route
            .as_ref()
            .map(super::host_route::HostRoute::child_fd)
    }

    /// Run `call` as this session's host does while it answers one call the
    /// child routed to it: a dispatch `call` makes resolves this session as
    /// its caller, whatever descriptors the process holds. A test stands in
    /// for the host route with this.
    #[cfg(all(unix, feature = "test-support"))]
    pub fn answer_routed_call<T>(&self, call: impl FnOnce() -> T) -> T {
        super::host_route::answer_as(&self.record, call)
    }

    /// Bind the spawning caller and the sandbox workspace before opening the host route.
    pub(crate) fn bind_spawn_context(
        &mut self,
        ctx: &crate::ToolContext,
        unconfined: bool,
    ) -> Result<(), OrbitError> {
        let workspace_id = ctx.session_context.workspace_id.clone();
        let requested_by = Self::spawning_writer(ctx);
        let decision = ctx.decision_apply.clone();
        if workspace_id.is_some() || requested_by.is_some() || decision.is_some() {
            self.record.spawning_caller = Some(Box::new(SpawningCaller {
                workspace_id,
                requested_by,
                decision,
            }));
        }
        self.bind_workspace_root(ctx.workspace_root.as_deref(), unconfined)
    }

    /// Create the session file and return a guard that unlinks it on drop.
    ///
    /// `effective_tools` is the spawning caller's intersection — what this
    /// one child is allowed to call back for, for as long as it lives.
    pub fn mint(
        global_root: &Path,
        provenance: &PluginProvenance,
        effective_tools: &[String],
    ) -> Result<Self, OrbitError> {
        Self::mint_with(global_root, provenance, effective_tools, open_credential)
    }

    /// [`Self::mint`] with the credential opener supplied. Opening fails only
    /// under descriptor exhaustion or on a host with no inherited descriptors,
    /// so a test drives that path through here.
    pub(crate) fn mint_with(
        global_root: &Path,
        provenance: &PluginProvenance,
        effective_tools: &[String],
        open: impl Fn(&Path) -> Result<File, OrbitError>,
    ) -> Result<Self, OrbitError> {
        let effective_tools = normalize_tools(effective_tools);
        let dir = callback_dir(global_root);
        ensure_private_session_dir(&dir).map_err(|error| {
            OrbitError::Io(format!(
                "create plugin callback session directory `{}`: {error}",
                dir.display()
            ))
        })?;
        remove_stale_sessions(&dir)?;
        for _ in 0..8 {
            let token = random_token()?;
            let path = dir.join(&token);
            let record = SessionRecord {
                workspace_root: None,
                spawning_caller: None,
                unconfined: false,
                report_scope: random_report_scope()?,
                schema_version: SESSION_SCHEMA_VERSION,
                plugin: provenance.name.clone(),
                version: provenance.version.clone(),
                manifest_digest: provenance.manifest_digest.clone(),
                effective_tools: effective_tools.clone(),
                token: token.clone(),
                pid: 0,
                starttime: 0,
            };
            // Before the file exists: an oversize ceiling publishes nothing.
            ensure_session_within_bound(&record)?;
            match write_session_exclusive(&path, &record) {
                Ok(()) => {
                    // The record exists and nothing owns it yet: its `pid` is
                    // zero, so the sweep reads it as a mint in progress and
                    // never reaps it. Remove it rather than strand it.
                    let credential = match open(&path) {
                        Ok(credential) => credential,
                        Err(error) => {
                            let _ = fs::remove_file(&path);
                            return Err(error);
                        }
                    };
                    return Ok(Self {
                        path,
                        record,
                        credential,
                        #[cfg(unix)]
                        host_route: None,
                        bound_invocation: None,
                    });
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    // `create_new` may have made the file before the write
                    // failed; a partial record is skipped by the sweep forever.
                    let _ = fs::remove_file(&path);
                    return Err(OrbitError::Io(format!(
                        "write plugin callback session `{}`: {error}",
                        path.display()
                    )));
                }
            }
        }
        Err(OrbitError::Execution(
            "could not allocate a unique plugin callback token".to_string(),
        ))
    }

    /// Name the inherited descriptor and mark the child for refusal if it
    /// drops that descriptor. The marker carries no authority and preserves
    /// refusal after a detached unsandboxed child loses its ancestry match.
    pub fn stamp_env(&self, env: &mut Vec<(String, String)>) {
        upsert_env(
            env,
            ORBIT_PLUGIN_CALLBACK_ENV,
            "descriptor-required".to_string(),
        );
        upsert_env(
            env,
            ORBIT_PLUGIN_CALLBACK_FD_ENV,
            PLUGIN_CALLBACK_FD.to_string(),
        );
    }

    /// Enable the pre-commit run-binding recheck callback on this session's
    /// host route, requiring no `orbit_tools` grant.
    ///
    /// Pass `Some(invocation)` for a single-call `exec` backend so the slot is
    /// armed before spawn, or `None` for a long-lived `mcp` backend whose
    /// calls arm and disarm per request via [`Self::arm_bound_invocation`].
    pub(crate) fn enable_bound_host_route(
        &mut self,
        initial: Option<orbit_types::workflow::BoundRunInvocation>,
    ) {
        self.bound_invocation = Some(std::sync::Arc::new(std::sync::Mutex::new(
            super::recheck::BoundInvocationSlot::bound(initial),
        )));
    }

    /// Give the child a route back to `host` whenever this session has a
    /// call for it: a bound invocation enabled the pre-commit run-binding
    /// recheck, or its ceiling names a tool the host runs for the child.
    /// For a confined backend that is every host-run tool; for an unconfined
    /// one, which runs its tools itself, only a decision-channel callback.
    /// Calls on the route are answered under this session for as long as it
    /// lives.
    ///
    /// A caller that supplies no host opens no route, and a confined child's
    /// host-run calls are then refused, never run in the child.
    ///
    /// Opened before the profile is built, so the spawn maps the route at
    /// [`super::PLUGIN_HOST_ROUTE_FD`] beside the credential.
    pub(crate) fn open_host_route(
        &mut self,
        host: Option<&std::sync::Arc<dyn crate::OrbitToolHost>>,
    ) -> Result<(), OrbitError> {
        #[cfg(unix)]
        if let Some(host) = host
            && self.host_route.is_none()
            && (self.bound_invocation.is_some()
                || super::host_route::ceiling_reaches_host(
                    &self.record.effective_tools,
                    self.record.unconfined,
                ))
        {
            let bound_invocation = self.bound_invocation.clone().unwrap_or_else(|| {
                std::sync::Arc::new(std::sync::Mutex::new(
                    super::recheck::BoundInvocationSlot::unbound(),
                ))
            });
            self.host_route = Some(super::host_route::HostRoute::start(
                self.record.clone(),
                bound_invocation,
                std::sync::Arc::clone(host),
            )?);
        }
        #[cfg(not(unix))]
        let _ = host;
        Ok(())
    }

    /// The ceiling this session was minted with, as it was recorded.
    pub fn effective_tools(&self) -> &[String] {
        &self.record.effective_tools
    }

    /// The record file the confined child is granted read access to. A
    /// Landlock rule binds an inode, so this path is resolved once, before
    /// the child starts, and [`Self::bind_pid`] never replaces it.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Record the spawned child's pid and start time for stale-session cleanup
    /// and refusal of descendants that drop the callback descriptor.
    pub fn bind_pid(&mut self, pid: u32) -> Result<(), OrbitError> {
        let key = process_start_key(pid).ok_or_else(|| {
            OrbitError::Execution(format!(
                "plugin callback session could not read start time for pid {pid}"
            ))
        })?;
        self.record.pid = key.pid;
        self.record.starttime = key.starttime;
        rewrite_session_in_place(&self.path, &self.record)
    }

    /// Record the workspace used to render this backend's sandbox before spawn.
    /// Older records omit this binding and cannot preflight explicit selectors.
    fn bind_workspace_root(
        &mut self,
        root: Option<&Path>,
        unconfined: bool,
    ) -> Result<(), OrbitError> {
        self.record.unconfined = unconfined;
        self.record.workspace_root =
            root.map(|root| std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf()));
        // Refuses, before any write, a binding whose record could outgrow the
        // readers' bound once the child's identity is bound.
        rewrite_session_in_place(&self.path, &self.record)
    }
}

impl Drop for PluginCallbackSession {
    fn drop(&mut self) {
        // Stop answering routed calls before the record they run under goes.
        #[cfg(unix)]
        self.host_route.take();
        match fs::remove_file(&self.path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(
                    path = %self.path.display(),
                    "could not remove plugin callback session: {error}"
                );
            }
        }
    }
}

/// The plugin a resolved callback belongs to, and what that session may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginCallbackIdentity {
    /// Workspace the host used to render the backend sandbox, when recorded.
    pub workspace_root: Option<PathBuf>,
    /// Logical workspace the host dispatched this plugin for, when recorded.
    pub workspace_id: Option<String>,
    /// Writer label of the spawning caller, for provenance only.
    pub requested_by: Option<String>,
    /// The human answer this child applies, when the host spawned it for a
    /// plugin decision request's apply step. Provenance only: it grants
    /// nothing and is never the writer label of the child's callbacks.
    pub decision: Option<orbit_types::task::DecisionApplyProvenance>,
    /// The host actually spawned this backend without filesystem confinement.
    pub unconfined: bool,
    /// The scope the host files this session's invocation reports under. Not
    /// a secret and not the credential: it names no file and admits nothing.
    pub report_scope: String,
    /// This session's plugin identity, exactly like the identity behind a
    /// call the plugin made directly — except `grants` is always empty: a
    /// callback's authority is `effective_tools`, minted from the spawning
    /// caller's ceiling, never the install row's recorded grants. A caller
    /// that also needs the row's grants (`stamp_callback_plugin_provenance`)
    /// merges them in itself.
    pub provenance: PluginProvenance,
    /// The tool ceiling the host minted this session with: the spawning
    /// caller's own `permissions.orbit_tools` ∩ grant ∩ `allowed_tools`
    /// intersection, sorted and deduped. A callback may never reach past it,
    /// whatever the plugin row says later [ORB-12801].
    pub effective_tools: Vec<String>,
}

impl PluginCallbackIdentity {
    /// Whether this session's ceiling covers `tool`: a tool, a whole family
    /// (every action of it) or one `family:action`, matched per action so a
    /// ceiling of `orbit.run:show` admits that action of an `orbit.run`
    /// family entry and nothing else of it.
    pub fn ceiling_admits(&self, tool: &str) -> bool {
        orbit_types::workflow::tool_allowed(tool, &self.effective_tools)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SpawningCaller {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) workspace_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) requested_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) decision: Option<orbit_types::task::DecisionApplyProvenance>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SessionRecord {
    #[serde(default)]
    pub(super) workspace_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) spawning_caller: Option<Box<SpawningCaller>>,
    #[serde(default)]
    pub(super) unconfined: bool,
    /// The scope the host files this session's invocation reports under: an
    /// id the host mints for that alone. It names no file and admits nothing,
    /// unlike `token`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub(super) report_scope: String,
    pub(super) schema_version: u32,
    pub(super) plugin: String,
    pub(super) version: String,
    pub(super) manifest_digest: String,
    /// Host-owned authority, fixed at mint time. The child can rewrite
    /// `ORBIT_ALLOWED_TOOLS` and `ORBIT_ACTIVITY_TOOLS` in its own
    /// environment; it cannot write this directory at all (§4.3).
    pub(super) effective_tools: Vec<String>,
    /// The record's own file name under the session directory. A child holding
    /// the descriptor checks that this name resolves to the very inode it
    /// holds, which is what a forged record cannot arrange.
    pub(super) token: String,
    pub(super) pid: u32,
    pub(super) starttime: u64,
}

/// Create the session directory owner-only and make an existing one so.
///
/// The records under it are the credential a backend's descriptor must name
/// (see the module docs), so who can list or open them matters: a directory
/// left `0755` by an older release or a permissive umask lets other local
/// users read live session records. This is the host's own directory, so a
/// looser one is tightened rather than refused.
fn ensure_private_session_dir(dir: &Path) -> std::io::Result<()> {
    orbit_common::fs::io::create_private_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = fs::metadata(dir)?.permissions().mode();
        if mode & 0o077 != 0 {
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

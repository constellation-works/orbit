use orbit_cmd::registry_runtime::RegisteredRuntimeFactory;
use orbit_common::observability::trace::TraceContext;
use orbit_core::Core;
use orbit_core::app::Session;
use orbit_core::app::run;

use super::*;
use crate::request_load::spawn_blocking;

/// Stable code for the environmental refusal when the selected workspace is
/// not active in the pinned registry snapshot. That state can change between
/// attempts and this rejection precedes any handler or receipt lookup, so a
/// retained replay key must not treat it as proof that no dispatch was
/// recorded. Mirrors the `workspace_unavailable` code in task creation.
pub(crate) const WORKSPACE_UNAVAILABLE_CODE: &str = "workspace_unavailable";

/// Stable code for the 404 when the selected workspace is not registered in
/// the pinned snapshot, so a client can tell it from a route this build does
/// not serve without reading the message.
pub(crate) const UNKNOWN_WORKSPACE_CODE: &str = "unknown_workspace";

/// A request-pinned view of dashboard state: one immutable [`Snapshot`]
/// generation plus shared access to the runtime cache. Every read and every
/// runtime resolution is evaluated against this single snapshot, so one response
/// never mixes old entry metadata with a runtime resolved from a newer binding.
pub(crate) struct Pinned {
    pub(super) inner: Arc<StateInner>,
    pub(super) snapshot: Arc<Snapshot>,
}

impl Pinned {
    /// Whether another request has published a different registry generation.
    pub(crate) fn same_generation(&self, other: &Self) -> bool {
        self.snapshot.generation == other.snapshot.generation
    }

    /// The pinned generation's servable workspace entries.
    pub(crate) fn entries(&self) -> &[WsEntry] {
        &self.snapshot.entries
    }

    /// The pinned generation's default-workspace selection.
    pub(crate) fn default_workspace(&self) -> Option<&str> {
        self.snapshot.default_workspace.as_deref()
    }

    /// Resolve the runtime for `id` against the pinned snapshot's exact binding.
    pub(crate) fn runtime_for(&self, id: &str) -> Result<Arc<Core>, WsRejection> {
        self.inner.resolve_runtime(&self.snapshot, id)
    }

    /// The session every request to this server arrives on.
    pub(crate) fn session(&self) -> Session {
        Session::new(self.inner.operator.load(Ordering::Relaxed))
    }

    /// The registered binding the pinned snapshot serves `id` under.
    pub(crate) fn binding_for(&self, id: &str) -> Result<WorkspaceRuntimeBinding, WsRejection> {
        self.inner.binding_in(&self.snapshot, id)
    }

    /// The app entry an inspection report reads `id` through: never a
    /// writable open (see [`StateInner::resolve_observational_runtime`]).
    pub(crate) fn observational_core_for(&self, id: &str) -> Result<Arc<Core>, WsRejection> {
        self.inner
            .resolve_observational_runtime(&self.snapshot, id)
            .map(|runtime| WsCore::over(&runtime, self.session()).0)
    }

    /// The app entry for a workspace from this pinned snapshot.
    pub(crate) fn core_for(&self, id: &str) -> Result<Arc<Core>, WsRejection> {
        self.runtime_for(id)
            .map(|runtime| WsCore::over(&runtime, self.session()).0)
    }

    /// Stale-tolerant resolve for `GET /api/config/file` only; see
    /// [`crate::state::dashboard`] for why aggregates stay strict.
    pub(crate) fn runtime_for_config_file(&self, id: &str) -> Result<Arc<Core>, WsRejection> {
        self.inner
            .resolve_runtime_for_config_file(&self.snapshot, id)
    }

    /// Open runtimes whose binding matches the pinned snapshot, in snapshot
    /// order — the coherent open set for this request's generation.
    pub(crate) fn open_runtimes(&self) -> Vec<(String, Arc<Core>)> {
        self.inner.open_runtimes_for(&self.snapshot)
    }
}

/// The structured, credential-safe diagnostic emitted when a registry refresh
/// fails. It carries only the registry *path* and Orbit's own error text —
/// never the file contents — so a tokenized `git_remote` in the registry cannot
/// leak into logs. Extracted so its fields are unit-testable without a
/// subscriber and so the `warn!` call site emits exactly these two values.
pub(crate) struct RefreshFailure {
    registry: String,
    error: String,
}

impl RefreshFailure {
    pub(super) fn new(registry_path: &Path, error: &OrbitError) -> Self {
        Self {
            registry: registry_path.display().to_string(),
            error: error.to_string(),
        }
    }

    pub(super) fn warn(&self) {
        tracing::warn!(
            registry = %self.registry,
            error = %self.error,
            "workspace registry refresh failed; retaining last valid workspace set"
        );
    }
}

/// Rejection returned by the [`Ws`] extractor when a workspace cannot be
/// selected or built. Renders as a JSON `{ "error": ... }` body.
#[derive(Debug)]
pub(crate) struct WsRejection {
    status: StatusCode,
    message: String,
    code: Option<&'static str>,
}

impl WsRejection {
    pub(super) fn unknown(id: &str) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: format!("unknown workspace: {id}"),
            code: Some(UNKNOWN_WORKSPACE_CODE),
        }
    }

    pub(super) fn inactive(id: &str) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: format!("workspace '{id}' is inactive; select an active workspace"),
            code: Some(WORKSPACE_UNAVAILABLE_CODE),
        }
    }

    pub(super) fn build_failed(id: &str, err: &OrbitError) -> Self {
        if matches!(err, OrbitError::StorageLockBusy { .. }) {
            return Self {
                status: StatusCode::SERVICE_UNAVAILABLE,
                message: format!("workspace '{id}' could not open while the store is busy: {err}"),
                code: Some(crate::request_load::SERVER_BUSY_CODE),
            };
        }
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: format!("failed to open workspace '{id}': {err}"),
            code: None,
        }
    }

    pub(super) fn missing_binding(id: &str) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: format!("active workspace '{id}' has no runtime binding"),
            code: None,
        }
    }

    pub(super) fn no_default() -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            message: "no workspace selected and no default is configured; \
                      pass ?workspace=<id>"
                .to_string(),
            code: None,
        }
    }
}

impl IntoResponse for WsRejection {
    fn into_response(self) -> Response {
        if self.status.is_server_error()
            && let Some(response) = crate::file_limit::response(&self.message)
        {
            return response;
        }
        if self.code == Some(crate::request_load::SERVER_BUSY_CODE) {
            tracing::warn!(error = %self.message, "dashboard request failed: the store is busy");
            return crate::request_load::busy_response();
        }
        let mut body = json!({ "error": self.message });
        if let Some(code) = self.code {
            body["code"] = json!(code);
        }
        (self.status, Json(body)).into_response()
    }
}

/// Extractor yielding the `Arc<Core>` for the request's workspace.
///
/// Selection order: the `?workspace=<id>` query parameter, else the state's
/// configured default. Handlers destructure it as `Ws(runtime)` — a drop-in
/// replacement for the former `State(runtime): State<Arc<Core>>`.
pub(crate) struct Ws(pub(crate) Arc<Core>);

impl FromRequestParts<DashboardState> for Ws {
    type Rejection = WsRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &DashboardState,
    ) -> Result<Self, Self::Rejection> {
        select_workspace(parts, state, |pinned, id| pinned.runtime_for(id))
            .await
            .map(Ws)
    }
}

/// Extractor yielding the opaque [`Core`] of the request's workspace, for a
/// handler that calls an app's `exec` (`orbit_core::app::<subject>::exec`).
///
/// It selects the workspace exactly as [`Ws`] does and wraps the same runtime,
/// so a handler destructures it as `WsCore(core)` without naming the runtime.
pub(crate) struct WsCore(pub(crate) Arc<Core>);

impl WsCore {
    /// The opaque [`Core`] over an already resolved workspace runtime, for a
    /// handler that selected its workspace itself.
    ///
    /// Each request derives its `Core` from the workspace's cached runtime
    /// and the session it arrived on: one clone of the runtime handle, and
    /// nothing opened or read. For an operator session on an `unidentified`
    /// server with an OS user, the `human:<user>` actor is substituted lazily
    /// when a layer is first accessed.
    pub(crate) fn over(runtime: &Arc<Core>, session: Session) -> Self {
        Self(Arc::new(RegisteredRuntimeFactory::core_for_request(
            runtime, session,
        )))
    }
}

impl FromRequestParts<DashboardState> for WsCore {
    type Rejection = WsRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &DashboardState,
    ) -> Result<Self, Self::Rejection> {
        let Ws(runtime) = Ws::from_request_parts(parts, state).await?;
        Ok(Self::over(&runtime, state.session()))
    }
}

/// A request's opaque [`Core`] and the cached workspace runtime it was derived
/// from.
///
/// The per-request `core` runs an app's `exec`; the shared `runtime` is the
/// identity a [`RuntimeMemo`](crate::runtime_memo::RuntimeMemo) or page-call
/// table keys on, so one workspace never serves another's cached answer. The
/// workspace is selected exactly as [`Ws`] does.
pub(crate) struct CachedWs {
    pub(crate) core: Arc<Core>,
    runtime: Arc<Core>,
}

impl CachedWs {
    /// The cached workspace runtime a memo keys on.
    pub(crate) fn runtime(&self) -> &Arc<Core> {
        &self.runtime
    }

    /// Identity of the selected runtime, so page calls share an execution
    /// only within one workspace runtime.
    pub(crate) fn runtime_identity(&self) -> usize {
        Arc::as_ptr(&self.runtime) as usize
    }
}

impl FromRequestParts<DashboardState> for CachedWs {
    type Rejection = WsRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &DashboardState,
    ) -> Result<Self, Self::Rejection> {
        let Ws(runtime) = Ws::from_request_parts(parts, state).await?;
        let WsCore(core) = WsCore::over(&runtime, state.session());
        Ok(Self { core, runtime })
    }
}

/// Stale-tolerant workspace extractor for `GET /api/config/file` only.
///
/// A broken layered config must stay repairable through the file view (400
/// with the file path), while every other endpoint — including fleet and
/// aggregate rows — reports the same breakage as an error/`unavailable`.
/// Handlers destructure it as `ConfigFileWs(core)`.
pub(crate) struct ConfigFileWs(pub(crate) Arc<Core>);

impl FromRequestParts<DashboardState> for ConfigFileWs {
    type Rejection = WsRejection;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &DashboardState,
    ) -> Result<Self, Self::Rejection> {
        select_workspace(parts, state, |pinned, id| {
            pinned.runtime_for_config_file(id)
        })
        .await
        .map(|runtime| ConfigFileWs(WsCore::over(&runtime, state.session()).0))
    }
}

/// The runtime of the workspace a request names, or of the default one.
///
/// One snapshot is pinned for the selection and the resolution, so a registry
/// rewritten since the last request is honored and the runtime always matches
/// the pinned binding.
///
/// Even a runtime that is already open is checked against the installed
/// plugins in the store, which can wait for a database reader. So this runs
/// off the async workers, where such waits would stop every other request, and
/// ends when the client leaves. Only a single-workspace dashboard, which reads
/// nothing here, answers inline.
async fn select_workspace(
    parts: &Parts,
    state: &DashboardState,
    resolve: fn(&Pinned, &str) -> Result<Arc<Core>, WsRejection>,
) -> Result<Arc<Core>, WsRejection> {
    let requested = parts.uri.query().and_then(workspace_from_query);
    let inline = state.is_single();
    let state = state.clone();
    let select = move || {
        let pinned = state.pin();
        let id = requested
            .as_deref()
            .or_else(|| pinned.default_workspace())
            .ok_or_else(WsRejection::no_default)?;
        let runtime = resolve(&pinned, id)?;
        // The registered ID, not the text the request asked with.
        if let Some(action) = TraceContext::current()
            && let Some(entry) = pinned.entries().iter().find(|entry| entry.id == id)
        {
            action.note_workspace(&entry.id);
        }
        Ok(runtime)
    };
    if inline {
        return select();
    }
    spawn_blocking(select).await.map_err(|error| WsRejection {
        status: StatusCode::INTERNAL_SERVER_ERROR,
        message: format!("workspace selection panicked: {error}"),
        code: None,
    })?
}

/// Extract the `workspace` value from a raw query string (percent-decoded),
/// ignoring empty values so `?workspace=` behaves like an omitted parameter.
fn workspace_from_query(query: &str) -> Option<String> {
    url::form_urlencoded::parse(query.as_bytes())
        .find(|(k, _)| k == "workspace")
        .map(|(_, v)| v.into_owned())
        .filter(|v| !v.is_empty())
}

/// Run one run-app command over `core` and answer its model.
pub(crate) fn run_read<'a, T: 'a>(
    core: &Core,
    command: run::Command<'a, T>,
) -> Result<T, OrbitError> {
    run::exec(core, command).map(|outcome| outcome.value)
}

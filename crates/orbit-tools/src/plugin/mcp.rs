//! The `mcp` backend: one stdio MCP server per plugin per *caller context* —
//! the workspace the call is made from and the allowed-tools intersection —
//! per runtime process, spawned on first use under the plugin's sandbox,
//! verified against the manifest, and proxied for every `<ns>.<verb>` call
//! (design §4.2).
//!
//! Orbit is the only client. Each child is kept for the life of this
//! [`McpBackend`], which the runtime holds for its own lifetime; a crashed
//! or unresponsive child ends the current call with an error, is killed, and
//! is respawned by the next call with the same key. A caller whose context
//! differs from a live session's gets its own child rather than inheriting
//! another caller's workspace or `ORBIT_ALLOWED_TOOLS`. There is no code path
//! that waits without a deadline.
//!
//! One process serves several workspaces (`orbit clock tick`, `orbit mcp
//! serve`), and a child is bound to a workspace three times over: its working
//! directory, its `ORBIT_WORKSPACE_ROOT`, and the sandbox profile's rendered
//! `{{workspace}}` write roots. So the workspace is part of the session key,
//! and the per-call context the `exec` envelope carries travels on
//! `tools/call` instead of only in the child's environment.
//!
//! Only the map of sessions is behind the backend's own lock; each session
//! has its own, so one caller's slow call does not hold up another session.

use orbit_common::OrbitError;
use orbit_common::process::OwnedChild;
use orbit_exec::StdinMode;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::process::ChildStdin;
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use super::backend::PluginBackendSpec;
use super::callback::PluginCallbackSession;
use super::envelope::{
    BackendReply, CallSecrets, PluginCallRecord, apply_secret_updates, call_context, run_recorded,
};
use super::line_queue::{LineReceiver, MAX_LINE_BYTES, line_queue};
use super::mcp_result::{McpExpectedTool, manifest_mismatch, tool_result};
use crate::ToolContext;

/// The MCP revision Orbit's own server speaks, and the one a plugin server
/// must accept.
const PROTOCOL_VERSION: &str = "2025-06-18";

/// Most `tools/list` pages startup follows. A plugin's tools are its
/// manifest's, so a legitimate list ends long before this.
const MAX_TOOLS_LIST_PAGES: usize = 64;

pub struct McpBackend {
    spec: Arc<PluginBackendSpec>,
    expected: Vec<McpExpectedTool>,
    state: Mutex<McpState>,
    startups: Mutex<BTreeMap<SessionKey, Arc<Mutex<()>>>>,
}

impl McpBackend {
    pub fn new(spec: Arc<PluginBackendSpec>, expected: Vec<McpExpectedTool>) -> Self {
        Self {
            spec,
            expected,
            state: Mutex::new(McpState::Ready {
                sessions: BTreeMap::new(),
            }),
            startups: Mutex::new(BTreeMap::new()),
        }
    }

    /// Spawn one confined child for `cwd`, the working directory the
    /// session key resolved for this caller's context.
    fn spawn(
        spec: &PluginBackendSpec,
        ctx: &ToolContext,
        cwd: &str,
    ) -> Result<McpSession, OrbitError> {
        let cwd = cwd.to_string();
        // A piped stdin the session keeps open for its lifetime.
        let mut launch =
            spec.prepare_launch(ctx, &cwd, None, None, StdinMode::Bytes(Vec::new()))?;
        let child = launch.spawn_bound()?;
        let mut session = McpSession::start(child)?;
        session.callback = Some(launch.into_callback());
        session.cancelled = ctx
            .broker_call
            .as_ref()
            .map(|call| Arc::clone(&call.cancelled));
        Ok(session)
    }

    pub(crate) fn for_broker(&self) -> Self {
        Self::new(Arc::clone(&self.spec), self.expected.clone())
    }

    pub fn spec(&self) -> &Arc<PluginBackendSpec> {
        &self.spec
    }

    /// The pid of the server serving `ctx`, for a supervisor or a test that
    /// kills it. There is one child per caller context, so the question only
    /// has an answer once a context is named. Answers during that context's
    /// call, which holds the session but not the pid.
    pub fn child_pid(&self, ctx: &ToolContext) -> Option<u32> {
        let key = self.session_key(ctx, "").ok()?;
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &*state {
            McpState::Ready { sessions } => sessions.get(&key).map(|handle| handle.pid),
            McpState::Refused(_) => None,
        }
    }

    /// Whether any server started by this runtime is still alive.
    pub fn is_running(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &*state {
            McpState::Ready { sessions } => sessions.values().any(|handle| handle.is_live()),
            McpState::Refused(_) => false,
        }
    }

    /// How many live sessions and startup entries this backend holds, for a
    /// supervisor or a test checking that one-shot children were released.
    pub fn retained_entries(&self) -> (usize, usize) {
        let sessions = match &*self.state.lock().unwrap_or_else(PoisonError::into_inner) {
            McpState::Ready { sessions } => sessions.len(),
            McpState::Refused(_) => 0,
        };
        let startups = self
            .startups
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .len();
        (sessions, startups)
    }

    /// The server disagreed with the manifest: nothing restarts it, and the
    /// sessions are dropped. A session another caller is mid-call on ends
    /// when that call releases its last reference, rather than having its
    /// wire cut underneath it.
    fn refuse(&self, state: &mut McpState, diagnostic: String) {
        *state = McpState::Refused(diagnostic);
    }

    /// The caller context this call's child must be bound to.
    fn session_key(&self, ctx: &ToolContext, tool_name: &str) -> Result<SessionKey, OrbitError> {
        let mut allowed_tools = self.spec.allowed_tools(ctx);
        allowed_tools.sort();
        allowed_tools.dedup();
        Ok(SessionKey {
            requested_by: None,
            decision: ctx.decision_apply.as_ref().map(|decision| {
                (
                    decision.request_id.clone(),
                    decision.answered_by.clone(),
                    decision.via.clone(),
                )
            }),
            workspace_id: ctx.session_context.workspace_id.clone(),
            run_binding: ctx
                .run_binding_invocation
                .as_ref()
                .filter(|inv| inv.plugin == self.spec.provenance.name)
                .map(|inv| (inv.run_id.clone(), inv.binding.id.clone())),
            cwd: child_cwd(ctx, tool_name)?,
            workspace_root: ctx
                .workspace_root
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            allowed_tools,
        })
    }

    /// Proxy one `<ns>.<verb>` call as `tools/call`.
    pub fn call(
        &self,
        ctx: &ToolContext,
        tool_name: &str,
        verb: &str,
        input: Value,
    ) -> Result<Value, OrbitError> {
        let secrets = CallSecrets::resolve(&self.spec)?;
        let record = PluginCallRecord {
            tool: tool_name,
            reads: false,
            recorded: true,
        };
        self.call_with_secrets(ctx, record, verb, input, &secrets)
            .map(|output| secrets.mask_json(output))
            .map_err(|error| secrets.mask_error(error))
    }

    /// Keep the original answer inside PluginTool until schema validation.
    pub(crate) fn call_with_secrets(
        &self,
        ctx: &ToolContext,
        record: PluginCallRecord<'_>,
        verb: &str,
        input: Value,
        secrets: &CallSecrets,
    ) -> Result<Value, OrbitError> {
        let tool_name = record.tool;
        let timeout = Duration::from_millis(self.spec.timeout_ms());
        let deadline = Instant::now() + timeout;
        // A live child runs the code it was started with, so a folder that no
        // longer matches its grant ends every child, not only this call.
        let files = self.spec.verify_files().inspect_err(|_| self.end_all())?;
        let prepared = self.spec.prepared_program_spec(ctx)?;
        let key = self.session_key(ctx, tool_name)?;
        // A shared child cannot be told in its environment which caller the
        // call is for, so the context an `exec` backend reads from its stdin
        // envelope rides the request (§4.2). So do the plugin's secrets, read
        // for this call: a value set since the child started reaches it
        // without a respawn, and none is ever in its environment.
        let params = tools_call_params(&self.spec, ctx, tool_name, verb, input, secrets);
        let call = McpCall {
            record,
            key: &key,
            params: &params,
            deadline,
            spec: &prepared,
            files: files.as_deref(),
        };
        let result = self.call_in_session(&call, ctx, tool_name, secrets);
        if key.decision.is_some() {
            // A decision apply runs once, under a request id no later call
            // shares: nothing could reuse or retire this child afterwards, so
            // it is released as soon as the apply settles, either way.
            self.release(&key);
        }
        result
    }

    /// Run one `tools/call` on the session for `key`, spawning it first when
    /// there is none.
    fn call_in_session(
        &self,
        call: &McpCall<'_>,
        ctx: &ToolContext,
        tool_name: &str,
        secrets: &CallSecrets,
    ) -> Result<Value, OrbitError> {
        let McpCall {
            record,
            key,
            params,
            deadline,
            ..
        } = *call;
        // At most one retry: the session this call found may have been ended
        // by another caller's failure between the lookup and the lock, and
        // that caller's broken wire is not this one's error.
        let mut retried = false;
        loop {
            let handle = self.ensure_running(call, ctx)?;
            let outcome = {
                let mut session = lock_for_call(&handle.session, ctx, deadline)?;
                session.cancelled = ctx
                    .broker_call
                    .as_ref()
                    .map(|call| Arc::clone(&call.cancelled));
                if !session.is_live() && !retried {
                    retried = true;
                    drop(session);
                    self.retire(key, &handle);
                    continue;
                }
                secrets.record_delivery();
                let _bound_guard = session.callback.as_ref().and_then(|callback| {
                    callback.arm_bound_invocation(ctx.run_binding_invocation.as_ref())
                });
                run_recorded(ctx, record, || {
                    let outcome = session.request("tools/call", params.clone(), deadline);
                    let (reply, stored) = match &outcome {
                        // A rotation rides the result's `_meta.orbit`, the reply
                        // to the request's `_meta.orbit.secrets`, and is applied
                        // whether or not the call itself succeeded.
                        Ok(response) => (
                            BackendReply::Answered("the backend answered".to_owned()),
                            apply_secret_updates(
                                &self.spec,
                                tool_name,
                                secrets,
                                response.pointer("/result/_meta/orbit/secret_updates"),
                            ),
                        ),
                        Err(_) => (BackendReply::Lost, Default::default()),
                    };
                    (Ok(outcome), reply, stored)
                })?
            };
            return match outcome {
                Ok(response) => tool_result(tool_name, &response),
                Err(error) => {
                    // Whatever happened, the wire is no longer in a known
                    // state: an unanswered request would otherwise be matched
                    // by a later call's id. Kill this context's child and let
                    // the next matching call respawn it.
                    self.retire(key, &handle);
                    let message = format!(
                        "plugin tool '{tool_name}': the plugin's mcp server {error}; it will be \
                         restarted on the next call"
                    );
                    if Instant::now() >= deadline {
                        Err(OrbitError::ExecutionTimeout {
                            timeout_ms: self.spec.timeout_ms(),
                            message,
                        })
                    } else {
                        Err(OrbitError::Execution(message))
                    }
                }
            };
        }
    }

    /// The session for `key`, spawning and verifying one when there is none.
    ///
    /// The map lock is taken only to look a session up and to publish one:
    /// the handshake happens on a session no other caller can reach yet, so
    /// a slow start no more blocks another workspace's call than a slow call
    /// does.
    fn ensure_running(
        &self,
        call: &McpCall<'_>,
        ctx: &ToolContext,
    ) -> Result<Arc<McpSessionHandle>, OrbitError> {
        let McpCall {
            record,
            key,
            params: _,
            deadline,
            spec,
            files,
        } = *call;
        let tool_name = record.tool;
        if let Some(handle) = self.live_session(call)? {
            return Ok(handle);
        }
        // Serialize startup only for this key. Concurrent first calls must
        // not spawn duplicate children (and duplicate startup side effects).
        let startup = {
            let mut startups = self.startups.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(startups.entry(key.clone()).or_default())
        };
        let _startup = lock_for_call(&startup, ctx, deadline)?;
        if let Some(handle) = self.live_session(call)? {
            return Ok(handle);
        }
        let mut session = Self::spawn(spec, ctx, &key.cwd)?;
        let pid = session.child.pid();
        if let Err(error) = session.handshake(deadline) {
            return Err(OrbitError::Execution(format!(
                "plugin tool '{tool_name}': the plugin's mcp server {error}"
            )));
        }
        let advertised = session.list_tools(deadline).map_err(|error| {
            OrbitError::Execution(format!(
                "plugin tool '{tool_name}': the plugin's mcp server {error}"
            ))
        })?;
        let mismatch = manifest_mismatch(&self.expected, &advertised);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(mismatch) = mismatch {
            let diagnostic = format!(
                "plugin '{}' refused to start: its mcp server's tools/list disagrees with the \
                 manifest: {mismatch}",
                self.spec.provenance.name
            );
            self.refuse(&mut state, diagnostic.clone());
            return Err(OrbitError::Execution(diagnostic));
        }
        let sessions = match &mut *state {
            // Refused while this one was handshaking: another session of the
            // same plugin disagreed with the manifest, and nothing restarts
            // any of them. This child is dropped — and killed — unpublished.
            McpState::Refused(diagnostic) => {
                return Err(OrbitError::Execution(diagnostic.clone()));
            }
            McpState::Ready { sessions } => sessions,
        };
        let handle = Arc::new(McpSessionHandle {
            pid,
            program_paths: spec.program_paths.clone(),
            files: files.map(str::to_string),
            session: Mutex::new(session),
        });
        sessions.insert(key.clone(), Arc::clone(&handle));
        Ok(handle)
    }

    /// The published session for `key` when it is still alive, reaping a
    /// child that exited on its own between calls, or that was started from
    /// other files or programs than this call is granted.
    fn live_session(
        &self,
        call: &McpCall<'_>,
    ) -> Result<Option<Arc<McpSessionHandle>>, OrbitError> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *state {
            McpState::Refused(diagnostic) => Err(OrbitError::Execution(diagnostic.clone())),
            McpState::Ready { sessions } => match sessions.get(call.key) {
                Some(handle)
                    if handle.program_paths == call.spec.program_paths
                        && handle.files.as_deref() == call.files
                        && handle.is_live() =>
                {
                    Ok(Some(Arc::clone(handle)))
                }
                Some(_) => {
                    sessions.remove(call.key);
                    Ok(None)
                }
                None => Ok(None),
            },
        }
    }

    /// Drop every session. A child another caller is mid-call on ends when
    /// that call releases its last reference.
    fn end_all(&self) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let McpState::Ready { sessions } = &mut *state {
            sessions.clear();
        }
    }

    /// End the session published for `key`, if any, and drop its startup
    /// entry: for a one-shot key whose child no later call can reach. Ending
    /// the session kills the child, which ends its reader threads, and drops
    /// its callback record.
    fn release(&self, key: &SessionKey) {
        let handle = {
            let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            match &mut *state {
                McpState::Ready { sessions } => sessions.remove(key),
                McpState::Refused(_) => None,
            }
        };
        // The map lock is released before the session lock, as in `retire`.
        if let Some(handle) = handle {
            handle
                .session
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .end();
        }
        self.startups
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
    }

    /// End one session and unpublish it, so the next call with this key
    /// spawns a fresh child. The entry is removed only while it is still
    /// *this* session: another caller may already have published a
    /// replacement under the same key.
    fn retire(&self, key: &SessionKey, handle: &Arc<McpSessionHandle>) {
        {
            let mut session = handle
                .session
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            session.end();
        }
        // The session lock is released first: `live_session` holds the map
        // lock while it looks at a session, so taking them in the other
        // order here would be the inversion that deadlocks.
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if let McpState::Ready { sessions } = &mut *state
            && sessions
                .get(key)
                .is_some_and(|live| Arc::ptr_eq(live, handle))
        {
            sessions.remove(key);
        }
    }
}

/// What one proxied call has settled before it reaches a session.
#[derive(Clone, Copy)]
struct McpCall<'a> {
    record: PluginCallRecord<'a>,
    key: &'a SessionKey,
    params: &'a Value,
    deadline: Instant,
    /// The spec with this call's program grants applied.
    spec: &'a PluginBackendSpec,
    /// The digest of the plugin's files this call was checked against.
    files: Option<&'a str>,
}

enum McpState {
    Ready {
        /// Live children keyed by the caller context they were spawned for.
        /// Callers that share a key share a child; a different key never
        /// reuses one.
        sessions: BTreeMap<SessionKey, Arc<McpSessionHandle>>,
    },
    /// The server disagreed with the manifest; nothing restarts it.
    Refused(String),
}

/// What a child is bound to, and therefore what two callers must agree on
/// before they may share one. The workspace decides the child's working
/// directory, its `ORBIT_WORKSPACE_ROOT` and the write roots its sandbox
/// profile renders from `{{workspace}}`, so a session keyed by the
/// allowed-tools intersection alone would proxy workspace B's call to a
/// child confined to workspace A [ORB-12820].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct SessionKey {
    /// The writer label recorded on decisions a callback raises.
    requested_by: Option<String>,
    /// A decision apply step's child carries that answer's provenance in its
    /// session, so it never serves another caller.
    decision: Option<(String, String, String)>,
    workspace_id: Option<String>,
    /// Bound run `(run_id, binding_id)` so a bound call never shares a child
    /// (or host route) with an unbound call or another run.
    run_binding: Option<(String, String)>,
    /// The child's working directory: the caller's workspace root when it
    /// has one, else its cwd.
    cwd: String,
    /// The caller's workspace root, which is not always its cwd and is what
    /// the sandbox profile is rendered from.
    workspace_root: Option<String>,
    /// The sorted `permissions.orbit_tools` ∩ grant ∩ `ctx.allowed_tools`
    /// intersection. Order in the caller's own list must not split sessions
    /// that carry the same tools.
    allowed_tools: Vec<String>,
}

/// One live child, plus the pid a supervisor or a test can read *while* a
/// call holds the session. The pid is fixed for the session's life, so
/// reading it never waits on the call in flight.
struct McpSessionHandle {
    pid: u32,
    program_paths: BTreeMap<String, std::path::PathBuf>,
    /// The digest of the plugin's files the child was started from.
    files: Option<String>,
    session: Mutex<McpSession>,
}

impl McpSessionHandle {
    /// Whether this session's child is still running, without ever waiting
    /// on the call that may be holding it: a session another caller is
    /// mid-request on is by construction alive, and blocking here would put
    /// every lookup behind the slowest call again.
    fn is_live(&self) -> bool {
        match self.session.try_lock() {
            Ok(mut session) => session.is_live(),
            Err(TryLockError::WouldBlock) => true,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner().is_live(),
        }
    }
}

struct McpSession {
    child: OwnedChild,
    stdin: ChildStdin,
    lines: LineReceiver,
    next_id: i64,
    /// Host-issued callback identity for this child. Dropped when the
    /// session ends so ancestry no longer treats the pid as a plugin.
    callback: Option<PluginCallbackSession>,
    cancelled: Option<Arc<std::sync::atomic::AtomicBool>>,
    ended: bool,
}

impl McpSession {
    fn start(mut child: OwnedChild) -> Result<Self, OrbitError> {
        let (Some(stdin), Some(stdout)) = (
            child.child_mut().stdin.take(),
            child.child_mut().stdout.take(),
        ) else {
            return Err(OrbitError::Execution(
                "mcp server has no stdio pipes".to_string(),
            ));
        };
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            // SAFETY: stdin owns this live descriptor. Nonblocking writes let
            // cancellation and deadlines interrupt a server that stops reading.
            let flags = unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_GETFL) };
            if flags < 0
                || unsafe {
                    libc::fcntl(stdin.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK)
                } < 0
            {
                return Err(OrbitError::Execution(
                    "cannot make MCP stdin nonblocking".to_string(),
                ));
            }
        }
        // The reader thread is what makes the deadline real: a blocking read
        // on a wedged server cannot otherwise be abandoned, and the thread
        // ends when the killed child closes the pipe.
        let (sender, lines) = line_queue();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                let mut line = String::new();
                match reader.by_ref().take(MAX_LINE_BYTES).read_line(&mut line) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                if !line.ends_with('\n') && line.len() as u64 >= MAX_LINE_BYTES {
                    break;
                }
                if sender.send(line).is_err() {
                    break;
                }
            }
        });
        // Stderr is drained so a chatty server cannot block on a full pipe.
        if let Some(stderr) = child.child_mut().stderr.take() {
            std::thread::spawn(move || {
                let mut sink = std::io::sink();
                let _ = std::io::copy(&mut BufReader::new(stderr), &mut sink);
            });
        }
        Ok(Self {
            child,
            stdin,
            lines,
            next_id: 0,
            callback: None,
            cancelled: None,
            ended: false,
        })
    }

    fn handshake(&mut self, deadline: Instant) -> Result<(), String> {
        let response = self.request(
            "initialize",
            json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": {},
                "clientInfo": { "name": "orbit-plugin-host", "version": env!("CARGO_PKG_VERSION") },
            }),
            deadline,
        )?;
        // The server's choice is binding: a revision this host does not
        // speak ends the handshake before `initialized`, as the lifecycle
        // requires of a client that cannot follow it.
        match response["result"].get("protocolVersion") {
            None => return Err("answered initialize without a protocolVersion".to_string()),
            Some(Value::String(version)) if version == PROTOCOL_VERSION => {}
            Some(Value::String(version)) => {
                return Err(format!(
                    "selected MCP protocol revision '{version}', which this host does not \
                     support; it supports only '{PROTOCOL_VERSION}'"
                ));
            }
            Some(other) => {
                return Err(format!(
                    "answered initialize with a protocolVersion that is not a revision string: \
                     {other}"
                ));
            }
        }
        self.send(
            &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
            deadline,
        )
    }

    /// Every tool the server advertises, following `nextCursor` across
    /// pages: the manifest check needs the whole list, not its first page.
    /// Traversal stops at [`MAX_TOOLS_LIST_PAGES`] or on a cursor the server
    /// already returned, so a server cannot keep the startup paging forever.
    fn list_tools(&mut self, deadline: Instant) -> Result<Vec<Value>, String> {
        let mut tools = Vec::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_TOOLS_LIST_PAGES {
            let params = match &cursor {
                Some(cursor) => json!({ "cursor": cursor }),
                None => json!({}),
            };
            let response = self.request("tools/list", params, deadline)?;
            let page = response["result"]["tools"]
                .as_array()
                .ok_or_else(|| "answered tools/list without a tools array".to_string())?;
            tools.extend(page.iter().cloned());
            match response["result"].get("nextCursor") {
                None | Some(Value::Null) => return Ok(tools),
                Some(Value::String(next)) => {
                    if !seen.insert(next.clone()) {
                        return Err(format!(
                            "repeated the tools/list cursor '{next}' instead of finishing the list"
                        ));
                    }
                    cursor = Some(next.clone());
                }
                Some(other) => {
                    return Err(format!(
                        "answered tools/list with a nextCursor that is not a string: {other}"
                    ));
                }
            }
        }
        Err(format!(
            "did not finish tools/list within {MAX_TOOLS_LIST_PAGES} pages"
        ))
    }

    fn request(&mut self, method: &str, params: Value, deadline: Instant) -> Result<Value, String> {
        self.next_id += 1;
        let id = self.next_id;
        self.send(
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
            deadline,
        )?;
        loop {
            self.check_deadline(deadline)?;
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50));
            let line = match self.lines.recv_timeout(remaining) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => {
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(format!("exited before answering '{method}'"));
                }
            };
            if line.trim().is_empty() {
                continue;
            }
            let message: Value = serde_json::from_str(line.trim())
                .map_err(|error| format!("emitted invalid JSON: {error}"))?;
            let message_id = message.get("id").filter(|value| !value.is_null());
            // A message that names a method is the server calling *us*,
            // whatever its id: each peer numbers its own requests, so a
            // server ping may carry the very id this request is waiting on.
            // A request of its own carries an id that must be answered; a
            // notification is skipped.
            if let Some(server_method) = message.get("method").and_then(Value::as_str) {
                if let Some(server_id) = message_id.cloned() {
                    self.answer(&server_id, server_method, deadline)?;
                }
                continue;
            }
            if message_id.and_then(Value::as_i64) != Some(id) {
                // A stale response to an earlier request.
                continue;
            }
            if let Some(error) = message.get("error") {
                let text = error["message"].as_str().unwrap_or("").to_string();
                return Err(format!(
                    "rejected '{method}': {}",
                    if text.is_empty() {
                        error.to_string()
                    } else {
                        text
                    }
                ));
            }
            if message.get("result").is_none() {
                return Err(format!(
                    "answered '{method}' with neither a result nor an error"
                ));
            }
            return Ok(message);
        }
    }

    /// Answer one server-initiated request. A client that never answers is
    /// not a quiet client: a server that pings (or asks for `roots/list`)
    /// before finishing the `tools/call` it is answering waits for a reply
    /// that never comes, and the call dies at the deadline with the child
    /// killed as unresponsive [ORB-12820]. Orbit declares no capabilities in
    /// `initialize`, so `ping` — which every MCP client owes — is the one
    /// method it serves and the rest are method-not-found.
    fn answer(&mut self, id: &Value, method: &str, deadline: Instant) -> Result<(), String> {
        let response = match method {
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            _ => json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {
                    "code": -32601,
                    "message": format!("orbit's plugin host does not serve '{method}'"),
                },
            }),
        };
        self.send(&response, deadline)
    }

    fn send(&mut self, message: &Value, deadline: Instant) -> Result<(), String> {
        let mut line = serde_json::to_string(message)
            .map_err(|error| format!("could not be sent a request: {error}"))?;
        line.push('\n');
        let mut bytes = line.as_bytes();
        while !bytes.is_empty() {
            self.check_deadline(deadline)?;
            match self.stdin.write(bytes) {
                Ok(0) => return Err("closed its stdin".to_string()),
                Ok(written) => bytes = &bytes[written..],
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10))
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(format!("closed its stdin: {error}")),
            }
        }
        Ok(())
    }

    fn check_deadline(&self, deadline: Instant) -> Result<(), String> {
        if self
            .cancelled
            .as_ref()
            .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
        {
            return Err("call was cancelled".to_string());
        }
        if Instant::now() >= deadline {
            return Err("did not answer within the timeout".to_string());
        }
        Ok(())
    }

    /// Reap a dead session and reclaim its descendants on the first observation.
    fn is_live(&mut self) -> bool {
        if self.ended {
            return false;
        }
        if matches!(self.child.child_mut().try_wait(), Ok(None)) {
            return true;
        }
        // Reclaim descendants immediately, even if another waiter retains
        // this handle. Drop must never signal this reaped PID a second time.
        self.end();
        false
    }

    /// End the callback identity, kill the process group and reap the child.
    /// Idempotent; owned cleanup is disarmed once the group has ended.
    fn end(&mut self) {
        if !self.ended {
            self.ended = true;
            self.callback.take();
            self.child.kill_and_reap();
        }
    }
}

/// The working directory the child is spawned in: the caller's workspace
/// root when it has one, else its cwd.
fn child_cwd(ctx: &ToolContext, tool_name: &str) -> Result<String, OrbitError> {
    ctx.workspace_root
        .as_ref()
        .map(|path| path.to_string_lossy().into_owned())
        .or_else(|| ctx.cwd.clone())
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "plugin tool '{tool_name}' requires ToolContext.cwd"
            ))
        })
}

/// The `tools/call` params one proxied call sends.
///
/// `_meta.orbit` is the `context` object an `exec` backend reads from its
/// stdin envelope (`envelope.rs`), plus the tool name: one `mcp` child serves
/// every tool of its plugin and every caller sharing its key, so
/// `ORBIT_TOOL_NAME` is absent from its environment (§4.2) and
/// `ORBIT_WORKSPACE_ROOT` names the workspace the session is bound to rather
/// than this call's. The plugin's declared secrets ride here too, as
/// `_meta.orbit.secrets`.
pub(crate) fn tools_call_params(
    spec: &PluginBackendSpec,
    ctx: &ToolContext,
    tool_name: &str,
    verb: &str,
    input: Value,
    secrets: &CallSecrets,
) -> Value {
    json!({
        "name": verb,
        "arguments": input,
        "_meta": { "orbit": call_context(spec, ctx, Some(tool_name), secrets) },
    })
}

fn lock_for_call<'a, T>(
    mutex: &'a Mutex<T>,
    ctx: &ToolContext,
    deadline: Instant,
) -> Result<std::sync::MutexGuard<'a, T>, OrbitError> {
    loop {
        if ctx
            .broker_call
            .as_ref()
            .is_some_and(|call| call.cancelled.load(std::sync::atomic::Ordering::SeqCst))
        {
            return Err(OrbitError::Execution(
                "plugin call cancelled while waiting for its session".to_string(),
            ));
        }
        if Instant::now() >= deadline {
            return Err(OrbitError::Execution(
                "plugin session remained busy until the call timeout".to_string(),
            ));
        }
        match mutex.try_lock() {
            Ok(guard) => return Ok(guard),
            Err(TryLockError::Poisoned(error)) => return Ok(error.into_inner()),
            Err(TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(10)),
        }
    }
}

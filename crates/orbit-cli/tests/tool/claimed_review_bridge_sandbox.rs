//! A claimed before-PR reviewer's review-artifact reads and report write from
//! inside a real agent sandbox, carried to a remote owner by its run's broker
//! (`docs/design/plugins/specs/agent-call-broker.md` §3, §4.4;
//! `docs/runbooks/RB-03-claimed-review-artifacts.md`).
//!
//! The owner is a separate Orbit home reached through an `ssh` stand-in that,
//! like the real client, needs `~/.ssh/known_hosts`; the agent sandbox masks
//! that directory. The claim comes from the owner's real probe, pull and bind
//! over that route; the follower's review ledger holds the admitted attempt
//! with its reviewer running. Inside the sandbox the built `orbit` serves the
//! reviewer through both the CLI and MCP, exactly as a provider calls it,
//! and SSH runs only in the unconfined broker. Besides the manifest, the
//! reviewer reads the prior evidence it continues from: the report, its
//! history, the evidence hold and exactly the evidence that hold names; any
//! other path is refused. Last, the claim's reservation
//! elapses and the reviewer still reads and writes, until the owner recovers
//! the claim and a later pull supersedes it: while the follower's ledger still
//! records the reviewer running, the owner refuses the bridged calls.
//!
//! Linux confines the reviewer with Bubblewrap and macOS with `sandbox-exec`;
//! everything else is the same fixture.
#![cfg(any(target_os = "linux", target_os = "macos"))]
#![allow(missing_docs, clippy::expect_used, clippy::unwrap_used)]

mod cleanup;

use chrono::Utc;
use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_core::runtime::plugin::sandbox_mask::prepare_plugin_mask;
use orbit_core::test_support::fixture_engine::HostEnvironment;
use orbit_core::test_support::fixture_engine::RunLifecycle;
use orbit_core::test_support::fixture_engine::{PluginBrokerHandle, PluginBrokerRun};
use orbit_core::test_support::{
    ReviewInvocationRecord, ReviewReserveRequest, route_worker_host_tool,
};
use orbit_mcp::federated::{Destination, FederatedMcpHost, SshDestinationProbe};
use orbit_tools::plugin::BrokeredCaller;
use orbit_types::policy::ResolvedFsProfile;
use orbit_types::task::TaskStatus;
use orbit_types::tool::{ToolSessionContext, WorkerInvocation};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::{
    ActivityToolDenyPolicy, REVIEW_CONTRACT_VERSION, REVIEW_EVIDENCE_HOLD_ARTIFACT,
    REVIEW_MANIFEST_ARTIFACT, REVIEW_REPORT_ARTIFACT, REVIEW_REPORT_HISTORY_ARTIFACT, ReviewBudget,
    ReviewConsumption, ReviewManifest, ReviewReportHistory, ReviewReservation,
    ReviewerInvocationEvent,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
#[cfg(target_os = "linux")]
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::Child;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use cleanup::ProviderChild;

const CHILD: &str = "ORBIT_CLAIMED_REVIEW_BRIDGE_FIXTURE";

/// The before-PR reviewer's catalog activity.
const REVIEWER: &str = "agent_review_repair";

/// The leaf run the claim is bound to; the reviewer runs in it.
const LEAF: &str = "leaf-review-1";

const LINEAGE: &str = "lineage-claimed-review";

/// Content of the follower's SSH trust file. It must never reach the sandbox.
const HOST_KEY_SECRET: &str = "owner-host ssh-ed25519 FIXTURE-HOST-KEY-SECRET";

/// Content of the follower's SSH identity. It must never reach the sandbox.
const PRIVATE_KEY_SECRET: &str =
    "-----BEGIN OPENSSH PRIVATE KEY-----\nFIXTURE-PRIVATE-KEY-SECRET\n";

/// Exec'd around the owner runtime. `PR_SET_PDEATHSIG`/`SIGKILL` survives
/// `exec`, so the runtime dies with the stand-in even when the broker's
/// session drop SIGKILLs that pid and cannot run a reaper. The `getppid()==1`
/// recheck covers the parent dying between `fork` and `prctl`.
///
/// The wrapper also holds `ORBIT_FIXTURE_RUNTIME_LOCK` across that exec. The
/// fd stays open for the runtime's whole life, including while the process
/// is stuck in an uninterruptible write and has not yet honored SIGKILL.
/// The next session blocks on the same flock until this process has exited,
/// so it does not spend the store's busy budget on a lock the kernel still
/// holds. Parent-death is armed before the wait: a session killed while this
/// process is only waiting must not become the lock holder.
const DIE_WITH_PARENT_WRAPPER: &str = r#"#!/usr/bin/env python3
import ctypes, fcntl, os, sys
if sys.platform.startswith("linux") and os.environ.get("ORBIT_FIXTURE_DIE_WITH_PARENT") == "1":
    libc = ctypes.CDLL(None, use_errno=True)
    prctl = libc.prctl
    prctl.argtypes = [ctypes.c_int, ctypes.c_ulong]
    prctl.restype = ctypes.c_int
    if prctl(1, 9) != 0:
        os._exit(1)
    if os.getppid() == 1:
        os._exit(1)
lock = os.environ.get("ORBIT_FIXTURE_RUNTIME_LOCK")
if lock:
    held = os.open(lock, os.O_CREAT | os.O_RDWR, 0o600)
    fcntl.flock(held, fcntl.LOCK_EX)
    os.set_inheritable(held, True)
os.execv(sys.argv[1], sys.argv[1:])
"#;

/// Holds `BEGIN EXCLUSIVE` across stdin EOF, the shutdown-checkpoint shape
/// that surfaces `database is locked` once the busy timeout expires. The
/// checkpoint outlasts the fixture hang guard, so a runtime that outlives its
/// stand-in keeps the store locked for the whole wait; the test kills it after.
#[cfg(target_os = "linux")]
const LOCK_HOLDING_RUNTIME: &str = r#"#!/usr/bin/env python3
import os, sqlite3, sys, time
db = os.environ["ORBIT_FIXTURE_DB"]
ready = os.environ["ORBIT_FIXTURE_READY"]
connection = sqlite3.connect(db, isolation_level=None, timeout=0)
connection.execute("BEGIN EXCLUSIVE")
connection.execute("CREATE TABLE IF NOT EXISTS held(x INTEGER)")
connection.execute("INSERT INTO held VALUES (1)")
with open(ready, "w") as handle:
    handle.write(str(os.getpid()))
sys.stdin.buffer.read(1)
time.sleep(600)
connection.execute("COMMIT")
"#;

/// The production connection's busy timeout. The next open must stay behind
/// the holder's runtime lock longer than this rather than spend it on SQLite.
#[cfg(target_os = "linux")]
const STORE_BUSY_BUDGET: Duration =
    Duration::from_millis(orbit_common::storage::sqlite::DEFAULT_BUSY_TIMEOUT_MS as u64);

/// One runtime, two modes selected by `ORBIT_FIXTURE_LOCK_MODE`. `hold` keeps
/// the write lock until released. `acquire` records that it started and then
/// takes the lock with the production busy timeout. The inherited flock stays
/// open until the process exits.
#[cfg(target_os = "linux")]
const LOCK_BUDGET_RUNTIME: &str = r#"#!/usr/bin/env python3
import os, sqlite3, sys, time
mode = os.environ["ORBIT_FIXTURE_LOCK_MODE"]
db = os.environ["ORBIT_FIXTURE_DB"]
if mode == "hold":
    ready = os.environ["ORBIT_FIXTURE_READY"]
    release = os.environ["ORBIT_FIXTURE_RELEASE"]
    released = os.environ["ORBIT_FIXTURE_RELEASED"]
    connection = sqlite3.connect(db, isolation_level=None, timeout=0)
    connection.execute("BEGIN EXCLUSIVE")
    connection.execute("CREATE TABLE IF NOT EXISTS held(x INTEGER)")
    with open(ready, "w") as handle:
        handle.write(str(os.getpid()))
    while not os.path.exists(release):
        time.sleep(0.05)
    connection.execute("COMMIT")
    with open(released, "w") as handle:
        handle.write("released")
elif mode == "acquire":
    open(os.environ["ORBIT_FIXTURE_ENTERED"], "w").close()
    connection = sqlite3.connect(
        db, timeout=float(os.environ["ORBIT_FIXTURE_BUSY_TIMEOUT"])
    )
    try:
        connection.execute("BEGIN IMMEDIATE")
    except sqlite3.OperationalError as error:
        raise SystemExit(2 if "locked" in str(error) else 1)
    connection.execute("ROLLBACK")
    open(os.environ["ORBIT_FIXTURE_ACQUIRED"], "w").close()
else:
    sys.exit(1)
"#;

/// The reviewer's side: the calls an agent makes through the built `orbit`,
/// plus raw broker requests no `orbit` would send.
const PROVIDER: &str = r#"import json, os, socket, struct, subprocess, sys, time
orbit, mode, task = sys.argv[1], sys.argv[2], sys.argv[3]

def wait_for_file(path, seconds):
    deadline = time.time() + seconds
    while not os.path.exists(path) and time.time() < deadline:
        time.sleep(0.05)
    return os.path.exists(path)

# Registration writes the follower store before this provider may open it.
start = os.environ.get('ORBIT_FIXTURE_PROVIDER_START')
if start and not wait_for_file(start, 180):
    sys.stderr.write('timed out waiting for %s\n' % start)
    sys.exit(1)

MANIFEST, REPORT = 'review-manifest.json', 'review-report.json'

def run(argv, env=None, cwd=None):
    result = subprocess.run(argv, capture_output=True, text=True, timeout=300, env=env, cwd=cwd)
    report = {'code': result.returncode, 'stderr': result.stderr[-4000:]}
    if result.returncode == 0:
        try:
            report['output'] = json.loads(result.stdout)
        except ValueError:
            report['stdout'] = result.stdout[-4000:]
    return report

def tool(name, payload, env=None, cwd=None):
    return run([orbit, 'tool', 'run', name, '--input', json.dumps(payload)], env, cwd)

def artifact(action, payload, env=None, cwd=None):
    return tool('orbit.task.artifact', dict(payload, action=action), env, cwd)

def with_broker(socket_path):
    env = dict(os.environ)
    env['ORBIT_PLUGIN_BROKER'] = socket_path
    return env

def mcp(calls, cwd=None, env=None):
    server = subprocess.Popen([orbit, 'mcp', 'serve'], stdin=subprocess.PIPE,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, cwd=cwd, env=env)
    def send(message):
        server.stdin.write(json.dumps(message) + '\n')
        server.stdin.flush()
    def answer(ident):
        while True:
            line = server.stdout.readline()
            if not line:
                return {'error': server.stderr.read()[-4000:]}
            message = json.loads(line)
            if message.get('id') == ident:
                return message
    send({'jsonrpc': '2.0', 'id': 0, 'method': 'initialize', 'params': {
        'protocolVersion': '2025-06-18', 'capabilities': {},
        'clientInfo': {'name': 'reviewer', 'version': '0'}}})
    answer(0)
    send({'jsonrpc': '2.0', 'method': 'notifications/initialized'})
    results = []
    for ident, call in enumerate(calls, 1):
        # A family call names its action: (family, action, arguments).
        name, arguments = call[0], call[-1]
        if len(call) == 3:
            arguments = dict(arguments, action=call[1])
        send({'jsonrpc': '2.0', 'id': ident, 'method': 'tools/call',
              'params': {'name': name, 'arguments': arguments}})
        response = answer(ident)
        result = response.get('result', {})
        if result.get('isError') or 'error' in response:
            results.append({'error': response})
        else:
            results.append(result.get('structuredContent'))
    server.stdin.close()
    server.wait(timeout=60)
    return results

def raw_artifact(action, payload):
    return raw('orbit.task.artifact', dict(payload, action=action))

def raw(tool_name, payload):
    connection = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    connection.connect(os.environ['ORBIT_PLUGIN_BROKER'])
    body = json.dumps({'schema_version': 1, 'tool': tool_name, 'input': payload,
        'cwd': os.getcwd(), 'workspace': None, 'entry_point': 'cli',
        'dry_run': False}).encode()
    connection.sendall(struct.pack('>I', len(body)) + body)
    def exactly(count):
        data = b''
        while len(data) < count:
            chunk = connection.recv(count - len(data))
            if not chunk:
                raise EOFError('broker closed')
            data += chunk
        return data
    length = struct.unpack('>I', exactly(4))[0]
    return json.loads(exactly(length))

report = {}
if mode == 'running':
    scratch, lose, stale_seen, pinned, selector, nested, mcp_done, mcp_checked = sys.argv[4:12]
    def wait(path):
        if not wait_for_file(path, 180):
            sys.stderr.write('timed out waiting for %s\n' % path)
            sys.exit(1)
    def readable(path):
        try:
            with open(path) as handle:
                handle.read()
            return True
        except OSError:
            return False
    report['known_hosts_readable'] = readable(os.path.expanduser('~/.ssh/known_hosts'))
    report['private_key_readable'] = readable(os.path.expanduser('~/.ssh/id_ed25519'))
    report['direct_ssh'] = run(['ssh', '-T', '--', 'isolated-owner', 'orbit mcp serve'])
    get = {'id': task, 'path': MANIFEST}
    report['stale_manifest'] = artifact('get', get)
    open(stale_seen, 'w').close()
    wait(pinned)
    report['cli_get'] = artifact('get', get)
    put = {'id': task, 'path': REPORT, 'source_path': os.path.join(scratch, 'report.json')}
    mcp_put = dict(put, source_path=os.path.join(scratch, 'mcp-report.json'))
    report['mcp_get'], report['mcp_put'] = mcp([('orbit_task_artifact', 'get', get),
                                                ('orbit_task_artifact', 'put', mcp_put)])
    # The host checks the owner's bytes before any CLI put replaces them.
    open(mcp_done, 'w').close()
    wait(mcp_checked)
    source = lambda name: dict(put, source_path=os.path.join(scratch, name + '.json'))
    evidence = [REPORT, 'review-report-history.json', 'review-evidence-hold.json',
                'review-evidence-ci.json', 'review-evidence-ci.log']
    report['evidence_reads'] = {path: artifact('get', {'id': task, 'path': path})
                                for path in evidence}
    report['evidence_mcp_reads'] = dict(zip(evidence, mcp([
        ('orbit_task_artifact', 'get', {'id': task, 'path': path}) for path in evidence])))
    names = ['wrong_path', 'gate_record', 'cross_task', 'stale_report', 'symlink', 'oversize',
             'task_show', 'unlisted', 'other_owner']
    report['mcp_refusals'] = dict(zip(names, mcp([
        ('orbit_task_artifact', 'get', {'id': task, 'path': 'review-evidence-unnamed.log'}),
        ('orbit_task_artifact', 'get', {'id': task, 'path': 'review-gate.json'}),
        ('orbit_task_artifact', 'get', {'id': 'TSO-999', 'path': MANIFEST}),
        ('orbit_task_artifact', 'put', source('stale')),
        ('orbit_task_artifact', 'put', source('link')),
        ('orbit_task_artifact', 'put', source('oversize')),
        ('orbit_task_show', {'id': task}),
        ('orbit_task_update', {'id': task, 'status': 'done'}),
        ('orbit_task_artifact', 'get', dict(get, workspace='another-owner/ws_other')),
    ])))
    # From a subdirectory, naming the owner's selector explicitly.
    named = dict(get, workspace=selector)
    report['nested_cli_get'] = artifact('get', named, cwd=nested)
    report['nested_mcp_get'] = mcp([('orbit_task_artifact', 'get', named)], cwd=nested)[0]
    report['nested_cli_put'] = artifact('put', dict(put, workspace=selector),
                                    cwd=nested)
    report['cli_put'] = artifact('put', put)
    report['cli_put_replay'] = artifact('put', put)
    open(lose, 'w').close()
    report['lost_put'] = artifact('put', put)
    report['retry_put'] = artifact('put', put)
    report['wrong_path'] = artifact('get', {'id': task, 'path': 'review-evidence-unnamed.log'})
    report['cross_task'] = artifact('get', {'id': 'TSO-999', 'path': MANIFEST})
    report['cross_task_evidence'] = artifact('get', {'id': 'TSO-999', 'path': 'review-evidence-ci.json'})
    for name in ('stale', 'link', 'oversize'):
        key = {'stale': 'stale_report', 'link': 'symlink', 'oversize': 'oversize'}[name]
        report[key] = artifact('put', dict(put, source_path=os.path.join(scratch, name + '.json')))
    report['task_show'] = tool('orbit.task.show', {'id': task})
    report['unlisted'] = tool('orbit.task.update', {'id': task, 'status': 'done'})
    content = __import__('base64').b64encode(open(os.path.join(scratch, 'report.json'), 'rb').read()).decode()
    report['forged'] = {
        'claim_override': raw_artifact('put', {'id': task, 'path': REPORT,
            'content_base64': content, 'claim_id': 'forged-claim'}),
        'workspace_override': raw_artifact('get', {'id': task, 'path': MANIFEST,
            'workspace': 'another-owner/ws_other'}),
        'certificate_path': raw_artifact('put', {'id': task,
            'path': 'review-certificate.json', 'content_base64': content}),
        'other_task': raw_artifact('put', {'id': 'TSO-999', 'path': REPORT,
            'content_base64': content}),
        'unrelated_tool': raw('orbit.task.update', {'id': task, 'status': 'done'}),
        'source_path': raw_artifact('put', {'id': task, 'path': REPORT,
            'source_path': '/etc/passwd'}),
    }
elif mode == 'calls':
    scratch = sys.argv[4]
    get = {'id': task, 'path': MANIFEST}
    put = {'id': task, 'path': REPORT, 'source_path': os.path.join(scratch, 'report.json')}
    report['cli_get'] = artifact('get', get)
    report['cli_put'] = artifact('put', put)
    report['mcp_get'], report['mcp_put'] = mcp([('orbit_task_artifact', 'get', get),
                                                ('orbit_task_artifact', 'put', put)])
else:
    get = {'id': task, 'path': MANIFEST}
    report['finished'] = artifact('get', get)
    report['other_activity'] = artifact('get', get,
        with_broker(os.environ['ORBIT_TEST_IMPLEMENTER_BROKER']))
    report['broker_gone'] = artifact('get', get,
        with_broker(os.environ['ORBIT_TEST_DEAD_BROKER']))
    report['broker_gone_mcp'] = mcp([('orbit_task_artifact', 'get', get)],
        env=with_broker(os.environ['ORBIT_TEST_DEAD_BROKER']))[0]
print(json.dumps(report))
"#;

/// One Orbit machine: its own home, global root and registered checkout.
struct Node {
    home: PathBuf,
    work: PathBuf,
}

impl Node {
    fn init(base: &Path, name: &str, prefix: &str) -> Self {
        let home = base.join(name).join("home");
        let work = base.join(name).join("work");
        let stub_bin = home.join("stub-bin");
        fs::create_dir_all(&stub_bin).expect("stub bin");
        fs::create_dir_all(&work).expect("work");
        // `orbit init` seeds crews from the agent CLIs on PATH.
        let codex = stub_bin.join("codex");
        fs::write(&codex, "#!/bin/sh\nexit 0\n").expect("codex stub");
        fs::set_permissions(&codex, fs::Permissions::from_mode(0o755)).expect("executable");
        let git = Command::new("git")
            .args(["init", "--quiet", "-b", "main"])
            .current_dir(&work)
            .status()
            .expect("git init");
        assert!(git.success());
        let node = Self { home, work };
        node.orbit(&[
            "init",
            "--non-interactive",
            "--skip-host-prerequisites",
            "--machine-name",
            name,
            "--task-prefix",
            prefix,
        ]);
        node.orbit(&["workspace", "init", "--name", name]);
        node
    }

    fn global(&self) -> PathBuf {
        self.home.join(".orbit")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_orbit"));
        orbit_common::test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        let path = std::env::join_paths(std::iter::once(self.home.join("stub-bin")).chain(
            std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
        ))
        .expect("PATH");
        command
            .current_dir(&self.work)
            .env("HOME", &self.home)
            .env("USERPROFILE", &self.home)
            .env("PATH", path);
        command
    }

    fn orbit(&self, args: &[&str]) -> Value {
        let output = self.command().args(args).output().expect("orbit");
        assert!(
            output.status.success(),
            "orbit {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap_or(Value::Null)
    }

    fn tool(&self, name: &str, input: Value) -> Value {
        self.orbit(&["tool", "run", name, "--input", &input.to_string()])
    }

    fn runtime(&self) -> Run {
        orbit_core::composition::from_roots(&self.global(), &self.work.join(".orbit"))
            .expect("runtime")
    }

    fn machine_id(&self) -> String {
        orbit_mcp::mcp_server_identity(
            &self.global(),
            None,
            orbit_mcp::McpSessionAuthority::Agent,
            &orbit_common::Env::default(),
        )
        .expect("machine identity")
        .process_machine_id
    }
}

#[cfg(target_os = "linux")]
struct KillChildOnDrop(Child);

#[cfg(target_os = "linux")]
impl Drop for KillChildOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[cfg(target_os = "linux")]
struct KillPidOnDrop(u32);

#[cfg(target_os = "linux")]
impl Drop for KillPidOnDrop {
    fn drop(&mut self) {
        let _ = Command::new("kill")
            .args(["-KILL", &self.0.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// A fixture session leading its own process group. Dropping it kills the
/// group and reaps the leader, so the stand-in and the runtime it launched do
/// not outlive the test whichever step fails, including before the runtime
/// reports ready.
#[cfg(target_os = "linux")]
struct SessionGroup {
    child: Child,
}

#[cfg(target_os = "linux")]
impl SessionGroup {
    fn spawn(command: &mut Command) -> Self {
        use std::os::unix::process::CommandExt as _;

        // The stand-in was just written; absorb the bounded parallel-fork
        // `ETXTBSY` transient described in `orbit_common::test_process`.
        // Every other spawn error still fails at once.
        let child =
            orbit_common::test_process::retry_executable_busy(|| command.process_group(0).spawn())
                .expect("ssh stand-in");
        Self { child }
    }

    /// SIGKILL the leader alone, as the broker kills a session by pid. The
    /// runtime it launched is left to the parent-death wrapper, or, for the
    /// negative control, to the drop.
    fn kill_stand_in_only(&mut self) {
        self.child.kill().expect("kill the stand-in");
        let _ = self.child.wait();
    }
}

#[cfg(target_os = "linux")]
impl Drop for SessionGroup {
    fn drop(&mut self) {
        // The leader's pid is the group id. A group outlives its reaped
        // leader while any member remains, so the id stays this fixture's
        // for as long as there is anything to kill.
        // Safety: `killpg` takes plain integers and touches no memory.
        unsafe { libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL) };
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Exclusive flock shared with the owner runtime the ssh stand-in execs.
///
/// Acquiring it means that process has exited, including when SIGKILL was
/// pending on an uninterruptible write. The guard must be dropped before the
/// next ssh session: that session blocks on the same file.
struct OwnerRuntimeLock {
    file: fs::File,
}

impl OwnerRuntimeLock {
    fn acquire(base: &Path) -> Self {
        let path = base.join("owner-runtime.lock");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            // Flock token shared with the stand-in wrapper. Keep the inode;
            // truncating is not part of taking the lock.
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .unwrap_or_else(|error| panic!("open {}: {error}", path.display()));
        let started = Instant::now();
        loop {
            // SAFETY: `file` is a live descriptor owned here. `LOCK_NB` returns
            // instead of blocking, so the hang guard below can fire.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
                return Self { file };
            }
            let error = std::io::Error::last_os_error();
            assert!(
                error.raw_os_error() == Some(libc::EWOULDBLOCK)
                    || error.raw_os_error() == Some(libc::EAGAIN),
                "lock {}: {error}",
                path.display()
            );
            assert!(
                started.elapsed() < orbit_common::test_env::FIXTURE_STEP_DEADLINE,
                "owner runtime still holds {} after its session ended",
                path.display()
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for OwnerRuntimeLock {
    fn drop(&mut self) {
        // SAFETY: `file` is the descriptor acquired above and still owned here.
        // Closing it would release the flock too; unlocking first makes the
        // reason visible next to the wait in `acquire`.
        unsafe { libc::flock(self.file.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// The leaf's owner route, built for each brokered call as the claimed
/// worker's production route is. Dropping the route when the call returns
/// closes its SSH session, so the owner runtime exits before the fixture
/// opens the owner store.
struct PerCallOwnerRoute<F>(F);

impl<F> orbit_tools::OwnerCoordinator for PerCallOwnerRoute<F>
where
    F: Fn() -> FederatedMcpHost + Send + Sync,
{
    fn call(
        &self,
        name: &str,
        input: Value,
        session: ToolSessionContext,
    ) -> Result<Value, orbit_common::OrbitError> {
        orbit_tools::OwnerCoordinator::call(&(self.0)(), name, input, session)
    }
}

/// The reviewer provider, confined as a managed launch confines it.
struct Confined {
    child: ProviderChild,
}

impl Confined {
    fn spawn(
        runner: &Run,
        follower: &Node,
        profile: &ResolvedFsProfile,
        provider: &Path,
        args: &[&str],
        brokers: &[&dyn PluginBrokerHandle],
        extra_env: &[(&str, String)],
    ) -> Self {
        let mut argv = vec![
            provider.display().to_string(),
            env!("CARGO_BIN_EXE_orbit").to_string(),
        ];
        argv.extend(args.iter().map(ToString::to_string));
        let mut env =
            orbit_core::test_support::EngineHost::new(runner).agent_subprocess_environment(&[]);
        env.push((
            "ORBIT_PLUGIN_BROKER".to_string(),
            brokers[0].socket_path().display().to_string(),
        ));
        env.push(("ORBIT_WORKER_CONTEXT_REQUIRED".to_string(), "1".to_string()));
        let start_signal = provider_start_signal(&follower.work);
        env.push((
            "ORBIT_FIXTURE_PROVIDER_START".to_string(),
            start_signal.display().to_string(),
        ));
        env.extend(
            extra_env
                .iter()
                .map(|(key, value)| ((*key).to_string(), value.clone())),
        );
        let prepared = prepare_plugin_mask(&follower.global()).expect("plugin mask");
        let confined = Self::launch(profile, &argv, &env, &follower.work, prepared);
        let pid = confined.child.id();
        // What the step runner records for the provider it just spawned.
        // The provider waits on `start_signal` before it opens the follower
        // store, so these writes finish first.
        RunLifecycle::register_worker_process(
            &orbit_core::test_support::EngineHost::new(runner),
            pid,
        )
        .expect("record the worker");
        RunLifecycle::register_worker_pid_namespace(
            &orbit_core::test_support::EngineHost::new(runner),
            pid,
        )
        .expect("record the namespace");
        for broker in brokers {
            broker.bind_sandbox(pid).expect("authenticate the sandbox");
        }
        fs::write(&start_signal, "").expect("release the confined provider");
        confined
    }

    #[cfg(target_os = "linux")]
    fn launch(
        profile: &ResolvedFsProfile,
        argv: &[String],
        env: &[(String, String)],
        cwd: &Path,
        prepared: orbit_core::runtime::plugin::sandbox_mask::PreparedPluginMask,
    ) -> Self {
        let mask = orbit_exec::LinuxBwrapMask {
            sentinel: prepared.sentinel,
            targets: prepared.trees,
            files: Vec::new(),
        };
        let plan = orbit_exec::compile_linux_bwrap_argv_with_authority(
            &orbit_common::Env::capture(),
            profile,
            &orbit_exec::LinuxBwrapCommand {
                program: "/usr/bin/python3",
                args: argv,
                cwd: Some(cwd),
                managed_worktree: false,
            },
            Vec::new(),
            Some(&mask),
        )
        .expect("compile the agent sandbox");
        let child = orbit_exec::spawn_under_linux_bwrap(orbit_exec::LinuxBwrapSpawnRequest {
            plan: &plan,
            env,
            cwd: Some(cwd),
            stdin: Stdio::null(),
            stdout: Stdio::piped(),
            stderr: Stdio::piped(),
        })
        .expect("spawn real sandbox");
        Self {
            child: ProviderChild::new(child),
        }
    }

    #[cfg(target_os = "macos")]
    fn launch(
        profile: &ResolvedFsProfile,
        argv: &[String],
        env: &[(String, String)],
        cwd: &Path,
        prepared: orbit_core::runtime::plugin::sandbox_mask::PreparedPluginMask,
    ) -> Self {
        let mut profile_text = orbit_exec::compile_macos_sandbox_profile(
            &orbit_common::Env::capture(),
            profile,
            "codex",
        )
        .expect("compile profile");
        orbit_exec::append_macos_subpath_mask(&mut profile_text, &prepared.trees);
        let child = orbit_exec::spawn_under_macos_sandbox(orbit_exec::MacosSandboxSpawnRequest {
            profile_text: &profile_text,
            program: "/usr/bin/python3",
            args: argv,
            env,
            cwd: Some(cwd),
            stdin: Stdio::null(),
            stdout: Stdio::piped(),
            stderr: Stdio::piped(),
            inherited_fds: &[],
        })
        .expect("spawn real sandbox");
        Self {
            child: ProviderChild::new(child),
        }
    }

    /// Wait for the provider and return its report.
    fn finish(self) -> Value {
        let output = self.child.supervise();
        assert!(
            output.success,
            "sandbox provider: {}\n{}",
            output.stdout, output.stderr
        );
        serde_json::from_str(&output.stdout)
            .unwrap_or_else(|error| panic!("provider report: {error}\n{}", output.stdout))
    }
}

#[test]
fn claimed_review_artifacts_cross_the_broker_from_a_confined_reviewer() {
    if !orbit_exec::macos_sandbox_test_guard(
        &orbit_common::Env::capture(),
        "claimed_review_artifacts_cross_the_broker_from_a_confined_reviewer",
    ) {
        return;
    }
    #[cfg(target_os = "linux")]
    if let Some(reason) = sandbox_unavailable() {
        orbit_exec::report_bwrap_deferral(
            "claimed_review_artifacts_cross_the_broker_from_a_confined_reviewer",
            &reason,
        );
        return;
    }
    // Short and outside the per-user temp directory, which the sandbox may
    // replace with its own; canonical, because a macOS profile names real
    // paths and `/var` is a link there.
    let root = tempfile::Builder::new()
        .prefix("ocr")
        .tempdir_in("/var/tmp")
        .expect("sandbox-visible fixture root");
    orbit_common::test_env::harden_dir_chain(root.path(), "follower/home/.orbit/state");
    let base = root.path().canonicalize().expect("resolve fixture root");
    let follower_home = base.join("follower/home");
    let path = std::env::join_paths(
        [base.join("bin"), follower_home.join("stub-bin")]
            .into_iter()
            .chain(std::env::split_paths(
                &std::env::var_os("PATH").unwrap_or_default(),
            )),
    )
    .expect("PATH");
    let mut child = Command::new(std::env::current_exe().expect("test binary"));
    orbit_common::test_env::clear_inherited_authority(|name| {
        child.env_remove(name);
    });
    child
        .env(CHILD, &base)
        .env("HOME", &follower_home)
        .env("USERPROFILE", &follower_home)
        .env("PATH", path)
        .current_dir(&base)
        .args([
            "--ignored",
            "--exact",
            "claimed_review_bridge_sandbox::sandbox_fixture",
            "--nocapture",
        ]);
    let output = orbit_common::test_env::run_child_test(
        &mut child,
        "claimed_review_bridge_sandbox::sandbox_fixture",
        &base,
    );
    orbit_common::test_env::assert_child_test_passed(
        "claimed_review_bridge_sandbox::sandbox_fixture",
        output.status,
        &output.stdout,
        &output.stderr,
    );
}

#[cfg(target_os = "linux")]
fn sandbox_unavailable() -> Option<String> {
    let probe = orbit_exec::probe_bwrap();
    (!probe.available).then_some(probe.detail)
}

/// An `ssh` stand-in for the follower: it needs the caller's
/// `~/.ssh/known_hosts`, as the real client does to verify the owner, then
/// runs the runtime-composed remote argv against the owner's home. The owner
/// runtime dies with this process, so a session drop cannot leave it
/// checkpointing the owner store. A marker file drops the answer to the next
/// artifact put after the owner commits it.
fn plant_ssh(base: &Path, owner: &Node) -> PathBuf {
    write_ssh_stand_in(
        base,
        &owner.home,
        &owner.work,
        Path::new(env!("CARGO_BIN_EXE_orbit")),
        true,
    )
}

fn write_ssh_stand_in(
    base: &Path,
    home: &Path,
    work: &Path,
    binary: &Path,
    release_on_parent_death: bool,
) -> PathBuf {
    let bin = base.join("bin");
    fs::create_dir_all(&bin).expect("bin");
    let wrapper = bin.join("die-with-parent.py");
    fs::write(&wrapper, DIE_WITH_PARENT_WRAPPER).expect("parent-death wrapper");
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).expect("executable");
    let lose = base.join("lose-next-put-answer");
    let runtime_lock = base.join("owner-runtime.lock");
    let launch = format!(
        "[sys.executable, {}, {}] + argv",
        json!(wrapper),
        json!(binary)
    );
    let die_with_parent = if release_on_parent_death { "1" } else { "0" };
    let script = format!(
        r#"#!/usr/bin/env python3
import json, os, shlex, subprocess, sys, threading
known = os.path.join(os.environ.get('HOME', ''), '.ssh', 'known_hosts')
try:
    with open(known) as trust:
        trust.read()
except OSError as error:
    sys.stderr.write('hostkeys_find_by_key_hostfile: %s: %s\r\nHost key verification failed.\r\n' % (known, error.strerror))
    sys.exit(255)
argv = shlex.split(sys.argv[-1])
assert argv.pop(0) == 'orbit'
env = os.environ.copy()
env['HOME'] = {home}
env['USERPROFILE'] = {home}
env['ORBIT_FIXTURE_RUNTIME_LOCK'] = {lock}
env.setdefault('ORBIT_FIXTURE_DIE_WITH_PARENT', {die})
child = subprocess.Popen({launch}, cwd={work}, env=env,
    stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
puts = set()
def forward():
    for line in sys.stdin.buffer:
        message = json.loads(line)
        params = message.get('params', {{}})
        name = str(params.get('name', ''))
        # A family call names its operation in the `action` argument [ORB-23280].
        action = str((params.get('arguments') or {{}}).get('action', ''))
        if message.get('method') == 'tools/call' and 'artifact' in name and ('put' in name or action == 'put'):
            puts.add(message.get('id'))
        child.stdin.write(line)
        child.stdin.flush()
    child.stdin.close()
threading.Thread(target=forward, daemon=True).start()
def exit_now():
    # forward() is blocked reading stdin under its buffer lock, so interpreter
    # finalization would abort on it [ORB-15926]. Exit without finalizing.
    sys.stdout.flush()
    os._exit(0)
for line in child.stdout:
    message = json.loads(line)
    if message.get('id') in puts and os.path.exists({lose}):
        os.rename({lose}, {lose} + '.consumed')
        child.terminate()
        child.wait()
        exit_now()
    sys.stdout.buffer.write(line)
    sys.stdout.buffer.flush()
child.wait()
exit_now()
"#,
        home = json!(home),
        work = json!(work),
        launch = launch,
        lock = json!(runtime_lock),
        die = json!(die_with_parent),
        lose = json!(lose),
    );
    fs::write(bin.join("ssh"), script).expect("ssh stub");
    fs::set_permissions(bin.join("ssh"), fs::Permissions::from_mode(0o755)).expect("executable");
    lose
}

/// The broker kills the ssh stand-in's pid. Without the parent-death wrapper
/// the owner runtime keeps its exclusive lock, and a fresh Orbit runtime's
/// store write probe exhausts the busy timeout. With the wrapper, the lock is
/// released and the next Orbit store open succeeds within the busy budget.
#[cfg(target_os = "linux")]
#[test]
fn ssh_stand_in_releases_the_owner_store_when_the_session_is_killed() {
    let before = session_kill_leaves_store_locked(false);
    let after = session_kill_leaves_store_locked(true);
    assert!(
        before,
        "without the parent-death wrapper, killing the stand-in leaves the owner runtime holding \
         the write lock"
    );
    assert!(
        !after,
        "with the parent-death wrapper, killing the stand-in releases the owner write lock"
    );
}

#[cfg(target_os = "linux")]
fn session_kill_leaves_store_locked(release_on_parent_death: bool) -> bool {
    let root = tempfile::tempdir().expect("session root");
    let base = root.path();
    let caller_home = base.join("caller");
    fs::create_dir_all(caller_home.join(".ssh")).expect("ssh dir");
    fs::write(caller_home.join(".ssh/known_hosts"), "trusted\n").expect("known_hosts");
    let owner = Node::init(base, "owner", "TSO");
    let holder = base.join("runtime.py");
    fs::write(&holder, LOCK_HOLDING_RUNTIME).expect("holder");
    fs::set_permissions(&holder, fs::Permissions::from_mode(0o755)).expect("executable");
    write_ssh_stand_in(
        base,
        &owner.home,
        &owner.work,
        &holder,
        release_on_parent_death,
    );
    let db = PathBuf::from(
        owner.runtime().base().persistence_config_json()["audit"]["path"]
            .as_str()
            .expect("owner store path"),
    );
    let ready = base.join("ready");
    // The guard owns the stand-in's whole process group, so every exit below,
    // a panic included, kills and reaps the stand-in and the lock holder.
    let mut session = SessionGroup::spawn(
        Command::new(base.join("bin/ssh"))
            .args(["-T", "--", "isolated-owner", "orbit hold"])
            .env("HOME", &caller_home)
            .env("ORBIT_FIXTURE_DB", &db)
            .env("ORBIT_FIXTURE_READY", &ready)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped()),
    );
    // Keep the stand-in's stdin open until after SIGKILL, as a broker session
    // is killed while its pipe is still held.
    let _stdin = session.child.stdin.take();
    let pid = wait_for_holder(&ready, &mut session.child);
    session.kill_stand_in_only();
    let locked = if release_on_parent_death {
        // The runtime is gone only once it has left the write that was in
        // flight. Waiting for that exit is the event; the hang guard bounds it
        // and reports the store still locked when it expires.
        !wait_until_owner_store_released(&db, pid)
    } else {
        owner_store_locked_now(&db) && holder_still_running(pid)
    };
    let open_started = Instant::now();
    let next_open =
        orbit_core::composition::from_roots(&owner.global(), &owner.work.join(".orbit"))
            .and_then(|runtime| runtime.stored().sqlite_store()?.check_writable());
    let open_elapsed = open_started.elapsed();
    if release_on_parent_death {
        if let Err(error) = next_open {
            panic!("the Orbit owner open after the killed session must succeed: {error}");
        }
        assert!(
            open_elapsed < STORE_BUSY_BUDGET,
            "the Orbit owner open must finish within the store busy budget; took {open_elapsed:?}"
        );
    } else {
        match next_open {
            Err(error) => {
                assert!(
                    error.to_string().contains("locked"),
                    "the failed Orbit store write probe must report its held SQLite lock: {error}"
                );
                assert!(
                    open_elapsed >= STORE_BUSY_BUDGET.saturating_sub(Duration::from_millis(250)),
                    "the next Orbit store open must wait out the busy budget; waited {open_elapsed:?}"
                );
            }
            Ok(()) => panic!("the deliberately held owner lock must exhaust its busy timeout"),
        }
    }
    locked
}

/// Fault path for the session guard, run without any concurrent load: a
/// panic that unwinds past the guard, as a readiness failure does, must leave
/// neither the stand-in nor a process it launched behind.
#[cfg(target_os = "linux")]
#[test]
fn a_failed_session_fixture_leaves_no_stand_in_or_holder_behind() {
    let holder = std::cell::Cell::new(0u32);
    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut session = SessionGroup::spawn(
            Command::new("sh")
                .args(["-c", "sleep 600 & echo $!; wait"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null()),
        );
        let mut line = String::new();
        std::io::BufRead::read_line(
            &mut std::io::BufReader::new(session.child.stdout.take().expect("stdout")),
            &mut line,
        )
        .expect("holder pid line");
        holder.set(line.trim().parse().expect("holder pid"));
        panic!("injected readiness failure");
    }));
    assert!(unwound.is_err(), "the fault must unwind past the guard");
    let pid = holder.get();
    assert_ne!(pid, 0, "the holder reported its pid before the fault");
    let started = Instant::now();
    // A killed holder may linger as a zombie until its new parent reaps it.
    let gone = || {
        fs::read_to_string(format!("/proc/{pid}/stat"))
            .map(|stat| {
                stat.rsplit_once(')')
                    .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
            })
            .unwrap_or(true)
    };
    while !gone() {
        assert!(
            started.elapsed() < orbit_common::test_env::FIXTURE_STEP_DEADLINE,
            "the holder {pid} outlived the failed fixture"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(target_os = "linux")]
fn wait_for_holder(ready: &Path, session: &mut Child) -> u32 {
    let started = Instant::now();
    loop {
        if let Ok(text) = fs::read_to_string(ready)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            return pid;
        }
        if let Some(status) = session.try_wait().expect("session status") {
            let mut stderr = String::new();
            if let Some(mut pipe) = session.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr);
            }
            panic!("stand-in exited {status} before the runtime locked the store: {stderr}");
        }
        assert!(
            started.elapsed() < orbit_common::test_env::FIXTURE_STEP_DEADLINE,
            "owner runtime did not take the write lock"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(target_os = "linux")]
fn probe_owner_store(db: &Path, timeout_secs: &str) -> i32 {
    let status = Command::new("/usr/bin/python3")
        .args([
            "-c",
            "import sqlite3, sys\nconnection = sqlite3.connect(sys.argv[1], timeout=float(sys.argv[2]))\ntry:\n    connection.execute('BEGIN IMMEDIATE')\n    connection.execute('ROLLBACK')\nexcept sqlite3.OperationalError as error:\n    raise SystemExit(2 if 'locked' in str(error) else 1)\n",
            db.to_str().expect("utf-8 db path"),
            timeout_secs,
        ])
        .status()
        .expect("probe the owner store");
    status.code().unwrap_or(1)
}

#[cfg(target_os = "linux")]
fn owner_store_locked_now(db: &Path) -> bool {
    match probe_owner_store(db, "0") {
        2 => true,
        0 => false,
        other => panic!("store probe exited {other}"),
    }
}

/// Whether the killed stand-in's runtime has left the store. A holder that is
/// still exiting is polled until the fixture hang guard, then reported as
/// still holding the store.
#[cfg(target_os = "linux")]
fn wait_until_owner_store_released(db: &Path, holder: u32) -> bool {
    let started = Instant::now();
    loop {
        if !holder_still_running(holder) && !owner_store_locked_now(db) {
            return true;
        }
        if started.elapsed() >= orbit_common::test_env::FIXTURE_STEP_DEADLINE {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// After the stand-in is killed, its runtime still holds the owner write lock.
/// A next owner open must not start through the busy budget; after releasing
/// the holder, that open must acquire the store successfully.
#[cfg(target_os = "linux")]
#[test]
fn next_owner_open_waits_out_a_lock_held_past_the_busy_budget() {
    let root = tempfile::tempdir().expect("lock-hold root");
    let base = root.path();
    let caller_home = base.join("caller");
    fs::create_dir_all(caller_home.join(".ssh")).expect("ssh dir");
    fs::write(caller_home.join(".ssh/known_hosts"), "trusted\n").expect("known_hosts");
    let owner_home = base.join("owner");
    let work = base.join("work");
    fs::create_dir_all(&owner_home).expect("owner home");
    fs::create_dir_all(&work).expect("work");
    let binary = base.join("lock_runtime.py");
    fs::write(&binary, LOCK_BUDGET_RUNTIME).expect("runtime");
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).expect("executable");
    write_ssh_stand_in(base, &owner_home, &work, &binary, false);
    let db = base.join("owner.db");
    let ready = base.join("ready");
    let release = base.join("release");
    let released = base.join("released");
    let entered = base.join("entered");
    let acquired = base.join("acquired");
    let mut holder_command = Command::new(base.join("bin/ssh"));
    holder_command
        .args(["-T", "--", "isolated-owner", "orbit hold"])
        .env("HOME", &caller_home)
        .env("ORBIT_FIXTURE_DB", &db)
        .env("ORBIT_FIXTURE_READY", &ready)
        .env("ORBIT_FIXTURE_RELEASE", &release)
        .env("ORBIT_FIXTURE_RELEASED", &released)
        .env("ORBIT_FIXTURE_ENTERED", &entered)
        .env("ORBIT_FIXTURE_LOCK_MODE", "hold")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    // The stand-in was just written; absorb the bounded parallel-fork
    // `ETXTBSY` transient described in `orbit_common::test_process`.
    let mut holder_session =
        orbit_common::test_process::retry_executable_busy(|| holder_command.spawn())
            .expect("holding stand-in");
    let holder = wait_for_holder(&ready, &mut holder_session);
    let _holder_guard = KillPidOnDrop(holder);
    holder_session.kill().expect("kill the holding stand-in");
    let _ = holder_session.wait();
    assert!(
        holder_still_running(holder),
        "without parent-death, the runtime keeps the write lock after the stand-in dies"
    );
    let mut next_command = Command::new(base.join("bin/ssh"));
    next_command
        .args(["-T", "--", "isolated-owner", "orbit acquire"])
        .env("HOME", &caller_home)
        .env("ORBIT_FIXTURE_DB", &db)
        .env("ORBIT_FIXTURE_ENTERED", &entered)
        .env("ORBIT_FIXTURE_ACQUIRED", &acquired)
        .env("ORBIT_FIXTURE_LOCK_MODE", "acquire")
        .env(
            "ORBIT_FIXTURE_BUSY_TIMEOUT",
            STORE_BUSY_BUDGET.as_secs_f64().to_string(),
        )
        .env("ORBIT_FIXTURE_DIE_WITH_PARENT", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let next = orbit_common::test_process::retry_executable_busy(|| next_command.spawn())
        .expect("next stand-in");
    let mut next = KillChildOnDrop(next);
    let started = Instant::now();
    while started.elapsed() < STORE_BUSY_BUDGET + Duration::from_millis(100) {
        assert!(
            !entered.exists(),
            "the next runtime started while the killed session's runtime still held the store"
        );
        if let Some(status) = next.0.try_wait().expect("next session") {
            panic!("next session ended before the lock was released: {status}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        !entered.exists(),
        "the next runtime started during the store busy budget"
    );
    fs::write(&release, "").expect("release the holder");
    let deadline = Instant::now() + orbit_common::test_env::FIXTURE_STEP_DEADLINE;
    let status = loop {
        if let Some(status) = next.0.try_wait().expect("next session") {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "next owner open did not finish after the holder released the store"
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(
        status.success(),
        "the open after the holder exits must succeed, not spend the busy budget: {status}"
    );
    assert!(released.exists(), "the holder committed before it exited");
    assert!(
        acquired.exists(),
        "the next runtime took the write lock after the holder exited"
    );
}

#[cfg(target_os = "linux")]
fn holder_still_running(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/cmdline"))
        .map(|command| command.contains("runtime.py"))
        .unwrap_or(false)
}

/// The broker's view of the reviewer run, as the step runner builds it.
fn broker_run(
    run_id: &str,
    activity: &str,
    task: &str,
    workspace: &str,
    caller: &BrokeredCaller,
) -> PluginBrokerRun {
    PluginBrokerRun {
        envelope: orbit_core::test_support::fixture_engine::test_support::managed_run_envelope(
            LEAF,
            Some(task),
        ),
        run_id: run_id.to_string(),
        job_run_id: Some(LEAF.to_string()),
        task_id: Some(task.to_string()),
        activity_name: activity.to_string(),
        agent_name: Some("codex".to_string()),
        model_name: None,
        workspace: Some(workspace.to_string()),
        allowed_tools: Vec::new(),
        tool_deny_policy: Some(ActivityToolDenyPolicy {
            activity: activity.to_string(),
            disallow_list: vec![
                "orbit.command.exec".to_string(),
                "orbit.task.update".to_string(),
            ],
        }),
        caller: caller.clone(),
    }
}

#[test]
#[ignore = "isolated child of the real-sandbox claimed-review bridge test"]
fn sandbox_fixture() {
    let Some(base) = std::env::var_os(CHILD) else {
        return;
    };
    let base = PathBuf::from(base);
    let owner = Node::init(&base, "owner", "TSO");
    // Claim transport is exercised independently of owner-side landing review.
    owner.orbit(&["config", "set", "review.timing", "off"]);
    let follower = Node::init(&base, "follower", "TSF");
    assert_eq!(
        Some(follower.home.as_os_str()),
        std::env::var_os("HOME").as_deref(),
        "the follower is this process's machine"
    );
    let lose = plant_ssh(&base, &owner);
    // The follower's SSH trust, readable here and masked in the sandbox.
    fs::create_dir_all(follower.home.join(".ssh")).expect("ssh dir");
    fs::write(follower.home.join(".ssh/known_hosts"), HOST_KEY_SECRET).expect("known_hosts");
    let identity = follower.home.join(".ssh/id_ed25519");
    fs::write(&identity, PRIVATE_KEY_SECRET).expect("identity");
    fs::set_permissions(&identity, fs::Permissions::from_mode(0o600)).expect("protect identity");

    // A pullable owner task.
    fs::write(owner.work.join("work.rs"), "fn work() {}\n").expect("context file");
    let task = owner.tool(
        "orbit.task.add",
        json!({"title": "Claimed review fixture", "description": "Disposable claim",
               "complexity": "low", "model": "codex", "context_files": ["file:work.rs"]}),
    )["id"]
        .as_str()
        .expect("task id")
        .to_string();
    owner.tool(
        "orbit.task.update",
        json!({"id": task, "plan": "Implement work.rs and validate"}),
    );
    owner.tool(
        "orbit.task.update",
        json!({"id": task, "status": "backlog"}),
    );
    let owner_machine = owner.machine_id();
    let owner_workspace = owner
        .runtime()
        .base()
        .workspace_id()
        .expect("owner workspace");
    let selector = format!("{owner_machine}/{owner_workspace}");
    let follower_machine = follower.machine_id();

    // The claim, over the same SSH route a follower drain uses.
    let route = {
        let owner_machine = owner_machine.clone();
        let follower_machine = follower_machine.clone();
        move || {
            FederatedMcpHost::new(
                vec![Destination::ssh("isolated-owner", &owner_machine)],
                Arc::new(SshDestinationProbe::new(
                    &orbit_common::Env::capture(),
                    follower_machine.clone(),
                    Duration::from_secs(60),
                    Duration::from_secs(60),
                    None,
                    orbit_mcp::McpSessionAuthority::Agent,
                )),
            )
        }
    };
    let drain = |name: &str, mut input: Value| {
        input["workspace"] = json!(selector);
        route()
            .call_internal_drain(name, input, ToolSessionContext::default())
            .unwrap_or_else(|error| panic!("{name}: {error}"))
    };
    let probe = drain("orbit.drain.probe", json!({}));
    let admitted = drain(
        "orbit.task.pull",
        json!({"request_id": "claimed-review-admission",
               "caller_version": probe["binary_version"],
               "caller_schema": probe["protocol_schema"], "caller_before_pr": false,
               "run_context": {"run_id": "follower-drain", "job_name": "workspace_pull_pipeline"},
               "ship": probe["ship"]}),
    );
    let claim = admitted["receipt"]["claim"].clone();
    assert_eq!(claim["task_id"], task.as_str(), "{admitted}");
    let bound = drain(
        "orbit.drain.claim.bind",
        json!({"claim_id": claim["claim_id"], "run_id": LEAF, "ship": probe["ship"]}),
    );
    assert_eq!(bound["phase"], "running", "{bound}");
    let binding: WorkerInvocation = serde_json::from_value(json!({
        "owner_machine_id": owner_machine,
        "owner_workspace_id": owner_workspace,
        "owner_destination": selector,
        "task_id": task,
        "claim_id": claim["claim_id"],
        "execution": claim["executed_on"],
        "bound_run_id": LEAF,
    }))
    .expect("worker binding");

    // The leaf's step runner: the follower runtime bound to the claim, with
    // the owner route its composition installs. Production builds that route
    // for each call (`FederatedWorkerRoute`), so no routed session stays
    // parked between calls; one long-lived route here would keep the owner
    // runtime alive for the pool's idle window after every brokered call.
    let runner = orbit_core::runtime::with_worker_invocation(
        orbit_core::runtime::with_automation_machine_identity(
            follower.runtime(),
            Some(follower_machine.clone()),
        ),
        binding,
        Arc::new(PerCallOwnerRoute(route.clone())),
    )
    .expect("bind the leaf");
    let workspace = runner.base().workspace_id().expect("follower workspace");

    // The admitted attempt, its reviewer running in the leaf.
    let store = runner.stored().sqlite_store().expect("review store");
    let candidate = SourceRevision {
        commit: "a".repeat(40),
        tree: "b".repeat(40),
    };
    let (reservation, _) = store
        .write(|tx| {
            orbit_core::test_support::review_ledger::reserve(
                tx,
                &workspace,
                &ReviewReserveRequest {
                    lineage_key: LINEAGE,
                    task_ids: std::slice::from_ref(&task),
                    run_id: LEAF,
                    task_meaning_digest: "digest",
                    candidate: &candidate,
                    budget: ReviewBudget::default(),
                    now: Utc::now(),
                },
            )
        })
        .expect("reserve");
    let ReviewReservation::Reserved { attempt } = reservation else {
        panic!("a fresh lineage reserves an attempt: {reservation:?}");
    };
    let attempt_id = attempt.attempt_id.clone();
    store
        .write(|tx| {
            orbit_core::test_support::review_ledger::record_invocation(
                tx,
                &workspace,
                &ReviewInvocationRecord {
                    lineage_key: LINEAGE,
                    attempt_id: &attempt_id,
                    run_id: LEAF,
                    event: ReviewerInvocationEvent::Started,
                    now: Utc::now(),
                },
            )
        })
        .expect("reviewer started");

    // The manifest the gate pins on the owner, through the claim, first for
    // another attempt: the reviewer must refuse it as stale. The gate's
    // records cross on the host channel, as in production: the owner refuses
    // the reserved review names from the agent route.
    let scratch = follower.work.join(".orbit/tmp");
    fs::create_dir_all(&scratch).expect("scratch");
    let attach = |path: &str, bytes: &[u8]| {
        route_worker_host_tool(
            &runner,
            "orbit.task.artifact",
            json!({"action": "put", "id": task, "artifacts": [{
                "path": path, "content": bytes, "media_type": "application/json",
            }]}),
        )
        .unwrap_or_else(|error| panic!("attach {path} on the owner: {error}"));
    };
    let pin_manifest = |attempt: &str| -> Vec<u8> {
        let bytes = serde_json::to_vec_pretty(&manifest(&task, attempt, &candidate)).unwrap();
        attach(REVIEW_MANIFEST_ARTIFACT, &bytes);
        bytes
    };
    pin_manifest("attempt-from-an-earlier-run");

    // An earlier review's evidence hold on the owner, the hosted-CI result it
    // names with that result's log, and an artifact no hold names.
    let hold = json!({
        "schema_version": 1, "attempt_id": "attempt-held", "lineage_key": LINEAGE,
        "run_id": LEAF, "candidate": candidate, "task_meaning_digest": "digest",
        "requirements": [{"kind": "hosted_ci", "name": "CI", "command": "make ci",
                          "artifact": "review-evidence-ci.json"}],
    })
    .to_string();
    let result = json!({
        "schema_version": 1, "attempt_id": "attempt-held", "candidate": candidate,
        "kind": "hosted_ci", "name": "CI", "command": "make ci",
        "outcome": "passed", "log_artifact": "review-evidence-ci.log",
    })
    .to_string();
    attach(REVIEW_EVIDENCE_HOLD_ARTIFACT, hold.as_bytes());
    attach("review-evidence-ci.json", result.as_bytes());
    attach("review-evidence-ci.log", b"ci passed\n");
    attach("review-evidence-unnamed.log", b"not named by the hold\n");

    // The reviewer's sources: its report, the one it first attaches over
    // MCP, one for another attempt, an oversize file and a link out of the
    // workspace.
    let report = serde_json::to_vec(&json!({
        "schema_version": REVIEW_CONTRACT_VERSION, "attempt_id": attempt_id,
        "verdict": "incomplete", "summary": "Bridge fixture review.",
        "findings": [], "validation": [], "escalation": "fixture only"
    }))
    .unwrap();
    let report_source = scratch.join("report.json");
    fs::write(&report_source, &report).expect("report");
    let mut mcp_report = serde_json::from_slice::<Value>(&report).unwrap();
    mcp_report["summary"] = json!("Bridge fixture review, attached over MCP.");
    let mcp_report = serde_json::to_vec(&mcp_report).unwrap();
    fs::write(scratch.join("mcp-report.json"), &mcp_report).expect("MCP report");
    // A subdirectory an agent may call from.
    let nested = follower.work.join("src/nested");
    fs::create_dir_all(&nested).expect("nested cwd");
    let mut stale = serde_json::from_slice::<Value>(&report).unwrap();
    stale["attempt_id"] = json!("attempt-from-an-earlier-run");
    fs::write(scratch.join("stale.json"), stale.to_string()).expect("stale report");
    fs::write(scratch.join("oversize.json"), vec![b' '; 1024 * 1024 + 1]).expect("oversize");
    // A link out of the workspace, to bytes a valid report would carry.
    let outside = base.join("outside-report.json");
    fs::write(&outside, &report).expect("outside source");
    std::os::unix::fs::symlink(&outside, scratch.join("link.json")).expect("symlink");

    let profile = ResolvedFsProfile {
        name: "claimed_review_probe".to_string(),
        read: vec!["/**".to_string()],
        modify: vec![format!("{}/**", base.display())],
        skip_rustdoc_env_pages: false,
    };
    let caller = BrokeredCaller {
        worktree: follower.work.clone(),
        fs_profile: profile.clone(),
        proc_allowed_programs: Vec::new(),
        proc_disallowed_programs: None,
    };
    let provider = base.join("provider.py");
    fs::write(&provider, PROVIDER).expect("provider");

    // Phase 1: the running reviewer reads, writes, retries and is refused.
    let broker = orbit_core::test_support::EngineHost::new(&runner)
        .start_plugin_broker(&broker_run(LEAF, REVIEWER, &task, &workspace, &caller))
        .expect("start broker")
        .expect("Unix broker");
    // The first read finds the stale manifest; the provider waits for the
    // pinned one before going on.
    let pinned_signal = base.join("manifest-pinned");
    let stale_seen = base.join("stale-manifest-seen");
    let mcp_put_done = base.join("mcp-put-done");
    let mcp_put_checked = base.join("mcp-put-checked");
    let first = Confined::spawn(
        &runner,
        &follower,
        &profile,
        &provider,
        &[
            "running",
            &task,
            scratch.to_str().unwrap(),
            lose.to_str().unwrap(),
            stale_seen.to_str().unwrap(),
            pinned_signal.to_str().unwrap(),
            &selector,
            nested.to_str().unwrap(),
            mcp_put_done.to_str().unwrap(),
            mcp_put_checked.to_str().unwrap(),
        ],
        &[broker.as_ref()],
        &[],
    );
    wait_for(&stale_seen, Duration::from_secs(180));
    let manifest_bytes = pin_manifest(&attempt_id);
    fs::write(&pinned_signal, "").expect("signal the pinned manifest");
    // The MCP put alone attached the owner's report, before any CLI put.
    wait_for(&mcp_put_done, Duration::from_secs(300));
    // The provider is paused on `mcp_put_checked`. Take the runtime flock
    // before this open so a session killed at the end of the MCP put cannot
    // still hold the store, then drop it before the provider continues.
    let (owner_runtime, attached_over_mcp) = {
        let _gate = OwnerRuntimeLock::acquire(&base);
        let owner_runtime = owner.runtime();
        let attached_over_mcp =
            task::get_task_artifact(owner_runtime.stored(), &task, REVIEW_REPORT_ARTIFACT)
                .expect("owner artifact")
                .map(|artifact| artifact.content);
        (owner_runtime, attached_over_mcp)
    };
    fs::write(&mcp_put_checked, "").expect("signal the checked MCP put");
    let running = first.finish();
    assert_eq!(
        attached_over_mcp.as_deref(),
        Some(mcp_report.as_slice()),
        "the MCP put attached its exact bytes on the owner: {running}"
    );
    assert!(
        running["mcp_put"].get("error").is_none() && running["mcp_put"]["id"] == task.as_str(),
        "the MCP put answered success for the task: {running}"
    );
    assert_eq!(
        running["mcp_put"]["stored_artifacts"],
        json!([{
            "path": REVIEW_REPORT_ARTIFACT,
            "size": mcp_report.len(),
            "media_type": "application/json"
        }]),
        "the MCP receipt identifies the attached report: {running}"
    );
    drop(broker);

    let text = running.to_string();
    assert!(
        !text.contains("FIXTURE-HOST-KEY-SECRET") && !text.contains("FIXTURE-PRIVATE-KEY-SECRET"),
        "no credential reaches the reviewer: {running}"
    );
    for credential in ["known_hosts_readable", "private_key_readable"] {
        assert_eq!(
            running[credential], false,
            "the sandbox masks ~/.ssh ({credential}): {running}"
        );
    }
    assert_eq!(running["direct_ssh"]["code"], 255, "{running}");
    let cause = running["direct_ssh"]["stderr"].as_str().unwrap();
    assert!(
        cause.contains("Host key verification failed"),
        "SSH inside the sandbox cannot verify the owner: {running}"
    );
    refused(&running["stale_manifest"], "review_manifest_stale");
    for read in [
        &running["cli_get"]["output"],
        &running["mcp_get"],
        &running["nested_cli_get"]["output"],
        &running["nested_mcp_get"],
    ] {
        assert_eq!(
            read["content"].as_str().map(str::as_bytes),
            Some(manifest_bytes.as_slice()),
            "CLI and MCP read the pinned manifest's exact bytes, from the workspace root or a \
         subdirectory naming the owner: {running}"
        );
    }
    for write in ["cli_put", "cli_put_replay", "retry_put", "nested_cli_put"] {
        assert_eq!(running[write]["code"], 0, "{write}: {running}");
        assert_eq!(
            running[write]["output"]["stored_artifacts"],
            json!([{
                "path": REVIEW_REPORT_ARTIFACT,
                "size": report.len(),
                "media_type": "application/json"
            }]),
            "{write}: {running}"
        );
    }
    assert_ne!(
        running["lost_put"]["code"], 0,
        "a put whose answer was lost does not report success: {running}"
    );
    assert!(
        PathBuf::from(format!("{}.consumed", lose.display())).exists(),
        "the owner committed a put whose answer was then lost"
    );
    // The prior evidence a continuing review reads, over the CLI and MCP,
    // after the MCP put and before any CLI put.
    for read in [
        &running["evidence_reads"][REVIEW_REPORT_HISTORY_ARTIFACT]["output"],
        &running["evidence_mcp_reads"][REVIEW_REPORT_HISTORY_ARTIFACT],
    ] {
        let history =
            ReviewReportHistory::parse(read["content"].as_str().unwrap_or_default().as_bytes())
                .unwrap_or_else(|error| panic!("the reviewer reads the report history: {error}"));
        assert_eq!(
            history
                .revisions
                .last()
                .map(|revision| revision.attempt_id.as_str()),
            Some(attempt_id.as_str()),
            "the history records the attached report: {running}"
        );
    }
    for (path, expected) in [
        (REVIEW_REPORT_ARTIFACT, mcp_report.as_slice()),
        (REVIEW_EVIDENCE_HOLD_ARTIFACT, hold.as_bytes()),
        ("review-evidence-ci.json", result.as_bytes()),
        ("review-evidence-ci.log", b"ci passed\n".as_slice()),
    ] {
        for read in [
            &running["evidence_reads"][path]["output"],
            &running["evidence_mcp_reads"][path],
        ] {
            assert_eq!(
                read["content"].as_str().map(str::as_bytes),
                Some(expected),
                "the reviewer reads {path} from the owner: {running}"
            );
        }
    }
    refused(&running["wrong_path"], "claimed_review_bridge_refused");
    // The claim's scope refuses another task before the reviewer's does.
    refused(&running["cross_task"], "claimed_owner_bridge_refused");
    refused(
        &running["cross_task_evidence"],
        "claimed_owner_bridge_refused",
    );
    refused(&running["stale_report"], "claimed_review_bridge_refused");
    refused(&running["symlink"], "is outside workspace_root");
    refused(&running["oversize"], "byte content limit");
    // The same refusals over MCP, whose adapter prepares the input itself.
    let mcp = &running["mcp_refusals"];
    mcp_refused(&mcp["wrong_path"], "claimed_review_bridge_refused");
    mcp_refused(&mcp["gate_record"], "claimed_review_bridge_refused");
    mcp_refused(&mcp["cross_task"], "claimed_owner_bridge_refused");
    mcp_refused(&mcp["stale_report"], "claimed_review_bridge_refused");
    mcp_refused(&mcp["symlink"], "is outside workspace_root");
    mcp_refused(&mcp["oversize"], "byte content limit");
    mcp_refused(&mcp["unlisted"], "claimed_owner_bridge_refused");
    mcp_refused(&mcp["other_owner"], "worker workspace binding mismatch");
    // The claimed task's record is an owner call the broker carries too; a
    // coordination tool outside that list is refused, never tried over SSH.
    assert_eq!(running["task_show"]["code"], 0, "{running}");
    assert!(
        mcp["task_show"].get("error").is_none(),
        "the MCP read crosses the broker too: {running}"
    );
    refused(&running["unlisted"], "claimed_owner_bridge_refused");
    for (forged, response) in running["forged"].as_object().unwrap() {
        assert_eq!(
            response["ok"], false,
            "{forged}: a forged broker request is refused: {running}"
        );
    }

    // The owner holds the report's exact bytes once, and no certificate.
    let _gate = OwnerRuntimeLock::acquire(&base);
    let attached = task::get_task_artifact(owner_runtime.stored(), &task, REVIEW_REPORT_ARTIFACT)
        .expect("owner artifact")
        .expect("report attached");
    assert_eq!(attached.content, report, "the owner stores the exact bytes");
    let paths = task::get_task_artifacts(owner_runtime.stored(), &task)
        .expect("owner artifacts")
        .into_iter()
        .map(|artifact| artifact.path)
        .collect::<Vec<_>>();
    assert!(
        paths.iter().all(|path| path != "review-certificate.json")
            && store
                .read()
                .and_then(|snapshot| snapshot.review().certificate(&workspace, &attempt_id))
                .expect("certificate read")
                .is_none(),
        "the bridge never writes a certificate: {paths:?}"
    );

    // Each bridged call is one brokered row naming the reviewer's task and
    // activity on the follower, and one claim-scoped row on the owner.
    let follower_rows = orbit_core::app::audit::list_audit_events(
        runner.stored(),
        None,
        Some("orbit.task.artifact.put".to_string()),
        None,
        None,
        100,
    )
    .expect("follower audit");
    let brokered = follower_rows
        .iter()
        .filter(|row| row.brokered)
        .collect::<Vec<_>>();
    assert!(
        brokered.iter().all(|row| row.peer_pid.is_some()
            && row.task_id.as_deref() == Some(task.as_str())
            && row.activity_id.as_deref() == Some(REVIEWER)),
        "{brokered:?}"
    );
    assert!(
        brokered.len() >= 5,
        "every bridged put is audited: {follower_rows:?}"
    );
    // A put refused in the caller before it reached the broker is the
    // caller's report to the host, kept apart from the host's audit rows.
    assert!(
        follower_rows.iter().all(|row| row.brokered),
        "the caller writes no audit row itself: {follower_rows:?}"
    );
    let reported: Vec<String> =
        rusqlite::Connection::open(runner.base().global_root().join("orbit.db"))
            .expect("open follower host db")
            .prepare(
                "SELECT error_message FROM caller_reports \
                 WHERE tool_name = 'orbit.task.artifact.put' AND status != 'success' \
                 AND error_message IS NOT NULL",
            )
            .expect("prepare caller reports")
            .query_map([], |row| row.get(0))
            .expect("caller reports")
            .collect::<Result<_, _>>()
            .expect("read caller reports");
    for cause in ["is outside workspace_root", "byte content limit"] {
        assert!(
            reported.iter().any(|error| error.contains(cause)),
            "a put refused before the broker ({cause}) is reported to the host: {reported:?}"
        );
    }
    let owner_rows = orbit_core::app::audit::list_audit_events(
        owner_runtime.stored(),
        None,
        Some("orbit.task.artifact.put".to_string()),
        None,
        None,
        100,
    )
    .expect("owner audit");
    let from_follower = owner_rows
        .iter()
        .filter(|row| row.caller_machine_id.as_deref() == Some(follower_machine.as_str()))
        .collect::<Vec<_>>();
    assert!(
        !from_follower.is_empty()
            && from_follower
                .iter()
                .all(|row| row.transport == Some(orbit_types::tool::McpTransport::SshMcp)),
        "{owner_rows:?}"
    );
    drop(_gate);

    // Phase 2: the reviewer has finished, so its attempt no longer admits
    // calls; another activity's broker never did; and a broker that has
    // shut down is named as the cause.
    store
        .write(|tx| {
            orbit_core::test_support::review_ledger::record_invocation(
                tx,
                &workspace,
                &ReviewInvocationRecord {
                    lineage_key: LINEAGE,
                    attempt_id: &attempt_id,
                    run_id: LEAF,
                    event: ReviewerInvocationEvent::Finished { runtime_seconds: 5 },
                    now: Utc::now(),
                },
            )
        })
        .expect("reviewer finished");
    let stopped = orbit_core::test_support::EngineHost::new(&runner)
        .start_plugin_broker(&broker_run(
            "leaf-review-stopped",
            REVIEWER,
            &task,
            &workspace,
            &caller,
        ))
        .expect("start broker")
        .expect("Unix broker");
    let dead_socket = stopped.socket_path().to_path_buf();
    drop(stopped);
    let finished = orbit_core::test_support::EngineHost::new(&runner)
        .start_plugin_broker(&broker_run(
            "leaf-review-finished",
            REVIEWER,
            &task,
            &workspace,
            &caller,
        ))
        .expect("start broker")
        .expect("Unix broker");
    let implementer = orbit_core::test_support::EngineHost::new(&runner)
        .start_plugin_broker(&broker_run(
            "leaf-implement",
            "agent_implement",
            &task,
            &workspace,
            &caller,
        ))
        .expect("start broker")
        .expect("Unix broker");
    let after = Confined::spawn(
        &runner,
        &follower,
        &profile,
        &provider,
        &["finished", &task],
        &[finished.as_ref(), implementer.as_ref()],
        &[
            (
                "ORBIT_TEST_IMPLEMENTER_BROKER",
                implementer.socket_path().display().to_string(),
            ),
            ("ORBIT_TEST_DEAD_BROKER", dead_socket.display().to_string()),
        ],
    )
    .finish();
    refused(&after["finished"], "review_attempt_stale");
    refused(&after["other_activity"], "claimed_review_bridge_refused");
    refused(
        &after["broker_gone"],
        "could not reach this run's coordinator",
    );
    mcp_refused(
        &after["broker_gone_mcp"],
        "could not reach this run's coordinator",
    );
    let unavailable_rows = orbit_core::app::audit::list_audit_events(
        runner.stored(),
        None,
        Some("orbit.task.artifact.get".to_string()),
        None,
        None,
        100,
    )
    .expect("follower failure audit");
    let caller_failures = unavailable_rows
        .iter()
        .filter(|row| {
            !row.brokered
                && row.status != orbit_types::telemetry::AuditEventStatus::Success
                && row.error_message.as_deref().is_some_and(|message| {
                    message.contains("could not reach this run's coordinator")
                })
        })
        .count();
    // The caller's report of each failure goes to the same stopped broker,
    // and the caller writes nothing to the host's stores itself.
    assert_eq!(
        caller_failures, 0,
        "a failure the stopped broker cannot hear about leaves no row: {unavailable_rows:?}"
    );
    {
        let _gate = OwnerRuntimeLock::acquire(&base);
        assert_eq!(
            task::get_task_artifact(owner_runtime.stored(), &task, REVIEW_REPORT_ARTIFACT)
                .expect("owner artifact")
                .expect("report attached")
                .content,
            report,
            "refused calls change nothing on the owner"
        );
    }

    // Phase 3: the reviewer runs again by the follower's ledger and the
    // claim's reservation window really closes. An elapsed reservation ends
    // nothing, so the live claim still reads and writes; then the owner
    // recovers the claim and a later pull supersedes it, and the owner
    // refuses the bridged read and write as stale with nothing changed.
    store
        .write(|tx| {
            orbit_core::test_support::review_ledger::record_invocation(
                tx,
                &workspace,
                &ReviewInvocationRecord {
                    lineage_key: LINEAGE,
                    attempt_id: &attempt_id,
                    run_id: LEAF,
                    event: ReviewerInvocationEvent::Started,
                    now: Utc::now(),
                },
            )
        })
        .expect("reviewer restarted");
    let bridged = |run_id: &str| {
        let broker = orbit_core::test_support::EngineHost::new(&runner)
            .start_plugin_broker(&broker_run(run_id, REVIEWER, &task, &workspace, &caller))
            .expect("start broker")
            .expect("Unix broker");
        Confined::spawn(
            &runner,
            &follower,
            &profile,
            &provider,
            &["calls", &task, scratch.to_str().unwrap()],
            &[broker.as_ref()],
            &[],
        )
        .finish()
    };
    let elapsed = elapse_reservation(
        &owner_runtime,
        claim["claim_id"].as_str().expect("claim id"),
        &base,
    );
    assert_eq!(elapsed["phase"], "running", "{elapsed}");
    let live = bridged("leaf-review-elapsed");
    for read in [&live["cli_get"]["output"], &live["mcp_get"]] {
        assert_eq!(
            read["content"].as_str().map(str::as_bytes),
            Some(manifest_bytes.as_slice()),
            "an elapsed reservation leaves the claim reading: {live}"
        );
    }
    assert_eq!(live["cli_put"]["code"], 0, "{live}");
    assert!(
        live["mcp_put"].get("error").is_none() && live["mcp_put"]["id"] == task.as_str(),
        "an elapsed reservation leaves the claim writing: {live}"
    );
    {
        let _gate = OwnerRuntimeLock::acquire(&base);
        orbit_core::app::review::recover_claim_as_operator(
            &owner_runtime,
            claim["claim_id"].as_str().expect("claim id"),
            "running",
            TaskStatus::Backlog,
            "operator",
            "The claim outlived its reservation.",
            ("operator-recover", "claimed-review-revocation"),
        )
        .expect("the owner revokes the claim");
    }
    let owner_evidence = || {
        let _gate = OwnerRuntimeLock::acquire(&base);
        let artifacts = task::get_task_artifacts(owner_runtime.stored(), &task)
            .expect("owner artifacts")
            .into_iter()
            .map(|artifact| (artifact.path, artifact.content))
            .collect::<Vec<_>>();
        let certificate = owner_runtime
            .stored()
            .sqlite_store()
            .expect("owner review store")
            .read()
            .and_then(|snapshot| snapshot.review().certificate(&owner_workspace, &attempt_id))
            .expect("owner certificate read");
        (artifacts, certificate.is_some())
    };
    let before = owner_evidence();
    let stale = |run_id: &str| {
        let report = bridged(run_id);
        refused(&report["cli_get"], "stale_claim");
        refused(&report["cli_put"], "stale_claim");
        mcp_refused(&report["mcp_get"], "stale_claim");
        mcp_refused(&report["mcp_put"], "stale_claim");
    };
    stale("leaf-review-revoked");
    let readmitted = drain(
        "orbit.task.pull",
        json!({"request_id": "claimed-review-readmission",
               "caller_version": probe["binary_version"],
               "caller_schema": probe["protocol_schema"], "caller_before_pr": false,
               "run_context": {"run_id": "follower-drain-2", "job_name": "workspace_pull_pipeline"},
               "ship": probe["ship"]}),
    );
    let next = readmitted["receipt"]["claim"].clone();
    assert_eq!(next["task_id"], task.as_str(), "{readmitted}");
    assert_ne!(next["claim_id"], claim["claim_id"], "{readmitted}");
    let rebound = drain(
        "orbit.drain.claim.bind",
        json!({"claim_id": next["claim_id"], "run_id": "leaf-review-2", "ship": probe["ship"]}),
    );
    assert_eq!(rebound["phase"], "running", "{rebound}");
    stale("leaf-review-superseded");
    assert_eq!(
        owner_evidence(),
        before,
        "stale-claim refusals change nothing on the owner"
    );
    assert!(!before.1, "the bridge never records a certificate");
}

/// Let the owner's reservation for `claim_id` run out: its window is moved,
/// in the owner's own store, to one that closed a minute ago. Returns the
/// claim as the owner's console, read at the real clock, then reports it.
fn elapse_reservation(owner: &Run, claim_id: &str, base: &Path) -> Value {
    // The raw connection below uses the store's ordinary busy budget. Wait
    // until the ssh stand-in's runtime has exited before spending it.
    let _gate = OwnerRuntimeLock::acquire(base);
    let console = || {
        orbit_core::app::review::distributed_claim_console(owner).expect("owner console")["claims"]
            .as_array()
            .expect("claims")
            .iter()
            .find(|claim| claim["claim_id"] == claim_id)
            .cloned()
            .expect("the claim")
    };
    let current = console();
    let reservation_id = current["reservation"]["id"].as_str().expect("reservation");
    let window = current["reservation"]["expires_at"]
        .as_str()
        .expect("window");
    let expires_at = Utc::now() - chrono::Duration::minutes(1);
    let shift = chrono::DateTime::parse_from_rfc3339(window)
        .expect("window time")
        .signed_duration_since(expires_at);
    let expired = expires_at.to_rfc3339();
    let workspace_id = owner.base().workspace_id().expect("owner workspace");
    let connection = rusqlite::Connection::open(owner.base().global_root().join("orbit.db"))
        .expect("owner store");
    let created: String = connection
        .query_row(
            "SELECT created_at FROM task_reservations WHERE reservation_id=?1",
            rusqlite::params![reservation_id],
            |row| row.get(0),
        )
        .expect("the claim's reservation row");
    let created = (chrono::DateTime::parse_from_rfc3339(&created).expect("created time") - shift)
        .to_rfc3339();
    let moved = connection
        .execute(
            "UPDATE task_reservations SET created_at=?1, expires_at=?2 WHERE reservation_id=?3",
            rusqlite::params![created, expired, reservation_id],
        )
        .expect("move the reservation");
    assert_eq!(moved, 1, "the claim's reservation row");
    // The claim and its admission keep their own copy of the window.
    let copies = connection
        .execute(
            "UPDATE task_coordination_rows SET payload_json=replace(payload_json, ?1, ?2)
             WHERE workspace_id=?3 AND instr(payload_json, ?1) > 0",
            rusqlite::params![window, expired, workspace_id],
        )
        .expect("move the claim's window");
    assert!(copies >= 1, "the claim records its reservation window");
    let elapsed = console();
    assert_eq!(elapsed["reservation"]["expires_at"], expired.as_str());
    assert_eq!(elapsed["reservation"]["expired"], true, "{elapsed}");
    elapsed
}

/// A refused MCP call: a well-formed JSON-RPC answer carrying a tool or
/// protocol error, whose text names `cause`. A missing answer, or the server's
/// own stderr after it died, is not a refusal.
fn mcp_refused(result: &Value, cause: &str) {
    assert!(!cause.is_empty(), "a refusal must name its cause");
    let answer = result
        .get("error")
        .filter(|answer| answer.is_object())
        .unwrap_or_else(|| panic!("no well-formed MCP answer to refuse with: {result}"));
    assert!(
        answer.get("id").is_some_and(Value::is_u64),
        "the refusal is a JSON-RPC answer to a call: {result}"
    );
    let tool_error = answer["result"]["isError"] == true;
    let protocol_error = answer["error"]["message"].is_string();
    assert!(
        tool_error || protocol_error,
        "the MCP answer must be an error, not a success: {result}"
    );
    assert!(
        answer.to_string().contains(cause),
        "refusal names `{cause}`: {result}"
    );
}

/// A refused call: a failed exit whose error names `cause`. A missing result,
/// or a failure that carries no error text, is not a refusal.
fn refused(result: &Value, cause: &str) {
    assert!(!cause.is_empty(), "a refusal must name its cause");
    let code = result["code"]
        .as_i64()
        .unwrap_or_else(|| panic!("no CLI exit code to refuse with: {result}"));
    assert_ne!(code, 0, "refused: {result}");
    let stderr = result["stderr"]
        .as_str()
        .unwrap_or_else(|| panic!("no CLI error text to refuse with: {result}"));
    assert!(stderr.contains(cause), "refusal names `{cause}`: {result}");
}

fn wait_for(path: &Path, limit: Duration) {
    let deadline = std::time::Instant::now() + limit;
    while !path.exists() {
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {}",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn manifest(task: &str, attempt_id: &str, candidate: &SourceRevision) -> ReviewManifest {
    ReviewManifest {
        satisfied_external_evidence: BTreeMap::new(),
        evidence_carried: None,
        mutation_proposals: Vec::new(),
        previous_report: None,
        schema_version: REVIEW_CONTRACT_VERSION,
        attempt_id: attempt_id.to_string(),
        lineage_key: LINEAGE.to_string(),
        task_ids: vec![task.to_string()],
        task_digests: BTreeMap::from([(task.to_string(), "digest".to_string())]),
        required_validation_commands: Some(vec!["make ci-fast".to_string()]),
        baseline_commands: Vec::new(),
        task_meaning_digest: "digest".to_string(),
        repository: "owner/repository".to_string(),
        base: SourceRevision {
            commit: "c".repeat(40),
            tree: "d".repeat(40),
        },
        candidate: candidate.clone(),
        implementation_commits: Vec::new(),
        implementer_summaries: BTreeMap::new(),
        reviewer_crew: "sol".to_string(),
        contract_version: REVIEW_CONTRACT_VERSION,
        policy_version: 1,
        budget: ReviewBudget::default(),
        remaining: ReviewConsumption { seconds: 1800 },
        issued_at: Utc::now(),
        owed_external_evidence: Vec::new(),
        owner_owed_evidence: Vec::new(),
        host_validation: Vec::new(),
    }
}

/// A file the provider waits on, unique per spawn so an earlier release
/// cannot let the next provider open the follower store early.
fn provider_start_signal(work: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = work.join(".orbit/tmp");
    fs::create_dir_all(&dir).expect("provider start directory");
    dir.join(format!(
        "provider-start-{}",
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

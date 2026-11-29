---
type: pattern
summary: "RAII Guard Pattern"
last_validated: 2026-11-12
---
# RAII Guard Pattern

Bind a side effect to a lexical scope: do something at construction, undo it in `Drop`. Callers write `let _g = Guard::enter(...);` and rely on scope exit — including `?`-return and panic unwind — to clean up. The defining trait: **`Drop` does meaningful work** (restoring state, releasing a lock, persisting a record), not just freeing memory.

```rust
struct Guard { /* captured state to undo */ }

impl Guard {
    fn enter(...) -> Self { /* install / acquire / stage */ }
}

impl Drop for Guard {
    fn drop(&mut self) { /* restore / release / finalize */ }
}
```

Four shapes in the codebase carry distinct lessons.

## Reference: `AuditGuard` — record the scope's outcome once

Simplified from `AuditGuard` in `crates/orbit-core/src/app/exec/audit/invocation.rs`, the per-`exec` row guard. The live guard records its outcome through `finished`, `finished_with_message` and `failed`, and keeps fields the sketch omits. The command-line scope `InvocationAuditScope` in `crates/orbit-core/src/app/invocation.rs` is a separate guard that is still live beside it:

```rust
pub struct AuditGuard<'a> {
    runtime: &'a OrbitRuntime,
    execution_id: String,
    meta: CommandMeta,
    start: Instant,
    status: AuditEventStatus,    // defaults to Failure
    exit_code: i32,              // defaults to -1
    error_message: Option<String>,
}

impl AuditGuard<'_> {
    pub fn finished(&mut self, exit_code: i32) { /* ... */ }
    pub fn failed(&mut self, error: &Error) { /* ... */ }
}

impl Drop for AuditGuard<'_> {
    fn drop(&mut self) {
        let row = self.row();                           // the fields above, as one insert
        let written = std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || record_audit_event(&self.runtime, &row),
        ));
        // An unwritten row stays owed to the command-line scope. A written one
        // marks the invocation recorded, so that scope writes no second row.
        if matches!(written, Ok(Ok(()))) { mark_tool_audit_recorded(); }
    }
}
```

Patterns to copy:

- **Default to the "bad" outcome.** Status starts as `Failure`/`-1`; returning or unwinding without a `finished` or `failed` call retains that failure outcome. Abrupt process termination does not run `Drop`, so the guard cannot emit an audit record on that path.
- **Mutation methods on `&mut self`, not constructor params.** Caller updates the outcome as it learns; `Drop` reads final state.
- **`catch_unwind` around the side effect.** A panic *during audit emission* can't double-panic the unwind.

## Reference: `StagedTextFile` — `Drop` as rollback

From [fs/io/atomic.rs](../../crates/orbit-common/src/fs/io/atomic.rs):

```rust
pub struct StagedTextFile {
    target_path: PathBuf,
    temp_path: PathBuf,
    parent_dir: Option<File>,
    sync_parent: bool,
    committed: bool,
}

impl StagedTextFile {
    pub fn new(target: &Path, content: &str) -> io::Result<Self> { /* write temp file */ }
    pub fn commit(&mut self) -> io::Result<()> { /* rename, set committed = true */ }
}

impl Drop for StagedTextFile {
    fn drop(&mut self) {
        if self.committed { return; }
        let _ = fs::remove_file(&self.temp_path);
    }
}
```

Patterns to copy:

- **`committed: bool` separates staged from published.** Before `commit()`, Drop removes the staged file. `commit()` renames the target and marks it committed; if the later parent-directory sync fails, the target has already been replaced and Drop does not roll it back.
- **Shape for "stage → validate → commit-or-bail."** Between `new()` and `commit()`, the caller can inspect the staged content; any early return before commit cleans up the temp file automatically.

## Reference: `SignalHandlerGuard` — restore global state

From `crates/orbit-common/src/process/supervisor/signal_guard.rs`:

```rust
pub(super) struct SignalHandlerGuard {
    slot: Option<usize>,     // lock-free live-pgid table index
}

impl SignalHandlerGuard {
    pub(super) fn install() -> Result<Self, OrbitError> {
        acquire_handlers()?;                  // refcount++; first waiter installs
        Ok(Self { slot: None })
    }

    pub(super) fn register_process_group(&mut self, child_pid: u32) {
        self.slot = if is_child_process_group_leader(child_pid) {
            register_pgid(child_pid)           // only a verified live group leader
        } else {
            None
        };
    }

    pub(super) fn release_process_group(&mut self) {
        unregister_pgid(self.slot.take());     // called as soon as the child is reaped
    }
}

impl Drop for SignalHandlerGuard {
    fn drop(&mut self) {
        unregister_pgid(self.slot.take());
        release_handlers();                    // last waiter restores prior sigaction
    }
}
```

`acquire_handlers` takes a process-wide `Mutex` only for the refcount/`sigaction` critical section. The first waiter snapshots the previous SIGINT/SIGTERM dispositions and installs a handler that records a pending forward and `killpg`s every registered child group. Every waiter observes that pending signal, including waits started during another child's termination grace period. Observing it does not consume it: all overlapping waits terminate, so a late child cannot postpone forwarding until its normal completion. The last drop restores the previous dispositions, clears the pending signal, and re-raises it (except `SIG_IGN`) with the mutex released. A subsequent handler lifetime starts without a pending signal.

Concurrent waits overlap. A slot only ever holds a pid that leads its own live process group (never our own group), the handler re-checks that before each `killpg`, and the waiter releases the slot the moment the child is reaped — a reaped pid can be reused by an unrelated group leader, and a fan-out to it would signal processes Orbit never spawned.

`SupervisedChild::spawn_guarded` installs the guard before running its spawn closure, then registers the returned child's group; every `orbit-exec` runner spawn path goes through it (`run_supervised`, `spawn_owned_supervised_cancellable`, and `run_process_streaming_stdout`). A signal received before registration stays pending; the wait loop checks it before its first blocking wait and terminates and reaps the group. `SupervisedChild` keeps the guard through relay and pipe setup, so error cleanup also kills and reaps before the last guard can restore and re-raise. If spawn fails before creating a child, the guard still restores and re-raises any pending signal. Callers of `supervise_child` already own a spawned child; a supervision request with `intercept_signals` installs the handler before pipe setup, but the caller owns the preceding spawn window. A caller that spawns through a sandbox wrapper and does fallible post-spawn work (the plugin callback bind) uses `spawn_owned_supervised_cancellable`. It installs the guard before running its spawn closure and retains cleanup ownership through `callback.bind_pid`, so signal handling and child cleanup cover that setup (ORB-15096).

Patterns to copy:

- **Refcount a process-global side effect.** The guard's job is "this wait is live", not "I own the handler exclusively". Last `Drop` restores prior state.
- **Keep the mutex off the long path.** Holding `MutexGuard` as a field would serialize every supervised child for its entire lifetime.
- **Hand-rollback on partial first install.** `Drop` only runs on values that successfully return; if SIGINT is installed and SIGTERM fails, restore SIGINT before returning `Err`, and do not bump the refcount.
- **Capture prior state next to the refcount, not on every guard.** Previous `sigaction` structs live in the shared install record because only the first/last waiter should swap them.

## Reference: `FileLockGuard` — resource held until `Drop`

From `crates/orbit-common/src/fs/file_lock/acquisition.rs`:

```rust
#[must_use = "the advisory lock is released as soon as the guard is dropped"]
pub struct FileLockGuard {
    file: Option<File>,
    clear_holder_on_drop: bool,
    shared_record: Option<PathBuf>,
    hold: Option<HoldReport>,
}
```

`ReportScopedFileLockGuard` wraps a direct `FileLockGuard` with a
`LockReportScope`; its descriptor field drops before the scope. It is
thread-affine because the report scope uses thread-local accounting.

Patterns to copy:

- **Release before reporting.** `FileLockGuard` keeps the locked `File` alive
  in `file`. `Drop` clears holder metadata while still locked, takes and drops
  the file, then snapshots the long hold. Release reports defer for the
  closure and held-path helpers `with_exclusive_file_lock`,
  `with_exclusive_file_lock_options`,
  `with_exclusive_file_lock_named_options`, `with_shared_file_lock`,
  `with_shared_file_lock_options` and `hold_exclusive_file_lock_options`;
  they enter `LockReportScope` through `claim_lock_path`. The direct
  `acquire_exclusive_file_lock_with_report_scope` helper provides the same
  deferral for an exact-path exclusive lock. Bare direct acquisition helpers
  do not create a report scope. A synchronous subscriber can block on I/O, so
  emitting a nested report while an outer lock remains held extends that
  critical section. The snapshot preserves the actual hold duration and step
  timings.

---

**Note on test fixtures.** Several test files use small fixtures that restore process or filesystem state on drop. Process-environment changes go through `ScopedEnv` in `orbit_common::test_env`, which restores the saved values on drop. The other fixtures follow the pattern but are too thin to be reference-grade; lift from a production guard above when writing new ones.

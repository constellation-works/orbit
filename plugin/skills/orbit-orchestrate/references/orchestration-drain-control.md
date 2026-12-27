# Retune, extend or stop a drain

## Resize, extend and stop

The [worker ceiling](orchestration-dispatch.md#drain-admission-and-capacity) is adjustable while the drain runs. `orbit run concurrency <run-id>
--set N` (MCP: `orbit_workflow` action `auto` with `mode: "resize"` and `concurrency`;
omit `id` to target the workspace's one live drain) records a live ceiling on the run,
so **do not cancel a drain to change how many workers it uses** — that mints a
new run id, restarts the window and re-states the completion authorization.

The retune keeps all of them:

- The next admission pass reads it. Raising fills extra slots from the same
  backlog; lowering stops new admissions until enough children finish and
  cancels nothing running.
- It is refused, with the reason, for a run that is not a drain (an `orbit run
  auto` window or a replica's `orbit run auto --pull` drain), has not started,
  or has finished.
- `--if-revision N` applies the change only if the ceiling is still the one you
  read, so two operators cannot silently overwrite each other. The current
  value and who last moved it are on `orbit run show <run-id>`
  (`drain_worker_limit`) and `orbit run readiness`.

The window adjusts the same way. `orbit run extend <run-id> --for <d>
[--concurrency N]` moves a live drain's deadline, on the same run, to the later
of its current one and now plus `<d>` (at most 24 hours ahead), retuning the
ceiling when `--concurrency` is given.

**Extend a drain whose window is about to lapse instead of starting another**:
a second `orbit run auto` queues behind the live drain and admits nothing until
it ends, which for a pull drain is after every claimed leaf has settled.

- A shorter window is a no-op (`outcome: unchanged`); a window never shrinks.
- A pull drain can be extended in its settling tail, after its window closed,
  and resumes requesting. An owner drain whose window closed is refused: it has
  stopped admitting.
- It is refused for a drain stopped with `--stop` or being cancelled (an
  extension never reopens one), for a drain started without `--for` (a single
  admission pass), and for a pull drain once a pass closed its window with
  nothing left to settle (it is ending).
- The run ID, completion authorization and every in-flight task are
  preserved. `--concurrency` changes the ceiling as `orbit run concurrency
  --set` does, so a pull drain keeps the [bounded review credit](orchestration-dispatch.md#drain-admission-and-capacity).
- Each request is audited on the run with the old and new deadline, and
  `orbit run show` prints `Window: extended to …` (`drain_window_extension`
  in JSON). `orbit run readiness` reports the extended `ends_at`.

`orbit run auto --stop` ends new admissions for this workspace's active
coordinator. It needs no run id, cancels no children, and is idempotent when
nothing runs. `orbit run show` reports `Admissions: stopped by ...` and lists
remaining children. To cancel in-flight workers, run
`orbit run cancel <child-run-id> --confirm` for each — not on the coordinator.

If you stop and restart instead of retuning, the replacement counts the
still-running workers against its ceiling: with K inherited slots and ceiling
N, it admits at most N-K new tasks (zero when K exceeds N). `run show` reports
`Capacity: occupied=… inherited=… limit=…` (JSON: `drain_summary.capacity`)
from the last admission pass, before it starts new work.

`Leaves:` outcomes stay the displayed coordinator's own children; inherited
work counts as neither its success nor failure.

An admission pass timing out on a busy task-store lock (`lock_busy`) is
skipped, not fatal: `run show` reads `Admission pass deferred:
consecutive_failures=N last_pass_error=...`, naming the holder, and the next
pass retries after the poll interval. Ten in a row fail the drain with that
error; find the holder in `orbit.jsonl` before restarting. Any other admission
error fails the drain at once.

A drain's `State: success` means the coordinator ran, not that its leaves
shipped: it dispatches them detached. Read the `Leaves:` line on `orbit run
show <drain-run-id>` (JSON: `drain_summary`) for admitted / succeeded / failed
/ running / cancelled counts. A leaf whose task is in `review` because its
newest delivery run ended `held` on a `delivery_*` refusal, or a
`completion.hold` rule is still current, counts in `held_in_review`, not
`succeeded`.

A leaf that ended `held` for another reason, such as a host-manager stop,
counts in `held`, printed only above zero.

`held_in_review` is not a failure: `failed` is unchanged. With no such leaf the counts
stay as they were and the line omits `held_in_review`. Above zero, the card
prints `held_in_review=N`, a `Held in review:` breakdown (delivery code or
completion-hold rule, with task ids) and one line per held task naming the
leaf run, hold, reason, delivery run and pull request.

`--json` always includes `held_in_review`, `held_in_review_by_reason` and
`held_leaves`, zeros included. The card lists each failed leaf with its
`orbit job resume <leaf-run-id>`, and a `Still waiting:` block for backlog
tasks the last pass never started.

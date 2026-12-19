---
id: RB-03-claimed-review-artifacts
type: runbook
reader: "an operator recovering a claimed follower review"
question: "why did the review artifact call fail, and how do I recover it?"
summary: Verify and recover a distributed-drain follower's before-PR reviewer, whose review-artifact reads and report write reach the owner through the run's coordinator instead of SSH inside the sandbox.
tags: [operations, review-gate, distributed-drain, sandbox, plugin-broker]
paths:
  - "crates/orbit-core/src/adapter/command/dispatch/claimed/owner.rs"
  - "crates/orbit-core/src/adapter/command/dispatch/claimed/review.rs"
  - "crates/orbit-core/src/adapter/command/dispatch/claimed/recovery.rs"
  - "crates/orbit-core/src/adapter/command/dispatch/claimed/findings.rs"
  - "crates/orbit-core/src/adapter/command/dispatch/brokered.rs"
  - "crates/orbit-core/src/adapter/tool_host/worker_tools.rs"
  - "crates/orbit-cli/src/command/mcp/claimed_owner.rs"
  - "crates/orbit-cli/tests/tool/claimed_review_bridge_sandbox.rs"
related_features: [review-gate, distributed-drain, plugins, policy-sandbox]
related_artifacts: [ORB-14260, ORB-14194, ORB-14221, ORB-14171, ORB-14321, ORB-14792, ORB-18667]
last_validated: 2026-10-26
created_date: 2026-10-05
---

# Verify and Recover Claimed-Review Artifacts

Inspect the claim state on the owner to recover a distributed-drain follower review when artifact calls fail:

```bash
ORBIT_OPERATOR=1 orbit tool run orbit.drain.claims --input '{"state":"active"}'
```

Filter to active claims with `state: "active"`, or to one task with `task_id`
(for a claim that may already have settled); an unfiltered listing also
includes settled history and may be large.

Contents:

- [Diagnose refusals and recover](#diagnose-refusals-and-recover)
- [How the review reaches the owner](#how-the-review-reaches-the-owner)
- [Run the live smoke procedure](#run-the-live-smoke-procedure)
- [Record the evidence](#record-the-evidence)
- [Related references](#related-references)

<a id="2-refusals-and-recovery"></a>

## Diagnose refusals and recover

Every refusal reaches the reviewer as an error. The reviewer reports
`incomplete`, and the gate blocks the task as in the
[review gate runbook](./RB-16-review-gate.md#decide-what-to-do-next). None of these refusals is fixed
by adding SSH credentials to the sandbox, loosening the sandbox profile,
attaching a report by hand, or disabling before-PR review.

| Error the reviewer sees | Cause | Recovery |
| --- | --- | --- |
| `review_attempt_stale` | The reviewer finished or ran past its deadline, or its attempt was settled or replaced | Preserve the call and run evidence. Do not replay it. After the normal run reaches terminal settlement, verify there is no live owner, diagnose the cause, and use the existing authorized backlog recovery to start a fresh attempt. |
| `review_manifest_stale` | The owner holds another attempt's manifest | Preserve the call and run evidence. Do not replay it. After terminal settlement and cause diagnosis, use the existing authorized recovery to start a fresh attempt. |
| `claimed_review_bridge_refused` | Another activity, path in the review gate's `review-*` namespace (including an evidence path the owner's current hold does not name), request field, report attempt, or a malformed report | Preserve the refusal and inspect the bound task, run, claim and review attempt. Correct the diagnosed prompt or binary cause before any normally authorized fresh run. |
| `plugin_broker_busy` | The listener rejected the connection before dispatch because its bounded queue is full | Retry only the same call and bytes while the admitted attempt remains current, following the retryable response. Do not create a second claim or report. |
| `owner_route_unavailable`, "ORBIT_PLUGIN_BROKER is not set" | The coordinator capability was not passed to this process, or the follower binary/launch configuration is wrong | The owner holds the task for an operator decision. Preserve the refusal and inspect the run's launch evidence. Confirm the deployed binary hash and broker setup before the task is pulled again; a version string alone is not proof. |
| An `orbit.task.artifact` action `put` source-path or size refusal | The report source is outside the workspace `.orbit/tmp`, is a link out of it, or is over 1 MiB | Fixed in the reviewer, not the host; the refusal happens before anything reaches the coordinator |

### `stale_claim`

**Cause:** The owner no longer holds the claim as active: it was released, failed, revoked by recovery, or superseded by a later pull, or it is bound to another run

**Recovery:** Preserve the refusal, the claim's owner state (using the owner command above) and the follower's ledger. Do not replay the call. The claim's lifecycle already ended, so the review cannot finish in this run. Let the run settle. Then follow the [distributed drain runbook](./RB-38-claim-recovery.md) for that claim state.

### `claimed_owner_bridge_refused`

**Cause:** A request field the coordinator does not carry, a task outside the claimed workspace, a `review-*` artifact get or put naming another task (refused before any review scope), a write (artifact put or friction) for another task, a new task's relation other than `spawned_from` the claimed task or a finding's `regression_from`, or, inside the sandbox, an owner call outside the claimed worker's list, or an `orbit.search` or `orbit.task.list` asking for a federated scope

**Recovery:** As for `claimed_review_bridge_refused`. A finding that cannot be filed belongs in the implementer's `unfiled_findings`, which the handoff attaches to the claimed task as `unfiled-findings.json`; file it from there on the owner.

### `owner_route_unavailable`, "could not reach this run's coordinator"

**Cause:** The coordinator could not provide a usable response; the owner may or may not have received the request

**Recovery:** The reviewer ends its step on this code, and the run skips recovery and retains release evidence while the owner holds the task for an operator decision. Treat the outcome as unknown: preserve both runs, the claim and ledger state, and use the existing idempotent/reconciliation path. Do not manufacture another claim or report.

An owner that cannot be reached over SSH fails the call outside the sandbox
with the owner-route error, which the coordinator returns unchanged. Recover it
as an unreachable owner in the
[distributed drain runbook](./RB-37-follower-drain.md).

If the report PUT is refused, the reviewer cannot persist an authoritative
`incomplete` report. Keep its refusal as diagnostic evidence and let the gate
fail closed on the missing or invalid report. A response envelope or a
manually attached artifact does not replace the report artifact.

A claimed leaf's final recovery reads the same gate evidence through the coordinator, read-only: `review-manifest.json`, `review-report.json`, `review-report-history.json`, `review-gate.json` and `review-baseline.json`, named exactly, plus the leaf's own delivery view, which the follower answers from its record of the leaf. Its refusals carry `review_write_refused`, `review_read_refused`, `not_claimed_leaf`, `claim_unbound`, `claim_not_live`, `final_recovery_stale` or `delivery_run_refused`.

The recovery agent treats a refused read as a gap in its evidence, so a refusal alone is no reason for its escalation; inspect the leaf's admission phase and run state before trusting a decision made with the gap.

Any step of a claimed leaf other than its final recovery may also read `review-evidence-findings.json`, named exactly: the findings an owner evidence run reported on a held candidate. The task's comment keeps only the first 4 KiB of them, so the leaf that repairs the candidate needs the whole artifact.

The coordinator carries this one read while the leaf holds its claim, and only when the leaf's admission receipt offered a kept candidate and the owner's artifact is Orbit's own findings on that candidate's held run and commit. Its refusals carry `findings_read_refused` (another spelling), `no_kept_candidate` (the claim resumes nothing), `findings_unverified` (not written by Orbit), `findings_candidate_mismatch` (findings on another run or commit), or the leaf refusals above.

A write of the artifact, and every other `review-*` path, stays the reviewer's.

## How the review reaches the owner

A claimed leaf's task lives on its owner. The follower's reviewer runs inside
the agent sandbox, which masks `~/.ssh`, so it cannot reach the owner
itself. Its nested `orbit`, from `orbit tool run` or `orbit mcp serve`, hands
a claimed worker's owner calls to the run's coordinator: the plugin broker
that the step runner starts outside the sandbox (`ORBIT_PLUGIN_BROKER`). The
[distributed drain runbook](./RB-37-follower-drain.md) lists them. The review
gate's `review-*` artifacts keep the running attempt's scope, which carries
only these:

| Action | Artifact |
| --- | --- |
| `orbit.task.artifact` action `get` | `review-manifest.json`, `review-report.json`, `review-report-history.json` and `review-evidence-hold.json` |

### Read held evidence

`orbit.task.artifact` action `get` reads a `review-*` evidence artifact the owner's
current `review-evidence-hold.json` names: a requirement's result artifact,
or the log that result names for that requirement. The coordinator reads
the hold and results from the owner to decide, never from the request; with
no hold, no such path is readable. Evidence outside the `review-*`
namespace is an ordinary artifact of the claimed task.

The coordinator also carries `orbit.task.artifact` action `put` of `review-report.json`.

Only the manifest read and the report write are required. The other reads
are optional prior evidence: the reviewer continues from the manifest when
one is absent or refused.

The coordinator decides on an artifact path's canonical form, the key the
owner stores it under, and sends the owner that form: ` review-gate.json`,
`./review-gate.json` and `Review-gate.json` are all in the `review-*`
namespace, so a worker cannot reach a gate artifact by spelling its name
differently.

The coordinator takes the task, claim, owner and attempt from its own records,
never from the request. It carries a call on a `review-*` artifact only when
all of these hold:

- the run is the claim's bound leaf;
- the step is the reviewer activity (`agent_review_repair`);
- the review ledger shows one open attempt, admitted by that leaf, whose
  reviewer is running and inside its deadline.

The coordinator also checks the content. It accepts a manifest only if the
owner's copy names the running attempt; the other reads return the owner's
bytes unchanged. It accepts a report only if the
report parses, is at most 1 MiB and names that attempt. The coordinator then
sends the call to the owner over the follower's own SSH route.

The owner's claim fence decides every call. The owner answers the reads, and takes the report write, only while the claim is still active: running or handed off, bound to this leaf on this follower, and still the task's current claim. If the claim was released, failed, revoked or superseded, the owner refuses the call with `stale_claim` and changes nothing. This holds even while the follower's ledger still shows the reviewer running.

A claim that has outlived its reservation is not revoked by that alone. It ends when an operator recovers it, and from then on the owner refuses its calls. While the claim remains active, a replayed report follows `artifact.put`'s normal semantics: the same bytes replace the same artifact. The owner checks claim authority before reconciling that replay, so a receipt from an earlier upload cannot make a stale call appear successful.

The coordinator never writes a review certificate, and no other `review-*` path crosses it.

The design is in the
[agent-call broker design](../design/plugins/specs/agent-call-broker.md) §3
("Claimed-owner calls").

## Run the live smoke procedure

The live before-PR smoke is owned by on-call after safe activation. Run the
normal claimed Mac lane against the deployed owner and follower, and collect
the evidence below through supported public commands. Do not start a second
claim, edit a task store, or substitute a fabricated reviewer report. The
retained rollout record starts as `NOT_VERIFIED` and is updated only from the
observed lane.

```bash
# Set the lane's task and run IDs from the authorized on-call record before it
# starts. Record START in UTC before dispatch so refusals are retained too.
# Run this block on the follower; owner commands go over the operator's own
# SSH route and select the owner workspace explicitly.
TASK='<task-id>'
OWNER='<owner-host>'
OWNER_WS='<owner-workspace>'   # registered name or ws_* id on the owner
REPO='<owner/repo>'
DRAIN_RUN='<drain-run-id>'
LEAF_RUN='<leaf-run-id>'
OWNER_LANDING_RUN='<owner-landing-run-id>'
PR_NUMBER='<pr-number>'
START="$(date -u +%Y-%m-%dT%H:%M:%SZ)"

# On both hosts, record host, `orbit --version` output and executable hash.
# The output has two lines: `orbit <version>`, then the build identity, which is
# `commit <full-sha>`; `commit <full-sha> (dirty build: ...)` when the build had
# uncommitted changes, so the binary may not match that commit; or
# `commit unknown (not built from a Git checkout)`. The build identity is what
# the binary embedded at compile time, not an authenticated record: keep the
# line verbatim, treat a dirty or unknown line as not identifying the installed
# commit, and record the deployed commit from the authenticated deployment/build
# receipt, with the executable hash.
hostname
orbit --version
shasum -a 256 "$(command -v orbit)"
ssh "$OWNER" 'hostname; orbit --version; shasum -a 256 "$(command -v orbit)"'
# review.timing is a workspace setting: read it for the owner workspace.
ssh "$OWNER" orbit config get review.timing --workspace "$OWNER_WS" --json # expect before_pr

# Follower: inspect the actual drain, claimed leaf and accepted owner handoff.
orbit run show "$DRAIN_RUN" --json --no-reconcile > drain-run.json
orbit run show "$LEAF_RUN" --json --no-reconcile > leaf-run.json
orbit run show "$LEAF_RUN" --step handoff --json --no-reconcile > leaf-handoff.json

# Owner: the landing run exists only on the owner.
ssh "$OWNER" orbit run show "$OWNER_LANDING_RUN" --workspace "$OWNER_WS" \
  --json --no-reconcile > owner-landing-run.json

# Owner: inspect the task artifacts through the public tool surface. Force
# --format json (piped output is plain text otherwise) and save each complete
# wrapper. The artifact bytes are the wrapper's `.content` string: hash and
# encode that, never the wrapper. jq -j adds no trailing newline.
for ARTIFACT in review-manifest review-report review-gate; do
  ssh "$OWNER" orbit tool run orbit.task.artifact --workspace "$OWNER_WS" \
    --input "'{\"action\":\"get\",\"id\":\"$TASK\",\"path\":\"$ARTIFACT.json\"}'" \
    --format json > "$ARTIFACT.output.json"
  jq -e '.encoding == "utf8"' "$ARTIFACT.output.json" > /dev/null
  jq -j '.content' "$ARTIFACT.output.json" > "$ARTIFACT.json"
  shasum -a 256 "$ARTIFACT.json"
  base64 < "$ARTIFACT.json" | tr -d '\n'; echo
done
jq -e '.content | fromjson | {verdict, validation_complete, final_candidate}' \
  review-gate.output.json

# Owner: the reviewed head as GitHub reports it. github.pr.list returns
# {count, pull_requests}; each row carries reported_head_sha and state, and
# no merge commit.
ssh "$OWNER" orbit tool run github.pr.list --workspace "$OWNER_WS" \
  --input "'{\"state\":\"merged\",\"repo\":\"$REPO\",\"limit\":100}'" \
  --format json > merged-prs.json
jq -e --argjson pr "$PR_NUMBER" \
  '.pull_requests[] | select(.number == $pr) | {number, state, reported_head_sha, url}' \
  merged-prs.json
# The merge (landed) commit is a different identity from the reviewed head
# under a squash merge; read it from GitHub's public PR view.
gh pr view "$PR_NUMBER" --repo "$REPO" \
  --json number,state,headRefOid,mergeCommit,mergedAt,url > pr-view.json
MERGE_COMMIT="$(jq -er '.mergeCommit.oid' pr-view.json)"
gh api "repos/$REPO/git/commits/$MERGE_COMMIT" > merge-commit.json
jq -e '{merge_commit: .sha, merge_tree: .tree.sha, landing_base: .parents[0].sha}' \
  merge-commit.json
jq -e '.. | objects | select(.phase == "complete" and has("merge")) | .merge |
  {strategy, managed_merge, delivery_evidence}' owner-landing-run.json

# Follower: retain all success, failure and denial rows for each artifact call.
orbit audit list --since "$START" --run "$LEAF_RUN" \
  --tool orbit.task.artifact:get --limit 1000 --json > follower-get-audit.json
orbit audit list --since "$START" --run "$LEAF_RUN" \
  --tool orbit.task.artifact:put --limit 1000 --json > follower-put-audit.json

# Owner: find the authenticated follower transport and report attachment.
ssh "$OWNER" orbit audit list --since "$START" --tool orbit.task.artifact:put \
  --caller-machine '<follower-machine-id>' --transport ssh-mcp --limit 1000 --json \
  > owner-put-audit.json

# For every retained row, preserve its public audit identity and full details.
orbit audit show '<audit-row-id>' --json
ssh "$OWNER" orbit audit show '<owner-audit-row-id>' --json
```

Read every saved run and audit response; do not infer fields that the public
projection does not return. Correlate the review step, the authenticated
caller/process machine and transport, the task, the review attempt, and the
manifest/report contents. The required evidence chain is:

- task, drain, leaf, reviewer and owner-landing run IDs; owner and follower
  machine identities; deployed commit and executable SHA-256 on both hosts;
- claim ID and settlement result; manifest attempt, base and candidate SHAs;
- exact manifest and report bytes with SHA-256, plus the public audit row IDs
  for authenticated GET and PUT and any refusal/failure rows;
- an independent reviewer finding with a substantive repair, its repair
  commit and diff, and the report's repaired finding and paths;
- `review-gate.json` with `validation_complete: true`, the deterministic
  verdict and `final_candidate`; the report verdict by itself is not evidence;
- the reviewed identity: the gate's `final_candidate.commit`, the accepted
  handoff's candidate and the merged PR's `reported_head_sha` are the same
  commit;
### Keep the landed identity separate

Record the merge commit from `gh pr view`, its
tree and first parent from GitHub's public Git commits API, the integration
strategy and `managed_merge` evidence from the owner's successful completion
step, and that step's `delivery_evidence` tying its head to the merge commit.

A squash merge produces a new commit, so its SHA never equals the reviewed
head. If the landed content differs from the reviewed candidate, the review
does not cover it.

The public audit projection does not expose every stored broker diagnostic.
Use its returned row ID with `orbit audit show`; do not query Orbit's SQLite
database directly or relabel another field as `peer_pid`.

Record the actual evidence and row IDs in the rollout record. Keep each field
`NOT_VERIFIED` until its evidence has been collected from the live lane.

### Native boundary regressions

These run the real public producer and consumer: a real owner home and a real
probe, pull and bind; the reviewer inside the real agent sandbox, calling
`orbit tool run` and `orbit mcp serve`; and an `ssh` stand-in that needs
`~/.ssh/known_hosts`.

```bash
# macOS (sandbox-exec), and Linux with unprivileged user namespaces (bwrap):
# Confirm the selector picks exactly one test, then run it.
NATIVE=claimed_review_bridge_sandbox::claimed_review_artifacts_cross_the_broker_from_a_confined_reviewer
cargo test --locked -p orbit-cli --test tool "$NATIVE" -- --exact --list
cargo test --locked -p orbit-cli --test tool "$NATIVE" -- --exact --nocapture
# Any Unix host: the broker's scope, refusals, lost answer and stopped broker,
# for the review artifacts and for every other claimed-owner call.
cargo test -p orbit-core --lib dispatch::claimed::tests::review
cargo test -p orbit-core --lib dispatch::claimed::tests::owner
```

The outer exact fixture uses the bounded child-test runner, which verifies that exactly one child test passed and cleans up its process group on exit or overrun. Each sandbox provider acquires a group cleanup guard immediately after spawn, before worker registration, broker binding or readiness checks. On an error or assertion unwind the guard kills the group and reaps the provider; `finish` transfers ownership to the existing supervisor.

A pipe watchdog also ends the provider's separate group if the outer fixture is killed before its destructors can run.

The deterministic cleanup harness waits until a blocked provider and its descendant each hold a file lock, then injects a failure: an error return or an expired readiness wait around a raw provider, and, through the fixture's own `Confined::spawn` under the real sandbox, a broker authentication failure after worker registration or an expired readiness wait.

Each case checks the original error, then that the provider was reaped, its group is empty and both locks are free, which also covers a descendant that Bubblewrap's new session moved out of the group. It also exercises an outer fixture overrun:

```bash
cargo test --locked -p orbit-cli --test tool claimed_review_bridge_sandbox::cleanup -- --nocapture
```

The sandbox tests print `DEFERRED: agent lane sandbox cannot nest Bubblewrap:` on Linux or
`SKIP: sandbox-exec cannot apply a profile:` on macOS when the nested sandbox
cannot start. A skip is not evidence. Record it as `NOT_RUN` with its reason,
and run on a host that can start the sandbox. Native macOS coverage sets
`ORBIT_REQUIRE_SANDBOX_EXEC=1` so an apply refusal fails the check.

## Record the evidence

The retained
[`claimed-review-artifacts-rollout.json`](./claimed-review-artifacts-rollout.json)
has one object for this rollout. Keep the following identity chain explicit
in that record:

| Field | Meaning |
| --- | --- |
| `candidate`, `owner`, `follower` | Candidate commit and executable hash; host, machine ID, `orbit --version` output (version and build-identity lines) and executable hash for both hosts |
| `runs` | Drain, claimed leaf and owner landing run IDs |
| `claim` | Claim ID and observed settlement state |
| `review` | Attempt ID, base, candidate, final reviewed head and substantive finding/repair evidence |
| `artifacts` | Exact manifest/report bytes and hashes, plus GET/PUT audit row IDs |
| `gate`, `handoff`, `landing` | Deterministic gate result and gate artifact SHA-256; accepted exact-head handoff; the merged PR's reported head (must equal `final_candidate.commit`) and, separately, its merge commit, tree, landing base, integration method and owner landing-run equivalence evidence |
| `checks.<name>.status` | `VERIFIED`, `FAILED`, `NOT_RUN` or `NOT_VERIFIED` |
| `checks.<name>.evidence` | The command run, retained public response/audit row IDs and the observed result |
| `checks.<name>.recorded_at` | RFC 3339 time of the run |
| `checks.<name>.reason` | Why a check is `NOT_RUN` or `FAILED` |

The checks are:

- `native_macos_sandbox`: the sandbox test on a Mac.
- `native_linux_bwrap`: the sandbox test on a Linux host that can start
  Bubblewrap.
- `broker_scope_unit`: the orbit-core test.
- `live_follower_get` and `live_follower_put`: the follower audit rows above.
- `live_owner_attach`: the owner audit row and report.
- `live_no_credentials`: no sandboxed process read `~/.ssh` (the follower's
  sandbox denies it, so any SSH inside the sandbox fails with "Host key
  verification failed").
- `live_refusal`: one refused call on a stale attempt, with nothing written
  on the owner.
- `live_reviewer_repair`: an independent reviewer finding with a substantive
  repair, its repair commit and diff, and the report's repaired finding and
  paths.
- `live_gate_handoff_landing`: the deterministic gate result, the accepted
  exact-head handoff, and the landed identity, as the evidence chain above
  requires.

The record starts with every stage `NOT_VERIFIED`. Change a stage only with evidence. The `native_*` and `broker_scope_unit` checks record actual runs of the tests above and name the exact source commit and tree they ran on. Never mark a `live_*` check or a live identity field `VERIFIED` from a final report, fixture, source merge, or the reviewer's own summary; the record's top-level `status` stays `NOT_VERIFIED` until the live lane is.

The smoke requires a real independent repair; a clean review with no substantive finding does not prove the repair leg.

## Related references

- [Review gate runbook](./RB-16-review-gate.md#decide-what-to-do-next) — deciding a blocked review.
- [Distributed drain runbook](./RB-37-follower-drain.md) — claimed leaves and
  unreachable owners.
- [Agent-call broker design](../design/plugins/specs/agent-call-broker.md) — the
  broker, its peer authentication and its error codes.

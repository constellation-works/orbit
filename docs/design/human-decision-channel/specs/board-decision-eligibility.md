---
title: "Board decision summaries and live answer eligibility"
owner: codex
created_date: 2026-12-05
updated_date: 2026-12-20
status: Accepted
type: design
feature: human-decision-channel
summary: "Read pending decisions locally on the board, resolve options on explicit detail, and recheck the selected answer at apply."
related_features: [user-interface, blocked-recovery]
related_artifacts: [ORB-32116, ORB-32134]
---

# Board decision summaries and live answer eligibility

The board tells the operator which tasks need a decision. Opening a specific decision loads its available answers. Submitting an answer asks the owner to determine whether that action is still eligible. Each operation has a different evidence requirement. [ORB-32134] owns this design of board summaries and explicit eligibility.

## Why this exists

On Orbit 0.57.0 the owner served one blocked row in 2.408 and 2.424 seconds and a blocked control row in 97 and 29 ms. Both had a linked PR. The slow row carried an open block-triage request with one stored answer, `done`. Rendering its summary derived an additional `accept-findings` option by authenticating the resumability of its preserved candidate. A decision-only read reproduced the work without HTTP or board rendering. Of 2,241 ms elapsed, 258 ms went to the remote branch head, 504 ms to PR metadata, 411 ms to the check rollup, 593 ms to the required-check query and 279 ms to branch rules. The control launched none of those commands. [ORB-32116] retains the paired trace.

The source baseline is `8c7f663e2a`. The row renderer calls `observe_open_decisions_json_in`. The decision query folds the request history and then enriches the answers via `add_handoff_landing_answers_with` and `add_candidate_disposition_answers_with`. The latter calls `accept_findings_resumable_with`. An observational read can therefore wait on a remote service even though it writes nothing. The proposed change is confined to decision reads and their consumers.

## Three operations

| Operation | Evidence and result |
| --- | --- |
| Load or refresh a board | Read local request identity, gate, prompt or recorded human action, and effective pending state. The result suffices for a row indicator and the “Waiting on you” count. |
| Open a decision | Resolve the named request at its owner. Compute the current options for that request, including eligibility, consequences and recommendations. |
| Apply an answer | Authenticate the caller and re-evaluate the selected action against current local and, when required, remote evidence. Only a successful admission can produce the effect and its receipt. |

### Board read

Factor a local decision projection ahead of answer enrichment. Fold request and resolution history, expiry, supersession, task/episode or pilot binding, and recorded plugin lifecycle with the same rules as the canonical reader. For legacy records use the existing local history and artifact readers. Missing or unreadable evidence follows the existing unavailable/error semantics. A failed projection must never silently reduce a pending count to zero.

Single-workspace and aggregate task lists, their grouped and paginated variants, selected-task detail embedded in a list response, the task panel's automatic refresh, and the decisions query used by the single-workspace “Waiting on you” chip all use the local projection. A request that happens to carry a selected task ID still counts as a board read. No board decision path runs remote Git, invokes a forge client, queues a background eligibility check, or fetches every pending decision detail after the list loads. Other features, such as stalled-review delivery attention, have their own forge paths; the zero-call acceptance test below covers decision work and the reproduced blocked rows.

For the dashboard's board request, return an explicitly identified summary in `open_decisions` with `id`, `gate`, `summary`, `human_action` when present, expiry and `options_state: "deferred"`. Omit executable answers and option payloads. A decision with no recorded options can still require human action. Update the task cards and navigation to understand deferred options. For decision endpoints or clients whose existing full contract includes answers, use an explicit board-summary projection selected by the dashboard; keep full CLI/MCP, decision-mail, plugin and decision-history contracts intact. Deploy the bundled frontend and server contract together. For a mixed-version host, detect the absence of the new discriminator and use the supported legacy response.

### Explicit detail

When the operator opens the decision card, request the existing `GET /api/decisions/{id}` against the owning host and workspace using the row's task ID as a validated lookup hint. A direct task lookup verifies that the request belongs to it. An older unindexed request can be found by local identity lookup; run option enrichment only for the named request. Today's fallback in `get_decision_request` can enumerate and enrich unrelated requests. Split discovery from eligibility so that fallback stays local. CLI/MCP decision show should share the resolver. The full decision endpoint and the compact task card use different shapes; adapt the explicit detail response to the card, preserving answer IDs, consequences and operator permissions.

Opening a card is the trigger. Coalesce duplicate in-flight loads for the same owner, workspace and request within an authorized session. Ignore superseded responses after navigation, resolution or a changed binding. An unavailable forge result leaves the prompt visible and offers retry; a dependent option with unverified eligibility cannot be submitted from that view. Independently eligible local options can still be shown. A closed or superseded decision shows its current state. Reads have no side effects.

### Answer submission

All answer entry points keep the common owner-side admission and existing authority rules. Resolve the request's owner and gate locally before gate-specific authorization. On POST, evaluate the **chosen answer** from fresh evidence even when the caller skipped detail or supplies an answer guessed from a previous view. A local answer incurs only the checks its gate requires. Remote-derived answers such as `accept-findings` and exact-head landing run their existing candidate, review, protection and identity checks as applicable. The detail response grants no capability.

Capture the local task revision, request/episode binding and candidate identity. Perform necessary network reads outside the task write lock, then reacquire the lock and verify that the request is still open, unexpired, bound to the same task and candidate, and admissible for this caller and answer. If inputs changed, refuse and return the reason for refresh. Preserve existing exact-head preconditions on external mutations, the later reconciliation of an ambiguous merge result, and the current plugin apply/receipt protocol. A local lock cannot freeze a GitHub branch or ruleset. Where the external action supports a head precondition, send it with the action. If a required check fails or evidence is unavailable, leave the task and request unmodified. Concurrent submissions and transport retries follow the existing durable receipt semantics and must never perform a second effect.

## GitHub latency and concurrency

The trace measured child process lifetimes. In a follow-up on the serving host, `gh --version` took 13–14 ms and three authenticated branch-rule reads took 239–253 ms. The trace includes CLI setup, connection and API service time; it did not measure DNS, TLS or GitHub processing individually.

A bounded comparison overlapped `git ls-remote` for the already identified branch with `gh pr view` for the already identified PR. Four runs in serial/overlap/overlap/serial order took 696/587/428/657 ms. All returned the same branch name and head SHA. This demonstrates overlap for **that pair**; the result applies to neither the full decision nor every GitHub call.

First remove all five reads from the automatic board decision path. On explicit detail, permit the remote branch lookup and PR identity lookup to overlap after cheap local prerequisites have passed and both targets are known. If the branch must be discovered from the PR, fetch the PR first. Bind both results to the same repository, PR, branch and head; discard a mismatch. Fetch head-specific check evidence for the confirmed head and rules for the resolved base branch. A rules response is branch-scoped, so revalidate the base if a concurrent PR read reports a retarget. Pagination, head verification, existing retry/fallback semantics and mutation fences remain ordered.

Prefer reusing already-read metadata and coalescing compatible GitHub fields before adding simultaneous API calls. Keep existing pagination and head checks if requests are combined. Use one deadline across the graph, bounded concurrency (initially two independent read legs per explicit request), and a shared per-host/credential limit. Preserve rate-limit backoff and cancel or discard expired work. A failed leg cannot imply that a PR passed its checks. Keep GitHub API requests serial by default; the measured overlap pairs Git transport with one API call. [GitHub REST guidance](https://docs.github.com/en/rest/using-the-rest-api/best-practices-for-using-the-rest-api#avoid-concurrent-requests)

## Verification and release

- Use a hermetic fixture with the two relevant shapes: an open block-triage decision whose persisted answers omit a derived candidate option, and a blocked task with a PR and no open decision. Add legacy, closed, expired, superseded and human-action-only records. A counting, delayable Git/forge adapter supplies stable evidence.
- Exercise actual single and aggregate board routes, board counts, automatic detail embedding and refresh. Check IDs, counts, prompts and existing task information; require **zero decision-induced remote invocations**. On both reproduced blocked-row fixtures the total number of remote invocations is zero. A deliberately unavailable forge must leave the local board usable. Opening one decision resolves only that request; verify detail option parity against the full baseline. Test cross-host/workspace scoping and a stale response arriving after navigation.
- Change candidate head, request binding, check conclusion, expiry or permissions between detail and apply. Exercise direct submissions, competing answers and retries. Assert a stale or unverifiable answer produces neither mutation nor success receipt, and a valid answer applies once. Test a PR head moving between parallel reads, retargeted base, rate limit and partial timeout. Verify the zero-call board contract and apply-time checks independently of latency.
- After design certification, pin base and candidate and record the fixture digest, population, storage and host. Compare the same normal board and control requests and explicit detail/answer paths. Separate cold and warm reads, use alternating order and an unchanged-build control, record endpoint wall time and external-call count. Timings from this draft are baselines only. Proposed end-to-end budget is 15 minutes: 2 minutes preflight, 4 build/fixture, 7 parity and samples, 2 cleanup. Use ready builds and one disposable fixture under 32 MiB with at most one reset. Stop on parity failure, exhausted time, or insufficient disk. No production answer is submitted for measurement.

## Task References

- [ORB-32116] — records the paired dashboard and decision-only traces.
- [ORB-32134] — owns the design of board summaries and explicit eligibility.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

---
type: context
summary: "Settings that decide when Orbit reviews a change before it lands, which crew reviews it, and which finished tasks stay in review for a person: [review], [operation] and [[completion.hold]]."
created_date: 2026-12-10
reader: "an operator who decides how Orbit reviews changes and which completions wait for a person"
question: "what can I set, and what does each key do?"
---

# Review and completion

This page lists the settings that decide when Orbit reviews a change before it lands and which finished tasks wait for a person: `[review]`, `[operation]`, `[[review.host_evidence]]` and `[[completion.hold]]`, with what each key does.

A *candidate* is the change a run produces. *Landing* is merging it into the base branch. The *owner* is the machine that holds the backlog in a distributed drain, where other machines, the *followers*, claim tasks from it. A task a follower has claimed is a *claimed leaf*. A *pool* is a list of crews, and a draw picks one by weight.

**On this page**

- [Review settings](#review-settings)
- [Choose when review runs](#choose-when-review-runs)
- [Move off the deprecated before_pr timing](#move-off-the-deprecated-before_pr-timing)
- [Old review keys that still load](#old-review-keys-that-still-load)
- [Review before landing on chosen machines](#review-before-landing-on-chosen-machines)
- [Set the time limit for a review](#set-the-time-limit-for-a-review)
- [Let reviewers confirm a red base](#let-reviewers-confirm-a-red-base)
- [Choose the review crew](#choose-the-review-crew)
- [Check after-landing review](#check-after-landing-review)
- [Skip review for light delivery](#skip-review-for-light-delivery)
- [Review with local-only delivery](#review-with-local-only-delivery)
- [Owed host evidence](#owed-host-evidence)
- [How a claimed leaf is reviewed](#how-a-claimed-leaf-is-reviewed)
- [Keep risky completions in review](#keep-risky-completions-in-review)
- [Release a held task](#release-a-held-task)
- [Unmet criteria hold](#unmet-criteria-hold)

<a id="review-and-operation--automatic-review"></a>

## Review settings

Both tables resolve built-in, then global, then workspace. Unknown keys warn and are ignored, and known values still validate at load. Design: [review gate](../design/review-gate/2_design.md). Operations: [review-gate runbook](../runbooks/RB-16-review-gate.md).

| Key | Default | What it does |
|---|---|---|
| `review.timing` | `off` | The one review layer before landing: `off` or `before_landing`. See [Choose when review runs](#choose-when-review-runs). |
| `review.before_landing_hosts` | `[]` | Machine ids whose claimed leaves review their open PR before it lands, while this owner's own deliveries do not. See [Review before landing on chosen machines](#review-before-landing-on-chosen-machines). |
| `review.minutes` | `30` | Wall-clock limit for one candidate's review, from 1 to 1440. See [Set the time limit for a review](#set-the-time-limit-for-a-review). |
| `review.baseline_commands` | `[]` | Commands settlement may rerun on the host to confirm a reviewer's red-base claim. See [Let reviewers confirm a red base](#let-reviewers-confirm-a-red-base). |
| `[[review.host_evidence]]` | `[]` | Checks a claimed leaf owes for the paths it changed or the tags its task carries. A workspace list replaces the global one. See [Owed host evidence](#owed-host-evidence). |
| `workflow.purpose_crews.review` | unset | Crew or pool for after-landing review tasks, and for the reviewer `review.timing` runs while the next key is unset. See [Choose the review crew](#choose-the-review-crew). |
| `workflow.purpose_crews.pre_landing_review` | unset | Crew or pool for before-PR and before-landing review only. Unset or `[]` falls back to `workflow.purpose_crews.review`. |

## Choose when review runs

`review.timing` sets the one review layer before landing. `off` is the recommended default. `before_landing` is the recommended value when you want a review before landing. Orbit captures the value at submission, so a run in flight keeps the value it started with. It applies to the PR route only.

New setups use `off` or `before_landing`. New run requests use `--review before-landing`.

`before_landing` works in this order:

1. Orbit opens the PR first.
2. It reviews the PR's published head while hosted CI runs.
3. It merges only the head the review settled.
4. A reviewer fix is validated and pushed onto the PR under a lease.

Any outcome but approve leaves the PR open and unmerged, with the task in `review` and a typed reason. See [before-landing review](../design/review-gate/2_design.md#32-before-landing-review-of-the-open-pr-orb-14849).

### Spellings the reader accepts

| You write | Orbit reads |
|---|---|
| `off`, `none`, `after_landing`, `after-landing` | `off` |
| `before_pr`, `before-pr` | `before_pr` |
| `before_landing`, `before-landing` | `before_landing` |

The retired after-landing timing captures no run review. The `delivery-code-review` auto-task controls after-landing review.

Config writes persist only `off`, `before_pr` or `before_landing`. That includes doctor repairs and unrelated edits. The previous release reads those three too, and an existing canonical value keeps its spelling.

During a mixed-version deployment, new writers therefore keep the config readable by older CLI and MCP processes. Normalize any aliases already written with a new build before older readers use that file. Editing aliases by hand while older readers remain active is unsupported.

Alias normalization preserves the resolved policy and its source. Published-run policy digests stay unchanged, and you need not drain admissions for this spelling-only rewrite.

## Move off the deprecated before_pr timing

`before_pr` is deprecated but still works. It holds PR creation for a fresh reviewer that fixes what it finds. An explicit `before_pr` keeps before-PR behavior: it resolves to before-PR with its deciding layer and source, and admission, publication order, reviewer and budget stay unchanged.

Orbit logs a bounded warning at two points. On load it names `review.timing`, the written value and the file. At submission it names `review.timing` with the `global` or `workspace` source, or `--review before-pr` with the `run-option` source.

Deprecation alone never fails `orbit doctor` and never hides a real configuration or gate error. The effective value and its provenance stay truthful.

To migrate, use the scoped, audited writer:

1. Run `orbit config set review.timing before_landing` for the workspace.
2. Add `--global` only when the global layer actually decides the timing. Use explicit owner and workspace targeting for other stores.
3. Run `orbit config show` to see the effective policy and source before and after.

The migration keeps minutes, crew pools, validation requirements, host evidence and unrelated settings. It tells a workspace override apart from the global setting it masks.

Ordinary writes, spelling normalization (`before-pr` to `before_pr`), default refresh and doctor's retired-key repair never change the timing silently. They never copy a masked global timing into another layer either.

Removing the accepted `before_pr` input and the internal before-PR handlers is a later, separately scoped decision.

## Old review keys that still load

`review.before_pr` and `review.before_landing` load into `review.timing` with a deprecation warning:

| Old key | Becomes |
|---|---|
| `before_pr = true` | `before_pr` |
| `before_landing = true` | `before_landing` |
| both off | `off` |

A workspace that sets one of them keeps the other from the global file, as it did before. Load fails, naming the keys, while both would be on, since there is one review layer before landing.

`operation.review_crew` loads into `workflow.purpose_crews.review`. A file that also sets the replacement keeps the replacement.

Runs, claims and pipeline state recorded with the old switches keep their captured review. The captured admission and ship contract still carry `before_pr` and `before_landing` flags.

## Review before landing on chosen machines

`review.before_landing_hosts` is read only by the owner, and only for claimed leaves. A leaf on a listed machine reviews its PR before it lands, as `review.timing = before_landing` makes every leaf do. The owner's own deliveries and unlisted machines are unaffected.

- Entries are trimmed and de-duplicated.
- Each entry must be an `hm_` machine id, with letters, digits, `_` or `-` after the prefix. Any other entry fails load, naming its index.
- The list is redundant while `review.timing` is `before_landing`.
- Loading fails while `review.timing` is `before_pr` and the list is not empty.

The owner resolves the list for the caller's machine when a follower probes or pulls. The claim captures the result, so a follower that echoes its probed contract matches.

The machine label is caller-chosen, so this is policy, not a security boundary. The protocol revision is unchanged. The contract is in the [`orbit.task.pull` spec](../design/distributed-drain/specs/task-pull.md).

## Set the time limit for a review

`review.minutes` is the wall-clock limit for one candidate's review, fix commit and final validation included. The range is 1 to 1440 and the default is 30.

- Retries and resumes share the minutes.
- The reviewer is stopped when they run out, and a spent review is not restarted.
- A changed candidate, after a completion rebase for example, is a new review.
- A base replay stopped at its review deadline is inconclusive and is not cached. Raising `review.minutes` therefore lets a retry complete without an earlier cutoff suppressing it.

## Let reviewers confirm a red base

A red base is a base commit whose own checks already fail. `review.baseline_commands` lists commands settlement may rerun on the host, besides `workflow.required_validation_commands`, to confirm a [reviewer's red-base claim](30-validation-holds.md#check-a-reviewers-red-base-claim).

- A listed command is binding. It needs a passing record or a claim that settlement reproduces, or the review settles incomplete.
- A confirmed claim holds the task in the backlog until the command passes on the base.
- Orbit captures the list when the delivery or claim is admitted.
- With the required commands, these are also the gates an implementer may hand off when its sandbox deferred only one kind's tests: Bubblewrap, Seatbelt, or `ps` on a macOS claimed leaf. See [required validation](05-workflow-validation.md#required-validation).
- List only commands whose base rerun tests what the candidate tested. A command that selects by diff must report and honour its selection, as `make ci-test-affected` and `make ci-lint-affected` do.

To let reviewers confirm a red base for the lint gate, run:

```sh
orbit config set review.baseline_commands '["make ci-lint", "make ci-test-affected", "make ci-lint-affected"]'
```

## Choose the review crew

Two keys name the reviewer crew. Each is one crew name (`"sol"`) or a pool (`["sol", "grok"]`, or `["sol:3", "grok:1"]`). Write it like the [complexity pools](06-crews.md#weighting-a-pool): all bare or all weighted, with at least one member above weight `0`. `[]` unsets it.

| Key | Used by |
|---|---|
| `workflow.purpose_crews.review` | The review tasks the after-landing `delivery-code-review` auto-task mints. Unset, that definition's template crew runs them. Set, it replaces that crew. It also supplies the reviewer `review.timing` runs while the next key is unset. |
| `workflow.purpose_crews.pre_landing_review` | Before-PR and before-landing review only, including the reviewer a claim captures for a `review.before_landing_hosts` machine. |

Load refuses:

- an empty name;
- a mix of bare and weighted entries;
- a weight that is not a non-negative whole number;
- a crew the registry does not define;
- a weighted pool that names a crew twice;
- a pool whose weights are all `0`.

### How a review draws its crew

Each review draws one crew by weight after three filters. Each filter applies only when some member survives it:

1. A member that is disabled or undefined here drops out.
2. A member whose provider is at a usage limit here drops out.
3. A member that implemented the reviewed work drops out. A distributed claim has no implementer, so it skips this filter.

If no member survives the first filter, the review refuses to start with that member's refusal. A distributed owner draws one crew per claim, when it answers the probe.

The review tasks `delivery-code-review` mints first discard members with weight `0`. They then apply a hard filter before the three above. A member drops out when its executor declares a `host_os` that shares no OS with the definition's `os:` tags, since no host could run that task. A single configured crew is never replaced by another.

The batch seeds the draw, so a retried mint carries the same crew while the pool and tags are unchanged. When the filter leaves no member, the consumer holds the batch instead of failing every tick. See [When no review crew can run](#when-no-review-crew-can-run).

### Split the before-landing pool from the after-landing pool

`workflow.purpose_crews.pre_landing_review` is written, admitted and drawn exactly like `workflow.purpose_crews.review`. It splits the two layers:

- Before-PR and before-landing review draw from it. These are local deliveries and the review contract an owner captures for claims.
- The review tasks `delivery-code-review` mints keep drawing from `workflow.purpose_crews.review`.

A host can then review before landing on cheap, fast crews (`pre_landing_review = ["luna", "haiku"]`) and keep a stronger after-landing pool.

While the key is unset, or a later layer sets it to `[]`, the reviewer before landing falls back to `workflow.purpose_crews.review`. A config without the key behaves as before. A review admission records the layer of whichever key supplied its crew as `crew_source`.

Before-PR and before-landing review refuse to start while neither key names a crew. The refusal names both keys.

### See the effective pool

`orbit config show --all` prints the effective pool on the before-PR and before-landing lines, with the key and layer it came from. When the pool is the fallback, the line says `workflow.purpose_crews.pre_landing_review is unset`.

`--json` carries the pool as `review.before_pr.crews`, `crew_source` and `crew_key`. The after-landing pool is `review.after_landing.crews` and `crew_source`. The dashboard's Config tab shows both pools on the review-layer steps.

### When no review crew can run

This hold applies to the after-landing review tasks. The pool may have no positive-weight member that can run under the definition's `os:` tags, because each excluded member's executor declares a `host_os` outside them. The claimed batch is then held, and the consumer records one `crew_os_ineligible` stall instead of an error per tick.

The stall names the definition, the pool key, each excluded crew with its executor and `host_os`, and the tags. Find it here:

- `orbit auto-task show delivery-code-review` prints it, and `--json` carries it as `automation.state.stall.crew_hold`.
- `orbit doctor`, `orbit config show` and the dashboard Config tab report it as an after-landing problem.

Every tick re-reads the configuration. Once the pool or the tags admit a positive-weight crew that can run under the `os:` tags, the stall clears and that tick mints the held batch. No operator recovery is needed. While a model is refused, the crew's model must also not be refused on this host and account.

One case differs. If the held batch is a retry (attempt 2 or later) whose deadline passed while it was held, that tick marks the retry `exhausted` with reason `retry_deadline_expired` and mints nothing. `orbit auto-task recover <name> --reissue-action --reason <why>` reissues it over the same frozen obligations. A batch an earlier release left claimed with no action after its mint failed is minted the same way on the next tick.

### When a provider refuses a model

The same hold applies when all of a pool's members are excluded because this host's provider account was verified to be refused their model (Muse and Antigravity report this).

- A failed owner-local implementation run on this host, for any task, records the exact requested model and provider account.
- For 12 hours, a newly minted review batch skips every pool member carrying that model on that account. It draws by weight and cross-implementer preference among the rest.
- With none left, the stall names each crew's model (`crew_hold.model_refused`) with when the refusal lapses. The frozen batch and cursor stay put.
- A newer verified success of the model on that host and account, or the 12-hour expiry, releases the hold.

A different host or provider account, claimed follower evidence, generic authentication errors and a successful response that quotes the refusal never exclude a model. Explicit task crews and the drain allowlist are unaffected.

## Check after-landing review

After-landing review is the `delivery-code-review` auto-task's `enabled` flag, not a config key. Switch it with `orbit auto-task enable|disable delivery-code-review`.

Four surfaces report all three review switches with their source. They give minutes for the first two and the next batch due for after-landing:

- `orbit config show --all`, and the `review` object in `--json`;
- `orbit doctor`'s `review` check;
- the dashboard Config tab;
- `orbit.drain.probe`.

The default text view of `orbit config show` already prints the `review.*` rows and omits that summary.

### What the doctor check reports

The `review` check names the commit observed against `origin/<branch>`. It fails once the oldest unobserved first-parent commit has waited the batch's `max_wait_minutes`, even if the tracking tip is recent.

Doctor and auto-task inspection read the existing tracking ref without fetching. With no origin they read the local branch, and a missing tracking ref leaves verification unknown. Delivery evaluation fetches, and defers on a fetch failure without spending a coverage retry.

### When a batch counts as reviewed

A batch counts as reviewed only on [per-delivery evidence](../design/automation-triggers/references/operations.md#evidence-submission). The evidence's examined and skipped paths must match each delivery's frozen diff. It must come from a review task whose agent persisted its own execution summary. Otherwise the batch stays owed with a typed reason.

A landing on a base that moved after review is covered too, labelled `rebased_clean`. This needs both of these:

- The landed PR's head is the reviewed candidate.
- A conflict-free merge of that change onto the new base reproduces the landed tree exactly. See [review gate §7](../design/review-gate/2_design.md#7-delivery-coverage).

Any other base change, a head pushed after review, or a conflicting base stays an ordinary obligation.

### Set the crew for the review tasks

The review tasks the auto-task mints carry `workflow.purpose_crews.review` when that key is set, whatever crew the definition names. The definition's crew takes effect while the key is unset.

`orbit auto-task update delivery-code-review --crew <crew>` stores the crew but prints a warning that the pool replaces it. `orbit auto-task show` prints the same note, as `crew_overridden` in `--json`.

## Skip review for light delivery

A candidate skips agent review when all three hold:

- All its tasks carry `skip-review`.
- None carries `security-state-review`.
- All changed paths match `workflow.light_delivery_paths`.

The gate records `skip_review_light_delivery`, and the after-landing sampler excludes the landing. See [light delivery](04-workflow-tags.md#light-delivery-skip-review-and-skip-validation).

## Review with local-only delivery

Before-PR and before-landing review need a PR, so both are refused for local-only delivery. See [captured timing](../design/review-gate/2_design.md#2-captured-timing). A workspace that uses local delivery with either on sees this:

- `orbit doctor`'s `review` check names the deciding layer, as `review.timing = before_pr (global)` or `(workspace)`. It also names the remedy: ship through the PR route, or set `review.timing = off` for local delivery.
- Readiness reports otherwise eligible local tasks as `eligible: false`, with `reason` `local_route_before_pr` or `local_route_before_landing` and the layer in `detail`.
- The local drain withholds those tasks before spawning delivery. Earlier per-task exclusions keep their own reasons.

A workspace `timing = "off"` clears the hold. Direct `task_local_pipeline` admission still fails closed whenever its captured policy enables before-PR review.

## Owed host evidence

Some checks run only on one OS, so a claimed leaf on another OS cannot run them. A Linux CodeQL run needs Linux extraction, and a sandbox test needs its own host's sandbox. A `[[review.host_evidence]]` rule says which checks a leaf owes and who fulfils them. A rule Orbit could never fulfil fails load.

Each rule has these fields:

| Field | Meaning |
|---|---|
| `kind` | `codeql` or `host_sandbox_test`. |
| `name` | The rule's name. Required. |
| `paths` | At least one workspace-relative glob. `*` stays within one path component and `**` spans components. |
| `tags` | Optional, since Orbit 0.51.0. Task tags that make the rule owed. |
| `os` | `linux` or `macos`. |
| `command` | The exact command. Required. |
| `artifact` | A relative `.json` path for the result, never starting with `./`, unique across rules. |
| `hosted_check` | Optional, `linux` `codeql` rules only. See [Let a hosted check stand in for the run](#let-a-hosted-check-stand-in-for-the-run). |

### What fails the load

- A missing `name` or `command`, an empty `paths` list, or a glob that does not compile.
- A `host_sandbox_test` command that is not a focused cargo form: `cargo test -p <crate> --test <target> [<filter>]` or `cargo test -p <crate> --lib [<filter>]`.
- A rule naming an owner required-validation command. Such a command is admitted only at settlement, against the owner's captured `workflow.required_validation_commands`.

### When a rule is owed

A rule is owed when the candidate changes a path matching `paths`. When `tags` is set, it is also owed when the claimed task carries any listed tag, whatever paths it changed.

Tags compare case-insensitively after trimming. An empty or blank tag fails load.

For example, `tags = ["security", "security-review"]` on a Linux `codeql` rule makes a security-tagged task claimed on macOS owe the Linux run, even when it changes only a JavaScript manifest. The implementer records the command `not_run`, and the review holds for the owner's run.

A rule without `tags` is sent to followers in its older shape. Adding the field changes the distributed-drain protocol fingerprint, so a follower on an older build refuses with `protocol_skew` before it can claim. Keep rules path-only, or upgrade every follower to 0.51.0 or later.

So the CodeQL rule in [Set up a CodeQL rule](#set-up-a-codeql-rule), with those tags, is owed by a macOS follower that changes a `.rs` file, or that works a `security`-tagged task. A Linux follower owes nothing for it.

### Who fulfils a rule

- A `codeql` rule is owed on a host of another OS and fulfilled by the owner on `os`.
- A `host_sandbox_test` rule is owed on a host of `os`. That host runs it outside the agent sandbox at settlement, so its command must be one settlement admits. A held `linux` rule the leaf could not run is fulfilled by a Linux owner whose host can create namespaces.
- The owner captures the rules on each claim, and the follower runs that captured contract, never its own settings.
- The implementer records an owed command `not_run` with the reason, such as the platform refusal, and hands off. The missing run is not a failure.
- The reviewer names the requirement in its owed evidence, records it `not_run` and never attempts it. A verdict whose only gaps are owed checks holds for them instead of blocking.

The owner's host then fulfils the hold. It runs the admitted command fresh: CodeQL through Bubblewrap namespaces in a standalone checkout of the held commit, a sandbox test outside the agent sandbox in a fresh detached worktree. It attaches the result at the rule's `artifact` path, with a log. Receipt sends the task back for a fresh review, which checks the evidence.

A complete CodeQL run whose SARIF has findings is a verdict on the candidate, not evidence. It does not wait under the hold.

### Set up a CodeQL rule

The [CodeQL runbook](../runbooks/RB-04-codeql-local.md#non-linux-hosts) gives the rule. It uses `kind = "codeql"`, `paths = ["**/*.rs"]`, `os = "linux"`, `command = "scripts/codeql-rust-local.sh …"` and `artifact = "evidence/codeql-rust-linux.json"`. Add `hosted_check` only where a hosted job runs that command.

The built-in fulfilment runs only that script, with optional `--ram` and `--toolchain` and one query selector. A custom `codeql` command still loads, and that fulfilment does not run it. To set it up:

1. Obtain the script from <https://raw.githubusercontent.com/constellation-works/orbit/v0.54.0/scripts/codeql-rust-local.sh> and save it at `scripts/codeql-rust-local.sh` in the workspace.
2. Make it executable with `chmod +x scripts/codeql-rust-local.sh`, and commit it as mode 100755. The fulfilment executes that path directly, so a copy saved without the executable bit cannot run.
3. Commit `.github/codeql/codeql-config.yml` too. Without it the script exits 1 with `missing CodeQL configuration`, and the fulfilment runs the held commit's checkout. The minimal file is in the [setup reference](../../crates/orbit-core/assets/skills/orbit-setup/references/configuration-review.md).

Design: [owed evidence](../design/review-gate/2_design.md#4-what-the-validation-records-establish-orb-11528-orb-11545).

### Let a hosted check stand in for the run

A `linux` `codeql` rule may add `hosted_check`. It is the pull request check that runs exactly its `command` on every candidate, named as the forge reports it: `CodeQL / Analyze (rust)`, or the check's own name.

Declare it only for a check that really runs the rule's command. Orbit compares the name, not the queries the job runs. Any other kind or OS with `hosted_check`, or an empty one, fails load. Without `hosted_check`, for a custom query or a workspace with no hosted CodeQL, the requirement holds the review like any other owed check.

On a before-landing review on a claim host of another known OS, such as macOS, the requirement is owed to the owner (`owner_owed_evidence`) instead of holding the review. Owner acceptance refuses a certificate that owes it any check its captured rules did not declare that way.

The owner's landing merges the pull request only after that check reports an explicit success on the reviewed head: a CheckRun `SUCCESS` or a StatusContext `SUCCESS`. It waits while the check is absent, still running, or completed without a success (`SKIPPED` or `NEUTRAL`). Branch protection's own reading of a skipped or neutral required check is unchanged.

### When the hosted check fails

Landing recovers or stops as for any failed pull request check. The cases below are for a failure on a pull request the owner is landing.

- **Failure inherited from the base.** Landing updates the branch. The owner waits within the landing deadline for a newer passing base, up to three updates per handoff.
- **Logged infrastructure or transient failure.** This uses the configured per-PR-head `workflow.ci_infrastructure_retry.max_attempts` budget (default 3) and its exponential backoff. It applies when the complete authenticated failed-job set is eligible. A candidate failure in the set vetoes that shared action.
- **Flaky failure, or a set transient solely because jobs concluded `cancelled` or `timed_out`.** It keeps one shared rerun.
- **Untouched-path failure.** A successful same-check push run on the accepted base ancestry authorizes one rerun of the original `pull_request` run. This base run may predate the candidate failure. A base pass alone does not attribute the failure to the candidate.
- **Set with no cause evidence.** It has no aggregate, no changed-file citation, and no transient, inherited, unknown or inconclusive job. An eligible set on a head with no prior rerun first gets one classification rerun on the unchanged head. A repeated candidate failure returns the task to the backlog.
- **Other candidate failures and inherited failures.** Candidate failures keep their requeue route. Inherited failures keep their base update and wait route.
- **Other failure classes with unreadable retry evidence.** They stop in review naming the read failure.

The changed-file comparison treats a rename as a deletion and an addition.

#### What counts as transient

A required check whose only unsuccessful jobs concluded `cancelled` or `timed_out` is transient from that conclusion, even when the job log cannot be read. An aggregator whose log is only a `ci-await` of those conclusions, or only a `ci-await` timeout, counts the same way. A job that concluded `failure` keeps log classification, and a mixed failure is not reduced to this set.

When that single rerun is already spent and the set is still only those conclusions or a `ci-await` timeout, completion records `required CI jobs keep cancelling or timing out` with the job names. It dispatches no repair agent.

#### The rerun itself

Orbit runs `gh run rerun <id> --failed`. GitHub retains the original event's `GITHUB_SHA` and `GITHUB_REF`. Orbit CI's candidate-build jobs explicitly check out the PR head rather than a merge with the current base.

A passing rerun clears the failure. The same signature failing again with the passing base result returns the candidate to the backlog for repair. If that retry's evidence cannot be read or authenticated for `max_base_ci_cycles` consecutive polls, a same-check base pass sends a flaky failure to repair, or requeues it once spent.

`ci_check_rerun_reserved` consumes the shared once-per-head budget before sending, and that one reservation covers at most two rerun requests for the same run and attempt. Read the task history after the reservation to tell the outcomes apart. No `ci_check_rerun` and no `ci_check_rerun_send_failed` for the reserved run and attempt means no send outcome was observed — for example a restart before the reply was recorded — so later polls only observe that reservation and send nothing. A `ci_check_rerun_send_failed` entry means that request returned an error with an unknown outcome: its JSON note carries `head`, `pr_number`, `run_id`, `run_attempt`, the send `attempt` number, `failed_at_ms`, and a redacted `error` bounded to 512 bytes. After 60 seconds from that recorded failure, a later poll that still authentically reads the same workflow attempt as completed sends exactly one more request under the same reservation, spending no further budget; before that interval, or once the read shows a higher attempt, it sends nothing and observes instead. An accepted reply instead records `ci_check_rerun`. If the second reply is also lost, landing observes again without another request; if the workflow starts, observations settle the rerun, and if the run stays unchanged through the observation window, landing stops with an unknown outcome and guidance to inspect GitHub before retrying. Later polls send nothing. `auto_fix=false` keeps its conservative manual-repeat hold. No new recovery setting weakens required checks.

#### When base evidence stays incomplete

If untouched-path evidence remains incomplete, landing holds the candidate in review as `delivery_base_checks_pending`. It does so after `max_base_ci_cycles` observation cycles (default 3) or `max_wait_seconds` (default 3600 seconds), whichever comes first.

At the cycle limit, one case reclassifies the failure. A same-check pass on a base-branch push run at a commit containing the candidate's base counts, with no same-check failure there or on the landing tip. The base-suspect failure is then reclassified as candidate (`ci_base_suspect_reclassified`) and requeued instead of held. A hold at the `max_wait_seconds` deadline never reclassifies. See the [distributed drain runbook](../runbooks/RB-39-owner-landing.md).

#### How the planner decides

Both owner completion with `auto_fix=true` and claimed landing use the shared bounded eligible-set planner. It authorizes the workflow-wide action only for a complete authenticated failed-job set of eligible roots and dependency-only waiters. An independent candidate failure vetoes that retry, and uncertain evidence holds.

The generic versioned producer contract authenticates the workflow and the producer's complete event-base source checkout. It also authenticates the workspace-owned `isolated-source-v1` execution promise. The trusted invocation must meet these conditions:

- It excludes ambient imports, shell hooks, configuration and executable search.
- It re-establishes the actual producer bytes after the last candidate operation.

This workspace uses an absolute isolated interpreter and a cleared environment. It runs a raw git byte check before launch, anchored through hash-verified commit and tree objects from the immutable trusted base. That excludes mutable refs, clean filters and replacement-object indirection. Execution uses those verified bytes without reopening the helper path.

Runner, OS and filesystem integrity remain prerequisites. This is no attestation against a compromised runner. Changed, legacy or spoofed sources, an overwritten helper or records grant no dependency-only authority.

See the [eligible-set recovery contract](../design/distributed-drain/2_design.md) and the [operator recovery procedure](../runbooks/RB-39-owner-landing.md).

## How a claimed leaf is reviewed

At claim admission the owner captures `review.timing` as the contract's `before_pr` and `before_landing` flags. When either is on, it also captures a review contract with these parts:

- its version;
- the reviewer crew from `workflow.purpose_crews.pre_landing_review`, else `workflow.purpose_crews.review`. For a pool, one crew is drawn when the owner answers the probe, and the pull that echoes it keeps that crew;
- `review.minutes`;
- `[[review.host_evidence]]`;
- `workflow.required_validation_commands`;
- `review.baseline_commands`.

The follower runs that contract, never its own settings. It needs a matching build and protocol, a before-PR gate and the captured reviewer crew. Without the crew it fails with `before_pr_reviewer_unavailable`, and the implementer's crew is never substituted. Its own `before_pr` is declared for diagnostics only.

The handoff's typed evidence must satisfy the contract: reviewed head and base, reviewer, certificate. It needs a passing required record per captured command and the captured `review.baseline_commands` unchanged. If the owner's current lists no longer match the snapshot, acceptance fails closed with fresh-claim guidance.

Protocol revision 8 carries the list. An explicit `[]` means no required checks, and a contract without the field is refused.

A claim on a machine listed in `review.before_landing_hosts` captures `before_landing` on while the owner's own `review.timing` is not `before_landing`. `before_pr` stays off for it.

Under `before_landing` the leaf reviews its own PR after `pr_open`, merges nothing, and hands off evidence for the head it settled. Evidence of the other timing or another head is refused. After-landing review stays owner-side and does not refuse a pull. Wire contract and refusal codes: [`orbit.task.pull` spec](../design/distributed-drain/specs/task-pull.md).

<a id="completionhold--keep-risky-completions-in-review"></a>

## Keep risky completions in review

`--complete` lets a run merge its pull request and move the task to `done` with nobody looking. It is a flag on `orbit run ship --complete` and `orbit run auto --complete`, and the dashboard and the desktop drain offer the same. Under `workflow.distributed_completion = "done"`, an owner lands claimed leaves the same way.

`completion.hold` is an ordered list of rules that keep such a task in `review` instead, so a person approves it. A rule can only lower a granted `done` to `review`. It never grants completion, which stays an explicit per-invocation authorization. A run without `--complete` is unchanged.

| Key | Default | Description |
|---|---|---|
| `completion.hold` | `[]` | Ordered `[[completion.hold]]` tables. Each sets at least one of the fields below, plus an optional `name` that labels the rule in the hold record. A workspace list replaces the global one. |

| Field | Matches |
|---|---|
| `paths` | Globs matched against the files the delivery changes. A `!`-prefixed glob excludes. |
| `complexity_at_least` | A complexity of `low`, `medium`, `hard` or `xhard` or above. |
| `types` | `feature`, `bug`, `refactor` or `chore`. |
| `tags` | Task tags, compared case-insensitively. |

### How rules match

A rule holds when **any** of its fields matches. Write one rule per reason so each hold names it. Rules are checked in order, and the first match is recorded.

`paths` reads the real delivery diff, never the task's declared `context_files`. For a pull request that is `git diff <base>...<published head>` in the run's worktree, the files the forge shows. For a local or claimed candidate it is the same merge-base diff against its base. When that diff cannot be read, a rule with `paths` holds rather than let an unchecked change land.

### What a hold does

- `pr_complete` decides the hold before it merges anything. That includes after a conflict rebase or a final-recovery resume, which run `pr_complete` again on the new head.
- The decision is re-evaluated against the actual candidate at every merge request. A repaired head the run adopts or publishes, and any refreshed head, is held on its own diff even when the original push checkpoint matched nothing.
- The pull request stays open and ready, and the task stays in `review`, exactly as a run without `--complete` leaves them. With `--auto-fix` the run still watches and repairs the pull request as it would without `--complete`, and never merges it.
- The task gets a comment naming the rule and saying a person has to review it. It also gets a `completion_held` history entry whose note names the rule and the match, for example `held for review: paths .github/workflows/** matched .github/workflows/ci.yml (rule ci-workflows)`. The comment leaves the match to the `completion_hold` field.
- `orbit task show` prints the hold as `Completion Hold:`. The JSON record carries it as `completion_hold` while the task is still in review. It has `rule`, `field`, `pattern`, `matched`, `run_id`, and `matched_task_id` when another task of a bundle matched. The dashboard normally shows it under **Held for review** and records it in task history. For an owner-landing hold on a claimed leaf, the Overview row is hidden only while the current stopped landing is the run named by the hold and Delivery shows that same hold as held for a person. If approval is withdrawn, Delivery shows the withdrawal and the task's current completion hold remains under **Held for review** in Overview, even when the stopped landing and hold name the same run. The independent task-history entry remains visible in either case.
- The `complete_pr` step succeeds. Its output names the tasks in `held_task_ids` with the `completion_hold`. Nothing is completed or reported as failed.
- With `--auto-fix`, the step still watches a held pull request. If that watch ends in a delivery refusal or in a timeout, the step still succeeds as held. Refusals of this kind include a pull request that is a draft or was closed, failed checks the run holds rather than repairs (such as a runner or network failure, check evidence that cannot be read, or failed checks that wait on the base's result), a repair already dispatched for the head, a conflict that no authorized repair is admitted for, and a forge that stays unreachable once the completion deadline has passed with no merge request sent, or after the run has repaired or rebased the branch. The output adds `watch_error`, with the failure's `code` and `message`, and `advice`, which states the hold first. Decide the hold before acting on the watch error.
- An admitted `--auto-fix` check repair still fails the step, so the repair can run. The step's error names the hold first, says that a person must decide the hold before the change can be completed, and then gives the repair handoff.
- Every other failure still fails the step, and the hold is recorded on the task only. Examples are a recoverable rebase conflict, a repair that fails validation, a policy refusal, an exhausted repair budget, and a transient forge read error within the completion deadline.
- The `task_complete` transition itself also refuses a task whose complexity, type or tags match a rule, so no completion route reaches `done` past it.

### Holds on other routes

- **No-diff completion.** A no-diff completion (`no-diff-expected`, already landed) and a final-recovery `complete_no_diff` carry no diff of their own. Only `complexity_at_least`, `types` and `tags` can hold them.
- **Local delivery.** `--mode local --complete` decides the rules in its merge step, against the candidate's diff, before anything lands on the base. A held candidate stays on its branch, is not pushed and is not completed. The run ends with the task in `review`, and the merge step's output names `held_task_ids` with the `completion_hold`.
- **Owner landing of a claimed leaf under `workflow.distributed_completion = "done"`.** The owner decides the rules before it merges the pull request or fast-forwards the landing branch. It uses the accepted candidate's diff and the owner's rules, in the owner's config. An operator's approval of the handoff answers the rules on every path of this landing. Right before its own merge or fast-forward, the owner also stops on an open operator decision and, without that approval, on a recorded completion hold.
- **A held claimed leaf.** The landing attempt stops unmerged and unlanded, with the same comment and `completion_held` record. The landing run ends `held` (`delivery_completion_held`) rather than `failed`, and the task stays in `review`.
- **The `review` policy.** Under the `review` policy the owner landing holds nothing, because a person already approved every landing there.
- **Merged by hand.** A pull request someone merged outside Orbit does not close its task while an operator decision is open, a completion hold is recorded or a rule matches the merged diff, whether a run delivered it, a claim since released did, or nothing Orbit ran did. A blocked task's triage question does not count as such a decision. A security review releases the hold and the rule: the newest independent review verdict on exactly the merged head accepts it with `security_review` true, was recorded before the merge, and Orbit sent no merge of that pull request. The task then closes, recording that the person who merged is not known. Otherwise the operator approves the task, or links the merged head in their own name, which answers a rule and neither of the other two. A link an agent writes answers none of the three, also from a session served with operator authority ([settle merged delivery pull requests](../runbooks/RB-33-settle-merged-delivery-prs.md)).
- **Delivered by somebody else, found by the owner landing.** A candidate the landing job finds already merged, or already on the landing branch, without a merge or push of its own is not completed past a hold. The same holds for a delivery with no diff of its own. An open operator decision stops the landing. Unless an operator approved the handoff, so do a recorded completion hold and a rule that matches the accepted candidate's diff. External-merge settlement then settles a stopped pull request landing, where the bullet above applies. A local candidate has no pull request to settle, so the operator recovers its claim.

### Rule errors

Load fails on any of these:

- an unknown key in a rule;
- a rule that sets nothing;
- a blank `name`, tag or glob;
- a glob that is not a confined relative path, or a `paths` list that only excludes;
- an unknown type;
- a complexity outside `low`, `medium`, `hard`, `xhard`. `unassessed` is also refused.

A typo never silently lets a risky change land.

Only errors found after a rule decodes name the rule by its 1-based position, such as `completion.hold[2]`. These are a rule that sets nothing, a blank `name`, tag or glob, a bad glob, a `paths` list that only excludes, and `complexity_at_least = "unassessed"`. Schema errors name only `completion.hold` and the bad field or value, without a rule position: an unknown key, or an unknown complexity or type value.

### Example rules

The built-in default is no rules (`completion.hold = []`). A workspace that sets no rules inherits the global list; a workspace list replaces the global list, so restate any global rules you want to keep when you add workspace rules. The rules below are an example to adapt; no workspace receives them by default. Their paths name Orbit's own repository, so point them at your layout before you use them. To use a rule, copy it into `<workspace>/.orbit/config.toml`.

To check the rules in effect, run `orbit config show` and read the `completion.hold` row in the Review section. Its state is `default` when no layer sets rules, or names the layer that does.

```toml
# CI workflows (the Homebrew formula is generated by the release workflow's
# bump-homebrew-tap job, so this rule covers it too).
[[completion.hold]]
name = "ci-workflows"
paths = [".github/workflows/**"]

# Release and installer files.
[[completion.hold]]
name = "release-and-installers"
paths = [
  "npm/**",
  "install.sh",
  "server.json",
  "RELEASING.md",
  "scripts/release*",
  "scripts/release/check-installer-pubkey.sh",
  "scripts/release/check_npm_package.py",
  "scripts/release/smoke-npm-install.sh",
]

# Store migrations.
[[completion.hold]]
name = "store-migrations"
paths = [
  "crates/orbit-store/src/driver/sqlite/host/schema/**",
  "crates/orbit-common/src/storage/sqlite/ledger/**",
  "crates/orbit-common/src/storage/compatibility.rs",
  "crates/orbit-store/src/driver/file/task_bundle/migrations.rs",
  "crates/orbit-common/src/migration/**",
  "crates/orbit-core/src/bootstrap/task_migration.rs",
  "crates/orbit-search/src/lexical/migration.rs",
]

# Sandbox and credential code.
[[completion.hold]]
name = "sandbox-and-credentials"
paths = [
  "crates/orbit-exec/src/sandbox.rs",
  "crates/orbit-exec/src/linux_sandbox/**",
  "crates/orbit-exec/src/linux_landlock/**",
  "crates/orbit-exec/src/macos_sandbox/**",
  "crates/orbit-exec/src/build_sandbox/**",
  "crates/orbit-exec/src/credential_paths.rs",
  "crates/orbit-common/src/security/**",
  "crates/orbit-core/src/adapter/engine_host/actions/sandbox/**",
  "crates/orbit-core/src/app/run/pipeline/claude_credential.rs",
  "crates/orbit-core/src/app/plugin/secret.rs",
  "crates/orbit-runtime/src/host/exec/git_sandbox.rs",
  "crates/orbit-runtime/src/host/plugin/sandbox_mask.rs",
  "crates/orbit-runtime/src/host/plugin/secrets.rs",
]

# The hardest tasks.
[[completion.hold]]
name = "xhard"
complexity_at_least = "xhard"
```

If you set rules, start strict and loosen with evidence: drop a rule once its held tasks are routinely approved unchanged. Design: [completion holds](../design/review-gate/2_design.md#61-completion-holds-orb-23322).

## Release a held task

Approve a held task as any task in review. Merge the pull request if it is still open, or land the local candidate. Then run `orbit task update <id> --approve` (`review -> done`), or approve it in the dashboard. If nothing landed, the command needs `--lands-nothing <reason>` and the dashboard asks first.

A held claimed leaf is the exception: its handed-off claim is still open and refuses approval. After the merge, run `orbit task settle-merged <id>` on the owner. For a local candidate, or if that refuses, run `orbit task recover-claim <claim-id> --phase handed_off --status done --reason <reason> --request <key>`, with the claim ID from the task's `pulled_by` history entry ([details](30-validation-holds.md#delivery_completion_held)).

Retrying the same `--complete` run or owner landing re-decides the rules, so it holds again until the change or the rules change.

## Unmet criteria hold

`--complete` also keeps a task in `review` when its implementer handed off an acceptance criterion unmet or only partly met, unless observed pipeline evidence discharges every reported partial (or an operator approval/merge exemption applies). This needs no configuration.

### How the hold is recorded

The implementer names each such criterion in its handoff's `unmet_criteria`, as `[{"criterion": N, "status": "unmet"|"partial", "reason": ...}]`, optionally adding `"owed_to": "required_checks"|"bubblewrap_tests"|"merged"|"base_ci"` on a `partial` entry. An entry owed to `base_ci` also [says which proof it needs](#say-which-base-ci-proof-a-criterion-owes). The implement step records the list on the task as an `unmet_criteria_reported` history entry.

When completion runs on a route that does not discharge every reported criterion — or when the newest report cannot be read — the task stays in `review` and is not completed, and its dependents stay ineligible:

- `task_complete` (local fast-forward delivery) and no-diff or already-landed `pr_complete` observe no post-handoff evidence, so every reported criterion holds there.
- `pr_complete` on a merged PR observes `merged`, and `required_checks` when owed and a fresh read shows every required check passed on the merged head (with skipped or neutral checks counting only when complete history shows they never failed there). It also observes `bubblewrap_tests` when hosted Linux CI proves the deferred tests on that head and all required checks explicitly passed. It discharges matching partials and holds only the remaining criteria.
- A confirmed batch PR merge (`git_merge` `pr_merge`) observes `merged`. When its Bubblewrap preflight succeeds on the head it merges, it also observes `bubblewrap_tests` and `required_checks`; it does not observe `base_ci`.

The task gets a comment and an `unmet_criteria_held` history entry naming the run and each remaining criterion (or the unreadability reason). For example: `held for review: the implementer of run jrun-… handed off criterion 4 partial`. The step output lists the task in `unmet_criteria_task_ids`.

A task that also still owes a post-deploy criterion gets the same hold record, and outstanding post-deploy criteria independently keep the task in `review` even when observed pipeline evidence discharges every reported `unmet_criteria` partial.

- `task_complete` lists a task with both holds in both `owed_task_ids` and `unmet_criteria_task_ids`.
- The `pr_complete` step output omits `owed_task_ids` and lists unmet-criteria holds in `unmet_criteria_task_ids` (and pipeline-met partials in `criteria_met_by_pipeline_task_ids`).
- A `git_merge` batch merge records both the pipeline-met partials and any remaining hold too. Its step output names neither field.

### Which report decides

The newest report decides. A later implementer handoff that reports every criterion met records an empty report and clears the hold. A fresh run that reuses the candidate without implementing again keeps it. An unreadable newest report holds too, and observed pipeline evidence never clears an unreadable report.

A claimed leaf cannot write its owner's task history. Its typed handoff carries `unmet_criteria`, and the owner records it as the task's `unmet_criteria_reported` entry when it accepts the handoff.

- An explicit all-met handoff carries `unmet_criteria: []` and clears an earlier report the same way.
- A legacy handoff, or a candidate reuse, that omits `unmet_criteria` preserves any active or unreadable prior report.

### What else the hold stops

The hold also governs `orbit.workflow` action `land` (operator authority, or a resident cycle holding `merge`; MCP and `orbit tool run` only), owner auto-landing, external-merge settlement and claimed owner landing, according to the evidence each route actually observes:

- **`orbit.workflow` action `land`, before it sends a merge,** refuses while a completion hold is recorded, an operator decision is open or a rule matches the head, for the task and for every other task its newest delivery run carried. The operator's own link of that head answers the rules for the linked task alone. Owner auto-landing asks the same right before it sends.
- **`orbit.workflow` action `land` and owner auto-landing** anticipate `required_checks`, `merged` and the reported `bubblewrap_tests` during candidate selection, so a task whose only partials are owed to them (with a readable report and no post-deploy hold) is not refused before merging. Before merging, they verify any owed Bubblewrap tests and all required checks (from rulesets and classic branch protection together) on the current PR head, refusing to merge while any required check is failed, pending, unreported, inconclusive (skipped or neutral) or unreadable, even when `enforce_admins` is false; after merging, they settle with the evidence actually observed (`merged`, plus `bubblewrap_tests` when verified, and `required_checks` when at least one required check passed and none failed, is pending, went unreported or is inconclusive). The already-merged path of `orbit.workflow` action `land` does not fetch fresh checks; see ordinary external-merge settlement below for how it uses any checks previously recorded by a native Orbit landing. Any other criterion, unobserved evidence or an unreadable report refuses before merge (or leaves the task in `review` if checks went unobserved after merge).
- **Ordinary external-merge settlement** (unclaimed tasks and rescued claims after recovery) observes `merged` once the merge is verified. For a verified external merge with no recorded check evidence matching it, settlement observes `merged` only (never `required_checks` or `base_ci`). Some settlements are different: an interrupted native completion, a pull request a requeue preserved for a `backlog` task, an [authenticated replacement](../runbooks/RB-33-settle-merged-delivery-prs.md#recover-a-changed-publication) and a pull request [linked by hand](../runbooks/RB-33-settle-merged-delivery-prs.md#a-pull-request-you-opened-by-hand) read the merged head's checks, so they can also observe `required_checks` and `bubblewrap_tests`. On a retry of a native Orbit merge, settlement can also use persisted pre-merge required-check and Bubblewrap test evidence, but only when it is bound to the same pull request, head and merge commit; missing or mismatched observations do not discharge either kind. A task whose only partials are owed to `merged` settles to `done` unless an independent hold (such as outstanding post-deploy criteria) still applies. When another criterion keeps an ordinary task held and post-deploy criteria are all met, verifying the merge still records any `merged`-owed partial in `unmet_criteria_met_by_pipeline` once per merge and keeps the task in its current status naming only the remaining criteria.
- **Stopped `handed_off` claim settlement** (the landing stopped and the handoff still holds completion authority) first verifies that the merge delivered the accepted candidate. It then observes the kinds the report owes: `merged`, and `required_checks` or `bubblewrap_tests` read fresh from the merged head's checks. Those checks are read only when the report owes one of the two. The write that ends the claim weighs the report as it stands at that moment, so a report that changed after the read is judged as changed. It settles only when nothing remains, and then records the partials in `unmet_criteria_met_by_pipeline`. Otherwise nothing is recorded met, the task stays in `review`, and the refusal names the criterion and the missing, skipped or failed check. An open operator decision, a recorded completion hold, a matching `completion.hold` rule and outstanding post-deploy criteria each still hold it. `base_ci` is not observed.
- **Revoked `handed_off` claim settlement** observes no post-handoff evidence and records no criterion met. Any reported criterion (including `owed_to: "merged"`) or an unreadable report refuses settlement and leaves the task in `review`.
- **Claimed owner landing under `workflow.distributed_completion = "done"`** lands the candidate, unless the Bubblewrap preflight in the next bullet refuses its merge. For a PR handoff (ordinary or intent reconciliation), it attaches observed post-handoff evidence (`merged`, `required_checks` when owed and readable, and `bubblewrap_tests` when hosted evidence proves the deferred tests on the merged head with all required checks explicitly passed), records matching partials met in `unmet_criteria_met_by_pipeline`, and completes the task to `done` when none remain and no outstanding post-deploy hold applies. Non-PR owner landings (`LocalCandidate`, `NoDiff`, `AlreadyLanded`) and absent or malformed `post_handoff_evidence` observe no evidence, so the reported criteria that need evidence stay unresolved. The task stays in `review` with the same comment and `unmet_criteria_held` entry while a reported criterion remains: an `unmet` or unowed `partial`, a `partial` owed to evidence the landing did not observe (such as `base_ci`), or an unreadable report. Apart from that preflight, the route and the absence of evidence do not hold the task by themselves: with no criterion or independent hold (such as outstanding post-deploy criteria) left, no evidence is needed and the landing completes to `done`.
- **Bubblewrap preflight before a claimed PR merge.** For a PR handoff without operator approval, a readable newest report that owes `bubblewrap_tests` is checked before the merge request. Orbit sends no merge unless hosted Linux CI passed every named test on the exact head with all required checks explicitly passed, and settling the report with that coverage, `merged` and `required_checks` leaves no criterion held. A refusal leaves the pull request open and writes no `unmet_criteria_held` entry, so it is not the post-merge hold above. An unreadable report is not checked by the preflight. Operator approval skips it.

An operator's own approval of a handoff (`workflow.distributed_completion = "review"` or **Approve for landing**) is the decision the hold waits for. It accepts a shortfall that can be read: it is exempt from the unmet-criteria hold and records no `unmet_criteria_met_by_pipeline` entry, so the landing reaches `done` unless an outstanding post-deploy measurement still holds it in `review`. It does not accept a report nobody can read. Approving a handoff whose newest report is unreadable says so on the approval — the report cannot be read, with the unreadability reason — and the change may still land, but after the merge the task stays in `review` under an `unmet_criteria_held` entry naming the unreadable report, until a person resolves it (a fresh handoff that records a readable report, or follow-up work). The same approval covers a handoff whose landing then stopped and whose accepted work merged outside Orbit: settlement accepts its readable shortfall once the merge and every other hold pass, and an unreadable report still holds there too. An approval that was withdrawn accepts nothing.

### When an operator merges the pull request

One exception applies to external-merge settlement. The task must be an unclaimed `review` task that no authorized completion has held on its current report. That means no `unmet_criteria_held` entry on it, so owner-landed distributed claims and batch completions stay held. Its newest delivery run, single-task or multi-task, must also never have carried completion authority.

The operator's merge of its pull request is then the decision. Settlement ignores the unmet-criteria hold, and the task reaches `done` on the next clock tick unless an independent hold (such as outstanding post-deploy criteria) or unreadable task history still applies.

External settlement preserves the current status of a held `review`, `blocked`, `in-progress`, or eligible preserved `backlog` task.

- For an unclaimed `in-progress` task, continue work.
- For an eligible preserved `backlog` task, start work with `orbit task update <id> --status in-progress`.
- A blocked task must return to work before a later handoff can clear the report.

### Let the pipeline prove a partial criterion

A partial criterion may name the pipeline evidence that proves its rest. Set `owed_to` to `required_checks`, `bubblewrap_tests`, `merged` or `base_ci`. See [kinds and observers](../../crates/orbit-core/assets/skills/orbit/references/task-fields-delivery-criteria.md#unmet-criteria-owed-to-pipeline-evidence).

For `bubblewrap_tests`, give the exact nextest identities in the criterion's `bubblewrap_tests` list. Each identity has the form `binary-id test` and must match a verified nested Bubblewrap deferral from the implementer's validation handoff. Orbit checks that every required check explicitly passed and that hosted Linux CI recorded a pass for every named test on the exact PR head. An omitted test, skip, deferral, or unavailable report keeps the criterion open. Existing native validation and review evidence remain required.

When the completing or landing step observed that evidence on the landed head, it records the criterion met in an `unmet_criteria_met_by_pipeline` history entry. The `pr_complete` step output lists the task in `criteria_met_by_pipeline_task_ids`. The hold then names only the criteria left; when none are left, no `unmet_criteria_held` entry is written, and the task reaches `done` unless an independent hold still applies (outstanding post-deploy criteria, a matching `completion.hold` rule, or unapplied mutation proposals / non-local resolves on settlement).

A partial without `owed_to`, a partial whose evidence was not observed or could not be read, or an unreadable newest report holds as above. No step observes `base_ci` yet, so such a criterion always holds.

#### Say which base CI proof a criterion owes

Choose the kind by what proves the criterion:

- **`required_checks`** when the pull request's CI will prove it. That includes a suite that also fails locally on the unmodified base, and a platform the worker does not have.
- **`base_ci`** only when the criterion is about the merged commit itself.

A handoff that owes `base_ci` must carry a `base_ci` object with one of two scopes:

```json
{"criterion": 4, "status": "partial", "reason": "...", "owed_to": "base_ci",
 "base_ci": {"scope": "all"}}

{"criterion": 2, "status": "partial", "reason": "...", "owed_to": "base_ci",
 "base_ci": {"scope": "tests", "platform": "linux", "tests": ["binary-id module::test"]}}
```

The implement step refuses the handoff, so the implementer can correct it, in these cases. The owner repeats the checks when it accepts a claimed handoff.

- The object is missing, or it appears with another kind.
- `tests` is empty, or an entry is not an exact nextest identity.
- `platform` is not `linux`. No other platform publishes per-test results.
- A named test's path does not appear in the task's acceptance criteria. A criterion that names the path only under a longer binary ID or module path does not count: `other-orbit-web::http_api::friction_writes::shared_reads` does not name `orbit-web::http_api friction_writes::shared_reads`. A different qualified binary ID before the path does not count either: `orbit-cli::cli friction_writes::shared_reads` and `orbit-web::other_api friction_writes::shared_reads` do not name `orbit-web::http_api friction_writes::shared_reads`. A word before the path reads as a qualified binary ID when it is one `package::target` pair that contains `-` or `/`, or whose package is the named binary's. Any other word, such as an earlier test path, leaves the path named: `friction_writes::shared_writes friction_writes::shared_reads` names it. So another package's ID with neither character, such as `store::contracts`, reads as a test path.

A report stored before this object existed stays readable and holds the task, even when all of base CI is green. Orbit does not guess the scope from its reason text. `orbit task settle-merged <id>` answers `scope_missing`, lists the base CI runs it found on the merge commit, and names the command that accepts the shortfall. See [settling a merged delivery](../runbooks/RB-33-settle-merged-delivery-prs.md#a-report-that-owes-base-ci).

### Release a task held on unmet criteria

Read the reasons and decide.

- **Accept the shortfall on an eligible `review` task.** Say so in a comment, then approve with `orbit task update <id> --approve` or in the dashboard. When a handed-off claim still owns the task, recover the claim with `orbit task recover-claim` instead.
- **Follow it up.** File follow-up tasks, or send the task back for more work.
- **Let a resident do it.** A resident cycle holding the `accept_shortfall` right may complete a held task whose delivery has landed and whose held criteria are all partial. It records a reason and a follow-up for each. An unmet criterion stays with you.

A rerun of the same `--complete` run holds again on any remaining criterion until observed pipeline evidence discharges it or a new handoff reports every criterion met.

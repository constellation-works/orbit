---
type: design
summary: "Spec: Check the Merged Result Before Landing"
tags: ["vcs-domain", "landing"]
last_validated: 2026-12-24
created_date: 2026-12-24
---

# Spec: Check the Merged Result Before Landing

**Status: draft. Nothing is built before the operator approves it.** Hosted checks run on a
pull request's own branch. Two pull requests that are green alone can break the base branch
together. This spec has Orbit build the combination just before it merges, and gives a
person who merges by hand the same check.

## What was seen

On `agent-main` between 2026-12-23T00:34Z and 2026-12-24T07:16Z:

| Fact | Count |
| --- | --- |
| Landings | 300, about one every six minutes |
| Duration of a full CI run | 13 minutes at the median, 18 at p90 |
| Base runs replaced by a newer push before they finished | 163 of 300 |
| Landings merged by hand | about 60, one in five |

The base broke twice in one evening. #16106 and #16102 each compiled alone and not
together, and their repair #16144 and #16145 then added the same field twice. The first
break came from two hand merges, the second from a hand merge followed by one of Orbit's.
A check that only Orbit's landing makes would have missed the first.

## The check

One operation with one implementation. Its input is a pull request, the exact head `H` and
the base tip `T`.

1. **Need.** If `H` already contains `T`, the hosted checks ran on the result. If every path
   that changed on the base since the merge base matches the skip list, nothing the commands
   read has moved. Both answer `not_needed` and name the reason.
2. **Tree.** `git merge-tree --write-tree T H` gives the tree a merge would land. A conflict
   ends the check as `conflict`.
3. **Build.** `workflow.merged_result_commands` run on that tree in the check's standing
   worktree, in order. The first failure ends it.
4. **Blame.** After a failure the commands run once more on `T` alone.
5. **Receipt.** `T`, `H`, the tree, the commands, the skip list, the versions of toolchain
   and sandbox, start, end and outcome are stored with the log. A later request that agrees
   in all but `T` and `H` reuses a passing receipt.

| Outcome | Meaning |
| --- | --- |
| `passed` | The combination builds. True for this `T` only |
| `not_needed` | The check adds nothing to the hosted checks of `H`. Whether those are green is not its answer |
| `conflict` | There is no combination |
| `failed` | The combination does not build and `T` alone does |
| `base_broken` | `T` alone does not build either; the pull request is not blamed |
| `not_run` | No sandbox, no space, time over. It says nothing about the change |

**Settings.** Both lists are the owner's, never the tree's, and empty by default. An empty
command list keeps today's behavior. `workflow.merged_result_skip_paths` is judged against
the commands: it names only files they do not read. Documents are not safe by their kind.
This repository compiles Markdown, YAML and JSON from `crates/*/assets` into the program, and
a test compiles in a JSON file from `docs/design/plugins/fixtures`. For
`cargo check --workspace --all-targets` the list here would be `docs/**/*.md` and
`website/**`, which no `include_str!`, `include_bytes!` or build script reads (searched on
2026-12-24). A command that runs tests or guards needs a shorter one.

## Confinement

Build scripts and procedural macros of the merged code run during a compile. The commands
run in Orbit's offline build sandbox, which denies by default and has no network.

- **There is no fallback.** The check never runs with the rights of the owner or of the
  person who asked. A sandbox that cannot start gives `not_run`.
- **The child sees** the tree, the toolchain and the dependency cache, all read-only, and
  writes one build folder that holds `CARGO_TARGET_DIR` and `TMPDIR`. Its environment is made
  from nothing, without credentials, with cargo offline and the tree's compiler wrapper off.
- **The dependency cache is filled first**, from the lock file, in the networked phase of the
  same sandbox and never on the host. That step starts outside the tree and names the
  manifest. Cargo then reads the owner's source settings and ignores the tree's
  `.cargo/config.toml`, which could name a program to fetch with (tried with cargo 1.98.1).
  Four things follow:
  - Outside the tree, rustup does not see `rust-toolchain.toml` either. The caller reads that
    file and starts the toolchain's own cargo by its absolute path, in both phases, with the
    toolchain's `bin` folder on `PATH` instead of rustup's proxies. It accepts one file at the
    root that names a **channel** of a strict form: a release number, or `stable`, `beta` or
    `nightly` with an optional date. The folder must lie directly in the owner's toolchains
    folder and must not be one the owner linked there. A `path`, any other form, or a
    toolchain, component or target that is not installed gives `not_run`. Nothing is
    installed.
  - Cargo also reads `config.toml` in its home, which is the cache this step may write. The
    caller writes that file anew, from the owner's settings, before each phase.
  - The networked phase allows port 443 on every address, the owner host included, and all
    UDP. That is accepted, because the step runs no program of the tree and takes its sources
    from the owner.
  - The step knows Cargo only. A repository without a `Cargo.lock` skips it, and its commands
    have to do without a dependency cache.
- **The cache belongs to this check alone**, for the same reason as the build folder: what one
  check writes never reaches a build outside this check.
- **Cache and build folder stay warm between landings.** Both are thrown away after a fetch
  or a check that failed or was broken off. A pull request that is no Orbit delivery gets a
  cache and a build folder of its own, which no landing uses.
- **One standing worktree for each build folder, one tree at a time.** Cargo decides by a
  file's date whether a crate must be built again. If two trees are written before the first
  one is built, the second counts as built already, and a tree that does not compile passes
  (tried with cargo 1.98.1). So no worktree is made for a tree. The next tree, also `T`
  alone after a failure, is written into the standing worktree only after the last build in
  its folder has ended. Git then rewrites exactly the files that differ and removes what the
  tree does not hold. The same trial, done this way, failed the broken tree and passed the
  good one again.
- **The dates are checked, not assumed.** Each build leaves a marker file in its folder when
  it ends, on the same filesystem as the worktree. Every rewritten file must be strictly
  newer than that marker. If one is not, or the worktree is not exactly the tree, the folder
  is thrown away first. A date cannot show a changed file mode, a symbolic link that now
  points to an older file, or a file that a build script reads without declaring it. A tree
  that changes a mode or a link gets a fresh folder; an undeclared file is a fault of the
  build script.
- **A receipt guards against accidents, not against a hostile tree.** A change that is meant
  to deceive the check remains the business of the review.
- **Linux owners only.** On macOS the profile cannot read the developer tools a build script
  needs, and it refuses a step with a network. Until that has a design of its own, a macOS
  owner refuses the setting with that reason.

## A check that waits

A landing cannot hold a job open for a build and a queue, and three of the six merge routes
answer within one call. So waiting belongs to neither. It belongs to a **check request**: one
stored record for each head, with its state (`queued`, `building`, `passed`, `failed`,
`base_broken`, `not_run`), its reason, its place in the queue and the time it began.

- Requests of one repository run one after another, the oldest first.
- **A request follows the tip.** While it stands and the base moves, it is built again for the
  new tip, so a caller who comes back is not too late every time.
- After `base_broken` it waits and is built again when the tip moves.
- After `not_run` it is tried again when the reason is gone, at most three times.
- After two hours (`workflow.merged_result_wait_limit`), or after the third `not_run`, it asks
  the operator to wait on or to stop. It never offers to merge unchecked. When the check
  itself is broken, the operator empties the setting.
- The task, the dashboard and `orbit attention` show the request as waiting. The item waits for
  the operator only once it asks.

## The six routes

They read the base for the last time in two functions:

| Last read | Routes | Slice |
| --- | --- | --- |
| `confirm_merge_base` (engine) | Owner landing, native completion, batch merge | 3 |
| `confirm_forge_merge_base` (core) | `orbit.workflow.land`, the sweep's merge, an operator's answer that lands a blocked handoff | 4 |

Both call one new function with the tip they read. It answers with a receipt for that tip, or
it opens a request and refuses with `merged_result_pending`. A merge request to the forge
carries the receipt, so a route that never asked cannot send one.

- **Owner landing and completion** end their run with that refusal. When the request passes,
  the sweep starts the landing again. Such a stop does not count against the landing's
  attempts.
- **`orbit.workflow.land` and the sweep** send nothing and come back.
- **An operator's answer** is kept for the exact head it was given for, and it is no blind
  order. When the request passes, required checks, holds, scope and the task's status are read
  again. Any change sends the question back. While it waits, the question shows the answer and
  offers to take it back.
- **`failed` and `conflict`** stop as a repairable refusal.
- **After the merge** the landed tree is compared with the checked one. A difference is
  recorded and raised as attention: something else landed in between, or, when the merge's
  parent is `T`, the forge merged differently.

The local fast-forward landing moves a base without a pull request and is outside this design.

## What exists and what is new

Every part this page takes from Orbit, read at its home on 2026-12-24:

| Part | Today | Here |
| --- | --- | --- |
| Offline build sandbox, `run_build_phase` | Runs a plugin's install-time build with a writable cargo home for each build. No test has run cargo in it. A sandbox that cannot start returns an exit code like a failed compile; a missing readable root is skipped silently | New caller. It checks every root first and runs a known command in the sandbox before the build, so that `not_run` and `failed` differ |
| `workflow.post_sync_check_commands` | Runs after Orbit has rebased a branch, without a sandbox | Untouched. It covers the branch, this check the base that moved afterwards |
| Build budget, `scripts/build-budget.py` | A script of this repository; Orbit's own code reads its settings and takes no slot. Inside the sandbox its lock folder is out of reach | New: the caller takes a slot by the same locks before it starts the sandbox, and lowers the priority |
| Red-base hold, `baseline_hold.rs` | Sends a task back to the backlog, accepts only required or baseline commands, runs them without a sandbox, files a repair task | **Not used.** `base_broken` is a state of the request. The base's own CI files the repair, as today |
| Waiting gate, `LandingWaitGate` | Evidence of a landing that has stopped, tried again after 1, 2 and 4 minutes and at most four times for all reasons together | **Not used.** The check request is a record of its own |
| Repairable refusal | Reserves one repair round for the task; the round starts by bringing the branch onto the base | As it is, with two new reasons |
| Landing conflict | Reported by the forge | As it is; the check only finds it earlier |
| `orbit attention` | Kinds with a typed `awaits` | One new kind |
| `orbit.workflow.land` | Operator only; waits at most 90 seconds | Same rights; new refusal |

## A merge by hand

```sh
orbit landing check <pull-request>...
orbit landing merge <pull-request> --head <sha>
```

Both run on the owner host, where the sandbox, the folders and the receipts are.

`check` sends nothing to the forge. It prints the outcome, the head, the tip and the tree.
With several numbers it builds them together, in the order given. For a pull request that has
merged it says whether the landed tree is the one that was checked.

`merge` takes one exact head. It confirms that the head is unchanged and the required checks
are green, needs a receipt for the tip of that moment, sends one merge pinned to that head and
compares the landed tree.

**Neither verb gives anybody a right to merge.** Each gets its own row in the authorization
table:

| Verb | Who | Why |
| --- | --- | --- |
| `check` | Agent and operator; refused when the call carries a run's scope | It runs merged code confined and uses build time; it changes nothing on the forge |
| `merge` | The operator only, like `orbit.workflow.land` | It merges |

- A receipt says that a tree builds. It is never leave to merge, whoever asked for it.
- A pull request that belongs to an Orbit delivery goes through the path of
  `orbit.workflow.land`. Its holds stay holds, and its task settles as it does there.
- When Orbit talks to the forge as a GitHub App, a merge uses the App's token and not the
  caller's. There `merge` refuses a pull request that is no Orbit delivery.
- A forge bypass is never used.

A seat that may merge by hand today, with its own forge credential, runs `check`, merges
exactly that head as before, and runs `check` once more on the merged pull request. Until the
verb exists, whoever merges by hand compiles the merge on the current tip first and compares
the landed tree afterwards.

## Cost and an end

A warm `cargo check` of this repository takes one to three minutes on a free machine. That is
the experience of about a dozen hand merges, not a measurement. At 230 landings a day it adds
up to between four and twelve hours of building; a failed check costs a second build.

The build folder keeps its use this way: only the crates whose files differ between two
trees are built again, and what depends on them. A change low in the tree of crates still
rebuilds most members, so slice 1 measures the minutes for each check and how many crates
were built. It also counts, from the base's CI of the last four weeks, how many breaks the
check would have caught. If that is not worth the minutes, nothing more is built.

Thirty days after slice 4 is switched on, the operator gets both numbers again. If the median
landing takes more than five minutes longer than before and the check has stopped nothing, the
recommendation is to empty the setting. If it has stopped something and landings wait too
long, the next step is one check for several waiting landings together (slice 5).

## What it does not catch

Two changes that build together and fail a test together. None was seen in the measured
window. The base's own CI still finds one afterwards.

## Alternatives

- **Require branches to be up to date.** Each landing outdates every other branch, and each
  then needs 13 to 18 minutes. That allows 80 to 110 landings a day.
- **The forge's merge queue.** It tests the real combination with the full suite. It also
  refuses the direct merge Orbit sends, so landing would become "enqueue, wait, learn that it
  was thrown out" in the most sensitive code there is. Every landing would wait for one more
  full run. It stays the next step if test failures between changes begin to appear.
- **The same commands with the owner's rights.** Simpler, and wrong: the merged code would run
  beside the owner's credentials.

## Slices

| Slice | What lands | Changes how something is merged |
| --- | --- | --- |
| 1 | The check on a Linux owner with its sandbox caller, cache and receipt; `orbit landing check`, one at a time; both numbers | No |
| 2 | `orbit landing merge` with its authorization row | Yes, for a merge by hand |
| 3 | The check request with queue, build slot, limit and attention; the three routes of the engine | Yes, when commands are configured |
| 4 | The three routes of the core | Yes, when commands are configured |
| 5 | One check for several waiting landings, if the numbers ask for it | Yes, when commands are configured |

The setting is offered to users only when slice 4 has landed, so that it never covers half of
the routes. Each slice needs a security review and the operator's approval before it lands.
Slice 2 stands alone, and the others do not wait for it.

### Proof

Slice 1:

- The two breaks of that evening, rebuilt as fixtures: each half passes alone, the combination
  is `failed`.
- A build script in the tree tries to read a credential, to reach the network and to write
  outside the build folder. All three fail.
- A tree that does not compile, prepared before a good one has been built, is `failed`; so is
  one that follows a good one in the same build folder. The scenario passes wrongly when each
  tree gets a worktree of its own. Equal dates give a fresh folder.
- Without a sandbox, or with a missing toolchain or cache, the outcome is `not_run`, and
  nothing of the tree has run.
- A compiler wrapper, a credential provider or a fetch program named by the tree does not run,
  on the host or in the sandbox.
- A toolchain file that names a path, a channel with a slash, or a component that is not
  installed: `not_run`, and nothing was fetched or started. A `config.toml` left in the cache
  by an earlier check has no effect.
- What one check writes into its cache reaches no build outside this check. A failed or
  broken-off check leaves no folder behind.
- A base that moved only in a `mod.rs`, a `Cargo.toml` or an asset that is compiled in is
  built, with the empty skip list and with the one for this repository.
- A managed run is refused `check`.

Later slices:

- An agent and a managed run are refused `merge`; in App mode so is a pull request without a
  delivery.
- Each of the six routes is refused without a receipt, by a test for each route.
- The tip moves during the build: nothing is merged on the old receipt, the request follows,
  and the landing's four attempts are not used up.
- An operator's kept answer merges nothing after a check turned red, a hold was added or the
  answer was taken back.
- A broken base blames no pull request and sends no task back to the backlog.
- A third `not_run` ends in the same question as the time limit.
- With no commands configured, every landing route sends the same requests as before.

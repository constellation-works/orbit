---
type: design
summary: "Spec: Check the Merged Result Before Landing"
tags: ["vcs-domain", "landing"]
last_validated: 2026-12-24
created_date: 2026-12-24
---

# Spec: Check the Merged Result Before Landing

**Status: draft. Nothing is built before the operator approves it.** Hosted checks run on a pull request's own branch. Two
pull requests that are green alone can break the base branch together. This spec has Orbit
build the combination just before it merges, and gives a person who merges by hand the
same check.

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

One operation, **merged-result check**, with one implementation and two callers. Its input
is a pull request, the exact head `H` and the base tip `T`.

1. **Need.** If `H` already contains `T`, the hosted checks ran on the result. If every
   path that changed on the base since the merge base matches
   `workflow.merged_result_skip_paths`, nothing that the build reads has moved. Both answer
   `not_needed` and name the reason.
2. **Tree.** `git merge-tree --write-tree T H` gives the tree a merge would land. A
   conflict is the existing landing conflict.
3. **Build.** The tree is checked out in a worktree of its own and
   `workflow.merged_result_commands` run there, in order. The first failure ends it.
4. **Receipt.** `T`, `H`, the tree, the command list, the sandbox, start, end and outcome
   are stored with the log and the versions of toolchain and sandbox. A later request with
   the same tree, commands and versions reuses a passing receipt.

| Outcome | Meaning | What follows |
| --- | --- | --- |
| `passed`, `not_needed` | The combination builds | The merge may go on, for this `T` only |
| `failed` | The combination does not build and `T` alone does | No merge |
| `base_red` | `T` alone does not build either, shown by a second build | The existing red-base hold; the pull request is not blamed |
| `not_run` | No sandbox, no space, time over, host busy | No merge, and no statement about the change |

`workflow.merged_result_skip_paths` is a list of its own and empty by default. It must name
only files that no build reads. `workflow.unlocked_context_paths` does not fit: it says
which files need no lock, and its default holds `mod.rs` and every TOML, the files two
changes collide in most. Documents are not safe by their kind either: this repository
compiles Markdown, YAML and JSON from `crates/*/assets` into the program, and a test
compiles in a JSON file from `docs/design/plugins/fixtures`. For this repository the list
would be `docs/**/*.md` and `website/**`, which no `include_str!`, `include_bytes!` or
build script reads (searched on 2026-12-24). A guard keeps that true. The list holds for a
build only: tests do read some of these files, so commands that run tests need a shorter one.

An empty command list keeps today's behavior. Orbit ships no default, as with
`workflow.post_sync_check_commands`: that check covers a branch Orbit has rebased, and this
one covers the base that moved afterwards.

### The commands run confined

Build scripts and procedural macros of the merged code run during a compile, so the check
is confined more tightly than a worker's build, which has a network, and more tightly than
`workflow.post_sync_check_commands`, which run without a sandbox.

It uses Orbit's offline build sandbox (`run_build_phase`), which denies by default, has no
network and no fallback. Today only the plugin installer calls it, with a cargo home of its
own for each build. The check is a **new caller**:

| It sets | Why |
| --- | --- |
| The tree, the toolchain and the dependency cache as readable roots | Nothing outside them can be read |
| One build folder as the only writable path, with `CARGO_TARGET_DIR` and `TMPDIR` in it | The folder stays warm between checks |
| Cargo's offline mode | A missing dependency is an answer, not a download |
| `ORBIT_COMPILER_CACHE=0` and no compiler wrapper from the tree | The tree under check must not choose what wraps the compiler |
| An environment made from nothing, without credentials | As for a plugin build |

Before the build, a separate step fills the dependency cache from the lock file:

- It runs in the networked phase of the same sandbox (`BuildPhaseNetwork::Https`), never on
  the host, with the cache as its one writable folder and no credentials.
- It uses the owner's source settings, not the tree's. A tree's `.cargo/config.toml` can name
  registries, a credential provider and a program to fetch with. Cargo looks for that file
  from the folder it is started in, so the step starts outside the tree and names the
  manifest (tried with cargo 1.98.1). A repository that needs its own registry names it in
  the owner's configuration.
- The cache belongs to this check alone. It is never the host's cargo home, nor one that
  workers, seats or releases build from: cargo compiles unpacked sources again without
  comparing them with the lock file (tried: an altered file was compiled).
- A pull request without a delivery gets a cache of its own, as it gets its own build
  folder. After a failed or broken-off fetch the cache is thrown away.

Every root is checked to exist first, because the sandbox skips a missing
one without a word.

- **`not_run` and `failed` must differ.** Today a sandbox that cannot start comes back as an
  exit code, like a failed compile. The caller starts a known command in the same sandbox
  first. If that does not run, the outcome is `not_run`.
- **There is no fallback.** The check never runs with the rights of the owner or of the
  person who asked.
- **The owner host must be Linux.** On macOS the profile cannot read the developer tools a
  build script needs, and a step with a network is refused. Until that has a design of its
  own, a macOS owner refuses the setting with that reason.

The commands come from the configuration of the owner, never from the tree under check.

**A receipt guards against accidents, not against a hostile tree.** Merged code can write
into the build folder, and the folder stays for the next check. So the folder is thrown away
after every check that failed or was broken off, and a change that is meant to deceive the
check remains the business of the review. Because `check` takes any pull request, one that is
no Orbit delivery builds in a folder of its own, which no landing ever uses.
Nobody has run cargo in this sandbox yet: the first slice is also that proof.

## Orbit's own landing

Six routes merge a pull request. They read the base for the last time in two functions:

| Last read | Routes | Slice |
| --- | --- | --- |
| `confirm_merge_base` (engine) | Owner landing, native completion, batch merge | 3 |
| `confirm_forge_merge_base` (core) | `orbit.workflow.land`, the sweep's merge, an operator's answer that lands a blocked handoff | 4 |

Both call one new function with the tip they read, and it answers with a receipt for that
tip or a refusal. A merge request carries the receipt, so a route that never asked cannot
send one. The local fast-forward landing moves a base without a pull request and is outside
this design.

- **The tip moves during the build.** The receipt is valid for one `T`. Completion keeps its
  present limit of rereads and checks again within it. Owner landing stops at once today
  when the tip moved. With a build in between that would happen often, so it may check
  again, at most three times in one attempt, and then waits.
- **Routes that answer at once.** The three routes of the second row are one call of at most
  90 seconds, too short for a build and a queue. They start the check, refuse with
  `merged_result_pending` and send nothing. The check they started stays. It follows the tip
  and builds again when the base moves, so a caller who comes back is not too late every
  time. It carries the waiting gate and falls under the wait limit. The sweep comes back on
  its next pass. An operator's answer is kept for the exact head it was given for.
- **A kept answer** is no blind order. When the receipt is there, owner landing's waiting
  path reads everything else again: required checks, holds, scope and the task's status. Any
  change sends the question back to the operator. While it waits, the question shows the
  answer and offers to take it back.
- **After the merge** the landed tree is compared with the checked one. A difference is
  recorded and raised as attention: something else landed in between.
- **`failed`** stops as a repairable refusal. The existing repair brings the base into the
  branch, where the hosted checks show the same error and the repair agent can work on it.

### Waiting is visible and ends

Checks of one repository run one after another, the oldest handoff first, inside the
host's build budget. While a landing waits or builds, it carries the typed waiting gate
`merged_result_pending` with its reason (`queued`, `building`, `host_busy`,
`sandbox_unavailable`), its place in the queue and the time it began. The task, the
dashboard and `orbit attention` show it as waiting.

An attempt that ends as `not_run`, for lack of space, a sandbox or time, goes back into the
queue and keeps its first waiting time. It is tried again when the reason is gone, and at
most three times.

After `workflow.merged_result_wait_limit` (default two hours), or after the third `not_run`,
the item changes to one that waits for the operator and says what stood in the way. It
offers to wait on or to stop the landing. It does not offer to merge unchecked.

## A merge by hand

```sh
orbit landing check <pull-request>...
orbit landing merge <pull-request> --head <sha>
```

Both run on the owner host, where the sandbox, the build folder and the receipts are.

`check` sends nothing to the forge. It prints the outcome, the head, the tip and the tree.
With several numbers it builds them together, in the order given. For a pull request that
has merged it says whether the landed tree is the one that was checked.

`merge` takes one exact head. It confirms that the head is unchanged and the required checks
are green, runs the check on the tip of that moment, sends one merge pinned to that head and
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
exactly that head as before, and runs `check` once more on the merged pull request.

Until these verbs exist, whoever merges by hand compiles the merge on the current tip first
and compares the landed tree afterwards.

## Cost

A warm `cargo check --workspace --all-targets` of this repository takes one to three
minutes on a free machine. That is the experience of about a dozen hand merges, not a
measurement; slice 1 measures it on the owner host. At 230 landings a day it adds up to
between four and twelve hours of building. Three things keep that bearable: one build
folder per repository that stays warm, the shared build budget, and no build when only
documents moved. A failed check costs a second build, of the base alone.

Slice 1 also counts, from the base's CI of the last four weeks, how many breaks the check
would have caught.

**When it goes off again.** If after 30 days the median landing takes more than five minutes
longer than before and the check has stopped nothing, the setting is emptied. If it has
stopped something and landings still wait too long, the next step is one check for several
waiting landings together, not a second build at the same time.

## What it does not catch

Two changes that compile together and fail a test together. None was seen in the measured
window. The base's own CI still finds one afterwards.

## Alternatives

- **Require branches to be up to date.** Each landing outdates every other branch, and
  each then needs 13 to 18 minutes. That allows 80 to 110 landings a day.
- **The forge's merge queue.** It tests the real combination with the full suite. It also
  refuses the direct merge Orbit sends, so landing would become "enqueue, wait, learn that
  it was thrown out" in the most sensitive code there is. Every landing would wait for one
  more full run. It stays the next step if test failures between changes begin to appear.
- **The same commands with the owner's rights.** Simpler, and wrong: the merged code would
  run beside the owner's credentials.

## Slices

| Slice | What lands | Changes how something is merged |
| --- | --- | --- |
| 1 | The check on a Linux owner, its sandbox caller, the receipt and `orbit landing check`; the proof that cargo runs there, and the measurement | No |
| 2 | `orbit landing merge` | Yes, for a merge by hand |
| 3 | The one function, and the three routes of the engine; the waiting gate and the limit | Yes, when commands are configured |
| 4 | The three routes of the core | Yes, when commands are configured |
| 5 | One check for several waiting landings, if the measured wait asks for it | Yes, when commands are configured |

The setting is offered to users only when slice 4 has landed, so that it never covers half
of the routes.

Slices 2 to 5 change how code is merged and slice 1 runs merged code. Each needs a
security review and the operator's approval before it lands.

### Proof each slice needs

- The two breaks of that evening, rebuilt as fixtures: each half passes alone, the
  combination is `failed`, and no merge is sent.
- A build script in the merged tree tries to read a credential, to reach the network and
  to write outside the build folder. All three fail.
- Without a sandbox, or with a missing toolchain or cache, the outcome is `not_run`, and
  nothing of the tree has run.
- A compiler wrapper configured in the tree does not run.
- The tip moves during the build: no merge on the old receipt, and a fourth move waits.
- Each of the six routes is refused without a receipt, by a test for each route.
- An agent and a managed run are refused `merge`; in App mode so is a pull request without a
  delivery.
- A red base blames no pull request.
- A base that moved only in a `mod.rs`, a `Cargo.toml` or an asset that is compiled in is
  built, with the default list and with the one for this repository.
- A failed check and one that was broken off leave no build folder behind, and a check by
  hand of a pull request without a delivery never writes into the folder a landing uses.
- A tree whose `.cargo/config.toml` names a credential provider or a fetch program: neither
  runs, on the host or in the sandbox.
- Sources altered in one check's cache reach no worker, no release and no landing.
- An operator's kept answer merges nothing after a check turned red, a hold was added or the
  answer was taken back.
- The base moves between two calls of `orbit.workflow.land`: the standing check follows, and
  the merge happens within the wait limit.
- A third `not_run` ends in the same question as the time limit.
- With no commands configured, every landing route sends the same requests as before.

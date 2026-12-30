# Changelog

## Unreleased

## 0.64.0 - 2026-12-30

Upgrade the owner and every follower that share work to 0.64.0 together. The store schema (123) and workspace layout (13) do not change, but an older version cannot read some new records.

### Breaking

- **Command names**: `job run`, `routine init --install-clock`, `routine init`, `clock pause`, `experiment create|delete`, `auto-task delete|toggle`, `agents`, `log tail` -> use `run job`, `clock install`, `clock install --dry-run`, `clock disable`, `experiment add|remove`, `auto-task remove|enable|disable`, `agent`, `log`; old names warn for one release ([ORB-42692])
- **Plugin named `agent`**: the name is now reserved -> rename the plugin ([ORB-42692])
- **Reading a task**: `orbit.task.show` without `fields` returns the newest 20 history rows and a short pilot receipt -> request `fields: ["history"]` or `["comments"]` ([ORB-41827])
- **Stopping a shipped review**: agents can no longer switch one off or waive its failed batch -> an operator does it, or approves an `orbit` act ([ORB-42512])
- **Editing a shipped review**: agents may only tighten it or run it more often -> an operator runs `orbit auto-task update <name>` ([ORB-42758])
- **Linked pull requests**: an older version cannot settle a task whose link records the new fields -> upgrade every host before linking this way ([ORB-41497])
- **Resumed source repairs**: an older version cannot read a task repaired after a resume held on file locks -> upgrade every host and do not downgrade ([ORB-42769])
- **Holds on proposals**: taking an approval-hold tag off a proposed task through `orbit tool run`, MCP or an act -> an operator uses `orbit task update` or the dashboard ([ORB-42310])
- **Closing without a landing**: closing a reviewed task with nothing landed fails without a reason -> pass `--lands-nothing "<reason>"` ([ORB-40883])
- **Rust: run failures**: `TaskDecision::RunTransition` gains `failure`, and `MissingLauncher` moves to `orbit_types::task` -> use `..` in patterns and update imports ([ORB-41863])

### Highlights

- **Answer from For you**: The dashboard's For you page says what each answer does, marks whether it can be undone and who recommends it, and takes your answer in place. ([ORB-43250])
- **Where a delivery stands**: A task's Delivery section shows what stands between it and landing. A "Waiting for you" pill, and an optional pull request label, mark work that needs only your approval. ([ORB-42835])
- **GitHub limits hold a delivery**: When GitHub's quota runs out while a pull request is being completed, the delivery is held and can continue after the limit resets. ([ORB-42825])
- **A hold stops the merge**: A hold set on a task while its delivery is running now also keeps it from merging. After you release the hold, a pull request with one task lands on its own; a batch or a local delivery does not continue in this version. Merge it by hand, then approve its tasks. ([ORB-43666])
- **One name per command**: Each command now has a single name, and help pages group commands by what they do. Old names still work for one release and tell you the new one. ([ORB-42692])
- **Closing work that never landed**: Marking a reviewed task done now tells you when nothing landed, and asks for a reason before closing it. ([ORB-40883])
- **Plugin grants cover the code**: A plugin's grant now covers every file in its folder. If a file changes, the plugin stops until you run `orbit plugin enable`. ([ORB-40900])

## 0.63.0 - 2026-12-28

Upgrade the owner and every follower that share work to 0.63.0 together. The store moves from schema 120 to 123 and the workspace layout stays at 13, so 0.62.0 can still read and write a store that has moved. `orbit update` finishes the workspace you run it in. For the others, run `orbit migrate --confirm` in each workspace and then `orbit workspace sync --all` once on each host, so that Orbit's own jobs and auto-tasks match the new version.

A correction to the 0.62.0 notes: `orbit sweep` was not removed. It still runs as another name for `orbit clock tick`. ([ORB-40669])

### Breaking

- **Work that waits for a base build**: a handoff that owes `base_ci` now names the proof it waits for, which 0.62.0 cannot read -> upgrade the owner and every follower together; a custom implementer adds the `base_ci` object ([ORB-40687])
- **Resolving a friction**: a friction id in a task's text no longer resolves it -> add a `resolves` relation to the task ([ORB-40907])
- **`caller_review_policy`**: removed from `orbit.drain.probe` and `orbit.task.pull` -> use `caller_before_pr` ([ORB-41037])
- **Plugins that start Orbit**: since 0.62.0, whose notes left this out, a sandboxed plugin backend that runs `orbit` itself also needs file descriptor 4 -> keep descriptors 3 and 4 open in the backend and its children (GHSA-x4j2-c54h-v36q)
- **Folders named with `*` or `?`**: a workspace, plugin, plugin state or plugin write folder with one of them in its path is refused -> rename or move the folder ([ORB-40633])
- **Rust: task decisions**: `TaskDecision` gains `PrAutoFixAdmitted` and `PrAutoFixOutOfRunStart` -> add an arm for each in an exhaustive match ([ORB-40658])
- **Rust: corrupt task bundles**: `OrbitError::TaskBundleCorrupt` gains `payload_fault` -> set it, or use `..` in a pattern ([ORB-40660])
- **Rust: pull request repair counts**: `pr_auto_fix_attempts`, `pr_auto_fix_pushes` and `pr_auto_fix_no_edit_reruns` can now fail -> handle the `Result` they return ([ORB-40875])

### Security

Upgrade to 0.63.0. Each advisory names the affected versions and what to do until you have upgraded.

- **Operator rights**: Task changes that only the operator may make now need the operator's own session. A caller that does not say who it is has an agent's rights, and answering a decision in the dashboard needs its operator session. Upgrade. (GHSA-84x5-2rm2-vvp2)
- **Act council**: A council can release only the creation and change of auto-tasks without extra tools. Every other call to Orbit waits for you. Upgrade, and review your settings if `acts.machine_approval` was `on`. (GHSA-xqr2-6rr2-c4q2)
- **Plugin folders**: A plugin stays inside the folders you granted it; an entry that does not lead to the folder it names is refused. Upgrade. (GHSA-jr2m-3h8x-jgh5)
- **Downloads**: `orbit update`, the npm package, `install.sh` and the bundled Bubblewrap now check that the signed checksum list belongs to the version they install. ([ORB-37484])
- **Text in the terminal**: Lists and detail views print terminal control characters in stored text as visible codes, so that they cannot change what you see. `--json` output is unchanged. ([ORB-42261])
- **Hidden files on macOS**: When a run starts outside the checkout and Orbit's own worktrees, rules that hide files now also apply in every Git checkout above its start folder, up to your home folder. ([ORB-40454])

### Highlights

- **For you**: The dashboard opens on a page that lists what only you can settle, from every workspace on the host, with one action each. `orbit attention --awaits operator` prints the same choice in a terminal. ([ORB-41329])
- **Dashboard on a phone**: Every page starts with its answer, filters sit behind one button and no control is cut off. When Orbit cannot be reached, the page says so and keeps what you were reading. ([ORB-42038])
- **Why something stopped**: The run page, Attention and `orbit run show --json` say in a sentence why a run stopped, with the original text behind it. ([ORB-41371])
- **Security proposals are held back**: No drain, CI sweep, resident or act council approves a proposal tagged `security` or `security-review`. Change the tags with `workflow.approval_hold_tags`; `[]` turns this off. ([ORB-41434])
- **Cancelling a run**: `orbit run cancel` also stops the program a shell or script step started, even when it ignores the first signal. ([ORB-40292])
- **Script steps on macOS 27**: A script step you granted starts again on macOS 27. ([ORB-40849])

## 0.62.0 - 2026-12-22

Upgrade every machine that shares an Orbit store or workspace at the same time. 0.62.0 moves the store from schema 113 to 120 and the workspace layout from 12 to 13. Orbit 0.61.1 and older refuse to open them afterwards, and there is no way back without a backup. Let running agents finish, or stop them, before you upgrade. Afterwards, run `orbit migrate --confirm` in each workspace: `orbit audit list` and `orbit audit stats` fail with a database error until the store has moved.

### Breaking

- **Store schema 120**: path leases and the consensus lease are dropped from the store, and older binaries refuse it -> upgrade every host that shares a store together ([ORB-38956])
- **Workspace layout 13**: task history records resumed cleanup in a form older binaries cannot read -> upgrade every host that shares a workspace together ([ORB-38232])
- **Typed task history**: history gains typed entries that 0.61.1 and older cannot decode -> upgrade every reader first; Rust callers handle the new `TaskDecision` variants, including `Unknown` ([ORB-39473])
- **Dashboard writes need enrolment**: a dashboard started without `--operator` no longer takes changes from a browser or script that is not enrolled -> enrol it with a ticket from `orbit web open` (GHSA-q559-2f23-3m8c)
- **Commands inside an agent run**: `orbit` commands that change something, `orbit audit export`, `orbit task export` and `orbit run trace` are refused inside a sandboxed run -> use the tool call the error names, where there is one (GHSA-x4j2-c54h-v36q)
- **Plugin tool calls**: a sandboxed plugin backend can no longer call `orbit.pipeline.wait` or another plugin's tools -> remove those calls from the plugin (GHSA-x4j2-c54h-v36q)
- **Resident consensus removed**: `orbit consensus`, held calls, leaders, quorum, disputes and elections removed -> residents raise act requests, which the act council or the operator releases ([ORB-38938])
- **`[consensus]` config table**: the table is ignored with a warning -> delete it from config files ([ORB-38939])
- **Path leases removed**: the listener, REST routes and dashboard page are gone -> no replacement; task locks stay ([ORB-38956])
- **NDJSON lists**: `--format ndjson` printed one envelope line on twelve lists, including `routine list`, `task eligible` and `search` -> read one record per line, or use `--json` for the envelope ([ORB-40408])
- **`orbit agents rank` and `vision-probe`**: both commands removed -> use the dashboard's rank view or `GET /api/agents/rank`; `vision-probe` has no replacement ([ORB-38959])
- **`orbit sweep` and `orbit skill`**: `orbit sweep` removed -> use `orbit clock tick`; `orbit skill list`, `show` and `doctor` removed -> use `orbit doctor` ([ORB-38958])
- **`orbit.decision.plugin_raise`**: tool removed -> call `orbit.decision` with action `raise` and a task ([ORB-38960])
- **Typed delivery refusals**: `DeliveryRefused` and `JobRunStep` gain cause fields -> Rust callers use `..` in patterns and supply `cause` or `held_cause` in constructors ([ORB-37307])

### Security

Upgrade to 0.62.0. Each advisory names the affected versions and what to do until you have upgraded.

- **Agent sandbox and Orbit's records**: Sandboxed runs and plugins can no longer write Orbit's own records, and a change is recorded before it is made. Upgrade every host, then review your custom tools, plugins and settings. (GHSA-x4j2-c54h-v36q)
- **Dashboard**: Every dashboard takes changes only from a browser you enrolled. Upgrade, then enrol other browsers and scripts with `orbit web open`. (GHSA-q559-2f23-3m8c)
- **Hidden files on macOS**: Rules that hide files now apply in the repository folder as well as in the folder a run starts in. Upgrade. (GHSA-6w23-x79f-9q3j)
- **Custom deny rules on macOS**: Custom deny rules now cover every file and folder they name. Upgrade. (GHSA-g9q6-r8xm-vq44)
- **Read restrictions on macOS**: Files and folders hidden from runs and plugins stay protected inside writable folders. Upgrade. (GHSA-w5g3-9494-qp2x)
- **Private `/tmp` on Linux**: The sandbox shows Git data from the host's `/tmp` only after checking it. Upgrade. (GHSA-hr24-3984-9952)
- **File names on Linux**: Filesystem rules now match the real file name. Upgrade. (GHSA-cqg2-5785-662r)
- **Plugin reads on Linux**: Plugin tools enforce every wildcard read exclusion. Upgrade. (GHSA-hxrw-4wfr-vcx5)
- **Required checks**: Orbit waits for every check that classic branch protection requires before it merges. Upgrade. (GHSA-qxfv-4rmw-6qg4)
- **Council approval**: Granting extra tools to a task or auto-task stays with the operator. Upgrade, and review tool grants if `acts.machine_approval` was `on`. (GHSA-p7xq-3hf9-cmx3)
- **Plugin commands**: Commands Orbit prints for a plugin now quote their arguments. Upgrade before you paste one. (GHSA-wwv3-7f7m-c3hv)

A sandboxed run is refused when the full path of Orbit's data folder is longer than 54 bytes on macOS or 58 bytes on Linux; set a shorter `ORBIT_ROOT`. With the default `~/.orbit`, that leaves 47 or 51 bytes for your home folder. On Linux, a run is also refused when a hidden file or folder, or a mount inside it, can be reached through another mount.

### Highlights

- **Shell completion**: `orbit completions` prints a completion script for bash, zsh or fish. ([ORB-38096])
- **Your own pull requests**: Link a pull request you opened by hand to its task. After the merge, Orbit settles eligible tasks once the required checks and reviews pass. ([ORB-40093])
- **Git email addresses**: Set the email that Orbit uses for implementer, reviewer, recovery and committer in a workspace's commits. ([ORB-39996])
- **Reasons for skipped tasks**: For backlog tasks a run recorded as excluded, `orbit run show` displays the reason and any recorded remedy. ([ORB-40533])
- **Reports only read**: When a report such as `orbit config show` finds a pending migration, it leaves the older workspace untouched and names the command to run. ([ORB-40570])

## 0.61.1 - 2026-12-17

0.61.0 was tagged but never published: its GitHub Release failed and it never reached npm. 0.61.1 is the first installable release with the 0.61.0 changes. If you upgrade from 0.60.x, read the [0.61.0 section](https://github.com/constellation-works/orbit/blob/v0.61.1/CHANGELOG.md#0610---2026-12-17) first: it lists 20 breaking changes, the highlights and corrections.

### Security

- **0.61.0 advisories fixed in 0.61.1**: The three advisories from 0.61.0 ship in this release. Upgrade to 0.61.1 and follow each advisory's guidance in the 0.61.0 section. (GHSA-fcw5-w82g-24v9, GHSA-p355-56xx-hpqf, GHSA-xv36-wr2p-87wv)

### Fixes

- **Release notes**: A GitHub Release now takes its notes from the tagged CHANGELOG section for its version, and refuses a missing, empty or oversized section. Generated notes exceeded GitHub's size limit and stopped the 0.61.0 release. ([ORB-38116])

## 0.61.0 - 2026-12-17

### Breaking

- **Script interpreters**: launcher lists, interpreter arguments and user-managed interpreters are refused at grant and run -> grant a protected system interpreter such as `[python3]`, move shell options into the script and grant again (GHSA-fcw5-w82g-24v9)
- **Task store schema 108**: binaries before 0.61.0 cannot read the migrated `job_run_states` store -> upgrade every Orbit binary before opening it ([ORB-34062])
- **Task store schema 113**: run bindings move the task store to schema 113 and add routine `binding` -> upgrade every Orbit binary before opening the migrated store ([ORB-35938])
- **Workspace layout v12**: audit blobs are compressed (v11) and every record names its actor (v12), which older binaries cannot open -> upgrade owner and follower binaries together ([ORB-33362])
- **Final recovery waits**: final-recovery decisions carry `after` and escalations carry `act` -> update custom recovery agents to emit `act`, and upgrade owners and followers before exchanging checkpoints ([ORB-33854])
- **Resident continuity**: resident checkpoints carry `continuity_reason`, which older binaries refuse -> upgrade every host before residents run across versions ([ORB-34179])
- **Handoff criteria**: delivery handoffs carry `unmet_criteria` and `owed_to`, which older owners refuse -> upgrade the owner and every follower together ([ORB-33921])
- **Drain intent store**: drain intents record `last_started_at`, which older binaries cannot write -> upgrade Orbit before writing drain intents ([ORB-35113])
- **Bubblewrap deferrals**: landing records carry Bubblewrap proof fields older readers refuse -> upgrade owner and follower runtimes first ([ORB-35424])
- **Security review triggers**: coverage evidence, batches and delivery triggers carry `security` and `security_policy` fields older binaries refuse -> upgrade every host before running delivery automation across versions ([ORB-37207])
- **Unknown MCP fields refused**: workflow, run, decision and nine other MCP tools refuse undeclared input fields instead of ignoring them -> pass only declared parameters ([ORB-34832])
- **`candidate_read` removed**: `orbit_attention` no longer advertises `candidate_read` -> use the public attention filters ([ORB-37699])
- **Browser kit command**: `orbit browser-kit` removed -> use `orbit config browser-kit` ([ORB-34633])
- **`--ignore-schedule` removed**: `orbit run ship --ignore-schedule` removed -> omit the flag; explicit task IDs already override `not_before` ([ORB-37892])
- **Routine `hosts:` key**: top-level routine `hosts:` removed -> delete the key from routine definitions ([ORB-31711])
- **Retired crews**: built-in `argon` and `gemini-flash` crews removed -> use `neon`, `hydrogen` or `carbon`, or define a custom crew ([ORB-35977])
- **Legacy notice refusal code**: `notice_agent_posting_disabled` removed -> refusals from pre-0.47.0 owners no longer parse as that code ([ORB-34703])
- **Typed step failure**: `StepFailureCode::Other("inspection_crew_unavailable")` removed -> match `StepFailureCode::InspectionCrewUnavailable` ([ORB-35372])
- **Typed resident refusals**: `ResidentCheckpointRefusal.code: String` and `ResidentCommentError::Invalid(String)` removed -> use `ResidentCheckpointRefusalCode` and `Invalid { field, message }` ([ORB-35373])
- **Typed post-deploy records**: `TaskDecision` gains `PostDeployOwed` and `PostDeployResult`, and older readers refuse the new history entries -> handle both variants in exhaustive matches and upgrade every reader first ([ORB-37906])

### Security

- **Granted script interpreters**: Script grants and runs now require one root-owned system interpreter with a protected parent chain. Scripts granted with other interpreters refuse until granted again. Upgrade, then re-grant affected scripts. (GHSA-fcw5-w82g-24v9)
- **Local plugin installs**: Orbit validates and installs a plugin from a private snapshot under the host plugin directory, and fetched sources use the same location. Upgrade, and install only from sources you trust. (GHSA-p355-56xx-hpqf)
- **Credential redaction**: Retained provider output now redacts credential-named variables (names containing SECRET, TOKEN, PASSWORD and similar) from runtime defaults and crew environments, including values rotated during a run. Credentials under other names are not recognised. Upgrade, give credentials recognisable names, and review retained execution records for exposed credentials. (GHSA-xv36-wr2p-87wv)

### Highlights

- **Operator acts**: Residents and decisions can raise an act, a concrete command or script, that runs when the operator approves it with one press on the dashboard. Doctor remediations also run from the Doctor page. ([ORB-34921])
- **Press binding for the operator dashboard**: A dashboard started with `--operator` refuses unsafe requests without a valid press token unless they arrive on the forward socket. Phones and the desktop app enrol once. ([ORB-34960])
- **Residents act on more**: Resident cycles wake on attention they can act on, read forge state, complete a landed task on partly met criteria with recorded reasons, and archive queued tasks the base branch already resolved. ([ORB-32066])
- **More honest forecasts and accounting**: Admission memory forecasts are recalibrated, forecast gaps name their real cause, and Antigravity usage counts in cost, task token and forecast views. ([ORB-37799])
- **GitHub App authentication**: Host `gh` calls can authenticate as a GitHub App configured under `machine.github.app` instead of your personal login. ([ORB-37543])

### Corrections

- **0.58.0 resident default rights**: `resident.default_rights` supplies starting rights only for keeper-opened standing-seat shifts; a manually filed mandate starts with empty authority. ([ORB-33255])
- **0.58.0 decision match arm**: the new Rust match arm is `TaskDecision::PilotAssessmentEdited { .. }`; `pilot_assessment_edited` is its serialized `kind`. ([ORB-33256])

## 0.60.0 — 2026-12-08

### Breaking Changes

- **Workspace rename records retired names**: after `orbit workspace rename`, the host's workspace registry keeps the old name, and binaries before 0.60.0 refuse that registry. ([ORB-33412])
  older hosts can't read a renamed registry → upgrade every host before renaming a workspace
- **Task history records changed documents**: a task field update now writes a new decision kind into task history that binaries before 0.60.0 can't read. ([ORB-33729])
  older binaries can't read new task history → upgrade every host that shares a task store

### Highlights

- **Rename a workspace**: `orbit workspace rename` renames a workspace, and its old name keeps resolving with a warning. ([ORB-33412])
- **Consensus disputes and elections**: a seat can dispute a peer's settlement or call a leader election, and disputed requests move up a list. ([ORB-32080])
- **Runs survive clock steps**: a wall-clock step no longer marks live Linux workers as mismatched, a finished run can no longer write to tasks or PRs, and recovery offers only options that apply. ([ORB-33745])
- **Provider refusals hold, not fail**: a run its provider refuses is held instead of failing the task. ([ORB-33586])
- **Decision answers shown by default**: the dashboard shows decision answers without a click and unfolds likely or critical actions. ([ORB-33789])
- **Security advisories on the website**: orbit-cli.com lists Orbit's published security advisories. ([ORB-33779])

## 0.59.1 — 2026-12-08

### Security

- Update `serde_json` to 1.0.157 for [RUSTSEC-2026-0649](https://rustsec.org/advisories/RUSTSEC-2026-0649.html) and [RUSTSEC-2026-0650](https://rustsec.org/advisories/RUSTSEC-2026-0650.html), in the CLI and the desktop app. Upgrade every host from 0.59.0 to 0.59.1.

## 0.59.0 — 2026-12-07

### Security

This release fixes [GHSA-g4g8-vcc6-gx4w](https://github.com/constellation-works/orbit/security/advisories/GHSA-g4g8-vcc6-gx4w). Upgrade every host to 0.59.0.

### Breaking Changes

- **`orbit task flow` removed**: the task filing-rate view is gone. ([ORB-33316])
  `orbit task flow` removed → use `orbit task list --json` and count tasks filed and closed per period
- **Application consents removed**: `orbit application consent|rotate|revoke` and `ORBIT_APPLICATION_CREDENTIAL_FD` are gone, and store migration v104 drops their table. ([ORB-33317])
  no replacement; archive any consent rows before upgrading
- **Crew-memory storage removed**: store migration v105 drops the crew-memory revision, proposal and event tables. ([ORB-33315])
  older binaries must not open a v105 store; archive the rows first
- **NDJSON lists print one row per line**: `orbit notice list` and `orbit ps` with `--format ndjson` no longer print a single envelope line, and an empty list prints nothing. ([ORB-33481])
  read one row object per line, or use `--json` for the envelope
- **`orbit evolution` removed**: the `orbit evolution` command and its MCP tools are gone, residents no longer ingest checkpoint costs, and `orbit resident digest` drops `top_pains`, `open_proposals` and `--top`. Store migration v106 drops the evolution tables. ([ORB-33314])
  no replacement; archive any evolution rows before upgrading
- **Resident checkpoints and layout v10**: decision quorums add a field to resident checkpoints and move the workspace layout to version 10, so older binaries refuse an upgraded workspace. ([ORB-32079])
  layout 9 clients cannot open layout 10 → upgrade Orbit on every host before opening a shared workspace

### Highlights

- **Decision quorums**: residents can put a decision to a quorum with sealed ballots, and decisions carry tags. ([ORB-32079])
- **Workspace on task detail**: a task opened from the all-workspaces dashboard view names its workspace. ([ORB-33410])
- **Queued drain readiness**: the dashboard's auto-drain queue shows why each queued task is waiting, attributed to the right window. ([ORB-33277])
- **Clearer CLI and MCP help**: every long CLI flag has a one-line description, and MCP fields without their own description fall back to a short one. ([ORB-33472])

## 0.58.0 — 2026-12-06

### Breaking Changes

- **Upgrade hosts together**: The task registry moves to SQLite schema 103, and resident mandates and source-repair bindings gain persisted fields. Older binaries open upgraded state read-only and refuse the new records. ([ORB-31588])
  Mixed 0.57 and 0.58 hosts on shared state → upgrade every owner and follower to 0.58.0 together
- **Search reindex filters**: `orbit search reindex` no longer accepts `--all`, `--kind`, `--limit`, `--status` or `--tag`, which it never applied. Passing one is now an error. ([ORB-31635])
  Query filters on `search reindex` removed → run `orbit search reindex` without them
- **Activity directory variable**: The legacy `ORBIT_V2_CATALOG_DIR` fallback is gone. ([ORB-31757])
  `ORBIT_V2_CATALOG_DIR` removed → use `ORBIT_ACTIVITY_DIR`
- **Public Rust enums**: `StepFailureCode` gains `ImageNotSeen`, and `orbit_types::task::TaskDecision` gains `pilot_assessment_edited`. ([ORB-31997])
  Exhaustive matches on either enum → add the new arm or a wildcard
- **Crew memory retired**: Crew-memory tools, the dreaming job and activity, memory experiment overlays and memory-only readout fields are removed. ([ORB-32886])
  Crew memory removed → use supported experiment overlays for new arms and stored conclusion events for original readouts

### Highlights

- **Resident seats**: A workspace can keep a standing resident seat. A shift keeper opens each shift and hands its summary to the next, and the dashboard's Residents view shows the seat, its crew, the live shift and the next wake. ([ORB-32069])
- **Scoped resident rights**: Residents can hold `jobs`, `auto_task` and `config` rights, and `resident.default_rights` sets the rights a new mandate starts with. ([ORB-32074])
- **Shared Frictions**: Frictions get hub-wide FR identifiers, shared listing and search, applicability tags and rates, and the dashboard's Frictions view reads the shared records. ([ORB-31590])
- **`orbit ps`**: Lists the live Orbit processes on this machine and marks any that run a different executable, such as before an update takes effect. ([ORB-32469])
- **Task list during writes**: `orbit task list` keeps answering from the index while a task writer is mid-commit. ([ORB-31415])

## 0.57.0 — 2026-12-04

### Security

This release fixes two low-severity issues. Upgrade to 0.57.0 or later.

- **Sandbox write boundaries on Linux and macOS.** Depending on the workspace policy and host permissions, a sandboxed agent could be granted filesystem write access beyond the intended workspace policy. [GHSA-p258-65g4-55pj](https://github.com/constellation-works/orbit/security/advisories/GHSA-p258-65g4-55pj)
- **Dashboard write attribution.** Dashboard write history on an operator server could record an unverified originating session. [GHSA-5q3g-fh3q-mppm](https://github.com/constellation-works/orbit/security/advisories/GHSA-5q3g-fh3q-mppm)

### Breaking Changes

- **Operation floor records**: Rust consumers of `INPUT_DEPENDENT_OPERATION_FLOORS` now receive typed records. ([ORB-30754])
  Three-element tuples removed → read `InputOperationFloor` fields by name and call `applies` to check the trigger
- **Store admission and routine fire APIs**: Rust consumers must select the admission inputs and routine fire state they need. No direct replacement returns the newest fire of any state. ([ORB-31269])
  `AdmissionLoadQuery` and `RoutineRepository::latest_fire` removed → use `Snapshot::admission_load()` or `Tx::admission_load()` with explicit inputs, and `blocking_fire` or `latest_non_skip_fire` for the corresponding routine decision

### Highlights

- **Guarded task requests**: Missing acceptance criteria or a review verdict now names the field and tells callers how to use the ordinary task operation where applicable. ([ORB-31303])
- **Drain start receipts**: MCP preserves the run ID after a drain starts even if the follow-up catalog lookup fails. ([ORB-31111])
- **Frictions dashboard polling**: The Frictions view updates aggregates without rereading unchanged completed tasks. ([ORB-31172])
- **Task history readability**: Long history entries wrap below their text, with timestamps kept in a separate column. ([ORB-31305])

## 0.56.0 — 2026-11-30

### Breaking Changes

- **Workspace-agent-corpus runtime removed**: Activity corpus injection, automatic corpus appends and `orbit decision consolidate` are gone. `workflow.agent_corpus` now only warns and applies to legacy pilot audits. ([ORB-30529])
  Corpus injection, corpus appends and `orbit decision consolidate` removed → delete `workflow.agent_corpus` from config; a later release may make it an error

### Highlights

- **Fleet host onboarding**: Fleet's membership view shows which host owns or replicates each workspace and gives a ready-to-run command to add a replica. `orbit workspace readiness` checks whether a replica can pull from its owner. ([ORB-30349])
- **Fleet for larger host sets**: Fleet is split into Hosts, Workspaces, Drains and Remote access tabs. The membership grid adds search, filters and a list view, and unreachable hosts stay visible, marked as such. ([ORB-30787])
- **Fleet pull outcomes**: When a Fleet pull's outcome is unknown, Fleet says the target may have started it, links that run's history and offers Start again only after an explicit "I checked" acknowledgment. ([ORB-30622])
- **Dashboard themes**: Choose Dark, Light or System in the dashboard. Dark is the default, System follows operating-system changes live, and the saved choice applies before styles load. ([ORB-30786])
- **Provider-limit waits**: When provider usage blocks a task across its runnable crew options, pull drains, readiness, the dashboard and `orbit.attention` show the provider, its current reading and when it resets. The wait clears as soon as the task can run. ([ORB-30289])
- **Operator recovery for stopped auto-fixes**: Operators can resume a held review task after an automatic repair stops, supplying an audited diagnosis without a resident cycle. Repeated requests replay the same run. ([ORB-30978])

## 0.55.0 — 2026-11-29

### Breaking Changes

- **Task history carries surface and caller**: Operator task writes now record the surface (`cli`, `mcp`, `web`) and caller on `TaskEventRowV2`, and older builds refuse such events. ([ORB-26919])
  Older binaries refuse the new history fields → update every host together
- **Host offline marks**: A registered host can be marked offline on purpose, and older builds reject host files that hold a mark. ([ORB-27669])
  Older builds reject host files containing offline marks → clear marks with `orbit host online` before downgrading
- **crew_memory_dream retired from default routines**: The shipped `crew_memory_dream` routine is gone. ([ORB-27813])
  `crew_memory_dream` removed as a shipped default routine → define a routine that targets `job:crew_memory_dream_pipeline` to keep dreaming
- **MCP task tools declare enums**: `orbit_task_add`, `orbit_task_update`, `orbit_task_list` and `orbit_search` now advertise `enum` for priority, complexity, origin, status, type, `runs_on` and `kind`. ([ORB-28222])
  Free-text values outside the declared enums refused by strict clients → send the listed values
- **Store schema 96 to 98**: Opening a workspace migrates `orbit.db` to schema 98 (codebase task facts, plugin page digests, decision audit provenance); six small records moved to repositories. ([ORB-28374])
  Migration is additive but one-way for older builds → update every host together before opening a shared workspace
- **Task envelope gains `context_creation_sealed_at`**: Unrelated task writes no longer append duplicate `context_creation_authorized` history rows. ([ORB-29199])
  Older binaries refuse envelopes carrying the new field → update every host together
- **Source repair binding gains `retained_patch`**: Governed source repair now keeps stopped final-recovery edits. ([ORB-29065])
  Older binaries refuse a binding a newer one wrote → update every host together
- **Claude Code Orbit mod removed**: The polling band, status line, toasts, Board and Ship pane, `/orbit-band`, `/orbit-board`, `/orbit-ship`, task prompt cards, automatic `Task:` commit trailers, session state contract and mod settings are gone. ([ORB-28916])
  Claude Code mod removed → use transcript links, the Orbit dashboard or MCP tools
- **orbit-common helpers removed**: `friction_tags_literal`, `inherited_child_env` and `redact_secret_values_json` are deleted. ([ORB-29416])
  `inherited_child_env` removed → use `inherited_child_env_from`; the other two had no callers
- **Implicit claude default crew removed**: A config that defines `[crews.claude]` with neither `default_crew` nor `[crews.opus]` now fails to load. ([ORB-29417])
  Implicit `claude` default crew removed → set `[workflow].default_crew` or define `[crews.opus]`
- **Plugin manifest pages and actions**: `spec.web.pages` and per-page `actions` are new manifest keys on strict types, and older builds refuse such manifests. ([ORB-29534], [ORB-29539])
  Older binaries refuse manifests with pages → update every host before installing a plugin that has pages
- **Decision requests apply plugin tools in two phases**: Answering a `plugin_request` decision applies the tool in two phases, and adds apply history events and a store schema step that older builds do not know. ([ORB-29941])
  Older binaries do not know apply records → update every host together
- **New `NoticeCloseCause` variant**: Closing a resident's status notice when its mandate ends adds `ResidentMandateEnded` to a public serialized enum. ([ORB-29975])
  Exhaustive `NoticeCloseCause` matches must handle `ResidentMandateEnded` → add the arm

### Highlights

- **Plugin pages**: A plugin can ship dashboard pages, including on another host, and a page can call a mutating tool behind a confirmation the dashboard draws. ([ORB-29534])
- **Decision history**: Closed decisions are listed with a bounded, filterable view, found by `orbit search` and shown under Knowledge › Decisions. ([ORB-30028])
- **Task holds**: A task carries a hold record, attention reports `held_ready`, and the dashboard shows the hold. ([ORB-29656])
- **Pilot notes**: The pilot's assessment carries `notes`, shown on `orbit task show` and `pilot_notes` without a comment. ([ORB-29588])
- **Dashboard on small screens**: The dashboard header, bottom bar, pills and Analytics views fit narrow viewports down to 375 px. ([ORB-29233])
- **Tailscale remote access**: `orbit web serve` admits trusted Tailscale Serve hosts and logins, and Fleet shows a remote access panel. ([ORB-28627])

## 0.54.0 — 2026-11-23

### Breaking Changes

- **orbit.search refuses unknown keys**: `orbit_search` now rejects undeclared input keys with a did-you-mean hint. ([ORB-26985])
  `orbit_search` undeclared keys removed → use declared parameters (`q` → `query`)
- **Source repair binding gains `candidate_ref`**: A landing review's own fix commit is no longer lost when the verdict is not accept, and the `SourceRepairBinding` record now carries `candidate_ref`. ([ORB-27226])
  Older binaries refuse a binding a newer one wrote → update every host together

### Highlights

- **Global dashboard search**: Dashboard search finds tasks and run IDs across every workspace from any page. ([ORB-27329])
- **Held PRs refresh to base**: Delivery refreshes a held PR to its base tip when its failure is inherited from the base, and a new `refresh` resident right lets a resident do the same and re-run checks. ([ORB-26860])
- **Residents do more**: A resident cycle can read drain status and update friction records in its covered workspaces. ([ORB-26833])
- **Friendlier task writes**: `orbit.task.add` accepts `dependencies` in the same write, id-keyed task tools accept `task_id` as an unadvertised alias for `id`, and a missing `file:` selector under an existing directory is recorded as creation intent with a warning. ([ORB-26984])
- **Clearer search and task output**: Multi-word `orbit search` zero-hit results carry a note on how matching works, and `orbit task show` prints readiness. ([ORB-26665])

## 0.53.0 — 2026-11-22

### Breaking Changes

- **Crew memory surface removed**: The `orbit memory` CLI, the `orbit.memory.*` tool listing and grants, the `crew_memory.enabled` key and the dashboard's Knowledge › Memory page are gone. Crew memory now runs only under an experiment with a memory arm. ([ORB-26501])
  `orbit memory` and `crew_memory.enabled` removed → run crew memory through an experiment's memory arm

### Highlights

- **Jobs opens on Running**: Jobs folds its Live subtab into History, whose state filter now reads Running, All and Failed with Running selected. History and Catalogue are the two subtabs. ([ORB-26506])
- **One tool-failures card**: Audit › Tools shows tool-call failures in one card with By tool and By model tabs, and the MCP vs CLI split is gone. ([ORB-26507])
- **Tab-specific Metrics panels**: Each Analytics › Metrics trend tab shows its own panels. Turns to first edit adds a turns-by-provider comparison, also returned as `provider_summary` in its API. ([ORB-26290])
- **Faster resident list**: The Tasks dock's resident list now reads in under 500 ms on a live-sized store. ([ORB-26324])
- **Reproducible perf timing**: `scripts/perf` checks in a paired timing protocol: a frozen store snapshot, a locked base and candidate build, and interleaved timed rounds. Paired runs share one perf lane per host, and each fixture reset re-copies only the files that changed. ([ORB-26322])

## 0.52.0 — 2026-11-21

### Breaking Changes

- **Refused-model review holds**: An after-landing review hold can now record the refused Muse model in `model_refused`, which older binaries reject as an unknown field. ([ORB-25562])
  Holds with `model_refused` refused by older binaries → upgrade every host that reads review state to 0.52.0+
- **Job runs read only `crew_model`**: Store schema 94 backfills `crew_model` from `implementer_model`, and job-run records no longer accept the `implementer_model` alias. ([ORB-25763])
  `implementer_model` job-run alias removed → use `crew_model`
- **`cli_command` executor type removed**: An Executor definition whose `spec.executor_type` is still `cli_command` now fails to load. ([ORB-25764])
  `cli_command` executor type removed → change `spec.executor_type` to `local_shell` in Executor definitions
- **Store schema 95 for drain intent**: The store schema rises to 95 with an additive `drain_intents` table. Older binaries can still read the store but ignore the drain-intent table. ([ORB-25965])
  Drain intent ignored by older binaries → use Orbit 0.52.0+ on every host that starts or stops drains

### Highlights

- **Standing drain**: Each workspace records whether its drain is on or paused, and by whom. An opt-in keeper, off by default, resubmits one bounded drain on the clock tick while work waits. ([ORB-25991])
- **Carbon crew**: A built-in `carbon` crew runs `gemini-4-carbon-high` through Antigravity. `orbit init` adds it to the xhard pool when it seeds a fresh config with `agy` detected; existing configurations keep their pool. ([ORB-25944])
- **GitHub quota reserve**: Orbit tracks each host's GitHub REST quota and holds background and agent reads back so delivery keeps a reserve. ([ORB-25868])
- **Faster aggregate board**: The five-section aggregate task board read is faster: the recorded warm grouped HTTP p95 on the 12-workspace fixture fell from 447 ms to 188 ms. ([ORB-25654])
- **Residents can re-pilot and requeue**: Resident cycles holding the `dispatch` right can now re-pilot and requeue tasks. Landing still needs the separate `merge` right. ([ORB-25959])

## 0.51.1 — 2026-11-17

### Highlights

- **Tasks page shortcuts**: Shift-Shift opens a floating quick filter that live-filters the board by id, PR, run, branch, host or tag. Cmd+B slides the drain dock away, and the nav rail collapses to a strip. ([ORB-25409])
- **"esc" close buttons**: Panels and dialogs that Esc closes now label their close button "esc". ([ORB-25410])
- **Fleet under Observe**: Fleet moved to Observe, with one host diagnostics dialog per host and only live drains listed. ([ORB-25239])
- **Clearer Residents page**: The resident card separates current authority from the authority its last cycle ran with, shows open decisions and lists checkpoint actions; resident cycles now read runtime attention. ([ORB-25312])
- **Held, not failed**: Implementer-declared blockers, review-budget refusals and stale already-landed evidence now hold the task instead of failing the run. ([ORB-25393])
- **Refusals name the fix**: CLI refusals point to the tool to call, `orbit doctor` findings lead with the fix, and readiness text shows only the reason. ([ORB-25222])

## 0.51.0 — 2026-11-16

### Breaking Changes

- **Host-evidence rules match task tags**: Host-evidence rules can now carry a `tags` field, which older Orbit binaries reject as an unknown field when loading the rule. ([ORB-24940])
  Tag-matching rules refused by older binaries → keep rules path-only or upgrade every reader to 0.51.0+
- **Store schema 93 for routine breakers**: The store schema rises to 93 with additive routine-breaker tables, which older binaries can read but do not enforce. ([ORB-25103])
  Breaker state ignored by older binaries → use Orbit 0.51.0+ to manage and honour breaker state
- **Named operator ship bypasses readiness gates**: A named `orbit run ship` now dispatches past schedule and readiness gates, and `--ignore-schedule` is a hidden no-op. ([ORB-25082])
  Readiness gates removed from named ships → use auto-drain or the agent ship path when gates must hold

### Highlights

- **Routine circuit breaker**: Routine jobs stop after three consecutive failures in the same error class and retry half-open after backoff or a deploy, with operator controls to inspect the breaker. ([ORB-25103])
- **Rebind a moved workspace**: Operators can rebind a registered workspace after moving its checkout, with identity checks and an atomic host-local update. ([ORB-25066])
- **Waivable readiness blockers**: The task readiness panel lets an operator waive waivable blockers, records the action, and lets the operator remove the waiver. ([ORB-25084])
- **Bounded resident briefs**: Resident briefs include the latest checkpoint in full, bounded summaries for earlier checkpoints, and delta-only notes instead of an unbounded history tail. ([ORB-25099])
- **Tag-matched host evidence**: Host-evidence rules can match task tags as well as changed paths, so security-tagged work can owe CodeQL on a non-Linux follower. ([ORB-24940])
- **Operator ship override**: An explicit operator ship can dispatch a named task past drain readiness gates and lock waits, recording what it overrode. ([ORB-25082])

## 0.50.0 — 2026-11-15

### Breaking Changes

- **Plugin exact-file writes**: Plugin manifests can declare a persisted `write_files` field for narrow regular-file writes, which older Orbit binaries reject when loading the manifest. ([ORB-24200])
  Manifests declaring `write_files` refused by older binaries → use Orbit 0.50.0+ on hosts loading them
- **One-field MCP projections keyed**: A one-element `fields` projection now returns the same keyed shape as a multi-field one instead of a `{value}` or `{items}` wrapper. ([ORB-24275])
  `{value}`/`{items}` wrappers removed → read `result[field]`, or use the `field` alias for a bare value
- **Store schema 89**: The `task_reservations` migration adds partial indexes; it is additive, so older binaries keep reading and writing the store and no user migration is needed. ([ORB-24410])
- **Store schema 90**: The `task_coordination_rows` migration adds indexes; it is additive, so older binaries keep reading and writing the store and no user migration is needed. ([ORB-24411])
- **Codebase layer names configured**: The compiled-in `orbit codebase {show,analytics} --layer` value list, including `ci_tests`, is gone; accepted names now come from workspace configuration. ([ORB-24520])
  Compiled-in `--layer` values removed → define names in `workflow.regression_layers`
- **Agent-facts schema 91**: A new additive cache table raises the store schema; older binaries keep reading and writing the store and no user migration is needed. ([ORB-24423])
- **Friction tags constrained**: Arbitrary `orbit_friction` tag strings are refused; tags must come from the active workspace taxonomy the tool advertises. ([ORB-24579])
  Free-form friction tags refused → choose a tag from the advertised `tags.items.enum`
- **Destructive-command confirmation flag**: The canonical confirmation flag for `orbit gc audit`, `orbit gc runs`, `orbit gc journal` and `orbit plugin remove` is now `--confirm`; the old spellings remain as visible aliases.
  `--apply`/`--yes` deprecated → use `--confirm`
- **Doctor retired-backend fix removed**: `orbit doctor --fix-retired-activity-backends` is retired, so affected activity files must be cleaned up by hand before the doctor passes.
  `--fix-retired-activity-backends` removed → delete obsolete `spec.backend: http|auto` manually, then rerun `orbit doctor`
- **Host-wide job-run IDs**: Job-run IDs are allocated uniquely across every workspace on a host, and schema 92 adds indexes only, so old IDs stay readable with no user migration. ([ORB-24769])
  Run IDs now host-wide → use the host-wide run ID the updated Orbit returns

### Highlights

- **Find tasks and runs anywhere**: Global dashboard search finds tasks across statuses and workspaces and opens full task and run pages, while board paging and navigation keep the selected view and history. ([ORB-24679])
- **Rankings easier to read**: The agent rank board opens on the leading rows and reveals the rest or unranked rows on demand, and scorecards attribute effort whenever the crew label or launch evidence supplies it. ([ORB-24177])
- **Pause and resume experiments**: Operators can pause a running experiment or resume a paused one from its dashboard page, with the change recorded in the event log. ([ORB-24173])
- **Clearer CLI and MCP inspection**: Run-inspection help shows JSON shapes and fields, one-field task projections match the multi-field keyed shape, and `orbit_friction` advertises the workspace tag taxonomy. ([ORB-24275])

## 0.49.0 — 2026-11-12

### Breaking Changes

- **Operator-granted crew-memory reads**: Auto-task definitions and settings gain `granted_tools`, so an older binary refuses a definition or settings file that sets a grant. ([ORB-23818])
  Older binaries refuse granted definitions → upgrade every host before setting a grant

### Highlights

- **Read-only crew-memory grants**: An operator can grant a task `orbit.memory.show` or `orbit.memory.history` for any space, read-only, and an auto-task definition can declare the grant so minted tasks carry it. ([ORB-23818])
- **Multi-workspace dashboard**: The rail's All workspaces entry opens an aggregate board whose Tasks chip row narrows it to chosen workspaces, alongside a host-selectable Auto-drain card with start and stop controls and a Fleet tab, without server fan-out. ([ORB-23882])
- **Grouped fleet task list**: Under All workspaces, each status section is grouped by workspace in picker order with colour-coded workspace pills, and paging walks the selected workspaces in that order. ([ORB-23884])
- **Blind regression-label audit**: A disabled `regression-label-audit` auto-task samples recorded regression labels blind across model families, so recorded accuracy can be checked without the auditor seeing the labels. ([ORB-23842])
- **Owner can land a held green PR**: A block decision now offers Approve and land for a green handoff PR, merging the exact reviewed head under the usual forge protections. ([ORB-23815])
- **Long Claude requests priced by tier**: Claude runs now capture each request's final usage, so requests of 100,000 or more prompt tokens are priced at their long-context tier, and an incomplete stream leaves the cost unknown rather than understated. ([ORB-23935])

## 0.48.0 — 2026-11-09

### Breaking Changes

- **MCP tool families consolidated**: Related tools now share one tool with an `action` field, cutting the surface from 43 to about 21 tools, and stored pre-family tool names migrate on upgrade. ([ORB-23280])
  `orbit_friction_add`/`_update`, `orbit_task_artifact_get`/`_put` and similar removed → call the family tool with `action`
- **MCP core and operator profiles**: `orbit mcp serve` advertises a core profile of tasks, artifacts, friction, search, attention and workspace discovery by default. Auto-task, automation, codebase and decision tools need a role or the operator profile. ([ORB-23279])
  Operator tools no longer listed by default → use `orbit mcp serve --operator` or `orbit mcp init --operator`
- **MCP task schemas slimmed**: Task add, update and list take arrays only, and the nested relation and verdict schemas are gone from the tool descriptions. ([ORB-23278])
  String-or-array fields removed → send arrays
- **MCP model provenance and aliases dropped**: The per-call `model` input, the `orbit_task_list` `agent` alias and the `context` alias on task add and update are removed. ([ORB-23277])
  Per-call `model` and aliases removed → use session crew config or MCP clientInfo, and `context_files`
- **Orchestrator scorecard removed**: `orbit orchestrator`, `--role orchestrators` on `orbit agents scorecard` and `show`, its MCP tool and `/api/agents/orchestrators` are gone, and the dashboard Orchestrators tab is replaced by Rank. ([ORB-23582])
  Orchestrator scorecard removed → no replacement
- **State schema 88**: Crew memory and the MCP provenance removal raise the SQLite schema from 86 to 88, and captured experiments gain a `memory` field, so older binaries and follower hosts refuse the new state. ([ORB-23113])
  Older binaries refuse upgraded state → upgrade every host in lockstep

### Highlights

- **Crew memory**: Per-model memory spaces with write rules, an `orbit memory` CLI, a weekly `crew_memory_dream` reflection routine operator-reviewed global-memory proposals and a read-only dashboard Knowledge › Memory tab, behind `crew_memory.enabled` and a shadow experiment. ([ORB-23113])
- **Holistic model ranking**: `orbit agents rank` and the dashboard Agents › Rank tab rank implementer models by escaped regressions, review outcome and rework against size-adjusted expectations, with tie bands and a per-tier score-versus-cost chart. Models working a single tier are ranked and flagged. ([ORB-23302])
- **Longer implement budget**: The `agent_implement` wall-clock timeout defaults to 6 hours and is configurable per workspace through `workflow.activity_timeouts`. ([ORB-23544])
- **Host-health updates**: The host-health auto-task runs weekly by default and reports available Orbit updates and pending migrations. ([ORB-23373])
- **Claim recovery**: Recover claim lets the operator choose any valid target status, and the dashboard offers it for failed claims and confirms forced status changes and deletes. ([ORB-23540])

## 0.47.0 — 2026-11-08

### Breaking Changes

- **Config surface trimmed**: 108 unused or tuning config keys, including the `[assistance]` table, are ignored with a deprecation warning and stop being recognised after 2026-12-08. Path leases, decision assistance, browser sessions and selective review are gone. ([ORB-22808])
  `orbit decision assist`, `orbit lease`, `orbit web open` and the `orbit.decision.assist_*` / `orbit.lease.*` tools removed → delete the keys from config
- **Crew ladder removed**: `orbit agents ladder`, `orbit crew ladder` and the `orbit.crew.ladder` tool are retired, and `workflow.crew_ladder.*` keys warn and are ignored. ([ORB-22803])
  `orbit agents ladder` removed → no replacement; delete the `workflow.crew_ladder.*` keys
- **Crew-performance weighting removed**: Crew draws no longer weight by performance, and `workflow.crew_performance*` keys warn and are ignored. The task-type list moves to `workflow.task_types`. ([ORB-22804])
  `orbit agents scorecard --shadow` removed → no replacement; rename `crew_performance_types` to `workflow.task_types`
- **Explore brief removed**: `workflow.explore_brief.*` keys warn and are ignored, and `orbit run show --json` no longer reports `tag_instructions.explore_briefs`. ([ORB-22805])
  Explore-brief keys and fields removed → no replacement
- **Regression-risk prompt marks removed**: `workflow.regression_risk.*` keys warn and are ignored, and analytics drop the `risk_marks` field. Riskiness scores remain. ([ORB-22806])
  `risk_marks` removed → no replacement
- **Visual review removed**: `orbit visual`, the `orbit.visual.*` tools, mock comparison and the visual-review metrics and JSON fields are gone, and `visual_review.*` keys warn and are ignored. ([ORB-22807])
  `orbit visual` removed → no replacement; delete the `visual_review.*` keys
- **Four routines retired**: The evolution-pass, ux-rules, finding-verification and pilot-warning-triage routines and their jobs and activities are removed. Their config keys warn and are ignored. ([ORB-22844])
  Retired routines removed → no replacement; delete `ux_rules.*`, `review.verify_findings` and the retired `resident.evolution.*` keys

### Highlights

- **MCP listener checks who connects**: `orbit mcp listen` grants Agent authority only to a local peer running as the listener's own user, on Linux and macOS. ([ORB-23052])
- **Resource forecast on the dashboard**: The dashboard shows the admission resource forecast, and the drain card's forecast opens it. ([ORB-22973])
- **Config keys explain themselves**: Config listings show each key's allowed values and a short description. ([ORB-22809])
- **Fresh defaults for new installs**: New installs seed the revised config and routine defaults. ([ORB-22802])
- **Audit rows mask keyed credentials**: Values under `authorization`, `x-api-key` and `api_key`-style JSON keys are masked in v2 audit rows and step errors, and the stored payload stays valid JSON. ([ORB-23084])
- **Faster dashboard pages**: Multi-second stalls are gone from the friction list and stats, and the Jobs catalogue, decisions and audit-incident reads are bounded. ([ORB-22914])

## 0.46.0 — 2026-11-07

### Breaking Changes

- **Explorer and agent invocation removed**: `orbit run agent`, the `orbit.agent.invoke` tool, the `agent-invoke` MCP toolset and explorer delegation are gone. The `workflow.explore.*` and `workflow.purpose_crews.explorer` keys are deprecated and warn. ([ORB-20383])
  `orbit run agent` removed → use task workflows or a provider CLI; delete the explorer keys and `agent-invoke` from `machine.mcp.toolsets`
- **Root help regrouped**: `orbit --help` now lists commands under Setup, Work, Operate, Observe, Analytics, Scheduler, Services and Advanced. Two commands move; their old paths still work, warn on stderr and stay for the compatibility window. ([ORB-22572])
  `orbit crew ladder` renamed → use `orbit agents ladder`; `orbit browser-kit` renamed → use `orbit config browser-kit`
- **Finding rejections bind to the finding**: A report rejecting a task's review finding now records which finding it judged, so a task edited since is not rejected. ([ORB-22588])
  A rejection report written by 0.45.x no longer verifies → re-run the task to judge the finding again
- **Auto-task completion contracts**: Auto-task definitions take an optional `completion` contract that their job step is held to. Orbit 0.45.x refuses to load a definition that sets one. ([ORB-20165])
  Upgrade every host before adding `completion` to a definition

### Highlights

- **Effort picked per task**: A `<crew>@auto` reference in an implementer, task-pilot or reviewer pool picks the effort level at admission from the crew's configured effort bands. Orbit refuses it until bands are set. ([ORB-20386])
- **Release-readiness job**: An example job runs QA, security review and release preparation as one gated run with validated evidence. Steps can reuse a recent accepted result, and routine conditions can read named accepted history. ([ORB-20166])
- **Task pilot holds what a leaf can't satisfy**: Acceptance criteria that need owner-only evidence, and explicit start prerequisites, now hold a task at piloting instead of failing it later in a worker. ([ORB-22621])
- **Hosted CI hiccups stop failing deliveries**: CI artifact download failures count as infrastructure and are retried longer, and a CI rerun waits for a workflow that is still running instead of escalating. ([ORB-22620])
- **Dashboard fits more screens**: Long Routines, crew settings and plugin tool lists are bounded and searchable, task actions move to the top bar, and narrow widths gain a Drain rail item. ([ORB-22551])
- **Doctor suggests a way back**: `orbit doctor --check` with an unknown name now offers a recovery command, and diagnostic summaries and failed-run headers wrap to the terminal. ([ORB-22544])

## 0.45.1 — 2026-11-06

### Highlights

- **Dashboard pages built around the job**: Automation > Residents, Notices, Health > Doctor and Analytics > Agents now open on what needs you, with fewer words: a supervised resident list, one-line notices, a Doctor work queue beside its fix pane, and the crew ranking first. ([ORB-22357])
- **Experiment details that load**: The page leads with the verdict and shows the experiment immediately, while the readout loads beside it with its own Retry. Readouts that outlasted the dashboard's request limit and failed the page now finish far sooner. ([ORB-22359])
- **Forecast in three tabs**: Analytics > Forecast splits into Forecast, Accuracy and Data gaps, with one scenario switch for the current backlog, proposed tasks or new arrivals, and a one-line-per-task table in dispatch order. ([ORB-22329])
- **Residents say why they stalled**: `orbit routine enable` and `orbit routine disable` control the cycle routine from the CLI, and a resident stalled by a disabled routine now names it. Invalid mandates refuse every control action except stop. ([ORB-22379])
- **Fewer deliveries stopped by transient states**: Landing rechecks a PR that reads blocked just after its checks pass, GitHub's internal push rejections retry, and a claimed implementer that finds the defect already fixed settles instead of blocking. ([ORB-22350])
- **Malformed agent replies get a second chance**: Read-only activities such as the task pilot now get one bounded correction round when a reply contradicts itself or ends without its completion envelope, rather than failing the run. ([ORB-22426])

## 0.45.0 — 2026-11-06

### Breaking Changes

- **Implementer scorecard nulls**: A review term with no reviewed deliveries now reports `per_100` as null instead of a numeric zero, so an unmeasured term no longer reads as a clean score. ([ORB-21946])
  numeric zero removed → read null with `reviewed_units` and `term_units`
- **Visual contract schema**: Claimed-live visual contracts can now carry `resolution_schema`, which older strict readers refuse. ([ORB-21963])
  old strict visual-contract compatibility removed → run matching owner and executor builds

### Highlights

- **Residents finish their own work**: A resident can raise decisions from inside its cycle sandbox, dispatch with its ship right and complete its own assignment lifecycle. ([ORB-21984])
- **Fewer false run failures**: Upgrade-quiesce interruptions no longer count as run failures, recurring Orbit-origin worker SIGTERMs are fixed, and a landing stop after base-suspect CI cycles holds instead of failing. ([ORB-21876])
- **CI sweeps survive claimed owners**: A matching compiler or repair owner under an execution claim no longer aborts the sweep. Its receipt lands when the claim settles, and independent failures still file. ([ORB-22211])
- **Forecast calibration**: Calibration scores the baseline forecast while adjusted totals are withheld, keeping adjusted scoring separate and labeled. ([ORB-21950])
- **Dashboard on phones and long settings**: The phone layout gives task content more room, and long Workflow settings gain section jumps, collapse controls and key search. ([ORB-21961])
- **A CLI that explains itself**: Help is shorter with policy moved to installed references, and unknown config keys, malformed durations and not-found errors now say what to do next. ([ORB-21990])

## 0.44.1 — 2026-11-04

### Highlights

- **Faster dashboard and task reads**: main views stay within ten API reads per poll, the fleet task list scans workspaces concurrently again, and task detail, auto-task, failed-run and host-list reads stay bounded on large stores. ([ORB-21829])
- **Minted auto-tasks face the pilot**: an auto-task without `no-diff-expected` now lands `proposed` instead of `backlog`, including from existing workspace definitions, so the task pilot assesses it before dispatch. ([ORB-21785])
- **Implementer scores count delivery review**: scorecards now score escaped regressions against the expected rate for a change's size. ([ORB-21789])
- **Clear plugin callback refusals**: a confined plugin calling into another workspace or host is refused up front with the reason, instead of failing with an SSH or migration error. ([ORB-21384])
- **Delivery recovers on its own more often**: an implementer that reports unfinished work continues within its activity budget, and a landing merge retries when the base branch moved. ([ORB-21837])
- **Quicker retention sweeps**: store-retention local work drops from about a minute to under 25 seconds on large stores, with the same counts reclaimed and retained. ([ORB-21830])

## 0.44.0 — 2026-11-03

### Breaking Changes

- **Commit trailers retired**: Orbit no longer writes Planned-By or Implemented-By commit trailers, and `commit.planned_by_trailer` and `commit.implemented_by_trailer` are deprecated → read the implementer from Co-authored-by or the task's planned_by/implemented_by. ([ORB-21285])
- **Layout version 9**: skipped-step resume markers and source-repair bindings gain fields that older binaries refuse, and layout-v8 clients are fenced from upgraded workspaces → upgrade every host in lockstep before opening one. ([ORB-21604])

### Highlights

- **Resident orchestrator**: a standing orchestrator runs under a mandate with operator-only grants, structured checkpoints, `orbit resident metrics` and an evolution pass, and the dashboard Residents view sets mandates up. ([ORB-21244])
- **`orbit attention`**: one read-only list of everything waiting on an operator, from pilot holds and blocked tasks to failed runs, red CI, untriaged frictions, notices and unhealthy hosts, across workspaces and hosts with a delta cursor. ([ORB-21168])
- **Fleet notices**: managed agents post and close notices, reads federate across hosts, and the dashboard shows a banner and a Notices view. ([ORB-21213])
- **Script steps**: declared file inputs, script-grant decision requests, Linux network grants with redaction of passed values, and a macOS sandbox profile with resource limits. ([ORB-21298])
- **Precedent decisions**: decision categories can be enabled one at a time, answer themselves from precedent, and be demoted. ([ORB-21097])
- **host-health on by default**: the host-health auto-task now ships enabled. ([ORB-21596])

## 0.43.0 — 2026-11-02

### Breaking Changes

- **Visual capture flag renamed**: `orbit visual capture` takes the task as `--id`, matching its MCP tool. `orbit visual capture --task <id>` removed → use `--id <id>`. ([ORB-20890])
- **Layout version 8**: kept script output files and parallel script-branch checkpoints are stored as durable run artifacts, and older binaries refuse an upgraded workspace → upgrade every host in lockstep before opening it. ([ORB-20866])
- **New persisted fields**: application consent scopes and operations, decision options and assistance questions gain fields that older binaries, followers included, refuse → upgrade followers together with the owner. ([ORB-21038])
- **Explicit re-pilot**: the first pilot still runs automatically, but a material edit now holds dispatch as stale instead of re-piloting. Automatic re-piloting removed → use `orbit task repilot <id>` or Readiness "Skip pilot". ([ORB-21073])
- **SQLite permission repair**: where safe descriptor handling is unavailable, Orbit no longer repairs database permissions in place. Unsafe automatic repair removed → quiesce database users and repair offline, then retry. ([ORB-20977])

### Highlights

- **Application consent v2**: apps declare named, rate-limited scopes with field-level operation bounds, validated at consent time. Callbacks, including auto-task callbacks, are bound to the approved payload, and every admission is audited. ([ORB-21038])
- **Pilot control**: a held assessment is re-checked only where it went stale, a `no-pilot` tag opts a ready task out, and Readiness offers an operator "Skip pilot". ([ORB-21238])
- **Fleet notices**: an opt-in `notice` MCP toolset and `orbit notice` CLI post fleet-wide notices with expiry and linked-task closure. ([ORB-21211])
- **Precedent-answered decisions**: decision requests carry a per-answer risk tier, and a precedent provider and shadow consumer predict answers from recorded decisions without acting on them yet. ([ORB-21089])
- **Visual review**: the reviewer flags design-rule and quality issues, and UX findings are grouped by underlying defect across screen sizes. ([ORB-21111])

## 0.42.0 — 2026-11-01

### Breaking Changes

- **Blocked-task triage retired**: `orbit.task.block_triage` no longer accepts `subject: block`, the `requeue`/`resume_run`/`rerun_ci`/`friction_reported` actions or the `blocker`, `run_id`, `head_sha` and `friction_*` fields → use final recovery's mechanical steps and `decide` decision. The seeded `blocked_task_triage` routine and `block_escalated` trigger are removed; old routine files load inert. ([ORB-20629])
- **Fewer shipped auto-task defaults**: 8 auto-task definitions (backlog-hygiene, ci-budget-watch, crew-ladder-review, design-sync, flaky-test-hunt, structure-sweep, suppression-ratchet, workflow-health-audit) are no longer shipped, and 19 remain. Existing workspace copies keep working as workspace-local definitions → re-add a dropped one with `orbit auto-task add`. ([ORB-20704])

### Highlights

- **Decision requests**: agents raise multiple-choice decision requests to humans, and the dashboard shows them in a human-task view with copy-paste commands and one-click decisions. ([ORB-20736])
- **Human-crew tasks**: the operator can move them to any status, and they use a short format with copy-paste commands. ([ORB-20727])
- **`workspace sync --all`**: converges every workspace registered on the host in one command. ([ORB-20660])
- **`no-drain` tag**: drains, followers and drain auto-approval skip tasks that carry it. ([ORB-20612])
- **Better backlog forecasts**: forecast bias and quantiles are corrected from scored residuals, with a residual time-series chart under Analytics › Forecast. ([ORB-20673])
- **Dashboard bounds**: Health Errors paginates, Frictions and Settings keys stay bounded, and the CLI wraps help text to the terminal width. ([ORB-20742])

## 0.39.0 — 2026-10-29

### Breaking Changes

- **Agent-callable plugin tools need updated hosts**: plugins can declare `agent_callable` mutating tools and `agent_tools` grants for interactive agent sessions. Older hosts reject those declarations → update every host before installing or enabling such plugins. ([ORB-19700])

### Highlights

- **Additive store migrations**: opening a workspace applies SQLite schemas 71–73. All three are additive, so older binaries can keep reading and writing that state; no manual migration step is needed. ([ORB-19680])
- **Optional decision assistance**: a bounded, host-owned assistance foundation with budgets, a persisted queue and evaluation contracts ships off unless a host configures a policy, and makes no production utility claim. ([ORB-19720])
- **Bounded operations views**: Auto-task, Forecast and Reliability views bound and filter large tables, and phone navigation keeps delivery and fleet status reachable. ([ORB-19692])
- **Delivery and CI hardening**: source-repair plans are preflighted before admission, CI reruns are bounded before candidate failures are attributed, and worker metadata reads stay within the owner transport budget. ([ORB-19873])
- **macOS worker limits**: a watchdog enforces `machine.worker_memory_max` and `machine.worker_tasks_max` over each worker's tracked process tree and fails a breaching run as `worker_resource_limit`. It is not kernel containment. ([ORB-19251])
- **Prompt-size pricing**: model prices gain prompt-size tiers and per-request long-prompt usage, improving cost estimates and usage visibility for model-assisted work. ([ORB-19680])

## 0.38.0 — 2026-10-29

### Breaking Changes

- **Creator model recorded**: tasks created with a full model id now store it as `created_by_model`. Older binaries refuse the new task field, so upgrade the owner and followers together. ([ORB-19636])

### Highlights

- **Live dashboard updates**: the dashboard receives workspace change events over a server-sent stream, so the Tasks page, drain card and run timers update without polling. ([ORB-19621])
- **Pilot rejects invalid findings**: the task pilot checks review-filed bugs against the code before backlog and rejects a finding it can disprove, recording the evidence and a rejected finding verdict. ([ORB-19635])
- **Fairer scorecards**: implementer scores no longer subtract escaped regressions, which track diff size, and show diff economy instead; review-job findings without a verification verdict are scored by their task's outcome. ([ORB-19629])
- **Handled by shows every hand**: task detail lists who piloted, reviewed and recovered a task alongside its creator, implementer and orchestrator, and names the creator's model. ([ORB-19636])
- **Faster forecast**: Analytics › Forecast serves its default backlog forecast from the hourly snapshot. ([ORB-19615])

## 0.37.0 — 2026-10-28

### Breaking Changes

- **Ship sweep removed**: the `orbit run ship-sweep` command, the seeded ship-sweep routine and its job are gone, and `workflow.auto_ship` is deprecated and ignored.
  Unattended dispatch → use `orbit run auto` drains or `orbit run ship`, and delete the key. ([ORB-19277])
- **Regression severity**: `regression_from` links and review findings carry one five-level `severity` (nit to critical). Older binaries refuse the new field, so upgrade the owner and followers together. ([ORB-19304])
- **Regression sites always recorded**: `workflow.regression_risk.record_sites` is deprecated and ignored, because `regression.sites` are now always kept.
  Config that sets it → delete the key. ([ORB-19276])
- **Store migrations**: opening a workspace applies SQLite v69 (`run_resource_minutes_freshness_index`) and v70 (`reopen_legacy_experiment_admissions`). Both are additive but change persisted storage, so upgrade hosts together. ([ORB-19463])

### Highlights

- **Size-based riskiness**: task regression risk is now fitted on footprint size (declared files before a diff exists, lines changed once one does), with the size-band evidence shown in place of driving files and a crew adjustment. ([ORB-19361])
- **Experiments from the dashboard**: Analytics › Experiments can create, edit and start experiments, and `task.crew` now records the crew that actually ran, including experiment arms and provider-hold redraws. ([ORB-19368])
- **Severity-weighted scorecards**: regressions and findings share one severity scale, and scorecards weight them by it. ([ORB-19304])
- **Site-attributed hotspots**: Analytics › Codebase counts a regression against the files its recorded sites name instead of the whole footprint, and a file view lists its regressed symbols. ([ORB-19442])
- **Steadier landing**: a failed check is rerun once before the candidate is blamed, and a handoff waits for the base fix after an inherited failure and reconciles PRs merged outside Orbit. ([ORB-19342])

## 0.36.0 — 2026-10-28

### Breaking Changes

- **Resource-minute migration**: opening a workspace applies SQLite v68 (`resource_minute_regime`). The migration is additive (two nullable columns older binaries never read) but changes persisted storage; upgrade hosts together. ([ORB-19199])
- **Scheduled task field**: v0.35.0 and older refuse unknown task fields, so they can't read a task whose `not_before` is set.
  Mixed-version hosts → upgrade the owner and followers together. ([ORB-19214])

### Highlights

- **Scheduled tasks**: a task's optional `not_before` stops every dispatcher from starting it earlier, and the hold lifts by itself. `orbit task list --scheduled` and `not_before` range filters list upcoming work; the dashboard shows the schedule in task detail and the forecast. ([ORB-19214])
- **Workspace presets**: `orbit workspace init --preset <file>` applies a distribution's TOML preset that picks which shipped routines and auto-tasks are seeded, enables plugin-seeded definitions and sets workspace config. The whole file is validated before anything is written. ([ORB-19186])
- **Count-based windows**: forecasts and per-task analytics can count the newest deliveries instead of a time period (`last50`, `last200`, `last500`, or `orbit run profiles --accuracy --last N`), so a quiet month no longer blanks them. ([ORB-19199])
- **Dashboard**: task detail shows the run's branch and worktree path. Locks held lists locked files with the tasks holding them, marks paths several tasks share and filters by a task's footprint. Fleet drains shows one tab per host. ([ORB-19190])
- **Symbol-level footprints**: task-pilot and the review auto-tasks declare `symbol:` selectors where they can, and a `regression_from` relation can name the defect's `sites`, recorded once `workflow.regression_risk.record_sites` is on.

## 0.35.0 — 2026-10-27

### Breaking Changes

- **Lease queue migration**: opening a workspace applies SQLite v67 (`task_reservation_lease_queue`). The migration is additive (three nullable columns older binaries never read) but changes persisted storage; upgrade hosts together. ([ORB-18553])
- **Hard leases queue by default**: an overlapping hard `orbit.lease.request` now waits in the lease queue (`granted=false`, `queued=true`, holding nothing) instead of being refused, and `orbit.lease.list` includes queued leases.
  Immediate refusal → pass `wait=false` (CLI `--no-wait`). ([ORB-18553])

### Highlights

- **Path lease queue and listener**: hard leases queue in priority-then-age order with aging, `orbit.lease.expand` adds paths with deadlock refusal, and the lease listener streams notices over SSE, terminates TLS natively and rate-limits every request. The dashboard gains a Leases view. ([ORB-18553])
- **Backlog forecast v2**: the forecast simulates the drain's real admission, including dependencies, file locks, dispatch order, CPU and memory fit, blocked, failed and retried runs, review modes and expected regression rework. The drain card shows it on one line. ([ORB-18686])
- **Task riskiness**: each task shows a regression riskiness score from its files' regression history, with the top driving files, on Tasks rows and in task detail. ([ORB-18690])
- **Claim recovery and bulk settling**: `orbit task recover-claim` and `orbit.task.recover_claim` return a live follower claim to blocked or backlog, and the dashboard's Settle merged PRs button settles every task whose delivery PR merged. ([ORB-19071])
- **Auto-task last fire**: `orbit.auto_task.list` reports each auto-task's last fire time, minted task and outcome, and routine retrieval exposes the last-fire run id and step outputs. ([ORB-19112])
- **Held, not failed**: agent-declared task blocks, fail-closed `pr_complete` stops and required commands that fail identically on the base are recorded as held, so they no longer count as failed runs. ([ORB-18850])

## 0.34.0 — 2026-10-26

### Breaking Changes

- **MCP task list**: `orbit_task_list` returns compact rows by default instead of full records, and `view=bounded` always needs an explicit `workspace`.
  Full records → pass `fields` for description, plan or acceptance criteria. ([ORB-18445])

### Highlights

- **Experiments**: Run randomized experiments over agent treatments, with sticky assignment at admission, instruction, tool, crew, config and skill overlays, and a per-arm readout with intervals and sample-ratio checks, from the CLI, MCP or Analytics › Experiments. ([ORB-18473])
- **Path leases**: Interactive sessions can take advisory or hard leases on paths through `orbit lease`, MCP and loopback REST, with a durable notice stream covering overlap, landing and expiry. ([ORB-18406])
- **Granted tools**: Operators can lift the implementer's deny list for named read-safe tools with `granted_tools`, with classification at grant time, an owner-host placement hold, and mutation proposals applied after approval. ([ORB-18545])
- **Explore brief**: Task-pilot stores a revision-keyed code map for each task, and runs receive it, with a turns-to-first-edit series and an accuracy report. It runs in shadow mode for now. ([ORB-18539])
- **Backlog forecast**: Orbit forecasts drain time, cost and tokens from delivery history, records forecasts on a schedule, and shows them on the Tasks drain card. ([ORB-18385])
- **Host labels and type crew pools**: Tasks can require host capability labels through `requires_labels` and `machine.labels`, and `workflow.type_complexity_crews` routes crew draws by task type. ([ORB-18316])

## 0.33.0 — 2026-10-25

### Breaking Changes

- **Job-run task recency migration**: opening a workspace applies SQLite v59 (`job_run_task_recency`). The migration is additive (a new table, index and triggers older binaries never touch) but changes persisted storage; upgrade hosts together. ([ORB-18182])
- **Cursor, Pi and OpenCode lanes retired**: configuration and dispatch now reject the `cursor`, `pi` and `opencode` providers; recorded history still displays them.
  Crews on those providers → move them to a supported provider. ([ORB-18096])
- **New task history decision**: tag edits record a `tags_changed` decision, which v0.32.0 and older cannot read, and the distributed admission contract now carries review-skip tags.
  Mixed-version hosts → upgrade the owner and followers together. ([ORB-18078])
- **`orbit tool run --pretty` removed**: the hidden error-formatting alias is gone, so scripts passing it now fail.
  `--pretty` removed → drop the flag. ([ORB-17997])

### Highlights

- **Decision channel**: Orbit records decision requests on held work and raises them through a new state trigger. Operators list and answer them from `orbit decision`, MCP or the dashboard, and registered plugins can submit authenticated answers. ([ORB-18176])
- **Why stuck**: a dashboard card links each blocked or held task to the run or finding that stopped it, with one-click requeue, settle-merged and pilot-admission actions. ([ORB-18232])
- **Workspace delivery conventions**: configure pull request titles, labels, commit messages and branch names per workspace so automated deliveries follow the repository's conventions. ([ORB-17982])
- **Review-skip tags and default review**: workspaces can map a task tag to the paths whose changes skip agent review, and `workspace init` seeds before-landing review for PR-route workspaces. ([ORB-18088])
- **Portable maintenance sweeps**: new built-in auto-task definitions cover code health, architecture, structure, dependency freshness, flaky tests and CI budgets. ([ORB-18124])

## 0.32.0 — 2026-10-25

### Breaking Changes

- **Crew performance snapshot migration**: opening a workspace applies SQLite v58 (`crew_performance_snapshot`). The migration is additive (two new tables older binaries never touch) but changes persisted storage; upgrade hosts together. ([ORB-17816])
- **Pull protocol fingerprint**: follower pull requests now carry per-crew usage pressure, which changes the distributed-drain protocol fingerprint.
  Mixed-version pull drains → upgrade the owner and followers together. ([ORB-17773])
- **Blocked-task triage auto-task retired**: `orbit workspace sync` removes seeded copies of the `blocked-task-triage` auto-task, even enabled ones, and keeps edited copies.
  `blocked-task-triage` auto-task removed → set `enabled: true` on the `blocked_task_triage` routine. ([ORB-17744])
- **`workspace init --refresh-defaults` removed**: the hidden no-op flag is gone, so scripts passing it now fail.
  `--refresh-defaults` removed → drop the flag. ([ORB-17868])
- **Rust API**: `AgentFamily::Muse` and `StateTriggerKind::{PilotWarningsHeld, BlockEscalated}` are new variants; `OrbitError::RemoteTool.code` is `RemoteToolCode`, `AutomationError::Deferred` carries `DeferredReason`, and `PolicyDecision` is removed. Unused `orbit-store` and `orbit-common` items are deleted.
  Downstream exhaustive matches and constructors → update them. ([ORB-17620])

### Highlights

- **Usage-pressure crew selection**: with `workflow.crew_selection = "usage_pressure"`, draws favour crews whose weekly allowance would otherwise go unused, and admission re-draws system-chosen crews. Pull followers weigh their own readings; the dashboard and `orbit run readiness` show pressure per account and crew. ([ORB-17770])
- **Performance-weighted crew draws**: `workflow.crew_performance` weights draws by an hourly per-task-type implementer snapshot. `orbit agents scorecard --by-type` shows the cells, and `--shadow` compares recorded shares with what the factor would give. Off by default. ([ORB-17817])
- **Escalation triage routines**: new `pilot_warning_triage` and `blocked_task_triage` routines, disabled by default, send pilot-held proposed tasks and escalated blocks to a hard-tier triager that records one requeue, proposal or human-action report per episode. ([ORB-17743])
- **Wider provider usage coverage**: Grok, Antigravity and Muse runs now record usage-window readings, so provider limits, holds and usage pressure cover them, and Muse crews run on Linux hosts. An auto-task whose crew hits a usage limit is reassigned within its complexity pool before it runs. ([ORB-17774])
- **Built-in `argon` crew**: Gemini 4 Argon through `agy` is a built-in crew, and `orbit init` adds it to the hard complexity pool when `agy` is installed. ([ORB-17942])
- **Dashboard refresh**: Settings is split into per-topic tabs, task History reads as a timeline, Context files group by crate or folder, and provider usage chips open a detail dropdown. Edits to `config.toml` now show without restarting the server. ([ORB-17974])

## 0.31.0 — 2026-10-22

### Breaking Changes

- **Executor census migration**: opening a workspace applies SQLite v55 (`executor_census`). The migration is additive at runtime but changes persisted storage; upgrade hosts together. Rust callers must replace `automatic_dispatch_cmp_for_host` and `AdmissionOrdering.owner_os` with the affinity/census inputs. ([ORB-17304])
- **Crew accounts migration**: opening a workspace applies SQLite v56 (`provider_crew_accounts`). Environment-backed crews now have separate account identities → explicitly allow those crews when an allow-list previously relied on their provider's default account. ([ORB-17288])
- **Handoff storage compatibility**: SQLite v57 moves handoff settlements into a sidecar and guards stale inline writers. Older binaries reopened afterward are read-only; already-running intermediate writers reject handoffs → upgrade and restart Orbit clients, including long-lived MCP servers, to resume writes. Rust settlement constructors and exhaustive matches also need updates. ([ORB-17530])
- **Workspace source credentials**: fresh workspace registration rejects Git origins containing embedded credentials; discovery redacts legacy values without rewriting registrations → use credential-free origins and a credential helper. ([ORB-17222])
- **External-merge Rust API**: `ClaimMutation` adds `SettleExternalMerge`; downstream exhaustive matches must handle the new variant. ([ORB-17078])

### Highlights

- **Crew-specific provider accounts**: environment-backed crews have separate usage limits, holds, auth exclusions and budget targets. Crews without an environment retain the provider's default account. ([ORB-17288])
- **Scarcity-aware task admission**: distributed and owner-local drains use a live executor census to prioritize work that fewer eligible hosts can run, with a workspace setting for affinity reach. ([ORB-17304])
- **Drain controls**: the dashboard composer covers local and pull drains, auto-run options, recorded settings and pull claim stages. ([ORB-17302])
- **Task detail navigation**: context files have a dedicated tab beside History, Runs, Artifacts and Comments, with the existing editor and keyboard navigation. ([ORB-17508])

## 0.30.0 — 2026-10-20

### Breaking Changes

- **Distributed pull compatibility**: the pull request fingerprint now covers browser-kit and forecast-fit admission fields, so an owner and followers on different builds refuse each other → upgrade every host together. ([ORB-16627])
- **`plugin.legacy_callback_identity` removed**: the legacy environment-token and process-ancestry callback authentication is gone, and the key now only warns → plugin backends must preserve the inherited callback descriptor. ([ORB-16772])

### Highlights

- **Read-only exploration**: implementing and review-repair agents can ask an explorer crew bounded code-reading questions in the same worktree. The explorer runs read-only under a restricted tool policy and returns the paths it read with its answer. ([ORB-16814])
- **Mid-run steering**: an opt-in setting delivers operator comments added after dispatch into managed agent runs. Orbit reruns a bounded checkpoint and holds promotion until the run has consumed the new guidance, including on claimed work. ([ORB-16601])
- **Agent scorecards**: evidence-linked scorecards rank orchestrators, implementers, reviewers and pilots, with drill-down to the tasks and runs behind each score. The dashboard has role tabs, and `orbit agents` and `orbit.agents.*` expose the same scores. ([ORB-16952])
- **Drain readiness and failure history**: `orbit run readiness` and `orbit run show` name admitted and waiting tasks and why they wait, and `orbit run history --failures` reports each leaf failure once by root cause, with a link to its logs. ([ORB-16918])
- **Host resource analytics**: Analytics charts host CPU and memory profiles alongside forecast accuracy and measured delivery peaks, so operators can see where forecasts miss when tuning auto-concurrency. ([ORB-16616])
- **Desktop fleet awareness**: the desktop tray watches registered remote hosts and notifies when a drain ends or a task is held. Linux `.deb` and `.AppImage` bundles for x86_64 and arm64 are attached to the release. ([ORB-16646])

## 0.29.0 — 2026-10-18

### Breaking Changes

- **`orbit logs` removed**: the hidden top-level `orbit logs <run-id>` compatibility command is gone → use `orbit run show` for steps and `orbit run logs` for raw output. ([ORB-16506])
- **`orbit run ship-local` removed**: the hidden refusal-only alias now fails as an unknown command → use `orbit run ship --mode local`. ([ORB-16505])
- **`orbit tool list --include-hidden` removed**: the hidden alias no longer parses → use `orbit tool list --all`. ([ORB-16456])
- **Scoreboard API reduced**: `GET /api/scoreboard` now returns the `GET /api/cost` subset with deprecation headers, dropping `agents`, `highlights`, `notable_completions` and `coverage`, until its 2026-11-12 sunset → read `/api/cost`. `scoring.enabled` is ignored. ([ORB-15922])
- **Forecast memory threshold must sit below the throttle**: config load now rejects `machine.auto_concurrency.admit_memory_percent` (default 75) at or above `workflow.resource_throttle.memory_high_percent`, even with auto-concurrency off → keep the throttle above 75 or lower the admit percent. ([ORB-15769])

### Highlights

- **Muse Code executor**: Meta's Muse Code joins the built-in executors as the `muse` lane on macOS, with a seeded crew, `orbit init` detection and sandbox grants for its state directories. Existing crews and pools are unchanged. ([ORB-16577])
- **Forecast-based admission**: with `machine.auto_concurrency.mode` set to `shadow` or `enforce`, drains fit deliveries against measured CPU and memory profiles and shared host reservations. `orbit run profiles --accuracy` reports how good the forecasts were, and `orbit run auto --auto-concurrency` picks the mode per window. ([ORB-15772])
- **Fleet drain overview**: the dashboard's All workspaces view shows every registered host and workspace's drain, with phase, slots in use, eligible work and the most common wait reason. Clicking a row switches to that host and workspace. ([ORB-16360])
- **Review for one run**: `orbit run auto|ship --review before-pr|before-landing` adds a review layer to a single run without changing workspace policy. It can only strengthen the configured review, and run details show the layer used. ([ORB-16572])
- **Auto-fix PR blockers**: `orbit run auto --auto-fix` repairs a delivery PR's failed required checks and branch conflicts through the existing recovery and validation path. It never merges; `--complete` stays the merge authority. ([ORB-16070])
- **Post-deploy criteria stay owed**: criteria that can only be measured on the deployed build are recorded as owed instead of failing the delivery, and repair handoffs or ordinary completion can't drop them. ([ORB-16514])

## 0.28.3 — 2026-10-12

### Highlights

- **Settings and Incidents redesign**: Settings shows every key's effective value, where it comes from and its built-in default, across the Effective, Workspace and Global views. Health › Incidents groups failures by a deterministic cause, with class tiles and a 24-hour timeline per incident. ([ORB-15430])
- **Faster dashboard polling**: polls reuse memoized scoreboard and diagnostics results, diagnostics payloads are bounded, JSON responses are compressed, and routine status no longer fetches from the remote, so typical polls drop from seconds to milliseconds. ([ORB-15529])
- **Faster on Apple silicon**: binary digests use hardware SHA-2 and the CPU baseline is shared, so each `orbit` process starts sooner and `orbit run readiness` drops from about 1.2 s to under 0.1 s. ([ORB-15531])
- **Sturdier distributed claims**: a failed claimed leaf keeps its uncommitted candidate, and Orbit builds the deferred-sandbox record itself. The owner captures its validation gates into the claim, and tests that also fail on the base, or pass when rerun alone, no longer block a candidate. ([ORB-15511])
- **Review-finding verification**: the `finding_verification_pipeline` job confirms or rejects review-filed bugs with file-and-line evidence. The opt-in `review.verify_findings` setting, off by default and toggleable in Settings, makes promotion and admission wait for a confirmed verdict. ([ORB-15662])
- **System crew retired**: system work (auto-task templates, the task pilot and recoveries) draws its crew from the complexity pools. `workflow.system_crew` and `crew: system` still load for one release with a deprecation warning → remove them. ([ORB-15663])

## 0.28.2 — 2026-10-11

### Highlights

- **Extend a live drain**: `orbit run extend <run-id> --for <duration>` moves a running drain's deadline later without restarting it, so in-flight tasks, claims and authority carry over. `--concurrency` retunes it in the same call. It never shortens a window and refuses stopped or windowless drains. ([ORB-15383])
- **Review crew pools**: `operation.review_crew` accepts a pool such as `["sol", "grok"]` (or weighted entries) as well as one crew. Each before-PR, before-landing or after-landing review draws one crew, preferring one that did not implement the work and skipping disabled or provider-limited crews. ([ORB-15195])
- **Red base gets an owner**: a baseline-red hold names the tests failing on the base in its hold text, verdicts and `orbit run readiness`. The owner's clock tick files one deduplicated `baseline-red-repair` bug per failure set, and reviewer red-base claims replay only those tests. ([ORB-15374])
- **One incident per failure**: a gate or auto run that failed only because a child failed records that leaf as its `root_cause`, and `orbit run history --incidents` and the dashboard fold them into one row. Red-base holds now end `held`, and parents whose unsuccessful children were all cancelled end `cancelled`. ([ORB-15202])
- **Dashboard redesign and codebase analytics**: tasks show as status cards whose readiness dot says why backlog work waits, and drain status and controls get their own cards. Audit › Codebase replaces Audit › Policy and ranks files, directories or crates by regression rate, lock contention, footprint misses and blocked runs. ([ORB-15355])
- **Linux worker containment**: `machine.worker_cpu_quota` caps contained worker scopes with systemd `CPUQuota=`, and `orbit doctor` reports the limit. Pass-listed credentials reach workers through their environment instead of `systemd-run` arguments, so a process listing no longer shows provider tokens. ([ORB-15196])

## 0.28.1 — 2026-10-10

### Highlights

- **Provider-limit-aware routing**: drains and crew-pool draws skip crews whose provider is near or at its usage limit and resume them after the reset. `orbit run readiness` shows the limits and gated crews, and operators can declare rolling budgets for providers that report no usage. ([ORB-14697])
- **Before-landing review**: `review.before_landing` reviews a task's open PR while hosted CI runs, and the PR lands only on an accepted review. It is an alternative to before-PR review and is off by default. ([ORB-14849])
- **Dashboard host switcher**: pick a registered host above the workspace picker, and every panel, action, log tail and resource chip follows it. The selection is URL-addressable as `?host=`. ([ORB-14680])
- **Run history by task**: `orbit run history` shows each run's task and duration and filters by `--task`, `--state` and `--since`, so you can find the run that delivered a task and how long it took. ([ORB-14597])
- **Declared reclaim paths**: `worktree.reclaim` globs declare which build outputs in kept run worktrees may be swept, replacing the hard-coded `target/`. ([ORB-14850])
- **macOS `.env` deny hardening**: renaming a containing directory out of the workspace no longer bypasses a `**/.env` sandbox deny on macOS. ([ORB-14929])
- **Claude worker token on macOS**: a Claude activity that receives neither `CLAUDE_CODE_OAUTH_TOKEN` nor `ANTHROPIC_API_KEY` is now refused before `claude` starts, instead of falling back to the Claude Desktop login, which the Desktop revokes mid-run (HTTP 401). Create a token with `claude setup-token` and list it in `[execution.env] pass`. For scheduled runs, the clock tick now exports credentials from `~/.orbit/clock.env` (mode `0600`) under the names `pass` admits, and `orbit doctor`'s `claude-worker-token` row warns when a routed Claude crew would run without the token. ([ORB-15154])

## 0.28.0 — 2026-10-08

### Breaking Changes

- **Distributed pull protocol**: the revision goes from 5 to 10, and a newer owner refuses older followers → run matching owner and follower versions. ([ORB-14261])
- **Job-run state migration**: SQLite migration 38 moves run state into `job_run_states` and drops `job_runs.pipeline_state_json`. It is declared Breaking, so older binaries refuse the migrated store. ([ORB-14585])
- **`terra` is no longer a built-in crew**: a config that names terra without defining `[crews.terra]` must define it. Existing `[crews.terra]` tables keep working. ([ORB-14672])

### Highlights

- **Host registry and routing**: `orbit host add|list|show|remove` keeps a registry of named hosts. Task IDs route to the host that owns their prefix, `--host` selects one explicitly, and Settings › Hosts manages the registry from the dashboard. ([ORB-14448])
- **Linux sandbox setup**: Linux installs can use Orbit's signed, pinned Bubblewrap when the host wrapper is missing, and package-manager discovery follows host capabilities. `orbit init` finishes with a readiness warning if preparation fails, and execution stays fail-closed until the sandbox is ready. ([ORB-14075])
- **Faster run, dashboard and scoreboard queries**: run listings no longer scan every run's pipeline state, and scoreboard failure aggregation and cold dashboard paths are optimized, taking pages that took many seconds down to a fraction of that. ([ORB-14585])
- **Distributed claimed review and recovery**: claimed PR work runs the owner's before-PR review contract and gets one automatic repair when landing stops on a stale or conflicting base. Operators can reconcile a merged PR whose final head differs from the candidate. ([ORB-13908])
- **Proposed-task intake**: `orbit run auto --approve-proposed` promotes qualifying proposed tasks and holds uncertain ones. The dashboard auto-drain panel offers it when starting a window, and proposed and backlog tasks show a readiness chip. ([ORB-14117])
- **Built-in Haiku crew**: fresh configs ship a Claude Haiku crew, and `orbit init` seeds complexity pools from the provider families it detects. ([ORB-14671])

## 0.27.0

### Breaking Changes

- **Review config split**: before-PR review is `review.before_pr`; after-landing review is the `delivery-code-review` auto-task's `enabled` flag and now covers follower landings. `operation.review_policy` and `review_minutes` still load with a warning, and `review.minutes` now limits one candidate's review. ([ORB-13992], [ORB-13894])
- **`delivery-qa` auto-task removed**: it is no longer seeded, and the `integrated_qa_v1` coverage is refused for new or updated schedules. Existing copies still load. QA is covered by `qa-sweep` and `qa-full-sweep`. ([ORB-13993])

### Highlights

- **Final recovery for blocked tasks**: a task that ends up `blocked` after its step recovery is used up now gets one last recovery agent, drawn from `workflow.final_recovery_crews` (default `sol:100, opus:20`). That agent can repair, requeue or resume the task instead of leaving it for an operator; `[]` turns it off. ([ORB-13898])
- **Before-PR reviewer fixes what it finds**: the reviewer commits its fixes as a second commit on the candidate instead of sending the task back for rework. Each candidate gets one review, limited by `review.minutes`. ([ORB-13989])
- **Re-runs resume from a preserved candidate**: re-running a task that has a `[BLOCKED]` candidate rebases and re-validates that candidate instead of implementing it again. ([ORB-13985])
- **Host resource throttle**: Orbit samples CPU, memory and disk, shows them as KPI chips and in a Settings › System tab on the dashboard, and holds drain and ship admissions while the host is under pressure. It is on by default, with warnings over the CLI and MCP. ([ORB-11415])
- **Agent invocations you can wait on**: `orbit run agent --wait` returns the agent's structured answer (summary, findings, next steps), `orbit run logs --follow` streams output, and `orbit_workflow_run_show` reports progress while it runs. ([ORB-13899])
- **Orbit closes its own PRs**: when a task lands, is rejected or is archived, Orbit closes the task's open delivery and `[BLOCKED]` PRs that it authored, keeping the PR that landed open. Human PRs are never touched. Turn it off with `pr.close_on_terminal = false`. ([ORB-13984])

## 0.26.0

### Breaking Changes

- **Public MCP tool surface consolidated**: `orbit_crew_list`, `orbit_friction_list`, `orbit_friction_rehome`, `orbit_auto_task_toggle`, `orbit_auto_task_delete`, and `orbit_workflow_run_workers` are gone. Use `orbit_workspace_list` with `include: ["crews"]`, `orbit_search` with `kind: "friction"`, `rehome_to` on `orbit_friction_update`, `enabled` on `orbit_auto_task_update`, and `orbit_workflow_auto` with `action: "resize"`. ([ORB-13809])
- **Distributed-drain tools removed from MCP**: `orbit_task_pull` and the `orbit_drain_*` probe, receipt, bind, and settle tools are no longer public, and calls to them are refused. `orbit run auto --pull` is unchanged. ([ORB-13806])
- **Older-client desktop compatibility removed**: the desktop MCP server no longer answers MCP peers that predate the guarded desktop contracts. Upgrade the desktop client to this release.
- **Desktop controls moved to guarded domain contracts**: desktop task, auto-task, and drain controls go through guarded MCP contracts, and guarded `orbit_task_*` fields are refused on older MCP peers. Upgrade MCP peers with the server.

### Highlights

- **Orbit mod for Claude Code**: the Claude Code plugin adds a band above the prompt, a status line, and an Orbit pane with Board, Ship, and Map tabs, so you can act on tasks and watch a ship without leaving the session. ([ORB-13862])
- **Desktop control center**: the desktop app gains a control center with guarded task review, and its Tasks list groups tasks by status, defaults to active ones, and carries the task controls. ([ORB-13843])
- **No bare agent spawns**: dispatch now refuses when a shipped agent executor has no sandbox backend for the host OS instead of running it unsandboxed. ([ORB-13857])
- **Disabled external tools stay manageable**: a disabled external tool remains listed and inspectable, and can be re-enabled.
- **Workspace-safe dashboard**: task edits, approvals, run actions, friction results, and plugin toggles made around a workspace switch no longer land on, or display under, the wrong workspace.

## 0.25.1

### Highlights

- **Cancel stops the agent**: `orbit run cancel` now stops the provider CLIs a run spawned, not just its owner, and `orbit run ship` refuses a task the pipeline cannot start from instead of reporting it submitted.
- **Symlinked homes and checkouts**: an Orbit home or workspace reached through a symlink (macOS `/tmp` and `/var`, a symlinked `~/workspace`) no longer breaks auto-task edits, plugin enablement, routine disables or `workspace remove`, and the plugin write-root containment check resolves `..` as the kernel does.
- **Tighter sandboxing and secret masking**: CLI workers inherit the sandbox on Linux and macOS, onboarding prepares the Linux sandbox prerequisites, and delivered plugin secrets and credential-bearing dotenv files are masked. ([ORB-13689])
- **MCP annotations and field projection**: `tools/list` advertises read-only, destructive and open-world hints so clients can auto-approve read-only tools, and `orbit_task_list` accepts `fields` to return only the fields you need.
- **Faster listings, search and dashboard**: filtered `task list`, search, the dashboard scoreboard and auto-drain readiness read task metadata instead of whole task bundles, cutting them from hundreds of milliseconds to tens at about 1,500 tasks.
- **Clearer runs and drains**: `orbit run show` summarizes a drain's leaf outcomes and names the holder of a waited-on lock, blocked tasks name their next step, and every confirmation command honours `--format json`.

## 0.25.0

### Breaking Changes

- **Plugin source root moved**: plugin sources must live under `.orbit-plugin/`; a top-level `plugin.yaml` is refused by `orbit plugin add`, `validate`, `test`, `sync`, and `upgrade`, with no fallback. Move `plugin.yaml` and its tree into `.orbit-plugin/` → `orbit plugin scaffold` creates the new shape. ([ORB-13626])

### Highlights

- **Follower pull**: `orbit run auto --pull` lets a follower machine pull one owner-admitted task at a time, run it, and hand the result back; the owner keeps landing authority. ([ORB-13625])
- **Plugin secrets and Python backends**: plugins declare secrets that the host stores, delivers to backends, and rotates, and exec backends can be written in Python. ([ORB-13080])
- **Brokered plugin calls and per-workspace enablement**: sandboxed agents call plugin tools through a broker, and plugins are enabled per workspace from the CLI or dashboard. ([ORB-13249])
- **New recurring auto-tasks**: disabled-by-default documentation, run-failure, and backlog-hygiene auto-tasks, plus delete and restore for shipped defaults with a durable opt-out. ([ORB-12930])
- **Deny-list agent policy**: shipped agent activities now name the operations they deny instead of allow-listing tools; custom allow-list activities keep working, and strict worker containment is opt-in. ([ORB-13315])
- **Safer upgrades**: upgrade admission checks store and layout compatibility, so an older binary can read but no longer write a store migrated by a newer one. ([ORB-13631])

## 0.24.0

### Breaking Changes

- **Activity, executor, and policy commands removed**: `orbit activity`, `orbit executor`, and `orbit policy` are gone with no aliases and now fail as unknown subcommands. `job`, `tool`, and `plugin` only moved in help. ([ORB-12893])
- **Operation mode removed**: the `orbit operation` CLI group, `orbit run auto --grant`, and the `orbit.operation.*` tools are gone. Store migration v26 drops operation grants, so older binaries fail against an upgraded store. ([ORB-12770])
- **Docs command and tools removed**: `orbit docs` and the five `orbit.docs.*` tools are gone. A leftover `[docs]` config section is ignored with a one-time warning → delete it. ([ORB-12741])
- **Host renamed to machine**: `orbit host` is removed; `~/.orbit/host.toml` moves into `[machine]` in global `config.toml` (copied automatically this release), and `host` fields become `machine_name` / `job_run_machine`. Migration v23 renames audit columns, so older binaries fail against an upgraded store. ([ORB-12725])
- **Semantic and hybrid search removed**: `orbit semantic`, `orbit search similar`, `--hybrid`, and the `semantic` / `hybrid` inputs on `orbit.search` are gone. Lexical `orbit search` / `orbit.search` is unchanged. ([ORB-12742])

### Highlights

- **Plugin standard**: `plugin.yaml` v2 plugins install and manage through `orbit plugin`, run under enforced grants in a sandboxed exec or `mcp` backend, and can ship tools, jobs, routines, auto-tasks, skills, and a schema-derived `orbit <ns> <verb>` CLI. ([ORB-12735])
- **Distributed drain v1**: drains across machines admit work atomically through durable claims with replayable receipts, pull and bind leaves uniquely, and hand results back to the owning workspace. ([ORB-12493])
- **Complexity crew pools**: a new `xhard` tier, weighted `name:weight` pool entries, and pool routing for ordinary `orbit run ship` admission; the drawn crew is fixed when the task is created. ([ORB-12605])
- **State-triggered task-pilot**: task-pilot runs as a `preparation_eligible` state routine and batches due tasks into one run instead of polling on a cron. ([ORB-12745])
- **Dashboard Config tab and runnable jobs**: the dashboard shows effective config grouped with provenance and inline edits, and the Jobs pane can start runs. ([ORB-12724])
- **Bounded worker runs**: on Linux, pipeline worker runs execute inside a bounded cgroup, so a runaway run cannot run the host out of memory. ([ORB-12903])

## 0.23.0

### Breaking Changes

- **MCP task-write response projections**: `orbit.task.add`, `orbit.task.update`, and `orbit.task.reject` no longer include `comments` and `history` by default; request those fields explicitly with `fields` or `field`. ([DANI-10379])

### Highlights

- **Federated semantic search**: search fans out concurrently across workspaces, reuses one query embedder, and batches embedding and reindex work for faster large-corpus queries. ([DANI-10365])
- **Workflow failure recovery**: agent-declared failed envelopes now enter step recovery instead of sending otherwise recoverable tasks directly to `blocked`. ([DANI-10438])
- **Safer process supervision**: execution cleanup validates process-group identity before signaling, preventing PID reuse from killing an unrelated process group. ([DANI-10447])
- **Reliable worktree cleanup**: garbage collection can continue cleaning stale worktrees whose large build directories exceed a single cleanup window. ([DANI-10448])
- **Actionable job diagnostics**: strict job catalog reads now surface malformed job files instead of silently hiding them from listing, inspection, and execution. ([DANI-10500])

## 0.22.1

### Highlights

- **`orbit run task-pilot`**: named entrypoint for `task_pilot_pipeline`, matching `orbit run triage` for on-demand discovery or explicit task IDs. ([ORB-12437])
- **`make install` targets `~/.orbit/bin`**: the source-checkout install now lands in the same directory as `install.sh` (override with `INSTALL_BIN_DIR`), so a stale `~/.cargo/bin/orbit` can no longer shadow the deployed binary on `PATH`.
- **Dashboard: force any task status**: a human can force any task to any status from the dashboard, matching the CLI's `--force` escape hatch. ([ORB-12445])
- **Forward-compatible store opens**: Orbit no longer hard-fails when a workspace's store schema or layout version is newer than the running binary supports; it opens read-only or auto-migrates instead. ([ORB-12434])

## 0.22.0

### Breaking Changes

- **Task start and approve tools consolidated**: `orbit task start` CLI command and `orbit.task.start` / `orbit.task.approve` MCP tools are removed in favor of `orbit.task.update`. ([ORB-12268])
- **Operation tools withdrawn from MCP**: all five `orbit.operation.*` tools are removed from the MCP surface; operations are managed via the Orbit CLI. ([ORB-12267])
- **MCP task listing response shape updated**: `orbit.task.list` returns `{ tasks, total, truncated }` instead of `{ items }`; update MCP callers to consume the `tasks` array. ([ORB-12195])
- **Routine hosts and source role configuration removed**: routine `hosts:` pins and `[routines] role = "source"` configuration schemas are removed in favor of host clock consolidation. ([ORB-12236])

### Highlights

- **Dashboard inline task editors**: the expanded task detail edits complexity, description, tags, acceptance criteria, and context files in place, each saved as a single-field `PATCH /api/tasks/:id` with inline errors and an allow-missing-context escape. ([ORB-12235])
- **Unified host clock consolidation**: `orbit clock tick` evaluates routines and auto-tasks in a single host loop, retiring separate auto-task schedulers and simplifying multi-host execution. ([ORB-12237])
- **Owner-wins cross-host task sync**: cross-host synchronization safely imports foreign-prefix task bundles while preserving local task state and preventing overwrites. ([ORB-12126])
- **Delivery auto-task reset and self-healing**: added `auto-task reset` and automated replay proof for diverged history recovery instead of silent per-tick deferrals. ([ORB-12346])
- **Effective provider sandbox visibility**: `orbit.agent.invoke` surfaces the active execution sandbox and warns when running under full-access mode. ([ORB-12249])

## 0.21.0

### Breaking Changes

- **Layout-v3 checkout task projections removed**: `.orbit/tasks` symlink projections and projection fields are removed in favor of canonical storage; stop older binaries before running layout migration v3 to prevent recreating obsolete links. ([ORB-11994], [ORB-12078])
- **Worktree GC activity schema updated**: custom `worktree_gc` invocations and automations must supply `target_run_id` instead of `run_id` for single-run scoping. ([ORB-11998])
- **Public config path Result API**: `OrbitRuntime::config_path` now returns `Result<PathBuf, OrbitError>` instead of an infallible `PathBuf`; callers must handle config validation errors. ([ORB-12023])
- **Linux runtime sandbox requires descriptor mounts**: Linux runtime write sandboxes now require Bubblewrap `--bind-fd` support; environments lacking descriptor-binding cannot mount writable runtime roots. ([ORB-12042], [ORB-12063])
- **Task-pilot admission contract enforced**: automatic and explicit implementation admission now withhold unassessed tasks until complexity is evaluated, while `no-diff-expected` tasks are exempt. ([ORB-11991], [ORB-12053], [ORB-12118])
- **Task complexity required on update**: human and agent `task.update` surfaces now reject `complexity: unassessed` with the create-time validation error; only automated system pipelines may assign unassessed status. ([ORB-12116])
- **Strict new-file delivery declarations**: task delivery now enforces explicit new-file intent declarations and rejects unknown untracked paths before index mutation; declare new files via `file:` selectors. ([ORB-12050])

### Highlights

- **Read-only observational Orbit modes**: SQLite databases can be safely observed without write locks even when uncheckpointed WAL frames exist, and workspaces can start without requiring semantic indexing. ([ORB-12090], [ORB-12092], [ORB-12093])
- **Rust path-validation and descriptor hardening**: file inspection and sandbox directory creation hold file descriptors through verification and mount operations, closing race conditions across runtime roots. ([ORB-12048], [ORB-12051], [ORB-12054], [ORB-12065])
- **Task-pilot automated repair assessment**: code-scanning tasks are minted without speculative selectors, while task-pilot evaluates repair complexity and persists modification targets atomically before implementation. ([ORB-11991], [ORB-12118])
- **CLI and MCP surface reliability**: fixes across tool execution, workspace filtering, MCP caller authorization, routine naming, credential redaction, and CLI output consistency improve agent ergonomics. ([ORB-12104], [ORB-12106], [ORB-12108], [ORB-12113])
- **End-to-end full-QA coverage**: comprehensive QA verification suites, deterministic process fixtures, and browser capability evidence retention ensure stability across supported platforms. ([ORB-12010], [ORB-12047], [ORB-12062], [ORB-12085], [ORB-12086])

## 0.20.0

### Breaking Changes

- **Task workspace flags clarified**: `task add --workspace` now selects the target workspace; use `--workspace-path` for task workspace-path metadata. ([ORB-11598])
- **Tool-run flags removed**: `orbit tool run` no longer accepts `--timeout` or `--output`; remove those flags from existing invocations. ([ORB-11618])
- **Operation grants upgraded**: operation-policy version 2 introduces independent review and repair controls; replace version-1 grants before delivery. ([ORB-11333])
- **Task-registry schema upgraded**: task action keys require schema version 6; older binaries that only support version 5 cannot open an upgraded registry. ([ORB-11529])
- **Semantic-index layout migrated**: semantic search now uses chunk storage with external-content FTS5; coordinate runtime upgrades because older index layouts are incompatible. ([ORB-11695], [ORB-11753])

### Highlights

- **Independent delivery review**: configure review timing and repair budgets separately from implementation, with direct repairs and explicit delivery admission. ([ORB-11333])
- **Flexible task lifecycle**: reopen completed work and make other explicitly authorized status transitions while retaining the audit trail. ([ORB-11449])
- **Shared-root workspace isolation**: multiple repositories sharing an Orbit root keep task writes and bundles in the selected workspace. ([ORB-11807])
- **Usable dashboard operations**: authorized sessions can mint and toggle automation, with compact controls that work on narrow screens. ([ORB-11557], [ORB-11559])
- **Filesystem policy for child processes**: Linux `proc.spawn` applies the declared filesystem policy to indirect child-process access. ([ORB-11514])

## 0.19.0

### Breaking Changes

- **Task-pilot activity schemas migrated**: custom `prepare_task_pilot`, `task_pilot`, and `apply_task_pilot_results` payloads must use the current required fields and `succeeded|failed` status contract. ([ORB-11330], [ORB-11331])
- **CI-failure filing schema migrated**: custom `file_ci_failure_tasks` producers must supply pilot partitions and match evidence under the current activity contract. ([ORB-11331])

### Highlights

- **More provider lanes and effort controls**: crews can forward validated effort settings, and Pi, OpenCode, and Antigravity join the supported executor catalog. ([ORB-11279], [ORB-11286], [ORB-11295], [ORB-11296], [ORB-11299])
- **Task artifacts render safely**: retrieve task attachments through the new read-only tool, with bounded presentation for validated raster images. ([ORB-11413])
- **Safer source-remote changes**: inspect or rebind a workspace source remote while preserving workspace, task, and checkout identity. ([ORB-11426])
- **Operator-controlled agent investigation**: authorized operators can invoke a bounded host-side agent run for diagnostics without changing task delivery state. ([ORB-11354])
- **Constellation-works distribution cutover**: active distribution references and the pre-release checklist now point to the current project owner. ([ORB-11427])

## 0.18.0

### Breaking Changes

- **SSH MCP caller authorization requires a protected launcher**: `orbit mcp callers authorize` now requires `--launcher` and no longer falls back to the current executable; configure the validated protected launcher before authorizing callers. ([ORB-11184])

### Highlights

- **Accurate task-flow lifecycle reporting**: `orbit task flow` now derives outflow and boundary openness from recorded transitions, including rejected tasks that later reopen. ([ORB-11183])
- **Safer direct lock reservations**: direct task-lock reservations canonicalize in-workspace selectors and reject outside-workspace paths, so they reliably conflict with task-scoped locks. ([ORB-11163])
- **Selected roots reach sweep execution**: `orbit sweep` now honors an explicit `--root` or `ORBIT_ROOT`, including when the process HOME points elsewhere. ([ORB-11165])

## 0.17.1

### Highlights

- **Managed workspace convergence**: `orbit workspace sync` safely refreshes shipped routines and other managed artifacts while preserving local edits, identity, registration, and automation choices. ([ORB-11149])
- **Security finding automation**: the disabled-by-default security sweep can collect Dependabot, Code scanning, and secret scanning findings into deduplicated, evidence-complete remediation tasks without exposing credentials to agent sandboxes. ([ORB-11124])
- **Corrective work prioritized automatically**: bounded `run ship` and `run auto` discovery now selects critical, bug, code-review, and security-review tasks ahead of ordinary feature work. ([ORB-11141])
- **Actionable friction triage**: the dashboard defaults to active frictions, adds status filtering, and provides keyboard-operable responsive detail views. ([ORB-11136])

## 0.17.0

### Breaking Changes

- **session_log tools withdrawn**: `orbit.session_log.append`, `orbit.session_log.list`, and `orbit.session_log.resolve` are gone from the public MCP/CLI agent surface → no public replacement. ([ORB-11097])
- **ci-failure-remediation auto-task removed**: the shipped `ci-failure-remediation` auto-task, catalog entry, and seed file are gone; existing workspace copies stay until removed by hand. ([ORB-11115])
- **code-review auto-task renamed**: the seeded `code-review-sweep` auto-task is now `code-review`; the old name no longer loads. ([ORB-11095])
- **Remote MCP `--operator` ignored**: destination-side caller authorization no longer honors caller `--operator` argv; a missing `~/.orbit/mcp-callers.toml` yields `agent` only. ([ORB-11052])

### Highlights

- **Agent plugins restored**: Claude Code, Codex, and Cursor plugin distribution ships again after the 0.15.0 retirement. ([ORB-11038])
- **Federated MCP includes local workspaces**: federated serve now includes the accepting machine's local workspaces automatically, so a missing destinations file is a valid local-only server. ([ORB-11044])
- **Task publication V1**: operators can bind a private Git publication repo, publish owner-only snapshots, inspect labelled read-only state, and restore without renumbering. ([ORB-11077])
- **Managed workspace routing**: managed CLI and MCP calls now keep the catalog workspace selector instead of inferring from a linked-worktree cwd. ([ORB-11117])
- **Richer task.show projections**: `orbit.task.show` can project every stable public task field, including relations, job run, and attribution. ([ORB-11119])

## 0.16.0

### Breaking Changes

- **Replica task writes report capability refusal**: `orbit.task.add` on a replica now returns `capability_refused` instead of `invalid_input`; update clients that branch on the old error code. ([ORB-11012])
- **Replica MCP access is capability-gated**: workspace-scoped control-plane reads and writes now return `capability_refused` on replica checkouts; route those calls to the owner selector. ([ORB-11021])

### Highlights

- **Federated multi-host MCP**: register an opt-in federated server, discover remote workspaces over configured SSH destinations, and route workspace-scoped calls with host-qualified selectors. ([ORB-11016])
- **Cross-workspace search**: one CLI or MCP search can query multiple registered workspaces, fuse ranked results, and attribute every hit to its source workspace. ([ORB-11027])
- **Official MCP Registry launch**: versioned registry metadata and the npm proxy now provide a validated, fail-closed path from registry installation to an unbound Orbit MCP server. ([ORB-11029])
- **Explicit docs-root overrides**: configured docs roots can opt out of gitignore filtering while retaining Orbit's `.git` and `.orbit` exclusions. ([ORB-11025])
- **Policy-bound process spawning**: activity `proc.spawn` calls now honor the child-environment allowlist and the activity's filesystem sandbox. ([ORB-11031])
- **Private SQLite state**: Orbit creates and repairs its state databases, WAL files, sidecars, and sensitive directories with private Unix permissions. ([ORB-11032])

## 0.15.0

### Breaking Changes

- **Agent plugin channel retired**: Orbit no longer ships Claude, Codex, or Cursor agent plugins; install and use the standalone Orbit CLI instead. ([ORB-10995])

### Highlights

- **Built-in code-review sweep**: fresh workspaces include a disabled code-review auto-task that teams can enable to schedule recurring reviews. ([ORB-10997])
- **Reliable concurrent task updates**: task writes now coordinate safely across simultaneous CLI, MCP, and dashboard activity. ([ORB-10988])
- **Simpler binary-first onboarding**: the Quick Start now leads with installing the standalone CLI and brings your existing repository conventions into Orbit. ([ORB-10992])

## 0.14.0

### Breaking Changes

- **Fresh installs no longer seed the legacy `qa` crew**: new `orbit init` workspaces use the supported `system` crew; update prompts that name the seeded `qa` crew. Existing user-authored `qa` configuration remains compatible. ([ORB-10955])
- **`proc.spawn` activities now require an allowlist**: v2 activities that grant `proc.spawn` must declare `proc_allowed_programs`; add the allowed programs explicitly. ([ORB-10959])

### Highlights

- **Cursor Agent Plugin support**: Orbit now ships as a Cursor-compatible Agent Plugin alongside the Claude and Codex plugin formats. ([ORB-10943])
- **More managed CLI executors**: GitHub Copilot CLI and Cursor Agent CLI are first-class workflow executors, with improved installed-agent detection. ([ORB-10946])
- **Operator-authorized MCP setup**: `orbit workspace init --mcp` can generate MCP configuration for a workspace. ([ORB-10960])
- **Dashboard workspace shell**: the dashboard gains a command rail, two-mode dock, and log status bar for faster operator navigation. ([ORB-10972])
- **Security-review automation**: fresh workspaces include a disabled security-review auto-task that teams can enable when ready. ([ORB-10950])

## 0.13.0

### Breaking Changes

- **Store schema 15 → 16**: audit actor identity splits `role` into `actor_kind` plus a normalized actor. Workspaces migrate on open; a newer store still refuses an older binary. ([ORB-10888])
- **Store schema 16 → 17**: unauthenticated MCP calls persist a self-reported actor. Same migrate-on-open / no-downgrade rule. ([ORB-10890])
- **Task complexity is required**: CLI `task add`, web `POST /api/tasks`, and `orbit.task.add` reject a missing `complexity` — pass `low`, `medium`, or `hard`. ([ORB-10892])

### Highlights

- **Dashboard delivery controls**: inspect, toggle, and mint auto-tasks; operate routines and the sweep clock; the Tasks view is clearer with safer live-log and inline edits. ([ORB-10876])
- **Complexity is first-class**: every new task must set it, and the dashboard charts it as a dimension. ([ORB-10892])
- **Governed MCP tools need an operator**: unauthenticated sessions can no longer invoke those tools. ([ORB-10916])
- **Claude Keychain OAuth under sandbox**: Claude can read the user Keychain for OAuth; an explicit `denyRead` still wins. ([ORB-10929])
- **System crew is seeded**: jobs can name a portable `system` crew; `qa` stays for compatibility. ([ORB-10877])

## 0.12.1

### Highlights

- **Release cut**: version files and the GitHub tag aligned at 0.12.1. ([ORB-10870])

## 0.12.0

### Breaking Changes

- **Seeded skill directories retired**: `orbit-task`, `orbit-search`, `orbit-workflow`, and the plugin `orbit-task-pilot` skill are gone — use the `orbit` router skill and its `references/`. ([ORB-10860])

### Highlights

- **One Orbit skill**: four seeded skills collapsed into a single `orbit` router with on-demand references. ([ORB-10860])
- **Stale skill links cleaned on upgrade**: `workspace init` removes dangling Claude/Codex skill symlinks left after skill retirement. ([ORB-10869])
- **Doctor reports leftover skill directories**: orphaned skill dirs without SKILL.md are a warning, not a clean bill of health. ([ORB-10862])
- **Safer artifact redaction**: env-value redaction no longer silently eats ordinary words in task prose. ([ORB-10867])

## 0.11.0

### Breaking Changes

- **Store schema 11 → 15**: workspaces migrate on open (friction SQLite, workspace-claim scope, learning-projection removal, invocation audit context). A newer store still refuses an older binary. ([ORB-10680])
- **Native project learnings removed**: `orbit learning`, `orbit.learning.*`, and learning search are gone — use tasks, docs, feature ADRs, and frictions. ([ORB-10736])
- **Native ADR store and tools removed**: `orbit adr` / `orbit.adr.*` and `.orbit/adrs/` are gone — author decisions in each feature's `4_decisions.md`. ([ORB-10726])
- **Duel, independent review, and `role:` retired**: planning-duel and review CLI/MCP/jobs are gone; activity YAML `role:` no longer loads — use `crew:` or the run-resolved crew, and ship via `task_pr_pipeline`. ([ORB-10628])
- **Jobs are asynchronous by default**: `orbit run job` returns a durable run immediately; `--backend http|cli|auto` is gone — use `agent_cli` and pass `--wait` when you need to block. ([ORB-10801])
- **MCP and `fs.*` builtins trimmed**: auto-task MCP advertises only list+mint; `fs.read`, `fs.delete`, and remaining `fs.*` tools are gone — use CLI/`orbit tool run` for auto-task authoring and provider-native file tools. ([ORB-10798])

### Highlights

- **Asynchronous job execution**: job submission returns a durable run immediately, with `--wait` and terminal diagnostics when you need to block. ([ORB-10801])
- **Epic-owned continuous delivery**: an epic run drains descendant work through one owned worktree and lands the epic branch only after the epic's own destination checks pass. ([ORB-10815])
- **One workspace selector grammar**: CLI and MCP accept the same registered name, logical `ws_*` id, or absolute checkout path. ([ORB-10758])
- **Network MCP transports**: `orbit mcp listen` and related tunnel/loopback paths serve isolated sessions with explicit workspace routing and claim-gated remote execution. ([ORB-10690])
- **Fail-closed Linux sandbox**: Bubblewrap plus policy-derived grants give Linux CLI agents and task-pilot a read-only, fail-closed execution path. ([ORB-10552])

## 0.10.0

### Breaking Changes

- **Task locks returned to task administration**: `orbit locks` is now `orbit task locks`. This partially reverses ORB-10000: unlike the other removed task verbs, which were consolidated into existing verbs, locks were only relocated to a more prominent top-level surface. Moving them back completes the original surface-reduction intent without changing the MCP tool surface. ([ORB-10428])
- **Learning vote and comment surfaces removed**: `orbit.learning.upvote` and all `orbit.learning.comment.*` tools and CLI subcommands are gone — use `priority` + search rank for ranking, `update`/`supersede` for corrections, and `evidence` for provenance. ([ORB-10046])
- **`orbit task` trimmed from 19 to 12 subcommands**: seven state-transition and read-projection verbs removed. `approve`/`reject`/`unarchive`/`delete` → `orbit task update --status …`; `locks` → `orbit locks`; `prune-context` → `orbit task lint --fix`; `templates` dropped. MCP tool surface unchanged. ([ORB-10000])

### Highlights

- **Graph-tool guidance lives only in the MCP surface**: removed graph-tool invocation instructions from activity prompts and deleted the `orbit-graph` skill; graph tools self-describe when present, and essential selector/usage knowledge now lives in the `orbit.graph.*` tool descriptions. ([ORB-10151])
- **QA sweep is an auto-task**: the checked-in six-hour definition routes hands-on validation to `crews.qa`, dedupes open runs, and files findings through Orbit; `no-diff-expected` exempts side-effect-only tasks from workflow diff gates. Legacy QA code, config, CLI, routines, and deployment units are removed. ([ORB-10148])
- **Auto-task primitive**: recurring chores are data, not code. `orbit auto-task add/list/show/update/toggle` (+ `orbit.auto_task.*` tools) define `.orbit/auto_tasks/*.yaml` templates with a cron/interval schedule and dedupe policy; one seeded scheduler routine mints tasks from the due ones with catch-up collapse and `skip_if_open` dedupe. Provider-neutral (ADR-0217). ([ORB-10149])
- **Routine scheduler health over HTTP**: `GET /api/routines` on the dashboard exposes each routine's last fire (timestamp, ok/error outcome, duration) and next-due slot, so a stopped scheduler is visible remotely as a stale `last_fire` without box ssh. ([ORB-10138])
- **ADR create over HTTP**: `POST /api/adrs` records a Proposed ADR (mirroring `orbit.adr.add`), so remote orchestrators can author decisions without an on-box run; malformed payloads get a structured 400. Friction/learning create routes stay absent. ([ORB-10141])
- **Learning + ADR update routes on the HTTP API**: `PATCH /learnings/:id` (summary/scope/tags/body/evidence/priority) and `PATCH /adrs/:id` (status/tags and mutable metadata) delegate to the CLI tools, preserving supersede-don't-delete and invalid-transition rejection; no create routes added. ([ORB-10143])
- **Default failed-run triage**: a seeded `task_triage_pipeline` (+ hourly routine, `orbit run triage`) diagnoses tasks blocked by failed runs, re-backlogs environmental failures with a bounded retry budget, and leaves the rest blocked with a diagnosis attached. See ADR-0215/ADR-0216. ([ORB-10129])
- **Orphaned pending job runs now reconcile to `interrupted`**: workers claim their queued run's pid, the open-time orphan scan and `orbit doctor` cover pending runs, and `orbit run cancel <run_id>` terminalizes stuck runs. ([ORB-10070])
- **Remote dashboard task actions now reach the selected workspace**: `approve`/`reject`/`archive` used a raw `fetch()` that skipped the workspace-routing helper, so they silently no-op'd against a non-default remote workspace; the workspace selector also no longer renders its filesystem path beneath the dropdown. ([ORB-10124])
- **Codex init default avoids nested sandboxing**: fresh Orbit configurations now seed Codex with `danger-full-access`, leaving Orbit and the host as the execution boundary. ([ORB-10131])
- **Crews are one provider-model assignment**: `[crews.<name>]` now uses flat `model`, `provider`, and `backend` fields shared by every activity role; legacy three-role crews load through their implementer assignment. See ADR-0213. ([ORB-10130])
- **`orbit web serve` defaults to global (multi-workspace) mode**: the all-workspaces dashboard dropdown is always present; `--global` is now a deprecated no-op. ([ORB-10029])
- **Versioned `.orbit/` upgrade path — `orbit migrate`**: the whole workspace layout is now versioned via a `state/layout.version` marker and an ordered migration registry; older layouts auto-migrate on open, newer ones refuse to open. `orbit migrate [--dry-run]` reports and inspects. ([ORB-10012])
- **Policy deny rules can no longer be dodged by respelling a path**: glob-path normalization rebuilds paths from their normal components so `secret/./key.txt`, `secret//key.txt`, and trailing-slash spellings all match rules for `secret/key.txt`; adds Linux enforcement integration tests and a CI sandbox/policy job. ([ORB-10009])
- **Task migration between machines**: new `orbit task export`/`import` pack and restore task bundles as a portable `tar.zst` with integrity validation and collision renumbering; `orbit task reindex` rebuilds the index from bundles, and `--task-id-start` seeds disjoint id ranges. ([ORB-00034])
- **`orbit web connect <ssh-host>`**: view a remote workspace's dashboard over an auto-managed SSH tunnel — picks a free port, starts remote serve, forwards, opens the browser, and tears down on Ctrl-C. ([ORB-00029])
- **Global, multi-workspace dashboard**: `orbit web serve` outside any workspace (or with `--global`) serves every registered workspace via a workspace-keyed runtime map, with a header selector and an aggregate "All workspaces" task view. ([ORB-00030])
- **Dashboard shows each workspace's filesystem location**: the global dashboard surfaces where each workspace lives on disk (home-abbreviated) in the header selector and task Details box, disambiguating same-named workspaces. ([ORB-00037])
- **Aggregate dashboard view no longer 400s**: an `isAggregateView()` predicate gates per-workspace fetches so the "All workspaces" view fetches only the aggregate task list and shows a placeholder for workspace-specific panels instead of erroring. ([ORB-00039])
- **Versioned store-schema migrations**: the store SQLite DB tracks numbered migrations in a `schema_meta` ledger, applies each atomically, adopts pre-ledger DBs via an idempotent baseline, and refuses to open a DB written by a newer orbit. ([ORB-10003])
- **Job-run checkpoint/resume for hard interruptions**: the v2 executor persists a recovery checkpoint after each completed step; dead-owner runs finalize to a new `interrupted` state, and `orbit job resume <run_id>` replays only the remaining steps. ([ORB-10002])
- **Always-on operability: detailed healthz and `orbit doctor`**: `/healthz?detailed=true` runs per-check probes, and `orbit doctor` runs workspace pass/warn/fail health checks. ([ORB-10005])

## 0.9.2

### Highlights

- **`orbit graph` is back as a thin CLI wrapper**: the v2 graph is now reachable from the single `orbit` binary via `orbit graph {sync, search, show, refs, callees, impact, trace, overview, implementors, deps, version, db-path, clean}`, not only the standalone `orbit-graph-cli` binary or the in-process MCP adapter. `orbit-graph-cli` is lib-ified (lib + bin) so both front ends share one command layer with no duplication; the agent-facing graph surface is unchanged (still MCP-only). This amends the ADR-0198 consequence that dropped the subcommand. ([ORB-00396], ADR-0199)
- **Task store crash durability hardened**: the task registry SQLite connection now runs with `synchronous=FULL`, and task-bundle creation fsyncs the bundle directory's parent before returning — so a power loss or OS crash mid-write can no longer leave the task store or a freshly-created bundle in a torn, unrecoverable state. ([ORB-00395], [ORB-00394])

## 0.9.1

This release completes the orbit-graph v2 migration — v1 (orbit-knowledge) is fully decommissioned and v2 is now the only graph surface — and adds a stable protocol for plugging in out-of-process executors.

### Highlights

- **orbit-graph v2 is now the sole graph surface**: the orbit-knowledge (v1) crate and its `orbit.graph.*` builtin tools are removed, the `orbit graph` CLI command is dropped (the v2 graph ships as the standalone `orbit-graph-cli` binary plus an always-on in-process MCP adapter), and `orbit init` no longer builds a graph up front — v2 syncs on demand. The MCP graph surface is now search / show / refs / callees / impact / trace / overview / implementors / deps; `pack` is gone and `callers` is folded into `refs`. ([ORB-00391], [ORB-00389])
- **External Executor Protocol v1**: register a homegrown agent or CLI as an Orbit executor without forking core, through a documented stdin/stdout envelope contract and dynamic out-of-process registration. ([ORB-00384])
- **Graph reads are faster and more accurate**: queries are index-backed and decoupled from a full-worktree rescan, `show` returns UTF-8 text instead of a raw byte array, `trace` resolves far more command handlers, and `refs`/`impact` fall back to fuzzy-name matches when the precise floor is empty. ([ORB-00377], [ORB-00380], [ORB-00386], [ORB-00387], [ORB-00381])

## 0.9.0

This is a security-hardening release: the bulk of the changes close secret-leak, sandbox-escape, network-exposure, and workspace-containment issues found in a focused audit (ORB-00355–ORB-00374).

### Breaking Changes

- **`Shell` activity/job type removed**: the v2 `type: shell` activity surface is deleted end to end — a workspace activity or job declaring `type: shell` now fails to deserialize at load instead of executing. The shell program allowlist was self-asserted within the same workspace-supplied YAML (the gate was a tautology) and `run_shell` spawned with no OS sandbox, cwd confinement, or policy consultation. The `shell_reference` asset and the pure-shell job fixtures/demos are removed; use the sandboxed agent-CLI execution path instead. ([ORB-00374], [ORB-00363])
- **`[execution.env] inherit` config key removed**: an auto-discovered workspace `config.toml` could set `inherit = true` and — because workspace config replaces global — flip agent subprocess spawning to full environment inheritance, leaking the orbit process's API keys and tokens into spawned agents. Env inheritance is now fixed to `false` and is no longer configurable; only the `pass` allowlist remains tunable. Stale `inherit` keys are silently ignored. ([ORB-00365])

### Highlights

- **Secret redaction hardened across audit and logs**: redaction now covers non-UTF-8 audit blobs (previously bypassed entirely), error/bytes fields recorded via `tracing`, and Gemini's HTTP transport no longer places the API key in the URL query string. The pattern redactor also learned major Google / SCM / cloud key formats it previously missed. ([ORB-00358], [ORB-00367], [ORB-00371], [ORB-00359])
- **Sandbox and execution confinement tightened**: the macOS sandbox profile no longer grants unrestricted `file-read*` plus `network*`, an SBPL `(?i)` inline-flag bug that disabled sandbox-exec for all macOS CLI runs is fixed, the `run_command` automation action no longer shell-interpolates rendered templates, and unbounded child stdout/stderr capture (a memory-exhaustion DoS) is now bounded. ([ORB-00370], [ORB-00372], [ORB-00364], [ORB-00362])
- **Dashboard network exposure closed**: `orbit web serve` now refuses to bind any non-loopback host (only `127.0.0.0/8` and `::1`) — the unauthenticated read/write API can no longer be exposed to the network via `--host 0.0.0.0`; bind loopback behind an authenticated tunnel/reverse proxy for remote access. Stored XSS from untrusted task/learning/ADR/friction content rendered in the dashboard is also fixed. ([ORB-00360], [ORB-00355])
- **Secret-file policy matching fixed**: `denyRead`/`denyModify` globs now match dotenv-variant secret files (`.env.local`, etc.), policy glob matching is no longer case-sensitive on case-insensitive filesystems, and audit blobs and JSONL logs are no longer written world-readable. ([ORB-00357], [ORB-00366], [ORB-00368])
- **Workspace containment enforced**: a malicious workspace can no longer override seeded `.orbit/resources/{jobs,activities}/` assets, and graph operations stay confined to the worktree even when an MCP session omits the workspace. ([ORB-00356], [ORB-00361])

## 0.8.2

### Fixes

- **Intel-macOS semantic companion dropped from the release**: `orbit-search-companion` cannot link on `x86_64-apple-darwin` — `ort-sys` (2.0.0-rc.12) ships no ONNX Runtime prebuilt for Intel macOS. The Intel-mac release leg now builds the `orbit` CLI only, and the release publishes companion binaries for macOS-arm64, Linux x86_64, and Linux arm64 only. The Intel-mac CLI tarball still ships; semantic search is unsupported on Intel Macs (it never successfully shipped). Together with the glibc fix in 0.8.1, this completes recovery of the `v0.8.0` release, whose GitHub Release never published while `@orbit-tools/cli@0.8.0` was already on npm. ([ORB-00351])

## 0.8.1

### Fixes

- **Linux release build of the semantic companion**: `orbit-search-companion` failed to link on the release runners — its prebuilt ONNX Runtime (via `ort` / `fastembed`) references glibc 2.38+ symbols (`__isoc23_*`) that don't exist on `ubuntu-22.04` (glibc 2.35), failing both Linux build legs and blocking the GitHub Release. The release workflow now builds the Linux companion on `ubuntu-24.04` (glibc 2.39) while keeping the `orbit` CLI on `ubuntu-22.04`, so the CLI's glibc-2.35 compatibility floor is preserved. This fixes forward after the `v0.8.0` GitHub Release failed to publish while `@orbit-tools/cli@0.8.0` had already been published to npm. ([ORB-00350])

## 0.8.0

### Breaking Changes

- **Agent MCP surface slimmed; `orbit.review-thread.*` alias dropped**: six tools moved off the agent-facing MCP surface to `register_inactive` — `orbit.task.reject`, `orbit.friction.list`, `orbit.friction.show`, `orbit.friction.resolve`, `orbit.learning.comment.list`, and `orbit.learning.upvote`. They stay reachable via the CLI (`orbit tool run`) and `runtime.run_tool`, but `tools/list` over MCP no longer advertises them and `orbit mcp serve` rejects agent calls to them — these are operator/triage actions, while agents file friction via `orbit.friction.add` and discover learnings via `orbit.search`. Separately, the duplicate `orbit.review-thread.*` alias (added in ORB-00273) is removed; the canonical `orbit.task.review_thread.*` form that the README, the `orbit-review-task` skill, and the audit/redaction policy reference is unchanged. Seeded activity allowlists and skill docs were updated to drop the stale references. `EXPECTED_INACTIVE_TOOL_NAMES` length canary moves 21 → 27. ([ORB-00346], [ORB-00348])

### Highlights

- **Dashboard and scoreboard redesign**: the dashboard adopts the new visual mock and the scoreboard gets a phase-1 reskin plus a window-aware backend — a `?window=` selector (1h / 24h / 7d / 30d / all) now scopes scoreboard metrics, on an additive snapshot schema bump (v5 → v6). ([ORB-00345], [ORB-00336], [ORB-00337])
- **Crew and duel composition adapt to detected agents**: `[workflow].default_crew` and `[duel].candidates` are now derived from the agent families detected at `orbit init` rather than hard-coded, so a workspace's defaults match the agents actually installed. ([ORB-00347])
- **Semantic-companion install hardened**: the release workflow now publishes the standalone `orbit-search-companion-*` binaries alongside the CLI tarballs, so `orbit semantic install` can resolve signed companion assets from the GitHub Release. ([ORB-00299])

## 0.7.1

### Fixes

- **Rotate release signing key and recover package installs**: adds `orbit-release-key-3` to the shell and npm installer trust sets, makes it the canonical `plugin/npm/release-signing.pub`, and documents the new current signing path. This patch fixes forward after the `v0.7.0` GitHub Release publish failed before assets were created while `@orbit-tools/cli@0.7.0` had already been published. ([ORB-00292])

## 0.7.0

### Breaking Changes

- **Agent MCP surface trimmed**: six admin/destructive tools moved off the agent-facing MCP surface — `orbit.task.delete`, `orbit.task.lint`, `orbit.semantic.uninstall`, `orbit.adr.list`, `orbit.learning.prune`, `orbit.learning.comment.delete`. They remain registered (`register_inactive`) and reachable via the CLI (`orbit task delete`, `orbit adr list`, etc.) and `runtime.run_tool`; `tools/list` over MCP no longer advertises them and `orbit mcp serve` rejects calls to them. Agents that need ADR enumeration use `orbit.search --kind adr`. A new `orbit adr list` CLI subcommand routes through the tool to preserve filter parity (`--include-remote`, `--status`, `--owner`, etc.). `EXPECTED_INACTIVE_TOOL_NAMES` length canary in `crates/orbit-cli/src/command/mcp/tests/mod.rs` bumps 15 → 21. ([ORB-00289])
- **Semantic companion lookup no longer searches `$PATH`**: normal runtime lookup uses the managed `~/.orbit/embed/bin/` install only. Dev/CI overrides must set `ORBIT_SEARCH_COMPANION=<absolute path>` plus `ORBIT_SEARCH_COMPANION_ALLOW_UNSAFE=1`; managed downloads now require a release-signed checksum manifest before replacement or execution. ([ORB-00265])
- **Envelope and embedding rebuild verbs renamed**: `orbit docs reindex` / `orbit.docs.reindex` is now `orbit docs index` / `orbit.docs.index` for doc-corpus embeddings, and `orbit learning reindex` / `orbit.learning.reindex` is now `orbit learning sync` / `orbit.learning.sync` for YAML-to-SQLite envelope reconciliation. No compatibility aliases are retained. ([ORB-00206], [ORB-00244])
- **`orbit search` mode split and per-kind status syntax**: the query surface now has three visible CLI forms: `orbit search <query>`, `orbit search similar <id>`, and `orbit search path <path>`. The old `orbit search --semantic <id>` and `orbit search --path <path>` forms are removed. `--status` now requires `kind:value` tokens such as `task:open,doc:active,adr:proposed`; bare tokens like `--status open` are rejected. CLI `--field` / `--model` and MCP `field` / `embedding_model` are removed from `orbit search`; MCP `model` remains provenance-only. ADR-0179 supersedes ADR-0175. ([ORB-00205])
- **Per-domain `search` subcommands removed; cross-kind filters on `orbit search`**: `orbit task search`, `orbit docs search`, `orbit learning search` (and the matching `orbit.task.search`, `orbit.docs.search`, `orbit.learning.search` MCP tools) are removed. Replacement: `orbit search --kind {task,doc,learning,adr,all} <query>` for content similarity and kind-specific `list` commands for structural filters. `orbit search --all`, `--tag`, per-kind `--status`, and `orbit search path <path>` cover the previous include-superseded/path/tag use cases. `orbit learning list --path` now uses glob containment rather than exact string match. ([ORB-00202])
- **`orbit search` flag rename**: free-text vector ranking is now `--hybrid` / `hybrid: true`; task-neighbor lookup is now `--semantic <id>` / `semantic: "<id>"`. The old `--semantic` boolean and `--related <id>` surfaces are hard-removed; JSON mode values are now `hybrid` and `neighbor`. Historical phase-1 audit payloads carrying `semantic: true` are orphaned by the no-shim rename. ([ORB-00204])
- **Design-doc tooling retired**: `orbit design check`, `orbit design init/list/show`, `orbit.design.*`, the `orbit-design` skill, the wrapper script, and `make check-design-docs` are gone. Use `orbit-docs`, `orbit.docs.*`, and the same-PR doc update rule; `orbit workspace init --design` still seeds `docs/design/CONVENTIONS.md`. ([ORB-00112], [ORB-00177], [ORB-00182])
- **Search namespace split**: `orbit.semantic.search`, `orbit.semantic.related`, and the `orbit-semantic` skill are removed in favor of `orbit.search` and `orbit-search`; `orbit semantic reindex` is now `orbit semantic index`. Historical `semantic.search` / `semantic.related` audit event names are orphaned by this hard break because there are no external audit-history consumers yet. ([ORB-00196])
- **Low-use CLI commands retired**: `orbit scoreboard`, `orbit metrics`, and `orbit adr migrate` are removed. Their supported replacements are the dashboard scoreboard and metrics views, dashboard HTTP metrics endpoints, and the already-migrated `orbit.adr.*` artifact tools. ([ORB-00183], [ORB-00190], [ORB-00197])
- **Legacy executor `models:` compatibility removed**: executor YAML must use `model_pair_override:`; the one-release `models:` alias and deprecation warning path are gone. ([ORB-00051])

### Highlights

- **Unified knowledge search**: lexical and hybrid search now spans tasks, docs, learnings, and ADRs, with doc/learning/ADR embeddings, task-neighbor lookup, path applicability, and a single `orbit search` mental model. ([ORB-00196], [ORB-00202], [ORB-00203], [ORB-00205], [ORB-00206], [ORB-00216], [ORB-00217])
- **Worktree-aware artifact foundations**: Orbit now distinguishes shared and local `.orbit/` roots, adds a global artifact ID allocator, and lays the groundwork for worktree-local ADR/Learning artifacts while keeping existing stores on the shared root. ([ORB-00199], [ORB-00200], [ORB-00201])
- **Docs and learning context in the agent loop**: PreToolUse learning reminders, `orbit-docs`, indexed design docs, and `task.show --with-context` make project knowledge easier for agents to retrieve before editing. ([ORB-00160], [ORB-00162], [ORB-00163], [ORB-00166])
- **Dashboard and steering improvements**: Audit / Diagnostics side panels, scoreboard grouping, a task resolver, metrics panels, review-thread message panels, and hook-driven async steering make the dashboard a fuller operations surface. ([ORB-00142], [ORB-00144], [ORB-00154], [ORB-00191], [ORB-00211], [ORB-00213], [ORB-00273], [ORB-00274])
- **Release and runtime hardening**: installers authenticate release archives, semantic-companion binaries require signed checksums, key rotation is documented in the installer trust set, and the companion freshness check closes a TOCTOU window. ([ORB-00265], [ORB-00266], [ORB-00270], [ORB-00271])
- **Safer agent writes and execution**: artifact-write redaction, ambient MCP session context, and restricted v2 `proc.spawn` execution reduce the odds of leaking secrets or running in the wrong workspace. ([ORB-00138], [ORB-00256], [ORB-00262])

## 0.6.0

### Breaking Changes

- **Branching model flipped**: `main` is now the release/production branch; `agent-main` is the dev integration branch where task PRs land. Each release tags on `agent-main` then promotes to `main` via merge commit; hotfixes branch from `main` and back-merge to `agent-main`. Install URLs in `README.md` and the website now point at `main`. Retired stub `crates/orbit-core/assets/activities/examples/promote_agent_main.yaml` removed. See `RELEASING.md` §10b and §Hotfix flow. ([ORB-00054])
- **Crew registry replaces role-keyed agent config**: `[agent.planner]`, `[agent.implementer]`, `[agent.reviewer]` blocks are removed in favor of named `[crews.<name>]` registries selected via `[workflow].default_crew` or per-task `crew`. Workspaces with stale schema are rejected at load. ([ORB-00058])
- **`ship-auto` and `ship-local` aliases removed**: `orbit run ship` is now the unified async-by-default command — empty task IDs trigger auto-backlog mode, explicit IDs queue-and-wait instead of fail-fast. ([ORB-00075])
- **Agent identity schema collapsed to family**: `PlanningRoleAssignment` drops `model`; planning-duel artifact paths and signatures rename to `{slot}.md` and `*authored by: {family} / {slot}*`; `resolve_agent_model_pair*` helpers and alias canonicalization removed; scoreboard `by_model` → `by_family`. Includes a read-side migration; downstream consumers indexing on `by_model` keys break. ([ORB-00080])
- **Family-identity migration script required after upgrade**: `scripts/migrate_family_identity.py` rewrites persisted task/friction/run/audit/scoreboard records and four SQLite stores to family-keyed shapes. Dry-run by default; back up before applying. ([ORB-00081])
- **Audit `task.locks.*` and `job run-pipeline-worker` events populate `task_id`/`job_run_id` semantically**: previously these overloaded `target_id`. Downstream analytics joining on `target_id` for these events need updating. ([ORB-00085])
- **`FrictionStatus::Default` derive swap**: enum default impl moved from a hand-rolled `impl` to `#[derive(Default)]` to satisfy a clippy-deny lint. Behaviorally a no-op; listed for completeness. ([ORB-00086])
- **Task relation enum gains `Produces`/`Resolves`; frictions auto-close on Review → Done**: relation enum extension is additive but the auto-friction-close on task completion is a semantics change. A `resolved_by_task` back-pointer is added to friction records. ([ORB-00093])
- **Learning storage layout: flat → per-entity directories**: `.orbit/learnings/<L-id>.yaml` moves to `.orbit/learnings/<L-id>/learning.yaml`. Legacy-layout load returns a typed error directing operators at `orbit learning migrate-layout`. ([ORB-00096])
- **ADR allocation policy**: new ADR headings must first allocate globally via `orbit.adr.add`; local 3-digit ADR headings under `4_decisions.md` are grandfathered. `docs/design/CONVENTIONS.md` §4 updated. ([ORB-00098])
- **Knowledge-graph workspace_root attribution fixed**: graph refs are now keyed on the worktree's actual branch rather than falling back to the main repo's `agent-main`; the missing-ref case rebuilds rather than silently reading the default branch. Cached selectors keyed off the old behavior may need refresh. ([ORB-00099], [ORB-00105])
- **`orbit.task.update` persists `source_task_id`**: the property was previously silently dropped on writes; clients that depended on the drop now see persistence. Empty-string clears the field. ([ORB-00101])
- **MCP schema emitter no longer degrades `object_list` params to `"string"`**: `evidence` and similar fields now emit array-shaped schemas. MCP clients that worked around the bug by string-encoding payloads must send arrays. ([ORB-00102])
- **Ship batch commit message template**: `feat: parallel batch [ORB-id]` is replaced by a deterministic template — `<type>: <truncated title>… [ORB-id] [EXT-id]…` with an optional full-title line, execution-summary paragraph, and `Planned-By` / `Implemented-By` trailers. Release-note builders and `git log --grep 'parallel batch'` workflows break. ([ORB-00107])

### Highlights

- **Grok onboarded as fourth agent family**: sandbox state dir + SBPL allowances; CLI runner + executor YAML; `orbit mcp init --client grok` writes `.grok/config.toml`; duel / scoreboard / friction-stats render zero-grok rows; design folder, commit identity, and docs updated. ([ORB-00043], [ORB-00044], [ORB-00045], [ORB-00046], [ORB-00047], [ORB-00048], [ORB-00049], [ORB-00050], [ORB-00052])
- **Knowledge tab in dashboard**: Learnings subtab (list, supersede, stats), Frictions subtab (triage, resolve, stats, tag-picker sourced from YAML), ADRs subtab (accept, supersede, related-task deep-links), task-detail enrichment, Locked Files panel, per-task crew selector, markdown rendering. ([ORB-00060], [ORB-00061], [ORB-00062], [ORB-00063], [ORB-00067], [ORB-00068], [ORB-00069], [ORB-00073], [ORB-00076], [ORB-00083])
- **Duel-plan agent pool configurable** via `[duel] candidates` + `[duel.models]` in `config.toml`; runtime-host trait methods for candidate/model resolution; preserves fallback for non-duel callers. ([ORB-00072])
- **Cross-artifact task relations**: `Produces` / `Resolves` variants enable typed task ↔ friction / learning links; auto-resolves frictions on Review → Done with a `resolved_by_task` back-pointer. ([ORB-00093])
- **Learning enrichments**: per-learning `comments.jsonl` with push-injection rendering; decay-weighted upvotes with task-anchored idempotency; learning-creation wired into agent activity loops with a checkpoint. ([ORB-00077], [ORB-00094], [ORB-00095])
- **Direct-agent runtime model injection**: `ExecutorDef.model_flag` enables data-driven `-m` / `--model` flag dispatch per step. ([ORB-00053])
- **Ship command unified to async-by-default**: `orbit run ship` empty-task-IDs → auto mode, explicit IDs → gated; waiting-reason fields surfaced through `orbit run history` / `show`. ([ORB-00074], [ORB-00075])
- **Backlog dependency gating**: `list_backlog_tasks` filters by `task_dependencies_ready`, fixing out-of-order auto-pipeline execution. ([ORB-00057])
- **Skill quality nudges**: `orbit-create-task` now teaches optional `complexity`, `dependencies`, `parent_id`, and cross-artifact `relations`; `orbit.friction.add` description enumerates the tag taxonomy from YAML. ([ORB-00064], [ORB-00070], [ORB-00104])

## 0.5.4

### Features

- **Project-learnings push-injection (L1/L2/L3)**: relevant learning summaries are now injected into agent context at three layers — engine pre-prompt before runtime spawn, MCP sidecar on path-bearing tools (`orbit.graph.show`, `orbit.graph.refs`, `orbit.task.show`), and a Claude Code `PreToolUse` hook on `Edit | Write | Read`. Summary-only payloads with per-session dedup, per-call caps, and an `ORBIT_SESSION_ID` envelope for cross-process dedup. ([ORB-00009])
- **First-class design-docs surface (`orbit.design.*` + `orbit design check` CLI)**: four MCP tools (`init`, `list`, `show`, `check`) plus a Rust port of the design-doc decay checker, with `orbit workspace init --design` seeding `docs/design/CONVENTIONS.md` when absent. `make check-design-docs` and `scripts/check_design_doc_decay.py` now wrap the Rust path. ([ORB-00019])
- **Default-seeded skills aligned across asset, registry, plugin, and router catalogs**: `orbit-learning` and `orbit-design` onboarded; `orbit-review-task` and the semantic-search skill brought into the default seed and the plugin's `skills/` symlinks; three drift-detection unit tests guard the four catalogs against recurrence. Default seed bumped 7 → 11. ([ORB-00020], [ORB-00022])
- **`orbit workspace init --inject-agent-rules`**: opt-in flag writes an idempotent Orbit-rules block into `CLAUDE.md` and `AGENTS.md` at the workspace root, delimited by `<!-- orbit-managed:start/end -->` markers. Block content sourced from an editable asset; malformed marker pairs refuse to write. ([ORB-00023])
- **Inline task status transitions in the dashboard**: per-task actions row gains a status selector wired through the existing `PATCH /tasks/:id` backend, ordered by `STATUS_ORDER` with `done` last and excluding `rejected`/`archived`/`friction`. Surfaces a "no longer shown in dashboard list" notice when transitioning to `done`. ([ORB-00025])
- **`orbit.learning.*` exposed over MCP**: the full eight-tool learning surface (`add`, `list`, `search`, `show`, `update`, `supersede`, `prune`, `reindex`) is now reachable from every MCP client, not just `orbit tool run`. Restores parity with the `orbit-learning` skill instructions. ([ORB-00039])

## 0.5.3

### Features

- **Claude Code plugin SessionStart hook**: the Orbit plugin now ships a `SessionStart` hook (`plugin/hooks/check-workspace.sh`) that detects an uninitialized workspace via a pure filesystem walk and surfaces a `systemMessage` instructing the user to run `orbit init` / `orbit workspace init`. Closes the silent-no-op gap where `orbit mcp serve` would attach with zero tools and no in-session signal. ([ORB-00018])

### Fixes

- **No-diff PR handoffs**: `pr_open` now treats branches with zero commits ahead of the configured base as successful repository-noop handoffs, moves completed tasks to `review`, returns `pr_created: false`, and avoids creating an empty GitHub PR. ([ORB-00016])

## 0.5.1

### Fixes

- **Deprecation warning routes through `tracing`**: the `knowledge.task_id_pattern` deprecation notice was emitted via `writeln!` directly to stderr from `orbit-core`, contradicting the `CLAUDE.md` "`tracing` for diagnostics; `eprintln!` only in `orbit-cli`" rule and leaking into `cargo test` output. Now goes through `tracing::warn!` with a structured `config` field.

## 0.5.0

### Breaking Changes

- **Legacy task artifact store removed**: the v1 single-file task store and its migration helpers were deleted in favor of the v2 bundle store. `[task] artifact_store` accepts `"v2"` as a no-op for forward compatibility and rejects `"legacy"` with an explicit migration error. Workspaces still on legacy storage must migrate under v0.4.0 before upgrading. ([commit e9582eba], [commit 222f6020], [commit 123f89f7])
- **`Task.workspace_path` / `Task.repo_root` dropped from the update path**: `TaskAutomationUpdate`, `TaskRecordUpdateParams`, and `TaskDocumentUpdateParams` no longer accept these fields, and the v2 document layer rejects them at load. Worktree setup and parallel-batch dispatch no longer thread them through. The fields remain on the public DTO via projection from workspace metadata, but write-path inputs that include them now fail. ([commit 6beb14a2])

### Features

- **ADR-artifact subsystem (`orbit.adr.*`)**: ADRs lift out of per-feature `4_decisions.md` markdown into first-class artifacts at `.orbit/adrs/<status>/<id>/{adr.yaml,body.md}` with globally-unique `ADR-NNNN` IDs and a three-state lifecycle (proposed/accepted/superseded). Ships domain types, a SQLite envelope index, a file store with per-ADR `fs2` locks, five tools (`add`, `show`, `list`, `update`, `supersede`) with lifecycle audit rows, an `orbit adr migrate` one-shot, and a parser/sweeper hardened against rollup-bullet form and code-fenced examples. Migration imported 142 ADRs (97 accepted / 39 proposed / 6 superseded) across the existing corpus. The envelope's `legacy_id: String` field was renamed to `legacy_ids: Vec<String>` mid-development per the ADR-002 amendment; pre-GA churn, no external consumers yet. ([T20260510-27], [T20260510-28], [T20260511-1], [T20260511-2], [T20260511-3], [T20260511-11])
- **Project learnings subsystem (`orbit.learning.*`)**: workspace-scoped `LearningFileStore` under `.orbit/learnings/<id>/learning.yaml` with a SQLite `learnings_index` for fast scope-glob lookups on the injection hot path. Eight MCP tools (`add`, `list`, `search`, `show`, `update`, `supersede`, `reindex`, `prune`) plus matching `orbit learning <verb>` CLI; `orbit learning migrate-layout` upgrades legacy flat workspaces. Learnings travel with the repo via a carved-out `.gitignore` entry. End-to-end dispatch latency p95 ≈ 0.04 ms at 500 records. ([T20260511-5], [T20260511-6], [ORB-00096])
- **Plugin install contract locked down**: `make release-check` enforces version lockstep across `plugin/npm/package.json`, `plugin/.claude-plugin/plugin.json`, `npm view @orbit-tools/cli`, and `gh release list -L 1`; `scripts/smoke-plugin-install.sh` exercises the published `@orbit-tools/cli@latest` postinstall + MCP `tools/list` handshake; `.github/workflows/smoke-plugin-install.yml` runs the smoke weekly and on every `v*` tag on macOS and Linux; `docs/RELEASE.md` codifies the chain. v0.5.0 switched the npm publish step to manual after the workflow ran into account-level 2FA. ([ORB-00012], [ORB-00014])
- **Typed error discriminators**: `KnowledgeError.kind` is now the typed `KnowledgeErrorKind` enum, and ten per-kind `OrbitError::*NotFound(String)` variants consolidate into `NotFound { kind: NotFoundKind, id: String }` with exhaustive matches in every error-code translator. JSON wire shape is preserved via `#[serde]`; internal Rust matchers move to the typed kind. ([ORB-00001])
- **Property + snapshot tests on protocol boundaries**: proptest-backed `Selector` display/parse roundtrip (256 cases per variant), multi-threaded `GraphLockGuard`/`LockStore` concurrency with a 5-second deadline, and committed JSON-snapshot coverage for `AuditGuard` success/failure/denied events. ([ORB-00002])
- **Knowledge graph workflow relocation**: `build`/`show`/`search`/`history` workflows moved from `orbit-tools` into a new `orbit_knowledge::workflows` module, so `orbit-knowledge` owns both the tool surface (`commands/`) and the host application surface (`workflows/`). ([commit 5fc2b72c])
- **Forward-only YAML migration framework**: `orbit_common::migration::Plan` chains `Value → Value` steps keyed on `schema_version`; `OrbitError::Migration` separates chain failures from store/parse errors; the v2 task-bundle envelope read path now flows through `task_migrations::envelope_plan()` (empty chain today — next schema bump adds one `add_step` call). ([commit 01928e76])
- **Semantic companion install hardening**: companion installation is version-aware, `--force` reinstalls supported, and background-companion stderr is suppressed during task-mutation indexing. ([T20260510-26])

## 0.4.0

### Breaking Changes

- **Friction reports relocated**: friction is no longer a task type or status. Records live as append-only markdown under `.orbit/frictions/{yyyy}-{mm}/F{nnn}.md` and are managed through `orbit.friction.add/list/show/stats`. `orbit.task.add` rejects `type: friction` / `status: friction`; web API and scoreboard JSON drop `friction_bounty`. ([T20260510-13])
- **Task type taxonomy reduced**: the `task | feature | epic | issue | bug | chore | refactor | friction` enum collapses to `feature | bug | refactor | chore`. `orbit.task.add` and `orbit.task.update` reject the removed values; existing tasks were migrated. ([T20260510-14])
- **Attribution narrowed to `model`**: the `agent` field is removed from `Actor`; `orbit.task.add` rejects an `agent` parameter and Orbit infers the agent family from `model` via `agent_from_model`. MCP `orbit_task_list`, `orbit_task_search`, and `orbit_task_review_thread_list` responses are now object-shaped (previously top-level arrays) so Cursor and VS Code accept them. ([T20260510-15])
- **Knowledge-graph leaf IDs unified across extractors**: Python, Rust, Java, and TypeScript leaf selectors now use a single canonical form so SQL and JSON paths return set-equivalent results. `GRAPH_SQLITE_INDEX_SCHEMA_VERSION` bumps; consumers caching selectors must rebuild. ([T20260510-7])
- **Semantic search requires a companion binary**: `orbit-embed-companion` is installed separately via `orbit semantic install`; `orbit semantic *` and the matching MCP tools fail until it is present. ([T20260510-9], [T20260510-10])
- **`JobV2Step` rejects multi-body shapes**: YAML steps that previously parsed silently with both `target` and `parallel` (or any other body combination) now fail at load. ([T20260509-31])
- **`orbit-locks` skill removed**: the seeded `orbit-locks/SKILL.md` and the ad-hoc `orbit.task.locks*` instructions in the seeded `orbit` skill are gone — the gate pipeline still owns reservations. External agent prompts referencing the skill must be updated. ([T20260510-17])

### Features

- **Knowledge graph latency wins**: lazy source hydration via `GraphReadOptions`, a bounded default-ranking work cap on search, and a `BinaryHeap` top-K in `overview.top_files`. ([T20260509-65], [T20260509-67], [T20260509-68])
- **Knowledge command surface**: graph business logic — ranking, classification, fast-path orchestration — relocated into `orbit_knowledge::commands::*` so non-tool consumers share canonical behavior. ([T20260510-5])
- **Semantic search subsystem**: `orbit-embed` client, `orbit-embed-companion` binary, `embeddings` and `tasks_fts` SQLite schema, paragraph chunker, BLAKE3 dedup, task-mutation index hooks, and `orbit semantic install/uninstall/reindex/stats/search/related` CLI plus MCP surface. ([T20260510-3], [T20260510-9], [T20260510-10], [T20260510-20])
- **Task tags**: first-class `tags: Vec<String>` field with normalized SQLite index and `--tag` filtering on `orbit task list/search`. ([T20260510-12])
- **Activity/job runtime polish**: wildcard-aware tool allowlists honored at dispatch and HTTP-loop schema advertisement, asset-load-time allowlist validation, agent-loop `on_denial: continue`, literal-boolean condition atoms, and exclusive locking on duel scoreboard appends. ([T20260509-15], [T20260509-22], [T20260509-23], [T20260509-25], [T20260509-32])
- **Recovery role configurability**: seeded step-failure recovery activity uses `role: reviewer` and resolves agent/model from `[agent.reviewer]` config instead of hardcoded Codex. ([T20260509-14])
- **Done-task sync cap**: website task sync caps generated pages to the 100 most recent `done` tasks. ([T20260509-20])
- **Debug-job-failure skill**: seeded `orbit-debug-job-failure` SKILL.md teaching agents how to investigate failed/stuck/cancelled job runs across run state, audit events, blobs, and live processes. ([T20260509-79])

## 0.3.1

### Features

- **Pipeline dispatch reliability**: hardened parallel, gate, and epic pipelines with failed-child completion handling, longer task lock coverage, epic timeout/convergence fixes, resolved workspace subprocess cwd, and per-step agent log/error surfacing. ([T20260427-34], [T20260427-36], [T20260427-38], [T20260427-40], [T20260508-8], [T20260508-14])
- **Metrics and public docs**: split the public metrics surface into Operations and Scoreboard views, added done-task sync pages for orbit-cli.com, refreshed positioning/reference docs, and refined the website UI. ([T20260508-4], [T20260508-16], [T20260508-19], [T20260508-20], [T20260507-21])
- **Registry and benchmark tooling**: added the `orbit-registry` crate and identity-key benchmark harness for exercising knowledge graph selector stability. ([T20260507-12], [T20260508-2])

### Fixes

- **macOS sandbox and CLI execution**: allowed Claude's `$HOME/.claude.json` lock/tmp siblings, re-allowed the active job-run worktree after global deny rules, and demoted successful CLI exits when the inner Orbit envelope reported failure. ([T20260508-13], [T20260508-17])
- **Workflow defaults and links**: made workflow base branches resolve from `[workflow] base_branch` when CLI flags are omitted, and fixed task-ID links in generated PR bodies with an opt-in URL template. ([T20260508-11], [T20260508-12])
- **CI clippy guardrails**: grouped macOS sandbox spawn inputs into a request struct so strict workspace clippy passes under `-D warnings`. ([T20260508-21])

## 0.3.0

### Release scope

- **Stable surface: CLI agent backends.** v1 supports `backend: cli` as the stable agent invocation path, running Codex, Claude Code, Gemini CLI, and other official CLIs as supervised subprocesses. `backend: http` (`LoopTransport`) and the Groundhog checkpoint runner remain preview-only for v1; they are exercised in tests but can change before v2.

### Breaking Changes

- **Activity/job schema v1 removed**: loaders now reject `schemaVersion: 1` activity/job assets, the v1 reconcile/runtime/store paths are gone, and `schemaVersion: 2` is the canonical activity/job surface. ([T20260419-2156], [T20260420-0036])
- **Workflow commands reorganized**: stable entrypoints are `orbit run ship <TASK_ID>...`, `orbit run ship --mode local <TASK_ID>...`, `orbit run ship-auto`, `orbit run duel-plan <TASK_ID>`, and `orbit run job <JOB_ID>`. The direct `orbit run <JOB_ID>` shorthand and workflow-specific `run ship list/show` and `run duel list/show` commands were removed; use `orbit run history` and `orbit run show` for job-run inspection. ([T20260417-0248], [T20260419-0355], [T20260425-2010], [T20260426-0742])
- **Task attribution history moved to `orbit graph history`**: selector history is graph-owned, so the query now lives next to `orbit graph search/show`, and rebuilds use `orbit graph build`. Both `orbit graph build` and `orbit graph history` accept `--task-id-pattern <regex>`; workspace config `knowledge.task_id_pattern` is the steady-state setting, with CLI flag > config > Orbit default precedence. The selected pattern is recorded in `manifest.json`, and mismatches emit a stderr warning. `orbit.graph.history` exposes the same surface to MCP clients. ([T20260426-0507])

### Features

- **Activity/job v2 runtime**: added schema v2 activities and jobs with typed DAG blocks (`parallel`, `fan_out`, `loop`, `retry`, `when`), activity name resolution, `backend: auto` normalization, `backend: cli` dispatch, HTTP agent loops, session-bound loop steps, and a v2 audit envelope with workspace provenance. ([T20260418-2018], [T20260418-2019], [T20260418-2143], [T20260418-2210], [T20260419-0002], [T20260419-0104])
- **Seeded task pipelines**: added load-bearing seeded workflows for PR, local, gate, auto-dispatch, and epic shipment, including task reservations, backlog bundling, admission-controlled dispatch, and session-backed epic orchestration. ([T20260419-0622-3], [T20260419-0623], [T20260419-0623-2], [T20260419-2347])
- **Knowledge graph**: added the Rust `orbit-knowledge` graph, `orbit graph build/update/search/show`, graph MCP tools, compact overviews, callers/implementors/dependency navigation, edit buffering, shared locks, auto-refresh, branch-scoped refs, task-ID attribution metadata, and markdown/config/table extraction. ([T20260411-0424], [T20260412-0645-2], [T20260412-0645-3], [T20260421-0358], [T20260421-0528], [T20260422-1540])
- **MCP integrations**: added the `orbit-mcp` crate, `orbit mcp serve`, safe default graph/task tool exposure, external MCP/plugin tooling, and `orbit mcp init/remove` setup for Claude, Codex, and Gemini clients. ([T20260418-0336], [T20260419-0236], [T20260422-1713], [T20260426-0354])
- **Dashboard and observability**: added `orbit web serve`; task, job, audit, scoreboard, and dashboard APIs; diagnostics and recent-runs views; task actions; copyable task IDs; connection health; skeleton/loading states; markdown rendering; and live-data animations. ([T20260417-0346], [T20260417-0412], [T20260417-0427], [T20260417-0437], [T20260417-0528], [T20260418-2004], [T20260426-0354])
- **Task planning and search**: added structured task plans, dependency support, epic task type support, selector-first task context, agent task search, and richer task field projection for agent/tool callers. ([T20260419-2300], [T20260420-0509-2], [T20260420-0521], [T20260421-0445], [T20260422-1756])
- **Groundhog execution model (preview)**: added Groundhog chronicle serialization, workspace snapshots, verb tools, checkpoint verification, and a dedicated Groundhog v1 activity runner. ([T20260420-0509], [T20260420-0509-3], [T20260420-0509-4], [T20260420-0510], [T20260420-0510-2])
- **Provider and evaluation support**: added Gemini support, configurable agent/model selection, provider invocation traces, HTTP LoopTransport implementations for Anthropic/OpenAI-compatible/Gemini providers, planning duels, scoreboard attribution improvements, and versioned knowledge-graph benchmark harnesses. ([T20260411-1937-2], [T20260412-0457-2], [T20260412-1939], [T20260412-2129], [T20260418-0645], [T20260418-0759], [T20260422-1609])

## 0.2.0

### Features

- **Parallel batch execution**: dispatch and execute multiple tasks in parallel with file-level conflict detection and shared worktrees
- **Auto-cleanup on merge**: ship workflow now deletes the remote branch after a successful PR merge

### Fixes

- **`--parallelism` flag**: serialized as JSON integer instead of string, fixing schema validation failure on `orbit run ship --parallelism N`
- **Stale default artifacts**: `orbit workspace init` now always refreshes default skills, activities, and jobs to their latest embedded versions (custom artifacts are preserved)
- **Clippy warning**: resolved unused-mut warning and removed clippy from CI

## 0.1.0

Initial release of Orbit.

### Core

- **Task lifecycle**: propose, approve, implement, review, and archive tasks with full history tracking
- **Activity system**: reusable operations with defined input/output schemas and three spec types (agent_invoke, cli_command, automation)
- **Job engine**: composable multi-step pipelines with conditional execution, retry logic, nested jobs, and parallel dispatch
- **Workflow aliases**: `orbit run ship`, `orbit run ship-local`, `orbit run review` as ergonomic entry points over raw job invocation
- **Multi-agent orchestration**: parallel task workers with file-level locking in shared worktrees
- **Multi-model strategy**: configurable agent/model per job step (e.g., Opus for planning, Codex for implementation)

### CLI

- Grouped command surface: run workflows, manage work, configure and inspect
- JSON and table output modes across all commands
- Audit event logging for every CLI invocation

### Infrastructure

- Layered Rust crate architecture (types, policy, exec, tools, store, agent, engine, core, cli)
- Two-root workspace model: global (`~/.orbit/`) and workspace-local (`.orbit/`)
- File-based (YAML) and SQLite persistence
- RBAC policy evaluation engine
- Process sandboxing and timeout handling
- Skill system for agent prompt composition

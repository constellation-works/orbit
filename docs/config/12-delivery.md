---
type: context
summary: "Settings for the pull requests, commit messages and branch names Orbit creates: templates, labels, reviewers, required sections, screenshots, which pull requests Orbit closes, and the commit-message standard."
reader: "an operator who wants to change how Orbit words, labels and closes its pull requests, commits and branches"
question: "what can I set, and what does each key do?"
created_date: 2026-11-27
---

# Pull requests, commits, and branches

This page lists the `[pr]`, `[commit]` and `[branch]` settings an operator uses to change the pull requests, commit messages and branch names Orbit creates, and says when Orbit closes those pull requests.

A delivery is how Orbit gets one task's change into the repository: a branch, commits and a pull request (PR). Landing is the merge of that PR. The forge is the Git host, such as GitHub. With none of the template keys set, titles, bodies, commit messages and branch names are Orbit's own, byte for byte. Every key below is an advanced key: `orbit config show` lists it only when a layer sets it.

**On this page**

- [Set pull request options](#set-pull-request-options)
- [Set commit and branch options](#set-commit-and-branch-options)
- [Write templates for titles, bodies, commits and branches](#write-templates-for-titles-bodies-commits-and-branches)
- [Label pull requests and request reviewers](#label-pull-requests-and-request-reviewers)
- [Require sections in the pull request body](#require-sections-in-the-pull-request-body)
- [Show screenshots in the pull request](#show-screenshots-in-the-pull-request)
- [Find out which pull requests Orbit closes](#find-out-which-pull-requests-orbit-closes)
- [Read the commit-message standard](#read-the-commit-message-standard)
- [Details](#details)

<a id="pr--pull-requests"></a>

## Set pull request options

| Key | Default | What it does |
|---|---|---|
| `pr.task_url_template` | unset | URL template that links a task ID in PR descriptions, with `{task_id}` as the placeholder. See [Link a task ID in the description](#link-a-task-id-in-the-description) |
| `pr.delivery_authors` | `[]` | Forge logins, case-insensitive, whose PRs count as Orbit-authored. See [Name the logins that author Orbit's PRs](#name-the-logins-that-author-orbits-prs) |
| `pr.title_template` | unset | Template for a single-task PR title. Unset: the task title. See [Placeholders](#placeholders) |
| `pr.body_template` | unset | `"repo"` or a repository-relative path, read at the delivery's base revision. Unset: Orbit's layout. See [Body template lookup](#body-template-lookup) |
| `pr.agent_sections` | `[]` | Body headings the implementer may fill through the `pr-sections.json` task artifact. See [Require sections in the pull request body](#require-sections-in-the-pull-request-body) |
| `pr.required_sections` | `[]` | Body headings the implementer must fill. A gap follows `pr.missing_required_section` |
| `pr.missing_required_section` | `draft` | `draft`: open the PR as a draft (with a note under any unfilled heading). `refuse`: open no PR and fail `pr_open`. Both record a `pr_section_gap` history event |
| `pr.required_fields` | `[]` | Line-oriented `Key: value` field names that must be non-empty and non-placeholder in the rendered PR body before ready publication. A gap follows `pr.missing_required_section`. See [Require line-oriented evidence fields](#require-line-oriented-evidence-fields) |
| `pr.labels` | `[]` | Labels that `gh pr create` applies to each PR Orbit opens |
| `pr.awaiting_approval_label` | unset | Label kept on a pull request while only a person's approval is missing ([details](#mark-pull-requests-that-wait-only-for-approval)) |
| `pr.task_tag_labels` | `[]` | Allowlist of task tags mirrored as PR labels, matched exactly (case-sensitive) |
| `pr.task_type_labels` | `{}` | Table mapping `feature`, `bug`, `refactor` or `chore` to a PR label name. Unknown types are refused |
| `pr.reviewers` | `[]` | Reviewers, as logins or `org/team`, requested on each PR Orbit opens |

`pr_open` is the pipeline step that opens or reuses the delivery PR.

### Which host's settings apply

A follower is another machine that pulls work from this one, the owner. When a follower opens a PR for the owner's task, these keys come from the owner, as they stood when it admitted the claim:

- `pr.title_template`, `pr.body_template` and `pr.task_url_template`
- `pr.agent_sections`, `pr.required_sections`, `pr.missing_required_section` and `pr.required_fields`
- `pr.labels`, `pr.task_tag_labels`, `pr.task_type_labels` and `pr.reviewers`
- The owner's `workflow.approval_hold_tags`, which decides which tasks' text stays off the PR

The follower's own values for them are ignored, and a key the owner leaves unset stays unset. `pr.body_template` travels as its configured value; the template is still read at the delivery's base revision. `pr.delivery_authors` and every other `pr.*` and `commit.*` key stay each host's own.

A follower publishes a task's protected text only when it knows the owner's tag list. It withholds the text of every task in the delivery when:

- the owner's build is too old to send these settings
- the follower cannot read the claim that holds them
- an older owner still sets the removed `pr.publish_held_task_text = true`, which sends no tag list

In the first two cases the follower's own keys still set the PR's title, body template, labels and the rest. A follower on an older build ignores the owner's settings and uses its own.

On a follower, the `pull-gates` row of `orbit doctor` names each of these keys whose local value differs from the owner's.

### Link a task ID in the description

`pr.task_url_template` makes a task ID in a PR description a link. New PRs use this URL or a plain task ID. URLs from historical PRs and other external references never select the link.

An authenticated same-PR continuation may link its verified target when this key is unset. A continuation is a later run that carries on with the same PR.

### Keep a held task's text off the pull request

A task can carry a tag that [`workflow.approval_hold_tags`](04-workflow-tags.md#hold-proposals-for-a-person) lists, by default `security`, `security-review` or `breaking-change`. Its PR carries the title, the execution summary, the validation results without a flaky test's raw rerun output, and a note of how many review findings were fixed and in which commit. The description, the acceptance criteria and what the reviewer wrote on each finding and check stay on the task, and the reviewer's commit has a generic subject. In a PR or commit template, `{{description}}` and `{{acceptance_criteria}}` render empty for it. If a failed run opens a `[BLOCKED]` PR, its body names the failed step, the error code and the `orbit run show` command that prints the failure message, not the message itself.

No setting publishes them. The title and the execution summary are always published in the PR, and the commit may use the execution summary as its body. Agent-filled PR sections and a body supplied to the run are published too. Name the change made in the execution summary and agent-filled sections; keep details of the gap and its evidence on the task. On a follower the owner's tag list applies, and without that list every task's text is withheld; see [Which host's settings apply](#which-hosts-settings-apply).

### Name the logins that author Orbit's PRs

`pr.delivery_authors` is the delivery-login test for which PRs count as Orbit-authored. Orbit uses it to [close PRs](#find-out-which-pull-requests-orbit-closes) and to settle a task from its delivery PR merged outside Orbit. See [stuck job runs](../runbooks/RB-33-settle-merged-delivery-prs.md#a-delivery-pull-request-merged-outside-orbit).

For that login test, authorship is decided by login alone: a PR you opened by hand under a delivery login counts as Orbit-authored — by default, your own `gh` login — and Orbit may close it when it also passes the [branch and body tests](#which-prs-orbit-may-close).

That PR settles its task only after an operator [links it](../runbooks/RB-33-settle-merged-delivery-prs.md#a-pull-request-you-opened-by-hand) — or, when the owning host turns on [`machine.delivery.agent_link`](02-machine.md#let-agent-sessions-link-pull-requests) (off by default), after an identified agent session links it while open and the merge meets the [agent-session settlement conditions](../runbooks/RB-33-settle-merged-delivery-prs.md#a-session-the-host-lets-link).

An accepted follower handoff is the second way in: its PR needs no listed login, but closure still requires the branch and body tests, and delivery requires the handoff's recorded landing branch.

Empty means the login `gh` is authenticated as on this machine. Add a follower's login if it opens PRs this owner has not accepted as a handoff. A follower is another machine that pulls work from this one, the owner. See the [distributed drain runbook](../runbooks/RB-39-owner-landing.md).

<a id="commit-and-branch--commit-messages-and-branch-names"></a>

## Set commit and branch options

| Key | Default | What it does |
|---|---|---|
| `commit.subject_template` | unset | Template for a single-task commit subject. It must contain `[{{task_id}}]`. Unset: Orbit's subjects |
| `commit.body_template` | unset | Template for a single-task commit body, placed before the trailers. Unset: Orbit's bodies |
| `commit.implementer_email` | unset | Bare Git email address for implementer commits and co-author trailers. Unset: `implementer@orbit.invalid` |
| `commit.reviewer_email` | unset | Bare Git email address for reviewer repair commits. Unset: `reviewer@orbit.invalid` |
| `commit.recovery_email` | unset | Bare Git email address for step-recovery commits. Unset: `recovery@orbit.invalid` |
| `commit.committer_email` | unset | Bare Git email address for Orbit's committer role and Orbit-authored fallback commits. Unset: `orbit@orbit.invalid` |
| `branch.name_template` | `{{prefix}}/{{task_id}}-{{hash}}` | Name of a single-task delivery branch. It must contain `{{task_id}}` and `{{hash}}` |

The [commit-message standard](#read-the-commit-message-standard) holds the rules that always apply, whatever these templates say.

<a id="delivery-templates-pr-commit-and-branch"></a>

## Write templates for titles, bodies, commits and branches

Templates apply to single-task deliveries. A bundle is one delivery of several tasks. It keeps Orbit's batch body, `[Bundle]` title, batch commit and `<prefix>/bundle-<hash>` branch.

### Placeholders

A placeholder is `{{name}}`, with optional spaces inside the braces. An unknown or misplaced placeholder, or an unterminated `{{`, fails the configuration load. The error names the key and the placeholder.

| Placeholder | Works in | Value |
|---|---|---|
| `task_id` | Text and branch templates | The task ID |
| `title` | Text templates | The task title |
| `type` | Text templates | `feat`, `fix`, `refactor` or `chore`, from the task type |
| `description` | Text templates | The task description |
| `acceptance_criteria` | Text templates | The criteria as a checklist |
| `execution_summary` | Text templates | The task's execution summary. Empty when it has none worth showing |
| `validation` | Text templates | The fixed line `- Not reported` |
| `freshness` | Text templates | Base and head refs, with behind and ahead counts. Empty in commits |
| `task_url` | Text templates | The URL from `pr.task_url_template`. Empty when that key is unset |
| `ext.<system>` | Text and branch templates | The task's external reference ID for that system. Text templates render it empty when the task has none |
| `prefix` | Branch templates | The branch prefix of the `worktree_setup` step, `orbit` by default |
| `hash` | Branch templates | Eight hex characters of the run ID |

Text templates are `pr.title_template`, the PR body and `commit.*_template`. `worktree_setup` is the step that creates the run's worktree and names its branch. PR titles and commit subjects collapse to one line.

### Body template lookup

`pr.body_template = "repo"` reads the forge's PR template at the delivery's base revision. Orbit takes the first `pull_request_template.md`, in any letter case, in `.github/`, the repository root, then `docs/`. With none there, Orbit's layout is used.

Any other value is a repository-relative path. It may hold no absolute path, `\`, `:`, `.` or `..` component. The file must exist at the base revision, or `pr_open` fails.

The template is never read from the candidate branch, so a task cannot rewrite the body it is published with. Orbit checks a file's placeholders when `pr_open` renders it. An unknown one fails that step, in phase `automation.vcs.pr.body`. The error names `pr.body_template` and the placeholder, and no PR opens.

### Task identity comment

A single-task body rendered from a template always ends with the comment `<!-- orbit-delivery-task: <TASK-ID> -->`. It comes after the template text, the signature and the orchestration trailer. Orbit generates it; it is not part of the template. Orbit's own layout already names the task and does not add it.

Delivery readers require three things: a branch that `branch.name_template` names for the task, that task ID as a whole token in the body, and an Orbit author. The comment supplies the token when the template has no `{{task_id}}` placeholder. It stays when the body is cut to GitHub's size limit.

### Commit subject templates

A subject keeps the 72-character budget, counted before account-mention protection. When a `commit.subject_template` render is too long, Orbit shortens `{{title}}` at a word boundary, never with an ellipsis. It keeps the rest of the template, including the `[<TASK-ID>]` marker that checks such as already-landed detection read. The full title then leads the body.

The rendered subject must follow the [subject grammar](#subject). One that does not (still over budget, no `<type>: ` prefix, or an ellipsis) is logged as a warning, and Orbit's own subject is used. The template must contain `[{{task_id}}]`.

### Branch names

`{{hash}}` comes from the run ID, so a branch name is stable across a run's retries. With `ext.*` placeholders, an existing local branch that carries the run's hash is reused, even if the task's refs changed.

Orbit checks a sample render at load, and each real render when `worktree_setup` names the branch. It refuses a name before creating any ref when the name:

- is empty, or contains `..`, `@{`, whitespace, a control character, or one of `~^:?*[\`;
- starts with `-`, or ends with `.`;
- has an empty component, or a component that starts with `.` or ends in `.lock`.

### How readers find a task from its branch

Some readers find a task from a branch: PR closure, external-merge settlement, PR adoption and CI-failure filing. They match the complete template, including the eight-character hex hash and any trailing literal, with `prefix` bound to `orbit`.

A task token inside an external reference, or a prefix of the owning task ID, does not establish ownership. An external reference is matched verbatim, including an ID that contains `/`. The fixed hash length also lets readers identify the task when `{{hash}}` immediately follows `{{task_id}}`.

## Label pull requests and request reviewers

`pr.labels` and `pr.reviewers` apply when `pr_open` creates a PR, through `gh pr create --label` and `--reviewer`. Orbit refuses an entry that starts with `-`, and a blank entry. It trims entries and drops case-insensitive repeats.

Task-derived labels are opt-in and separate from `pr.labels`. This example mirrors the `ui` and `security` tags, and labels bugs `bug` and features `enhancement`:

```toml
[pr]
task_tag_labels = ["ui", "security"]

[pr.task_type_labels]
bug = "bug"
feature = "enhancement"
```

After Orbit creates or reuses a PR, it adds the union of two sets. One is the allowlisted tags present on every delivered task. The other is their mapped type labels. Empty settings add no forge commands. Label names must be non-empty and must not start with `-`, as with `pr.labels`.

Orbit creates missing labels and accepts existing ones without changing their color or description. Then it adds the labels. Label creation and application use normal transient retries.

Any remaining failure is warned and recorded in the `pr_open` output, in `task_labels.applied` and `task_labels.failed` (label and reason). The PR step still succeeds with its original decision and PR identity. Orbit never removes these labels or syncs later task edits.

### Mark pull requests that wait only for approval

Set `pr.awaiting_approval_label` to a label name to find, in GitHub's own list, the pull requests that need only a person's yes:

```toml
[pr]
awaiting_approval_label = "awaiting approval"
```

Unset, the default, Orbit sends no such label request. The owner's setting applies, also to pull requests a follower opens. The owner's scheduler pass always refreshes the same cached state for the dashboard's **Waiting for you** pill, whether or not this label is set; reading a task list sends no request to GitHub. When that cached observation is missing, null, or unreadable, the pill stays hidden. A matching recorded completion hold still shows while its stopped landing is held, as **Held for a person** in Delivery. After that approval is withdrawn, Delivery shows the withdrawal instead, and the hold's facts stay visible on the task's Overview while the task remains in review. When the label is set, the scheduler pass adds the label while all of these hold for the pull request's current head:

1. A person must approve the landing: a [`completion.hold`](11-review.md#completionhold--keep-risky-completions-in-review) rule holds the delivery, or `workflow.distributed_completion` is `review`, and nobody has approved yet. A dashboard approval of a held pull request counts only while the head commit and base branch name are the ones it approved. An operator's `--delivery-pr` link approves the head it names; it does not end a hold.
2. Someone other than the author accepted exactly this head. That is Orbit's own review certificate, or an accepted review verdict recorded through `orbit.task.update`. A comment never counts. A later verdict on the same head that requests changes cancels it.
3. The required checks passed and the branch has no conflict.

Orbit takes the label off after an approval, a new head, a merge or a close. It reads a pull request's head and checks at most every five minutes while the task's records stay the same, so a new head can keep the label that long, and a new base branch name can stay unlabelled that long after an approval. It sends a label request only when the state changes. It logs a failed request and tries again after 5 minutes, then waits twice as long each time, up to 2 hours. The delivery does not wait for it. The name must not be `.` or `..`, start with `-` or contain a control character. Changing it moves the label. After you remove the setting, take remaining labels off by hand.

The label is a sign. Orbit never reads it as an approval or a hold, so adding or removing it by hand changes nothing about the delivery. It has these limits:

- A verdict needs a task in review with its pull request linked. Link one you opened by hand at its current head with `--delivery-pr` and `--delivery-head` before the review. An operator's own link already approves that head, so only an [agent session's link](02-machine.md) leads to the label. A pull request without a task never gets it.
- Neither the label nor the **Waiting for you** pill can see a review that exists only as a comment or a mail.
- Orbit refuses a verdict while a follower's claim on the task is open. Such a delivery gets the label only through Orbit's own review certificate.
- "Someone other than the author" compares what the records say about who wrote and who reviewed. The sessions that started the task, moved it to review or linked its pull request count as the author's. If a part of the current attempt names no session, the reviewer must also have another name than the recorded implementer. When the author cannot be told, there is no label. Agents report their own names and sessions, so it is not proof of an independent review.

## Require sections in the pull request body

A section is a heading in the PR body that the implementer, the agent that writes the change, fills. Set `pr.agent_sections` for headings it may fill and `pr.required_sections` for headings it must fill.

### How the implementer fills them

When either key is set, `agent_implement` tells the implementer to write `{"sections": {"<heading>": "<markdown>"}}` to `.orbit/tmp/pr-sections.json`. The implementer attaches it as the `pr-sections.json` task artifact. A claimed leaf lists it in `task_artifacts`.

`pr_open` reads that artifact. A missing or malformed one counts as no filled sections, with a warning.

### Where a filled section goes

Each filled section replaces the body under the template's Markdown heading of the same name. Headings are ATX headings, matched case-insensitively, and fenced code is skipped. The replacement runs up to the next heading of the same or higher level.

With Orbit's layout, filled sections are appended as `## <heading>`. An unfilled agent section keeps the template's own text.

### When a required section stays empty

When the rendered body lacks a required field or section, the single-task PR pipeline asks the implementer once for the missing evidence before publication. The read-only turn uses the same session when available and has a three-minute limit or the shorter implementation timeout. Orbit checks the rendered body again, including any new section content and plain field lines. Task history records the request and outcome under `pr_evidence_followup`. Retries reuse the recorded additions. A complete body proceeds without a gap.

If evidence is still missing or the implementer cannot reply, the configured policy applies. Orbit never publishes an unfilled required section as an empty heading. The section's body becomes a "Missing required section" note. Then `pr.missing_required_section` decides: `draft` opens the PR as a draft, and `refuse` opens no PR and fails `pr_open`. A required section the template has no heading for is not checked.

Either way the task's history gets a `pr_section_gap` event that names the sections. Its typed decision records the sections, the policy and the run. When `pr_open` created the PR, it also records the head branch and the SHA-256 of the exact body the PR was created with. A retried `pr_open` records any remaining gap.

Orbit opens PRs ready for review, and as a draft only for a required-section gap. Completion never merges a draft.

### How a section-gap draft recovers

A resumed `pr_open` recovers a draft when two things hold. The live body is exactly the body a recorded section gap created it with. Every required section is now filled. Then Orbit refreshes the body from the current artifacts and marks the PR ready for review.

Labels and reviewers are preserved. The typed `pr_draft_recovery` history event records the ready transition, or the reason for keeping a draft.

Drafts without section-gap evidence, and drafts with remaining gaps, keep their body and draft state. Mark them ready on the forge to continue.

A durable body-refresh reservation lets a failed ready request retry. The retry does not mistake the updated body for an unrelated draft. Human body edits invalidate that reservation.

A body edited after publication is no longer section-gap evidence, even when it still carries the missing-section note. A PR published before Orbit recorded the typed decision, with no typed publication for its head branch, is recognized another way. Orbit looks for the missing-section note under a required heading outside fenced code.

### When a follower hands off a section-gap draft

Owner landing returns the claim for an automatic repair, instead of leaving it stopped in review. The `landing_stopped` history entry names the missing sections from the section-gap evidence. It asks the repair to fill them or attach their evidence, then resume `pr_open`. That step refreshes the body and marks the PR ready under the recovery rules above.

If the automatic repair was already used, the owner preserves the candidate and returns it to the backlog for another repair round. The existing landing repair budget still applies.

Drafts without section-gap evidence, including an edited body, keep their refusal. An operator marks the PR ready and retries landing.

### Require line-oriented evidence fields

Some repositories run a PR body validator (for example, a test-evidence check) that expects specific `Key: value` fields on separate lines. Set `pr.required_fields` to opt a workspace into validating those keys on the final rendered PR body before Orbit publishes a ready PR. Unconfigured workspaces keep `pr.required_fields = []` and behave unchanged.

When `pr.required_fields` is non-empty:

- `agent_implement` lists every configured key in its prompt and asks for one concrete `Key: <value>` line per key (never combined on one line and never fabricated).
- `pr_open` validates the final bounded PR body after all sections, review notes and evidence blocks are rendered. It ignores HTML comments (`<!-- ... -->`) and fenced code blocks, matches only the first plain `Key: value` per line (no list bullets or Markdown around the key), and rejects empty values and placeholders (`TBD`, `TODO`, `N/A`, `none`, `Not reported`, `-`, `...`, `<...>`, `[...]`, `{{...}}`).
- Fields still missing or placeholder-only after the follow-up follow `pr.missing_required_section` (`draft` or `refuse`), record `missing_fields` in the typed `pr_section_gap` event and its history note, and reuse the exact-body `pr_draft_recovery` path: a resumed `pr_open` refreshes and marks ready only a matching gap draft once every field is complete, and preserves any human edit to the draft body.
- When `pr_failure_handoff` creates a new `[BLOCKED]` preservation PR (no matching open PR for the head and base), it honors the configured draft setting and validates `pr.required_fields` against the final bounded projected body. With missing or placeholder-only fields, `draft` opens the blocked PR as a draft and records a `pr_section_gap` event bound to the created body, while `refuse` opens no PR, records `pr_section_gap` without a publication, keeps the committed candidate pushed on its branch, blocks the task with `blocked_pr_refused`, and preserves the original failure and recovery command. Explicit draft configuration is honored even when all fields are complete. Any existing open PR matching the head and base is reused without duplicate creation, promotion, or overwriting human edits.
- Optional forge checks (such as an optional test-evidence workflow) never trigger or consume automatic source-repair budget; only failing required checks route to `auto_fix`.

Example opt-in workspace configuration (such as a workspace enforcing Scribe's test-evidence fields; keep separate from live workspace settings until the workspace owner enables it):

```toml
[pr]
required_fields = ["Cases", "Coverage", "Cost", "Validation"]
missing_required_section = "draft"
```

Combine `pr.required_fields` with `pr.body_template` and `pr.required_sections` when the fields belong under a dedicated section in `pr-sections.json`, or enable `pr.required_fields` alone when the implementer supplies the lines in its execution summary.

## Show screenshots in the pull request

A single-task delivery tagged `ui` gets a `## Screenshots` table in its PR. `pr_open` publishes the task's `screenshots/` artifacts and renders them there. The section is optional evidence for opening the PR. With no publishable screenshots, the body says `No screenshots attached.`, and that never counts as a required-section gap.

On an untagged task, `pr_open` reads no screenshots and pushes no evidence ref, so the body is unchanged. Screenshots follow the `ui` tag: a non-UI diff does not override a `ui` tag.

### Name the screenshot files

Name each file `screenshots/<view>-<theme>-<width>[-before|-after].<ext>`:

- The width is the last number, and the theme is the token before it.
- The view is the rest, and may hold hyphens.
- Use ASCII letters, digits, `-`, `_` and `.`.
- A name without a suffix is an After shot. The Before shot is optional.

Only PNG, JPEG, GIF and WebP files within the 1 MiB artifact limit are published. Orbit skips with a warning in the log any other artifact under `screenshots/`, an unconventional name, and a second shot of the same view, theme, width and phase.

### Where the images are stored

Before it builds the body, `pr_open` commits exactly the published files to the task's permanent evidence ref `refs/orbit/evidence/<TASK-ID>` on `origin`. The path in that commit is `screenshots/<file>`. The commit goes through the same private VCS boundary as the branch push.

The ref sits outside `refs/heads`, so it is never listed or merged as a branch. Nothing deletes it: landing, cleanup and worktree GC leave it, so a merged PR keeps working images.

A retried or resumed `pr_open` with unchanged artifacts reuses the ref's tip. Changed artifacts chain one new commit onto it without force, so earlier commits stay reachable.

### How the table looks

The table has one row per view, width and theme, with Before and After columns. Views are in name order and wider viewports come first. The theme is named only when the shots carry several.

Each image is `<repository URL>/blob/<commit sha>/screenshots/<file>?raw=true`. It is pinned to the evidence commit's sha, never the ref name. It is shown 420 pixels wide, or 200 for a viewport of 480 or less.

### Where the section sits in the body

With Orbit's layout, the section follows the task contract, ahead of the execution summary. Truncation to GitHub's body limit therefore cuts the summary first.

A `pr.body_template` heading named `Screenshots`, matched as agent-filled headings are, is filled in place. A template without one gets the section appended after its text and before the task identity comment.

When the section applies and no screenshot is publishable, it carries the `No screenshots attached.` note. No gap is recorded, and `pr.missing_required_section` does not draft or refuse the PR for it.

A `body` input supplied to `pr_open` is published with account-mention protection and without the section. A bundle keeps its batch body.

## Find out which pull requests Orbit closes

Orbit closes a task's open Orbit-authored PRs when they can no longer deliver it. These are its delivery PRs and its `[BLOCKED]` preservation PRs. A `[BLOCKED]` PR is the one a failure handoff opens to keep a blocked task's candidate. Human-opened PRs are not exempt: a PR opened by hand under a delivery login (by default your own `gh` login) counts as Orbit-authored under the login test and may be closed when it passes the [three tests](#which-prs-orbit-may-close). That third test also admits the delivery PR of an accepted follower handoff, by its recorded PR number, even when the follower's login is not listed. Other tasks' PRs and merged PRs are never touched, and Orbit never deletes a branch.

### Which PRs Orbit may close

Orbit closes a PR only when all three tests pass:

1. Its head branch is one that `branch.name_template` names for the task. By default that is `orbit/<TASK-ID>-…`.
2. Its body names the task.
3. A `pr.delivery_authors` login opened it, or it is the delivery PR of an accepted follower handoff.

### When Orbit closes them

| When | What happens |
|---|---|
| The task lands (`done`) | Orbit closes the task's open PRs except the landing PR. See [When the task is done](#when-the-task-is-done) |
| The task is rejected or archived | Orbit closes them |
| An operator or agent moves the task back to `backlog` or `someday` | Orbit closes them, except the PRs a later run may continue. See [When a task goes back to the backlog](#when-a-task-goes-back-to-the-backlog) |
| A newer delivery attempt opens its own PR | Orbit closes the older ones. See [One open PR per task](#one-open-pr-per-task) |
| A run starts, or the task is blocked | Orbit closes nothing |

A closure records each closed PR as a `pull_request_closed` task-history entry, with its closing comment. This holds for a terminal closure and for a requeue. A task with no recorded PR makes no forge call. A forge error is logged as a warning and never fails the transition.

### When the task is done

On `done` the landing PR stays open. That is any `#N` the done note names. When the note names none and the task leaves `review`, it is the PR the task was reviewed through.

The closing comment names the landing. That is the done note, such as `delivered by pull request #N merged as <sha>` or `already landed as <sha>`. Without a landing, it names the state and the reason. When the done note names a landing PR, the comment says `superseded by #N`.

### One open PR per task

A task keeps one open delivery PR. When a run's `pr_open`, or a failure handoff, creates a PR, it closes the task's other open PRs that pass the same branch and body tests and whose author is a delivery login. An accepted follower PR from an unlisted login does not qualify here; the terminal and requeue closures above still apply to it. Its comment reads `Superseded by #N`, with the new PR. Reusing an existing PR closes nothing more.

Without `pr.delivery_authors`, the author test uses the author of the PR the run just created. The `closed_stale_pull_requests` output of the step lists each close. A failed close is listed there too, and the step still succeeds.

This is how a re-admitted task's earlier `[BLOCKED]` PR closes. The failure handoff keeps it open while the task is blocked, and until the next attempt publishes.

If a run stops between creating its PR and closing the others, the others stay open. Three things close them: the task's next created PR, an attributed requeue or a terminal decision. Close them by hand meanwhile.

Orbit lists at most 500 open PRs at a time. In a repository with more, an earlier PR beyond that page stays open. When the superseded-PR lookup hits that 500-result limit, it still processes any qualifying PRs returned and appends a `lookup_incomplete` entry (with `limit`, `returned` and `detail`) to `closed_stale_pull_requests`. The same cap applies to the terminal and requeue closures.

### When a task goes back to the backlog

An operator's or agent's move from active work back to `backlog` or `someday` also closes the task's open Orbit-authored PRs. The move can be `orbit task update --status`, the dashboard or `orbit.task.update`. The closing comment names the move and its note.

Orbit keeps every PR a later run may still continue:

- All of them while a run of the task is live or a claim on it is unsettled, or when that cannot be read, since a leaf may still be landing one.
- All of them when the task was last `blocked` before it was shelved, since the next run resumes the failure handoff's candidate.
- All of them when a final recovery requeued the task, since the next run resumes that published candidate.
- The PR of the candidate the owner kept from the task's last claim, or all of them when that candidate cannot be read.

A resumed or adopted `task_pr_pipeline` retry counts as live while it is live. That holds even when the task's recorded run is still the finished source that retry continues.

A move made while a run or claim is live closes nothing. Only a later move from `backlog` to `someday`, a terminal decision or the task's next created PR closes them. The blocked and final-recovery exceptions hold however often the task moves between `backlog` and `someday` afterwards.

### Discard a candidate to close its PRs

`--discard-candidate` with the move drops every exception except a live run or claim. Only an operator can use it: run the command from your own terminal, or set `ORBIT_OPERATOR=1`. The dashboard's **Discard candidate** action also closes undelivered PRs when the task is already in `backlog` or another open status. It refuses while a run or claim is live.

Some moves close nothing:

- Moving from `someday` to `backlog`.
- Moving out of `done`, `rejected` or `archived`, including with `--force`.
- Automation's own requeues and holds.

The first two close nothing unless an open task is discarded through the dashboard.

### Move a task while a job run lists it

Orbit refuses an ordinary status change while a non-terminal local job run lists the task in its submitted `task_ids`. Ordinary means `orbit task update --status`, the dashboard or `orbit.task.update`. The refusal names the run, even when the task has no `job_run_id` or distributed execution claim.

For a manual close in the dashboard, choose **Archive**, **Reject**, or **Done**. When the task has active runs of its own, one confirmation names the task, the outcome, and the number of runs to cancel. **Keep working** dismisses it. Orbit checks the transition first, stops the confirmed runs on the owner, and applies the status once they have settled. **Done** uses the normal completion requirements, and closing a task does not merge a pull request.

If the active runs changed, refresh and confirm the current list. If any stop fails, the closure reports which runs still need attention and leaves the requested status unapplied. Refresh the run list and retry. A drain can continue with its other tasks. A local execution claim is released once its worker stops and the task closes. A shared run or a claim held on another host must be resolved before closing the task.

For other status moves, stop the run before moving the task, or override deliberately with `orbit task update --force`, run from your own terminal or with `ORBIT_OPERATOR=1`, or with `force: true` in the task update API of a dashboard that has an operator session (`orbit web serve --operator`). Any other caller is refused and nothing is written. The override records a `forced` status event. The tool has no force override. Same-status writes, field edits and pipeline-internal transitions remain available.

<a id="the-commit-message-standard"></a>

## Read the commit-message standard

Every message Orbit writes comes from one composer and follows one standard. That covers task, finalize and bundle commits, step-recovery commits, reviewer repairs, preserved partial repairs, task-record publication commits, and the squash message a PR lands with.

The templates change only a single-task delivery's subject and body text. The trailers, identities and squash rules below always apply.

### Subject

A subject reads `<type>: <summary> [<ID>]… (#<PR>)`.

- `type` comes from the task type alone, never from the kind of commit. `feature` gives `feat`, `bug` gives `fix`, `refactor` gives `refactor`, and `chore` gives `chore`.
- A bundle takes the first of `feat`, `fix`, `refactor`, `chore` that one of its tasks has.
- A `commit.subject_template` writes its own type word, so it may also name `docs`. Orbit checks only the grammar of the rendered subject.
- Each task ID sits in its own brackets: `[ORB-1] [ORB-2]`, never `[ORB-1, ORB-2]`. A non-`github-pr` external ref is bracketed as `[<SYSTEM>-<id>]`.
- `(#<PR>)` is added only to a squash message.

The whole subject is at most 72 characters, counted before account-mention protection. Orbit fits it in this order:

1. It rewrites a literal `…` in the title to `...`, and commas inside brackets to semicolons.
2. It cuts the summary at a word boundary, never with an ellipsis. It drops a trailing `:`, `;`, `,`, `-`, `(` or `[`.
3. If the subject cuts or rewrites the title, the full title leads the body.

A bundle whose IDs would leave the summary under 16 characters drops IDs from the end of the subject. Its `Orbit-Task` trailers still name every task.

### Body

One blank line follows the subject, then prose paragraphs. The first is the full title, when the subject cut or rewrote it. Next comes `commit.body_template`, or the `## Summary` section of the execution summary. Without that section, Orbit uses the first prose paragraph of the execution summary.

A squash message adds one paragraph when automatic recovery repaired the candidate after its first commit. It names each repaired step and up to 25 files each repair changed, because the text above it predates the repair. A repair that changed no file adds nothing.

A bundle lists `- <ID>: <summary>` per task. A reviewer repair names the repaired findings and the changed paths.

### Trailers

Exactly one trailer block ends the message, after one blank line. It holds only these keys, in this order, each key once per value:

| # | Key | Written for |
|---|---|---|
| 1 | `Orbit-Task` | One per task |
| 2 | `Fixes`, `Regression-From`, `Regression` | A `regression_from` relation. See [Regression trailers](#regression-trailers) |
| 3 | `Orbit-Review-Attempt`, `Orbit-Review-Crew`, `Orbit-Review-Run`, `Orbit-Review-Step` | Reviewer repairs and preserved partial repairs |
| 4 | `Orbit-Recovery-Run`, `Orbit-Recovery-Step`, `Orbit-Recovery-Activity` | Step-recovery commits |
| 5 | `Orbit-Publication` | Task-record publication |
| 6 | `Orchestrated-By` | A freshly composed task commit. See [The Orchestrated-By trailer](#the-orchestrated-by-trailer) |
| 7 | `Co-authored-by` | One per distinct co-author |

No trailer-shaped paragraph appears in the body, so `git interpret-trailers --parse` reads the whole block.

### Regression trailers

The composer emits one `Fixes`, `Regression-From` and `Regression` triple per `regression_from` relation, in relation order. Rendering then sorts the trailers by key and drops exact duplicate values. The finished block therefore groups by key: all `Fixes` lines, then all `Regression-From` lines, then all `Regression` lines. It does not hold one group per relation.

With several relations, do not pair a target to its classification by counting or zipping trailer lines.

- `Regression-From` names the target task. It is always written for the relation.
- `Regression` is written only when the relation is classified.
- `Fixes` is written only when the target's landed commit has both a SHA and a subject. Orbit finds it from a landing recorded in the target's history. Failing that, it takes a commit reachable from HEAD whose subject contains `[<target>]`. A target without that evidence gets no `Fixes`, even when the relation is classified.

`commit.regression_trailers` is an unknown setting. Loading ignores it with a warning, and it cannot turn these trailers off.

### The Orchestrated-By trailer

A freshly composed task commit gets one `Orchestrated-By` line. It lists the distinct orchestrators of the commit's tasks, sorted and comma-separated. Only a task's `orchestrator` field supplies it, and only when the value is nonempty and single-line after trimming. A commit whose tasks have none has no `Orchestrated-By`. Creator and implementer fields never supply it. The generated PR body's `Orchestrated-By:` line follows the same rule.

A squash message does not recompute this line. It carries the registered trailers collected from the branch's inner commits, one line per distinct value. It can therefore hold several distinct `Orchestrated-By` lines, when inner commits name different orchestrators.

`commit.orchestrated_by_trailer` and `pr.orchestration_trailer` are unknown settings. Loading ignores them with a warning, and they cannot turn the trailer off.

### Identities

Orbit authors and commits as `orbit[<model>] <<email>>`, or as `orbit <<email>>` without a model. The model is the resolved crew model: the part after ` / ` of a `provider / model` label. By default, `<email>` is `<role>@orbit.invalid`, where the role is `implementer`, `reviewer`, `recovery` or `orbit`.

An operator may override each role's email address in the workspace's `config.toml` under `[commit]` while keeping the dynamic `orbit[<model>]` name:

```toml
[commit]
implementer_email = "270255973+orbit-agent-01@users.noreply.github.com"
reviewer_email = "reviewer@example.org"
recovery_email = "recovery@example.org"
committer_email = "committer@example.org"
```

- Every configured value must be a single bare ASCII email address (plus-addressed addresses such as GitHub noreply addresses are supported). Surrounding ASCII spaces are trimmed. Control characters, including tabs and line breaks, are rejected first. Blank values, display names, angle brackets, whitespace inside the address, multiple addresses, and malformed local or domain parts are rejected before any Git write. Any valid address is accepted, including one under `@orbit.local`; Orbit itself never writes that domain.
- Unset keys keep `<role>@orbit.invalid` and the dynamic `orbit[<model>]` label.
- `commit.committer_email` maps to Orbit's own role (`orbit`): it is every workflow commit's committer, and it is also the author, as `orbit <committer email>`, of multi-implementer bundle commits (with each distinct implementer as a `Co-authored-by` trailer), of implementer commits with no resolved model, and of Orbit-authored detached snapshots. A delivery rebase onto an advanced base, and the continuation of a resolved rebase conflict, keep each rewritten commit's original author and record this committer. Those Git commands pass the committer only to that process and leave the repository's Git user name and email unchanged. A local delivery that publishes after the remote moved merges the moved head into the local base. That merge is a new commit, so this identity is both its author and its committer, whether or not the repository has a Git user.
- A step-recovery repair keeps the recovery role even without a resolved model: `orbit[<recovery model>] <recovery email>`, or `orbit <recovery email>` when the model is absent. `commit.recovery_email` sets that address. Orbit still commits it under its committer identity.
- Roles may share the same email address. Reviewer repair ownership still requires exact parent lineage, the attempt's `Orbit-Review-Attempt` trailer, the admitted reviewer's `orbit[<model>]` author name, and Orbit's committer identity; an email match alone never grants ownership.
- No `@orbit.local` address is written by default. Legacy addresses are recognised in reviewer repair ownership and in squash messages (below). A reviewer repair is the reviewer's own when its author is `orbit[<model>]` with the configured `commit.reviewer_email`, the default `reviewer@orbit.invalid`, or the older `<family>-reviewer@orbit.local`, and its committer is the configured `commit.committer_email`, the default `orbit@orbit.invalid`, or the older `orbit <orbit@orbit.local>`.
- Squash messages normalize a built-in `@orbit.invalid` role address (`implementer@`, `reviewer@`, `recovery@`, `orbit@`) or a legacy `@orbit.local` role address to that role's effective address. The legacy addresses are `orbit@orbit.local` (Orbit), `orbit-recovery@orbit.local` (recovery), `<family>-reviewer@orbit.local` (reviewer; for example `codex-reviewer@orbit.local`) and any other `<family>@orbit.local` (implementer). The implementer names Orbit wrote were `codex`, `claude`, `gemini`, `grok` and any other slug. Normalization applies to an author or `Co-authored-by` line only when that original address is not configured for any role. A configured role address wins, including when it overlaps another role's built-in or legacy address: the name and address stay as written. An Orbit name (`orbit` or `orbit[<model>]`) keeps its model. The historical model-free names Orbit wrote — `orbit-recovery`, `<family>-reviewer` and the implementer family or slug, each the same text as the address's local part — become `orbit` at the effective role address. A human name that is not one of those historical names stays as written, even at a built-in or legacy role address. Distinct models stay distinct. Authors and `Co-authored-by` trailers that normalize to the same identity become one trailer. Other `@orbit.invalid` local parts, such as the historical `agent@orbit.invalid`, are kept as written.

### Squash messages

Orbit never lets the forge compose a merge commit message. Every squash or merge landing sends an Orbit-composed title and body. That covers `pr_complete`, batch and handoff landing, external-merge landing and decision landing. The call is `gh pr merge --subject … --body …`, or `commit_title` and `commit_message` on the REST merge.

The private `pr.merge` operation refuses a squash or merge without them. A rebase merge keeps its commits and needs none.

A squash message has the delivered tasks' subject with `(#<PR>)`, and their body. It ends with one trailer block. That block merges the registered trailers of every commit on the branch (`git log --no-merges <base>..<head>`, the reviewed head). It adds one `Co-authored-by` per distinct inner-commit author, normalized to the identity scheme above.

When Orbit cannot read the tasks, the subject and body come from the first inner commit that follows the standard. Failing that, the subject is `chore: deliver pull request (#<PR>)`.

### Delivery markers

Already-landed and base-obsolescence checks find a task's commits by `[<ID>]` in the subject, by its `Orbit-Task` trailer, or by an older comma-separated subject list (`[ORB-1, ORB-2]`). History written before this standard still matches.

## Details

### Account-mention protection

Before publication, Orbit inserts an invisible zero-width joiner after `@` in bare mention-shaped tokens. This covers PR titles, bodies and commit messages, including squash messages. It stops task titles and agent prose such as `opus@auto` or `@orbit-tools/cli` from notifying unrelated GitHub accounts. It also applies to explicit PR title and body inputs and to body refreshes.

The visible text stays the same. Copying a protected token includes the joiner.

These stay unchanged:

- Email addresses with dotted domains.
- `Co-authored-by:` lines.
- The final trailer block of a commit or squash message, copied byte for byte, so `Orbit-Review-Crew: haiku@xhigh` stays exact.
- Existing backtick code spans and fenced code blocks.
- `@` signs inside a bare URL with a scheme, such as `https://www.npmjs.com/package/@scope/pkg`, autolinks included.
- `@` signs inside a closed Markdown link destination, such as `[pkg](…)`.

An unclosed destination is prose and does not get that exemption. A schemeless `www.` URL is not exempt.

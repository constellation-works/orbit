---
type: context
summary: "Pull request, commit and branch settings, and their templates."
created_date: 2026-11-27
---

# Pull requests, commits, and branches

Pull request, commit and branch settings, and their templates.

## `[pr]` — pull requests

| Key | Default | What it does |
|---|---|---|
| `pr.task_url_template` | unset | **Advanced.** Stable task URL template linking a task ID in PR descriptions (`{task_id}`). New pull requests use this URL or a plain task ID; historical PR and other external-reference URLs never select the link. An authenticated same-PR continuation may link its verified target when this is unset. |
| `pr.delivery_authors` | `[]` | **Advanced.** Forge logins (case-insensitive) whose PRs count as Orbit-authored, for closing them and for settling a task from its delivery PR merged outside Orbit ([stuck job runs](../runbooks/RB-18-stuck-job-runs.md#a-delivery-pull-request-merged-outside-orbit)). Empty: the login `gh` is authenticated as on this machine. Add a follower's login if it opens PRs this owner has not accepted as a handoff. |
| `pr.title_template` | unset | **Advanced.** Single-task PR title template ([delivery templates](#delivery-templates-pr-commit-and-branch)). Unset: the task title. |
| `pr.body_template` | unset | **Advanced.** `"repo"` or a repository-relative path, read at the delivery's base revision. Unset: Orbit's layout. |
| `pr.agent_sections` | `[]` | **Advanced.** Body headings the implementer may fill through the `pr-sections.json` task artifact. |
| `pr.required_sections` | `[]` | **Advanced.** Body headings the implementer must fill; a gap follows `pr.missing_required_section`. |
| `pr.missing_required_section` | `draft` | **Advanced.** `draft`: open the PR as a draft with a note under the heading. `refuse`: open no PR and fail `pr_open`. Both record a `pr_section_gap` history event. |
| `pr.labels` | `[]` | **Advanced.** Labels `gh pr create` applies to each PR Orbit opens. |
| `pr.task_tag_labels` | `[]` | **Advanced.** Allowlist of task tags mirrored as PR labels, matched exactly (case-sensitive). |
| `pr.task_type_labels` | `{}` | **Advanced.** Table mapping `feature`, `bug`, `refactor` or `chore` to a PR label name. Unknown types are refused. |
| `pr.reviewers` | `[]` | **Advanced.** Reviewers (logins or `org/team`) requested on each PR Orbit opens. |

Orbit closes a task's open Orbit-authored delivery and `[BLOCKED]` preservation PRs when it lands (`done`), is rejected or archived, when an operator or agent moves it back to `backlog` or `someday`, and when a newer delivery attempt opens its own PR. It closes a PR only if its head branch is one `branch.name_template` names for the task (`orbit/<TASK-ID>-…` by default), its body names the task, and it was opened by a `pr.delivery_authors` login or is the delivery PR of an accepted follower handoff. Human PRs and other tasks' PRs are never touched, and branches are never deleted. On `done` the landing PR stays open: any `#N` the done note names, or, when the note names none and the task leaves `review`, the PR it was reviewed through. The closing comment names the landing (the done note, such as `delivered by pull request #N merged as <sha>` or `already landed as <sha>`) or the state and reason. Starting a run or blocking a task closes nothing.

A task keeps one open delivery PR. When a run's `pr_open` (or a failure handoff) creates a PR, it closes the task's other open PRs that pass the same three tests, commenting `Superseded by #N` with the new PR. Reusing an existing PR closes nothing more. Without `pr.delivery_authors`, the author test uses the author of the PR the run just created. If the run stops between creating its PR and closing the others, the others stay open until the task's next created PR, an attributed requeue or a terminal decision closes them; close them by hand meanwhile. One listing reads at most 500 open PRs, so in a repository with more, an earlier PR beyond that page stays open; the same cap applies to the terminal and requeue closures below. This is how a re-admitted task's earlier `[BLOCKED]` PR closes: the failure handoff keeps it open while the task is blocked and until the next attempt publishes. The step's `closed_stale_pull_requests` output lists each close; a failed close is listed there and the step still succeeds.

An ordinary status change (`orbit task update --status`, the dashboard,
`orbit.task.update`) is refused while a non-terminal local job run lists the
task in its submitted `task_ids`. The refusal names the run, even when the task
has no `job_run_id` or distributed execution claim. Stop the run before moving
the task, or deliberately override with the human CLI's `--force` (dashboard
`force: true`); the override records a `forced` status event. The tool has no
force override. Same-status writes, field edits and pipeline-internal
transitions remain available.

An operator's or agent's move from active work back to `backlog` or `someday` (`orbit task update --status`, the dashboard, `orbit.task.update`) also closes the task's open Orbit-authored PRs, with a comment naming the move and its note. It keeps every PR a later run may still continue:

- all of them while a run of the task is live or a claim on it is unsettled, or when that cannot be read, since a leaf may still be landing one. A resumed or adopted `task_pr_pipeline` retry counts while it is live, even when the task's recorded run is still the finished source that retry continues. A move made then closes nothing, and only a later move from `backlog` to `someday` (or a terminal decision, or the task's next created PR) closes them;
- all of them when the task was last `blocked` before it was shelved, since the next run resumes the failure handoff's candidate;
- all of them when a final recovery requeued the task, since the next run resumes that published candidate;
- the PR of the candidate the owner kept from the task's last claim, or all of them when that candidate cannot be read.

The blocked and final-recovery exceptions hold however often the task moves between `backlog` and `someday` afterwards. `--discard-candidate` with the move drops every exception except a live run or claim. The dashboard's **Discard candidate** action also closes undelivered PRs when the task is already in `backlog` or another open status, and refuses while a run or claim is live. Moving from `someday` to `backlog`, or out of `done`, `rejected` or `archived` (including `--force`), closes nothing unless an open task is discarded through the dashboard. Automation's own requeues and holds close nothing. Merged PRs are never touched.

A terminal or requeue closure records each successfully closed PR as a `pull_request_closed` task-history entry, including its closing comment. When the done note names a landing PR, the comment says `superseded by #N`. A task with no recorded PR makes no forge call. A forge error is logged as a warning and never fails the transition.

## `[commit]` and `[branch]` — commit messages and branch names

| Key | Default | What it does |
|---|---|---|
| `commit.subject_template` | unset | **Advanced.** Single-task commit subject template; must contain `[{{task_id}}]`. Unset: Orbit's subjects. |
| `commit.body_template` | unset | **Advanced.** Single-task commit body template, placed before the trailers. Unset: Orbit's bodies. |
| `branch.name_template` | `{{prefix}}/{{task_id}}-{{hash}}` | **Advanced.** Single-task delivery branch name; must contain `{{task_id}}` and `{{hash}}`. |

### The commit-message standard

Every message Orbit writes comes from one composer and follows one standard. That covers task, finalize and bundle commits, step-recovery commits, reviewer repairs, preserved partial repairs, task-record publication commits, and the squash message a pull request lands with. The templates above change only a single-task delivery's subject and body text; the trailers, the identities and the squash rules below always apply.

**Subject.** `<type>: <summary> [<ID>]… (#<PR>)`:

- `type` comes from the task type alone, never from the kind of commit: `feature` → `feat`, `bug` → `fix`, `refactor` → `refactor`, `chore` → `chore`. A bundle takes the first of `feat`, `fix`, `refactor`, `chore` that one of its tasks has. A `commit.subject_template` writes its own type word, so it may also name `docs`; Orbit checks only the grammar of the rendered subject.
- Each task id sits in its own brackets: `[ORB-1] [ORB-2]`, never `[ORB-1, ORB-2]`. A non-`github-pr` external ref is bracketed as `[<SYSTEM>-<id>]`.
- `(#<PR>)` is added only to a squash message.
- The whole subject is at most 72 characters before account-mention protection. Before fitting it, Orbit rewrites a literal `…` in the title to `...` and commas inside brackets to semicolons. The summary is cut at a word boundary (trailing `:`, `;`, `,`, `-`, `(` and `[` dropped), never with an ellipsis. If the subject cuts or rewrites the title, the full title leads the body. A bundle whose ids would leave the summary under 16 characters drops ids from the end of the subject; its `Orbit-Task` trailers still name every task.

**Body.** One blank line after the subject, then prose paragraphs: the full title when the subject cut or rewrote it, then `commit.body_template` or the `## Summary` section of the execution summary (else its first prose paragraph). A bundle lists `- <ID>: <summary>` per task. A reviewer repair names the repaired findings and the changed paths.

**Trailers.** Exactly one trailer block ends the message, after one blank line. It holds only these keys, in this order, each key once per value:

1. `Orbit-Task` (one per task)
2. `Fixes`, `Regression-From`, `Regression`, one group per `regression_from` relation in relation order. `Regression-From` names the target task and is always written for the relation. `Regression` is written only when the relation is classified. `Fixes` is written only when the target's landed commit has both a SHA and a subject, found from a landing recorded in its history or, failing that, a commit reachable from HEAD whose subject contains `[<target>]`. A target without that evidence gets no `Fixes`, even when the relation is classified. `commit.regression_trailers` is an unknown setting: loading ignores it with a warning, and it cannot turn these trailers off.
3. `Orbit-Review-Attempt`, `Orbit-Review-Crew`, `Orbit-Review-Run`, `Orbit-Review-Step` (reviewer repairs and preserved partial repairs)
4. `Orbit-Recovery-Run`, `Orbit-Recovery-Step`, `Orbit-Recovery-Activity` (step-recovery commits)
5. `Orbit-Publication` (task-record publication)
6. `Orchestrated-By`, one line listing the distinct orchestrators of the commit's tasks, sorted and comma-separated. Only a task's `orchestrator` field supplies it, and only when the value is nonempty and single-line after trimming, so a commit whose tasks have none has no `Orchestrated-By`; creator and implementer fields never do. The PR body's `Orchestrated-By:` line follows the same rule. `commit.orchestrated_by_trailer` and `pr.orchestration_trailer` are unknown settings: loading ignores them with a warning, and they cannot turn the trailer off.
7. `Co-authored-by` (one per distinct co-author)

No trailer-shaped paragraph appears in the body, so `git interpret-trailers --parse` reads the whole block.

**Identities.** Orbit authors and commits as `orbit[<model>] <<role>@orbit.invalid>`, or `orbit <<role>@orbit.invalid>` without a model. The role is `implementer`, `reviewer`, `recovery` or `orbit`; the model is the resolved crew model (the part after ` / ` of a `provider / model` label). Orbit itself, `orbit <orbit@orbit.invalid>`, commits every workflow commit and authors a commit of several implementers, with each as a `Co-authored-by`. No `@orbit.local` address is written. A reviewer repair committed under the older `orbit[<model>] <<family>-reviewer@orbit.local>` identity is still recognised as the reviewer's own.

**Squash messages.** Orbit never lets the forge compose a merge commit message. Every squash or merge landing (`pr_complete`, batch and handoff landing, external-merge landing and decision landing) sends an Orbit-composed title and body: `gh pr merge --subject … --body …`, or `commit_title` and `commit_message` on the REST merge. The private `pr.merge` operation refuses a squash or merge without them; a rebase merge keeps its commits and needs none. The squash message has the delivered tasks' subject with `(#<PR>)`, their body, and one trailer block that merges the registered trailers of every commit on the branch (`git log --no-merges <base>..<head>`, the reviewed head) with one `Co-authored-by` per distinct inner-commit author, normalized to the identity scheme above. When the tasks cannot be read, the subject and body come from the first inner commit that follows the standard, else `chore: deliver pull request (#<PR>)`.

**Delivery markers.** Already-landed and base-obsolescence checks find a task's commits by `[<ID>]` in the subject, by its `Orbit-Task` trailer, or by an older comma-separated subject list (`[ORB-1, ORB-2]`), so history written before this standard still matches.

## Delivery templates: `[pr]`, `[commit]` and `[branch]`

With none of these keys set, titles, bodies, commit messages and branch names are byte-for-byte Orbit's own. Templates apply to single-task deliveries; a bundle of several tasks keeps Orbit's batch body, `[Bundle]` title, batch commit and `<prefix>/bundle-<hash>` branch.

Placeholders are `{{name}}`, with optional spaces inside the braces. An unknown or misplaced placeholder, or an unterminated `{{`, fails the configuration load naming the key and the placeholder. Text templates (`pr.title_template`, the PR body, `commit.*_template`) take `task_id`, `title`, `type` (`feat`/`fix`/`refactor`/`chore` from the task type), `description`, `acceptance_criteria` (a checklist), `execution_summary`, `validation`, `freshness` (base and head refs, behind and ahead counts; empty in commits), `task_url` (from `pr.task_url_template`, empty when unset) and `ext.<system>` (the task's external ref ID for that system, empty when it has none). Branch templates take `prefix` (the `worktree_setup` step's branch prefix, `orbit` by default), `task_id`, `hash` (eight hex characters of the run ID) and `ext.<system>`. PR titles and commit subjects collapse to one line.

**Account mentions.** Before publication, Orbit inserts an invisible zero-width joiner after `@` in bare mention-shaped tokens in PR titles, bodies and commit messages, including squash messages. This prevents task titles and agent prose such as `opus@auto` or `@orbit-tools/cli` from notifying unrelated GitHub accounts. Email addresses with dotted domains, `Co-authored-by:` lines, the final trailer block of a commit or squash message (copied byte for byte, so `Orbit-Review-Crew: haiku@xhigh` stays exact), existing backtick code spans and fenced code blocks stay unchanged. So do `@` signs inside a bare URL with a scheme (`https://www.npmjs.com/package/@scope/pkg`, autolinks included) and inside a closed Markdown link destination (`[pkg](…)`); an unclosed destination is prose and does not receive this exemption. A schemeless `www.` URL is not exempt. This also applies to explicit PR title/body inputs and body refreshes. The visible text stays the same; copying a protected token includes the joiner.

**Body template lookup.** `pr.body_template = "repo"` reads the forge's PR template at the delivery's base revision: the first `pull_request_template.md` (any case) in `.github/`, the repository root, then `docs/`. With none there, Orbit's layout is used. Any other value is a repository-relative path (no absolute path, `\`, `:`, `.` or `..` component), which must exist at the base revision; a missing file fails `pr_open`. The template is never read from the candidate branch, so a task cannot rewrite the body it is published with. Placeholders in a file are checked when `pr_open` renders it: an unknown one fails that step (phase `automation.vcs.pr.body`) naming `pr.body_template` and the placeholder, and no PR opens.

**Task identity.** A single-task body rendered from a template always ends with a generated HTML comment, `<!-- orbit-delivery-task: <TASK-ID> -->`, after the template text and after the signature and orchestration trailer. The comment is Orbit's, not part of the template. Delivery readers still require a branch `branch.name_template` names for the task, that task id as a whole token in the body, and an Orbit author. The comment supplies the token when the template has no `{{task_id}}` placeholder, and it is kept when the body is cut to GitHub's size limit. Orbit's own layout already names the task and does not add the comment.

**Agent-filled sections.** When `pr.agent_sections` or `pr.required_sections` is set, `agent_implement` tells the implementer to write `{"sections": {"<heading>": "<markdown>"}}` to `.orbit/tmp/pr-sections.json` and attach it as the `pr-sections.json` task artifact (a claimed leaf lists it in `task_artifacts`). `pr_open` reads that artifact; a missing or malformed one counts as no filled sections, with a warning. Each filled section replaces the body under the template's Markdown heading of the same name (ATX headings, case-insensitive, fenced code skipped), up to the next heading of the same or higher level. With Orbit's layout, filled sections are appended as `## <heading>`. An unfilled agent section keeps the template's own text. An unfilled required section is never published as an empty heading: its body becomes a "Missing required section" note, and `pr.missing_required_section` drafts the PR or refuses it. Either way the task's history gets a `pr_section_gap` event naming the sections; its typed decision records the sections, the policy, the run and, when `pr_open` created the PR, its head branch and the SHA-256 of the exact body it was created with. A required section the template has no heading for is not checked. A retried `pr_open` records any remaining gap. If the reused PR is a draft whose live body is exactly the body a recorded section gap created it with and every required section is now filled, Orbit refreshes its body from the current artifacts and marks it ready for review. A body edited after that publication is no longer section-gap evidence, even when it still carries the missing-section note. A PR published before Orbit recorded the typed decision, with no typed publication for its head branch, is recognized by the missing-section note under a required heading outside fenced code. Configured drafts, drafts without section-gap evidence and drafts with remaining gaps keep their body and draft state. Labels and reviewers are preserved. The typed `pr_draft_recovery` history event records the ready transition or the reason for keeping a draft. A durable body-refresh reservation lets a failed ready request retry without mistaking the updated body for an unrelated draft; human body edits invalidate that reservation.

**Screenshots.** For a single-task delivery tagged `ui`, `pr_open` publishes the task's `screenshots/` artifacts and renders them as a `## Screenshots` table. This section is optional evidence for PR opening: no publishable screenshots produces the neutral note `No screenshots attached.` and never counts as a required-section gap. Name each `screenshots/<view>-<theme>-<width>[-before|-after].<ext>`: the width is the last number, the theme the token before it, and the view (which may hold hyphens) the rest, in ASCII letters, digits, `-`, `_` and `.`. A name without a suffix is an After shot; the Before shot is optional. Only PNG, JPEG, GIF and WebP files within the 1 MiB artifact limit are published; any other artifact under `screenshots/`, an unconventional name, or a second shot of the same view, theme, width and phase is skipped with a warning in the log.

Before the body is built, `pr_open` commits exactly the published files, at `screenshots/<file>`, to the task's permanent evidence ref `refs/orbit/evidence/<TASK-ID>` on `origin`, through the same private VCS boundary as the branch push. The ref sits outside `refs/heads`, so it is never listed or merged as a branch, and nothing deletes it: landing, cleanup and worktree GC leave it, so a merged PR keeps working images. A retried or resumed `pr_open` with unchanged artifacts reuses the ref's tip; changed artifacts chain one new commit onto it without force, so earlier commits stay reachable. The table has one row per view, width and theme (views in name order, wider viewports first; the theme is named only when the shots carry several), with Before and After columns. Each image is `<repository URL>/blob/<commit sha>/screenshots/<file>?raw=true`, pinned to the evidence commit's sha, never the ref name, and shown 420 pixels wide, or 200 for a viewport of 480 or less.

With Orbit's layout, the section follows the task contract, ahead of the execution summary, so truncation to GitHub's body limit cuts the summary first. A `pr.body_template` heading named `Screenshots` (matched as agent-filled headings are) is filled in place; a template without one gets the section appended after its text and before the task identity comment. When the section applies and no screenshot is publishable, it carries the neutral `No screenshots attached.` note; no gap is recorded, and `pr.missing_required_section` does not draft or refuse the PR for it. On an untagged task, `pr_open` reads no screenshots and pushes no evidence ref, so the body is unchanged. A `body` input supplied to `pr_open` is published with account-mention protection, without the section, and a bundle of several tasks keeps its batch body.

**Commit subjects** keep the 72-character budget before invisible account-mention protection is applied. An over-long `commit.subject_template` render shortens `{{title}}` at a word boundary, never with an ellipsis, keeping the rest of the template, including the `[<TASK-ID>]` marker that delivery checks such as already-landed detection read; the full title then leads the body. The rendered subject must follow the [standard's subject grammar](#the-commit-message-standard); one that does not (still over budget, no `<type>: ` prefix, an ellipsis) is logged as a warning and Orbit's own subject is used. The subject template must contain `[{{task_id}}]`.

**Branch names** are stable across a run's retries: `{{hash}}` comes from the run ID, and with `ext.*` placeholders an existing local branch carrying the run's hash is reused even if the task's refs changed. A sample render is checked at load, and each real render when `worktree_setup` names the branch: a name that is empty, contains `..`, `@{`, whitespace, a control character or one of `~^:?*[\`, starts with `-`, has an empty component, a component starting with `.` or ending in `.lock`, or ends with `.`, is refused before any ref is created. Readers that find a task from a branch (PR closure, external-merge settlement, PR adoption and CI-failure filing) match the complete template, including the eight-character hex hash and any trailing literal, with `prefix` bound to `orbit`. A task token inside an external reference or a prefix of the owning task ID does not establish ownership. An external reference is matched verbatim, including an id that contains `/`. The fixed hash length also lets readers identify the task when `{{hash}}` immediately follows `{{task_id}}`.

`pr.labels` and `pr.reviewers` apply when `pr_open` creates a PR (`gh pr create --label/--reviewer`); an entry starting with `-` is refused. Orbit opens PRs ready for review, and as a draft only for a required-section gap. Completion never merges a draft. Section-gap drafts can recover on a resumed `pr_open` as described above; other drafts must be marked ready on the forge to continue.

When a follower hands off a section-gap draft, owner landing returns the claim for an automatic repair instead of leaving it stopped in review. The `landing_stopped` history entry names the missing sections from the section-gap evidence above and asks the repair to fill them or attach their evidence, then resume `pr_open`. That step refreshes the body and marks the PR ready under the same recovery rules above. If the automatic repair has already been used, the owner preserves the candidate and returns it to the backlog for another repair round, subject to the existing landing repair budget. Drafts without section-gap evidence (including an edited body) keep their refusal, with an operator action to mark the PR ready and retry landing. Screenshots continue to follow the `ui` tag; a non-UI diff does not automatically override a `ui` tag.

Task-derived labels are opt-in and separate from `pr.labels`. For example:

```toml
[pr]
task_tag_labels = ["ui", "security"]

[pr.task_type_labels]
bug = "bug"
feature = "enhancement"
```

After creating or reusing a PR, Orbit unions the allowlisted tags present on every delivered task with their mapped type labels. Empty settings add no forge commands. Label names must be non-empty and must not start with `-`, just like `pr.labels`. Orbit creates missing labels, accepts existing labels without changing their color or description, then adds the labels. Label creation and application use normal transient retries; any remaining failure is warned and recorded in the `pr_open` output's `task_labels.applied` and `task_labels.failed` (label and reason), while the PR step still succeeds with its original decision and PR identity. It never removes labels or syncs later task edits.

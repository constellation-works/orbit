# Configuration: pull requests, commits and branches

## Common settings: pull requests, commits and branches

| Key | Purpose |
|---|---|
| `pr.task_url_template` | URL template linking a task ID in PR descriptions. |
| `pr.delivery_authors` | Forge logins whose PRs count as Orbit-authored, for closing them (Orbit closes a task's open delivery and `[BLOCKED]` PRs when it lands, is rejected or archived, moves back to backlog or someday, or a newer attempt opens its own PR) and for settling a task to done when its delivery PR merges outside Orbit. Empty uses this machine's `gh` login. |
| `pr.title_template`, `pr.body_template` | Single-task PR title and body templates with `{{placeholder}}` values (`task_id`, `title`, `type`, `description`, `acceptance_criteria`, `execution_summary`, `validation`, `freshness`, `task_url`, `ext.<system>`). The body is `"repo"` (the repository's `pull_request_template.md`) or a repository-relative path, read at the delivery's base revision. An unknown placeholder fails the config load. A rendered body ends with an Orbit comment naming the task, so a template without `{{task_id}}` still identifies the delivery. |
| `pr.agent_sections`, `pr.required_sections`, `pr.required_fields`, `pr.missing_required_section` | Body headings the implementer fills through `pr-sections.json`, and optional line-oriented `Key: value` fields (`pr.required_fields`, default `[]`) validated on the final rendered PR body outside HTML comments and fenced code (rejecting placeholders). An unfilled required section or field opens the PR as a draft (`draft`, default) or opens none (`refuse`), recorded in task history. |
| `pr.labels`, `pr.reviewers` | Labels and reviewers applied when Orbit opens a PR. PRs open ready for review, as a draft only for a required-section gap; a draft is never merged automatically. |
| `pr.task_tag_labels`, `pr.task_type_labels` | Opt-in task labels applied after PR creation or reuse: an exact, case-sensitive tag allowlist (array, default `[]`), and a table mapping `feature`, `bug`, `refactor`, `chore` to label names (default `{}`, e.g. `{ bug = "bug", feature = "enhancement" }`). Names must be non-empty and cannot start with `-`; unknown types are refused. Unioned over every delivered task; missing labels are created, existing ones accepted. Failures warn and are recorded in `pr_open.task_labels.applied` / `.failed` without failing the PR step. Empty settings add no commands; labels are never removed or synced after later task edits. |
| `pr.awaiting_approval_label` | One label name (default unset, no request). The owner's scheduler pass keeps it on a pull request while only a person's approval is missing for the current head, and takes it off after. It is a sign: Orbit never reads it as approval or hold. |
| `commit.subject_template`, `commit.body_template` | Single-task commit templates; the subject must contain `[{{task_id}}]` and keeps a 72-character budget. |
| `commit.implementer_email`, `commit.reviewer_email`, `commit.recovery_email`, `commit.committer_email` | Optional per-role bare Git email addresses (plus-addressed GitHub noreply addresses supported). Keep the dynamic `orbit[<model>]` author name; unset roles fall back to `<role>@orbit.invalid`. `committer_email` maps to Orbit's committer role, including Orbit-authored fallback and multi-implementer bundle commits. Roles may share an address; malformed addresses, display names, and control characters are refused before Git writes. |
| `branch.name_template` | Single-task delivery branch name (default `{{prefix}}/{{task_id}}-{{hash}}`); must contain `{{task_id}}` and `{{hash}}`. Names with `..` or a leading `-` are refused. |

## PR screenshot section

A single-task PR body for a task tagged `ui` (case-insensitive) carries the
optional `## Screenshots` table built from the task's `screenshots/`
artifacts. An untagged task gets no section: `pr_open` reads no screenshots
and pushes no evidence ref. This is fixed; the former `pr.screenshot_section`
key is an ordinary unknown setting.

A multi-task bundle keeps Orbit's batch body and never gets the section; a
`body` supplied to `pr_open` is published as given, without it. The `ui`
tag's implementer routing is in
[Tag instructions](configuration-tags.md#tag-instructions).

This rule governs only PR publication. Task-artifact evidence is separate: a
diff that changes something a user sees still attaches screenshots as task
artifacts when the workspace guide requires them, whatever its tags. Name each
`screenshots/<view>-<theme>-<width>[-before|-after].<ext>`: the width is the
last number, the theme the token before it, the view the rest. No suffix means
an After shot; the Before shot is optional.

Only PNG, JPEG, GIF and WebP files within the 1 MiB artifact limit are
published; any other artifact under `screenshots/` is skipped with a warning
in the run's log.

When the section applies and no screenshot is publishable, the body carries
the note `No screenshots attached.` That is not a required-section gap:
`pr.missing_required_section` never drafts or refuses the PR for it; only
`pr.required_sections` gaps do.

### Verify the outcome

Check a real delivery, without opening a test PR:

- Before `pr_open`, `orbit task show <task-id> --fields artifacts` lists the
  task's `screenshots/` artifacts.
- After the PR opens, `gh pr view <pr-number> --json body --jq .body` should
  show:
  - a `## Screenshots` table with one row per view, width and theme (theme
    named only when shots carry several), with Before and After columns, when
    publishable shots exist;
  - the `No screenshots attached.` note, when the section applies and no shot
    is publishable;
  - no `## Screenshots` section on an untagged task.

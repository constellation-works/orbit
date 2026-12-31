---
type: design
summary: "Spec: Artifact Write Redaction"
tags: ["auditability"]
last_validated: 2026-10-24
created_date: 2026-05-17
---

# Spec: Artifact Write Redaction

Orbit artifact tools persist repo-backed YAML, markdown, and JSON. Their write boundary sanitizes selected input fields after `OrbitBuiltinAction` is known and before typed params are built. The sanitizer is action-keyed rather than field-blind, so structural IDs, statuses, tags, and artifact blobs keep their native validation rules.

This is the author-facing inventory for the shipped artifact-write redactor. Redaction is a backstop: authors should summarize terminal diagnostics and environment dumps instead of pasting them verbatim whenever the source can be reduced safely.

## Field Policy

| Tool | Free text (`redact_all` + `redact_home_dir`) | Path-only (`redact_home_dir`) | Skip |
|------|----------------------------------------------|-------------------------------|------|
| `orbit.task.add` | `title`, `description`, `plan`, `acceptance_criteria[]`, `comment` | `context_files[]`, `context`, `external_refs[].url` | workspace, ids, enums, dependency/relation targets, crew, tags |
| `orbit.task.update` | `title`, `description`, `plan`, `execution_summary`, `acceptance_criteria[]`, `note`, `comment` | `context_files[]`, `context` | provenance/status/identity fields, tags, raw artifacts |
| `orbit.task.reject` | `note`, `comment` | - | `id` |
| `orbit.task.recover` action `reconcile_review` | `reason` | - | workspace, action, ids, request key, exact-match command, remediation commit |
| `orbit.task.recover` action `review_reset` | `reason` | - | workspace, task id, lineage key, `adopt_configured_budget` |
| `orbit.task.recover` action `requeue` | `reason` | - | workspace, task id, `discard_candidate` |
| `orbit.friction` action `add` | `title`, `body`, `description` | - | `model`, `during_task`, tags |
| `orbit.friction` action `update` | `title`, `body` | - | `id`, status, tags, `rehome_to`, `move`; a `rehome_to` move (also the CLI `orbit friction rehome`) copies a body that was already redacted when it was written |
| `orbit.auto_task` action `add` / `orbit.auto_task` action `update` | `description`, `template.title`, `template.description`, `template.acceptance_criteria[]` | - | name, schedule, dedupe, template enums/tags |

For `orbit.task.update`, `note` is the optional note attached to a lifecycle status change; it is sanitized before the transition body persists it in task history. Task and friction tags are taxonomy fields and pass through verbatim.

Task creation and mutation also apply the shared `redact_all` secret redactor
at the application write boundary, covering direct CLI and dashboard calls.
Updates and guarded starts scrub `title`, `description`, `plan`,
`execution_summary`, `acceptance_criteria[]`, and `comment`; approval, start,
rejection, and activity status writes scrub their notes and comments before
bundle, history, or write-journal persistence. The tool policy above additionally
normalizes home paths and reports redaction metadata for tool calls. Existing
records and raw artifact bytes retain their existing contracts.

`orbit.task.recover` action `reconcile_review` sanitizes its free-text `reason` and returned
reconciliation response; its selected `command` is preserved byte-for-byte for
exact evidence matching.

The table establishes the artifact boundary: task, friction, and auto-task writes are covered on their listed operations. The current source tree no longer defines `orbit.docs.add`; documentation is maintained as repository content outside this tool-write inventory. Session-log writes are not public tool mutations, so they are not in this inventory ([ORB-11097]).

`policy_for_action` exhaustively matches `OrbitBuiltinAction`. Adding any builtin action therefore fails to compile until it receives either a field policy or an explicit no-redaction decision, instead of falling through to an unredacted default.

## Pattern Set

Free-text fields first replace eligible values of live environment variables
whose names indicate credentials: names containing `SECRET`, `TOKEN`,
`PASSWORD`, `PASSWD`, `PASSCODE`, `API_KEY`, `PRIVATE`, `CREDENTIAL`,
`COOKIE`, `BEARER`, or an `AUTH`-family segment other than `AUTHOR`,
`AUTHORS`, or `AUTHORED`; names ending in `_KEY` and
most names containing `SESSION` are also covered. Well-known non-credential
session metadata such as `XDG_SESSION_*`, `DBUS_SESSION_BUS_ADDRESS`,
`SESSION_MANAGER`, `TERM_SESSION_ID`, `CLAUDE_CODE_SESSION_ID`,
`CODEX_SESSION_ID`, and `ORBIT_SESSION_ID` is exempt unless the name also
contains a credential indicator. After trimming, values shorter than four
bytes, the ordinary values `user`, `true`, `false`, `none`, `null`, `root`,
`main`, `test`, `prod`, `local`, and `auto`, and pure ASCII decimal values
shorter than twelve digits are not substituted. The shared structural
patterns then mask:

- JSON and raw header forms of `Authorization`, `x-api-key`, `x-orbit-press-token`, `Cookie`, `Set-Cookie`, and `api_key`; JSON `claim_token` fields; press tickets in URL fragments or query strings (`#press-ticket=`, `?press-ticket=`, `&press-ticket=`); prefixed JSON API-key properties with JSON whitespace (including line breaks) around the colon; bearer values; `key` query parameters; and same-line API-key assignments (`key=value` / `key: value`) whose key ends in an `api key` segment at a separator, camel-case or all-caps `API` boundary, wherever they appear on the line
- OpenAI, Google, GitLab, GitHub, AWS, npm, and Slack credential token shapes, AWS secret assignments, and URI user-info passwords
- OpenSSH `SHA256:` public-key fingerprints
- comments on serialized OpenSSH public keys, and the key descriptor/comment on `ssh-keygen -l` and canonical verbose key-offer lines
- host/address identifiers only in canonical OpenSSH `Connecting to`, `Authenticating to`, and `Authenticated to` diagnostics

A tool response returned to its own caller keeps the `claim_token` member it names (the holder's own token, granted once by `orbit.workspace.claim.acquire` and checked on later calls); every other credential key in a response is masked as above, and audit rows and logs still mask `claim_token`.

SSH replacements are class-labelled as `[REDACTED_SSH_FINGERPRINT]`, `[REDACTED_SSH_KEY_COMMENT]`, or `[REDACTED_SSH_HOST]`. Host matching is deliberately contextual rather than a general hostname rule. Commit SHAs, lowercase content hashes, run ids, task ids, worktree paths, repository names, and model strings are not secret classes and are preserved unless they literally contain a separately recognized credential or live sensitive environment value. [ORB-10591]

## Refuse vs Mask

Free-text fields reject a value that is exactly one high-confidence credential token, using the shared high-confidence provider-token, secret-assignment, and credentialed-URI patterns.

The rejection is a typed `OrbitError::SensitiveInput` and never includes the token value. The same token shapes embedded in larger prose are masked by the shared redaction module. Path-only fields only normalize HOME-prefixed strings; token-shaped globs and character classes are preserved.

## Response and Audit Contract

Covered mutating tools add `redactions_applied: bool` and `redactions: [{field_path, redaction_kinds, redaction_classes}]` to object responses. The boolean is `true` only when at least one persisted field changed from the caller's input. The detail list names every changed field, whether environment, structural-pattern, or home-directory normalization acted, and concrete safe classes such as `credential`, `ssh_fingerprint`, `ssh_key_comment`, or `ssh_host`. Re-running a write with already-redacted text is idempotent: no field changes means `redactions_applied: false`, `redactions: []`, and no redaction audit event.

Task writes retain their existing response projection: a one-field `fields: ["id"]` request returns the id string, while multi-field projections can omit `id`. A scalar response cannot carry the redaction flags. Audit attribution uses the persisted task id supplied by the write handler, independent of the projected response. Friction writes keep their object response and audit against its id.

When a field changes, Orbit emits one command-audit row per field. The payload contains only:

- artifact type and id
- field path
- actor
- tool name
- redaction kinds: `env`, `pattern`, `home_dir`
- redaction classes: `sensitive_environment_value`, `home_directory`, `authorization`, `credential`, or the structural SSH classes above

Original and redacted values are not recorded. Tests should inspect these rows through the same backing surface as `orbit audit list --json` per L-0009.

## Non-Goals

- Display-time/read-time redaction.
- Raw task artifact blob redaction through `orbit.task.artifact` action `put` or task `artifacts` / `upsert_artifacts`.
- General-purpose schema validation in the sanitizer; existing typed parsers keep reporting shape errors.
- Auto-publish, commit, or remote cleanup behavior after a secret has already entered history.
- Automatic sweeps of existing authored records or git history rewriting; see the forward-only decision recorded for [ORB-10591].

## Task References

- **[ORB-10591]** — Document the artifact-write redaction boundary, add structural SSH identifier coverage, and return field-level redaction details.
- [ORB-11097] — Delivered: Withdraw orbit.session_log.* from the public agent tool surface.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

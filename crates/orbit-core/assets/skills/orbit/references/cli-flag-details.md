# CLI flag details

## Contents

- [Flag details](#flag-details)
- [Plugin enable grants](#plugin-enable-grants)
- [Plugin test grants](#plugin-test-grants)
- [Tool output fields](#tool-output-fields)
- [NDJSON output for lists](#ndjson-output-for-lists)
- [Dispatch effort backfill](#dispatch-effort-backfill)
- [Claimed effort backfill](#claimed-effort-backfill)
- [Workspace initialization force](#workspace-initialization-force)
- [Workspace initialization preset](#workspace-initialization-preset)
- [Decision options](#decision-options)
- [Task artifact source](#task-artifact-source)

## Flag details

### Plugin enable grants

Complete permission grant set to record (repeatable, comma-separated): fs, network, env_pass, orbit_tools, unsandboxed,
agent_tools — or one of the reserved words `none` (revoke every grant), `all` (every grant) or `requested` (exactly what
the manifest asks for). Replaces the recorded set when present; omitting --grant preserves it. A tool whose plugin
requests a grant it has not been given registers inactive.

Scope fs to particular roots with `fs=<root>[,<root>]`, in the manifest's template language ({{workspace}},
{{plugin_state}}, absolute, or relative to the plugin root); the sandbox then opens only where those roots and the
manifest's request overlap. Write a bare relative root after the first as `./<root>`, so it is not read as a mistyped
grant name. Plain fs grants every root the manifest requests.

### Plugin test grants

Consent to these grants for this run (repeatable, comma-separated): fs, network, env_pass, orbit_tools, unsandboxed,
agent_tools. Same names as `orbit plugin enable --grant`. Required when the manifest asks for an unconfined backend, a
write root that resolves outside the run's temp directory, `network: any`, or `env_pass`, unless `--accept-requested` is
set. Does not record a host grant.

### Tool output fields

For `orbit.task.list`, fields project each task row inside the `{tasks, total, truncated}` envelope, and the envelope's
own keys stay. Other object output, such as the `orbit.search` response, keeps the named top-level keys of the object
itself, so `--fields results` keeps the search records.

One task exception constructs a key before filtering, so it is not a filter over keys the tool returned. When an
ordinary task tool (`orbit.task.show`, `orbit.task.add`, `orbit.task.update` or `orbit.task.reject`) is called with the
singular `field` alias in its tool input, the tool answers that field's bare value (a scalar, object or array). The
runner keys that value under the input `field` name before applying `--fields`.

This bare-field wrapping applies only to bare answers. On `orbit.task.show` it excludes responses that answer as
structured objects of their own — `field: "terminal"`, `field: "delivery"`, and `snapshot: true` with a non-null
`limit` (with a single `field`). For those, the runner does not wrap and `--fields` instead filters their top-level
keys directly.

`field: "terminal"` answers keyed as `{"terminal": ...}`. `field: "delivery"` answers with the delivery observation
object, so `--fields run_id,delivery_status` selects those keys directly rather than wrapping under `"delivery"`.

`snapshot: true` with a non-null `limit` and a single `field` (`field: "revision"`, `limit: 1`) answers
`{"value": ..., "note": "limit was ignored for snapshot: true"}` (or adds `note` to an object field), so
`--fields value,note` selects those keys directly. `limit: null` is treated as absent here and still wraps.

A selection naming that field, alone or in a multi-key list, returns the value whole as a keyed object
(`field: "status"` with `--fields status,id` returns `{"status": ...}`); a selection not naming it returns `{}`
(`field: "status"` with `--fields id`); and with no `--fields` the bare value passes through unchanged. The value is
never relabeled under a selected name it did not project. A `fields` array in the input already answers keyed, so
`--fields` then filters those keys directly.

Task writes (add/update/reject) return the record without append-heavy `comments` and `history`; naming those fields
here requests them from the tool. A present `audit_warning` is retained because it reports a committed write whose audit
row could not be saved. With `--fields` it stays a top-level key beside the selected fields, including for a single
`field` write (`{"status": ..., "audit_warning": ...}`, or only `audit_warning` when the selection omits the field).

### NDJSON output for lists

On an enveloped list command, `--format ndjson` writes one JSON record per line to stdout, in listing order and with no
envelope wrapper: each line is one complete JSON object. This covers lists such as `orbit routine list`,
`orbit task eligible`, and `orbit search`. Use `--json` when you need the envelope object itself, with its totals and
other list-level fields.

An empty list that emits only rows writes nothing to stdout under NDJSON. `orbit attention --format ndjson`
is an exception: it always appends a summary record (counts, cursor and degradation metadata), so it can
emit that summary even with zero items. Ordinary and table truncation notices go to stderr in every mode,
but a notice already in the JSON envelope stays only there under `--json` (such as `orbit search` notes)
and goes to stderr when NDJSON replaces the envelope with rows.

Verify the contrast on any list command, for example `orbit routine list --format ndjson` (one routine object per
line, nothing when the list is empty) against `orbit routine list --json` (the single envelope object).

### Dispatch effort backfill

Reads the reasoning effort each agent invocation without a recorded dispatch identity was launched with from its audited
launch command, so agent scorecards stop showing it as effort unknown. Invocations whose launch cannot be matched, or
whose matching launches disagree, stay unknown; running it again changes nothing

### Claimed effort backfill

Reports the reasoning effort and implementing model of each claimed leaf this host settled, read from this host's own
records, so the owner's agent scorecards stop showing those attempts as effort unknown or model unknown. Run
--backfill-dispatch-effort here first when this host's invocations predate dispatch identity. The owner never overwrites
an effort or model it holds; running it again records nothing new

### Workspace initialization force

A missing or malformed identity is restored only for that exact binding; malformed bytes are archived first. Also
replaces a checkout identity that no registration claims. On the declared owner's checkout, records a first source
identity from a portable Git origin. An existing source identity requires `workspace source-remote rebind` to change.

### Workspace initialization preset

The file may set which shipped default routines and auto-tasks this workspace seeds (`[seeding]`), enable definitions an
enabled plugin already seeded here (`[enable]`), and set workspace config keys `orbit config set` accepts (`[config]`).
It never grants plugin permissions or enables a plugin. The whole file is validated before anything is written, and its
name and digest are recorded.

### Decision options

JSON options for the decision request (2-4, or 1 with acts).

Each option has a label, consequence and recommended flag. Optional risk_tier values are routine, reversible,
irreversible, authority or spend; omitted means unknown, and any other value is refused.

An option may include one to eight acts: Orbit runs these calls in order when the operator approves it. An orbit act
names a registered tool that writes and its input object. A script act names a workspace script and its manifest input;
it runs once as its own run and must be the option's last act.

A free_form act carries one command line and the directory it runs in, with an optional timeout, environment names and
head commit; it runs once as its own run, unsandboxed, on the operator's approval, and must be the option's last act.

### Task artifact source

Source file to store as a task artifact, up to 1 MiB, inside the workspace

Any content is accepted; the media type comes from the file name, and unknown extensions are stored as
application/octet-stream. Resolved against the current directory, not the checkout root, so a file that exists only at
the checkout root is refused with the absolute path to pass. Then confined to the workspace checkout after symlink
resolution: sources that escape it, including under `/tmp`, are refused, so write evidence under `.orbit/tmp/`
(`$ORBIT_SCRATCH_DIR`)

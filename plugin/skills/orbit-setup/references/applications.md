# Scoped application authority

## Contents

- [Install and consent](#install-and-consent)
- [Invoke through a descriptor](#invoke-through-a-descriptor)
- [Built-ins and completion callbacks](#built-ins-and-completion-callbacks)
- [Rotate, revoke and audit](#rotate-revoke-and-audit)
- [Rust integration API](#rust-integration-api)

An application can act on an operator's explicit consent without Operator or
Runner capability, through a host-local API for Unix services and CLI children.
`agent_callable`, MCP placement, task tool allowlists and application labels are
separate and grant no application authority.

Like Orbit's other same-user checks, this is an accident guard, not protection
against arbitrary code running as the host's OS user; keep the agent and plugin
sandboxes. Windows credential provisioning and application MCP sessions are
unsupported and fail closed.

## Install and consent

Install and enable the plugin through the normal operator flow, with its
requested grants. Inspect `orbit plugin show <namespace> --format json` and
review the installed `manifest_digest`. An application approval tool neither
needs nor should request `agent_callable`.

The operator reviews a JSON request with an application id, expiry and exact
operations, the sample digest replaced by the installed manifest digest:

```json
{
  "application_id": "approval-service",
  "expires_at": "2026-11-01T12:00:00Z",
  "scopes": [
    {
      "operation": {
        "tool": "example.apply",
        "input": {"proposal": "proposal-42"},
        "plugin": {
          "name": "example",
          "manifest_digest": "<installed manifest digest>"
        }
      },
      "callbacks": [
        {
          "tool": "orbit.task.update",
          "input": {"id": "<task id>", "comment": "Approved payload applied"},
          "plugin": null
        }
      ]
    }
  ]
}
```

From the intended registered checkout, the operator runs:

```sh
orbit --workspace <workspace> application consent \
  --input-file consent.json --credential-file /private/service/credential \
  --format json
```

This binds consent to this host, logical workspace id and physical checkout root,
and returns the non-secret consent record. The credential is written once to a
**new** `0600` file (existing files are refused) and never printed; keep it in an
owner-only service directory outside repositories and agent/plugin readable
roots. The application id is the operator's authenticated service label; a
self-declared `ORBIT_APPLICATION_ID` or process ancestor grants nothing.

Limits: 4 KiB, 1–64 scopes. Tool names and the entire JSON input must match
structurally; added keys, omitted keys and changed values are different
operations. No wildcards or implied defaults. When an input includes
`workspace`, use the exact spelling sent to dispatch (CLI routing may
canonicalize a selector to its checkout path). Scopes are audit data: no
provider credentials or other secrets in consent inputs.

A scope may list `fields` (field name → typed constraint) instead of `input`,
never both. Such a scope needs a `name` and may carry a `rate_limit`. Orbit
records it as a version 2 consent, validates every constraint against the
built-in ceiling at consent time, refuses any operation or input needing host
operator authority, caps each operation at 8 KiB and refuses an `expires_at`
more than 30 days out. Exact scopes work unchanged.

A direct call (or plugin entry) under a constrained scope is admitted when every
field it sends is listed and every listed non-`optional` field passes its
constraint on the task's current state: a `task` predicate reads the task's tags,
status and bound artifact digest; a `transition` reads the status of the task the
call's `id` names. The first matching scope wins.

A refusal names each constrained scope of that tool with its first failing field
and constraint kind, never a sent value. The write rechecks the status admission
saw, so a task that moved in between is not changed. A move to `backlog` is
admitted only from `review` or `in-progress`. `orbit.task.update` applies
`status`, `comment`, `note`, `plan` and `execution_summary`; `note` needs a
status change.

The audit row's `application` object records bound identity and digest values,
a digest and length per free-text field, and the task state admission read. A
plugin entry's callbacks are admitted the same way against the scope's listed
callbacks: `bound` admits only the entry's admitted value for that field, and a
`task` predicate with `pin: true` binds the first task a callback names for the
rest of that entry call, refusing any other.

When the entry's `task` predicate bound an artifact digest, every callback
rechecks it and `orbit.task.artifact` action `get` rechecks the bytes it returns,
so a payload changed after admission is refused (`bound artifact changed`).
`orbit.task.show` returns only the fields the call names, within `id`, `status`,
`tags`, `terminal`, `artifacts`, `crew`, `updated_at` and `execution_summary`
(all when it names none).

An application-bound plugin sends these callbacks to the host that spawned it,
since the consent witness is hidden from the plugin sandbox.

A scope's optional `rate_limit` (`{"admissions": N, "window_seconds": S}`) caps
calls admitted under it in any trailing window of `S` seconds; a call over the
limit is refused and audited. Without `rate_limit` there is no limit.

`orbit application consent` and `orbit application rotate` print one plain line
per constrained scope: name, tool, each constraint, consent expiry and rate limit
if set. Exact scopes aren't summarized.

Consent is reusable for those exact calls until expiry or revocation; it gives no
idempotency and doesn't prove a fresh human interaction per invocation. Use short
expiries and consumer idempotency keys for operations such as sending a message,
and a fresh decision request for a snapshot-bound human answer.

## Invoke through a descriptor

The login service opens its private file and passes each CLI child a read-only
regular-file descriptor; only the descriptor number is in the environment:

```sh
(
  exec 9</private/service/credential
  export ORBIT_APPLICATION_CREDENTIAL_FD=9
  orbit --workspace <workspace> tool run example.apply \
    --input '{"proposal":"proposal-42"}' --format json
)
```

In a native service launcher, map the open file onto a child descriptor above 2
and clear close-on-exec for the CLI child. Never put the credential in argv,
environment values, JSON session metadata or logs. Orbit reads it with a bounded
positional read (no shared changing offset) and sets close-on-exec at ingress;
plugin children get their own host callback descriptor, never the application's
bearer credential. Close the service's copy when the child exits.

Application CLI callers can run only workspace `tool run` calls (including a
plugin-derived spelling). Host-global dispatch without a resolved workspace, MCP
sessions, worker envelopes and sessions carrying Agent, Operator or Runner
capabilities cannot borrow the credential. For a tool otherwise advertised
globally, use the workspace-bound runtime API.

A spoofed label, malformed descriptor, unknown credential, different
workspace/checkout, unlisted call, stale plugin digest, or expired or revoked
consent is refused before mutation.

## Built-ins and completion callbacks

Supported built-in write operations include:

* `orbit.task.update`: an exact scope may include `id`, optional `status`
  (`backlog`, `done`, `rejected` or `archived`), optional `comment` and optional
  `workspace`; a constrained `fields` scope may add `note`, `plan` and
  `execution_summary`. `note` only with `status`. Normal lifecycle, proposal
  completion and coordination ownership checks apply. Other keys are refused.

  Force, tool grants and review artifacts are not admitted through this operation.
* `orbit.decision.answer`: exact `id` and `answer`, optional `note` and optional
  `workspace`. The decision handler checks the current request, allowed answers,
  expiry and supersession, including an allowed `dismiss` answer, which keeps its
  gate's consequences.
* `orbit.auto_task` action `add`: callback-only, constrained `fields` scope.
  `name`, `schedule` and `template` required; `description` and `dedupe`
  optional. Every listed definition field must be bound with `artifact_json` to
  the artifact whose digest the parent entry's `task` predicate checks.
  `workspace` is an optional ceiling field, not part of the definition. Exact
  calls and caller-supplied definition values are refused.
* `orbit.auto_task` action `update`: callback-only, constrained `fields` scope.
  `name` required, bound with `artifact_json` to the approved artifact. Optional
  `enabled` must be constrained to a boolean with `const` or a non-empty `one_of`
  of booleans. `workspace` is optional and selects no other workspace.
  `expected_enabled` and every other field are refused, as are exact calls.

A callback entry's `tool` names the operation behind a family action, e.g.
`orbit.auto_task.add` for `orbit.auto_task` action `add`.

With an entry `task` predicate binding the digest of `proposal.json`, these
callbacks bind the definition fields and update name to that approved proposal,
with `enabled` limited to a boolean constant:

```json
{
  "callbacks": [
    {
      "tool": "orbit.auto_task.add",
      "plugin": null,
      "fields": {
        "name": {"artifact_json": {"path": "proposal.json", "pointer": "/add/name"}},
        "description": {"artifact_json": {"path": "proposal.json", "pointer": "/add/description"}},
        "schedule": {"artifact_json": {"path": "proposal.json", "pointer": "/add/schedule"}},
        "template": {"artifact_json": {"path": "proposal.json", "pointer": "/add/template"}},
        "dedupe": {"artifact_json": {"path": "proposal.json", "pointer": "/add/dedupe"}}
      }
    },
    {
      "tool": "orbit.auto_task.update",
      "plugin": null,
      "fields": {
        "name": {"artifact_json": {"path": "proposal.json", "pointer": "/update/name"}},
        "enabled": {"const": false}
      }
    }
  ]
}
```

All other built-in writes stay unavailable through application consent: routine
control, unconditional auto-task minting, auto-task delete/reset, dispatch,
lifecycle force and consent administration. They need their own Operator
surfaces; a plugin cannot manufacture that authority.

For a plugin's completion callbacks, the operator lists each permitted callback
and its constrained fields under its parent operation. The plugin must also
request the tool in `permissions.orbit_tools`, and the host must grant
`orbit_tools`. Plugin grants, the caller ceiling and the consent are
intersected; none replaces another. Callbacks run on the spawning host through
its authenticated descriptor route.

They cannot invoke other plugins, create callbacks, change the workspace or use
another scope in the app's consent. Each rechecks expiry, revocation, protected
witness and the original plugin's live digest. Long-lived MCP backends are
separated by consent and exact parent scope.

The consumer sequences completion: apply the approved payload, then request the
approved completion callback only after it succeeded. Core doesn't infer success
from a plugin's return value, auto-close a task, or undo a committed payload when
a callback is refused. The consumer owns partial-failure recovery and must not
report completion until the callback succeeds. A refused callback never falls
back to a local operator call.

## Rotate, revoke and audit

```sh
orbit --workspace <workspace> application rotate <consent-id> \
  --input-file replacement-consent.json --credential-file /private/service/new-credential
orbit --workspace <workspace> application revoke <consent-id>
```

Rotation requires renewed operator review, revokes the old credential and all
callbacks, and mints a new independent credential; switch the service to the new
file after provisioning succeeds. Failed provisioning leaves no usable new
credential and may leave the previous consent revoked; recover with a new
consent. Revocation and rotation don't roll back an already admitted operation.
Every later operation or callback rechecks host state, including in a long-lived
backend.

Remove retired credential files through the service's normal secret-management lifecycle.

`orbit audit list --tool <tool> --format json` and `orbit audit show` expose an
`application` object on invocations and authenticated refusals: host-issued
application id, consent id, workspace/root, operator attribution, consent
provenance/time/expiry, the reviewed scopes, the selected scope name and index,
exact or constrained match (`match`) and the callback flag.

A constrained admission also records `bindings` (identity and digest values
only), `text_digests` (sha256 and length, never the text) and `predicate` (the
task state admission read). Each callback row sets `entry_execution_id` to the
entry row's execution id, and `orbit audit show` of that entry lists those
callbacks, newest 100 at most; beyond that the list is headed `incomplete` and
older callbacks are omitted.

A constrained refusal adds `refused` with scope name, field and constraint kind,
no call values. The attempted tool stays the call's own audit context; call
arguments aren't copied into the application object. Unauthenticated labels never
populate it. MCP client attribution stays in `self_reported_actor`, not an
authenticated app identity. Credential values never appear in either field.

Consent, rotation and revocation have their own application audit events.

Authority is a host SQLite record plus an owner-only witness under
`state/application-consents/`. Agent and plugin sandboxes hide the witnesses; a
modified database row alone creates no authority. Witnesses and their
directories are checked for ownership, permissions and symlink substitution.

## Rust integration API

The workspace-bound `OrbitRuntime` exposes `consent_application(request,
operator_session, replaces)` and `revoke_application(consent_id,
operator_session)`. A trusted in-process adapter supplies the existing
host-authenticated operator session; never deserialize operator capabilities from
application input. The mint returns `(ApplicationConsent,
ApplicationCredential)`; consume the latter with `provision(path)`. It has no
serialization or secret-bearing Debug implementation.

Invoke through `execute_tool_command_dispatch_with_session_context` with the
local CLI entry point and a session without capabilities; it applies the same
credential, scope, callback, lifecycle and audit checks as `tool run`. The
application field of `ToolSessionContext` is host-owned and skipped by serde,
populated after credential verification, never from client metadata.

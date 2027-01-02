---
type: design
summary: "Spec: Canonical Audit Actor Identity"
tags: ["auditability"]
last_validated: 2027-01-01
created_date: 2026-08-16
---

# Spec: Canonical Audit Actor Identity

`audit_events.role` is a single free-text label that conflates five unrelated kinds of
value. A 30d production audit window measured this mix as of 2026-08-16; the table
uses current model names as examples of each kind, not as a copy of that sample:

| kind | example values |
|---|---|
| agent family | `codex`, `claude`, `gemini`, `grok`, `muse` |
| model string | `claude-opus-5-5`, `gpt-6-luna`, `opus`, `sonnet`, `claude-sonnet-5` |
| system / synthetic | `admin`, `system`, `program:clock`, `program:drain`, `program:run-worker`, `hook` |
| unattributed | `unknown`, `unverified`, `unidentified`, `agent` |
| human | `human`, `operator`, `human:<user>`, `dashboard` |

Two defects follow. **Granularity split**: `claude`, `opus`, and `claude-opus-5-5` are one
actor recorded at three grains, so every per-agent denominator is split across rows that
should aggregate. **Kind conflation**: `admin` is hardcoded on ID-allocation and direct-CLI
rows, `hook` is machinery, and `unknown` is overwhelmingly human-run read-only inspection —
none are agents, yet all outrank real agents in a role-ordered view.

[ORB-10888] adds a canonical actor projection beside `role` rather than replacing it.

## What This Spec Does Not Change

Trust classification. This normalizes identity *shape* only:

- `role` is never rewritten, re-derived into, or reinterpreted. It stores exactly the bytes
  the attribution path produced.
- `unverified` — the MCP trust boundary's marker, set by
  `audit_role_label_for_entry_point` when a standalone MCP call has no authenticated
  managed envelope — resolves to its own unattributed actor. It is never resolved into
  whatever agent its surrounding context hints at.

Which callers count as authenticated is unchanged for every existing and future row.

## The Canonical Actor

`crates/orbit-types/src/identity/actor.rs` owns the shared non-agent alias table
(`NON_AGENT_ALIASES`), model-shorthand table (`MODEL_SHORTHAND_ALIASES`), and
`human:` / `program:` prefix helpers. `crates/orbit-types/src/telemetry/audit_actor.rs`
builds the canonical audit projection on top of those shared tables so audit attribution
and task human-attribution checks (`is_automation_actor`, `is_unattributed_actor`,
`is_human_attributed_task_actor`) stay in sync:

| field | meaning |
|---|---|
| `kind` | `human` \| `agent` \| `system` \| `hook` \| `unattributed` |
| `id` | grouping key within `kind`: the agent family for agents, the canonical label otherwise |
| `vendor` | `anthropic`, `openai`, `google`, `xai`, `meta`, `ollama` — agents only |
| `family` | `claude`, `codex`, `gemini`, `grok`, `muse`, `ollama` — agents only |
| `model` | the model string as recorded, when the label named one rather than a bare family |
| `alias_version` | the alias-map version that produced this record |

`kind` is what makes "real agents only" expressible without string-matching a label.
`id` is what collapses the granularity split: `claude`, `opus`, and `claude-opus-5-5` all
carry `id = "claude"` while `model` keeps the finer grain retrievable.

## The Alias Map

`canonical_actor_for_role_label` resolves in this order:

1. Blank label → unattributed `unknown`.
2. A known non-agent alias — `admin` and `system` → system, `program:<name>` (non-empty
   name) → system with `id = "program:<name>"`, `hook` → hook, `human`, `operator`, and
   `dashboard` → human, `human:<user>` (non-empty user) → human with
   `id = "human:<user>"`, `unknown` / `unverified` / `unidentified` / `agent` →
   unattributed keeping its own `id`, and a bare `program`, an empty `program:`, or a
   bare `human:` → unattributed `unknown`. Each named alias keeps its own `id`, so
   distinct diagnostics stay distinct.
3. A bare agent family name (`claude`) → agent with no model recorded.
4. A model string whose family is inferable via `identity::agent_from_model`
   (`claude-opus-5-5`, `opus`, `fable-5.1`, `gpt-6-luna`), or a shorthand in the
   explicit table (`haiku`) → agent with both family and model.
5. Anything else → an agent with unknown family, keeping the label as both `id` and
   `model`. Every label reaching this point came from an attribution path that held a
   model or family, so an unrecognized *agent* loses less than a discarded row would.

Matching folds case and trims; `model` preserves the label's original casing.

**Adding a model.** A new `claude-*` or `gpt-*` build is resolved by rule 4 with no code
change at all, and never requires touching an aggregate query. Only a genuinely new
shorthand or a new family needs an edit here.

## Versioning

`ACTOR_ALIAS_MAP_VERSION` stamps every derived record, and every persisted row carries the
version that produced it. Re-running an aggregate over old rows is therefore stable and
reproducible: a map change is an explicit version bump plus a re-derivation step, not a
silent reinterpretation of history.

Bump the version when a label's canonical resolution changes — a new alias, a re-kinded
label, a corrected family. Do **not** bump it for a model that an existing rule already
resolves. When rows already stored must read differently in aggregates, the bump also
takes a new append-only ledger migration with its own private backfill helper, which
re-derives exactly the rows whose stamped version is not current. Otherwise stored rows keep
the classification and version they were written with.
The shipped v16, v18, and v124 helpers are private to their versions; their current domain-map
calls remain valid because they stamp the derivation version on every affected row. Map history: v2 (migration v18 `audit_actor_alias_v2`) promoted `fable`
from a shorthand alias to a family rule so versioned Fable labels resolve to `claude`; v3 registers `muse` as a canonical family, so `muse` and `muse-*` labels resolve to the `muse` family (vendor `meta`); v4 classifies `unidentified` as unattributed, `operator` as human, and `program:<name>` as system — v4 itself has no migration, so rows stamped before it
keep what they were written with unless a later migration re-derives them. v5 classifies
`human:<user>` (non-empty user) and `dashboard` as human and a bare `human:` as
unattributed `unknown`; migration v124 `audit_actor_alias_v5`
(`backfill_audit_actor_identity_v124`) re-derives rows stamped at an older version, which
had recorded `human:<user>` and `dashboard` as agents.

## Process Attribution Cases

`ActorIdentity::from_env` (`crates/orbit-runtime/src/base/actor.rs`) and `Host::session_record_actor` (`crates/orbit-runtime/src/run/record_actor.rs`) record callers in this precedence order:

| Caller signal | Recorded label (`by` / `created_by`) | `RecordActor.actor_kind` | `audit_events.role` | Extra detail |
|---|---|---|---|---|
| `ORBIT_AGENT_NAME` / `ORBIT_AGENT_MODEL` (or CLI `--model`) | canonical agent family (`claude`, `codex`, …) | `agent_session` (or `job_run` in a run) | canonical family | `provider`, `model` |
| Agent envelope without a canonical identity | `unknown` | `unknown` | `unknown` | tracing warning |
| Orbit's own processes (clock tick, drain, run worker) | `program:clock`, `program:drain`, `program:run-worker` | `routine` | `program:<name>` | — |
| `ORBIT_ACTOR=program:<name>` (non-empty `<name>`) | `program:<name>` | `routine` | `program:<name>` | — |
| `ORBIT_ACTOR=<name>` (other non-empty value) | `<name>` | `human` | `human` | — |
| `ORBIT_OPERATOR=1` (outside an agent envelope) | `operator` | `human` (`human:<user>` when OS user is set) | `operator` | — |
| Interactive terminal (`stdin` and `stderr` are TTYs) | `human:<user>` | `human` | `human` | `unknown` if no OS user is set |
| No terminal and no name | `unidentified` | `unknown` | `unidentified` | `RecordActor.os_user = <user>`; mutating CLI commands print one line on stderr showing how to name the caller |

### Whether a stored label is a person's

One rule, `is_human_attributed_task_actor` (`crates/orbit-types/src/task/model/support.rs`), answers it: matching after trimming and ASCII case-folding, the label is not automation, not unattributed, not the bare fallback or incomplete labels `agent`, `workflow` or `human:` (including `human:` followed by blanks), not the precedent actor and not an `application` label. Because `is_automation_actor` and `is_unattributed_actor` share `NON_AGENT_ALIASES`, `MODEL_SHORTHAND_ALIASES`, and the `human:` / `program:` prefix helpers in `crates/orbit-types/src/identity/actor.rs` with `canonical_actor_for_role_label`, non-human aliases and shorthands — including `admin`, `system`, `hook`, `haiku`, and `program:<name>` — are automation/non-human and never a person, and `unidentified`, `unknown`, `unverified`, `agent`, `program`, bare `program:`, and bare `human:` are unattributed in both paths. Arbitrary names not matching those rules (such as `named-human` or a dashboard author) remain human-attributed task actors, while the audit path's fallback treats unrecognized `audit_events.role` strings as unknown-family agents. Old entries are not rewritten.

- **Writes.** A pilot admission decision or a post-deploy result that would be stored under a label that names no person is refused, with the way to give a name, and nothing is stored. Operator authority still comes from the caller's capabilities; the label only decides whether the record can be read.
- **Replay and triage.** Hold replay, pilot-warning triage and the post-deploy readers apply the same rule, so a stored decision either releases its hold everywhere or nowhere.
- **Stored creators.** A resident does not archive a task whose creator is `program:<name>`: a person's `ORBIT_ACTOR=program:<name>` once counted as that person's, and the record does not say which rule wrote it. It also does not archive a task whose stored creator is `agent`, `workflow` or bare `human:`, because those ambiguous labels do not say what wrote the record.
- **Headless dashboard.** A request over an operator session on a server with no terminal and no name records `human:<user>`. A request without operator capability stays `unidentified`.
- **Headless dashboard with no OS user.** Such a server resolves to `unknown`, and an operator session does not name it. There a write under that name that needs a person is refused, and `ORBIT_ACTOR` on the server is the way out. Resident and seat controls still record, as `unknown` with `human_actor` false. The comment form signs with its own author.

Checks that ask only whether someone other than automation acted, such as recovery's look for a later operator touch, count `unidentified` as such an act, which stops the automated step.

## Persistence

Migration v16 `audit_actor_identity` adds `actor_kind`, `actor_id`, `actor_vendor`,
`actor_family`, `actor_model`, and `actor_alias_version` to `audit_events`, indexes
`(actor_kind, actor_id)`, and backfills every existing row.

The backfill keys on `SELECT DISTINCT role` — a handful of labels, not a row-by-row pass —
and runs each through the same Rust function the insert path uses. New rows and migrated
rows therefore land in identical buckets, so a 30d or 90d window that spans the change
stays comparable.

Columns exist for SQL `GROUP BY`; they are not the read path for a single event.
`AuditEvent::actor()` derives the actor from `role` on hydration, so a row always reads
back under the *current* map while aggregates stay pinned to the stamped version.

## Aggregates

`AuditEventRepository::aggregates_by_actor` groups on `(actor_kind, actor_id, actor_vendor,
actor_family)` and carries the same MCP-vs-CLI surface split as the older
`AuditEventRepository::aggregates_by_role`. `model` is deliberately absent from the group key —
that is the grain the raw role aggregate already splits on.

The role-grouped aggregate is retained: it is the raw, un-normalized view, and keeping
both makes the normalization auditable rather than implicit.

The dashboard summary emits `actor_split`, and `orbit-web`'s
`audit_event_to_json` exposes `actor`, `actor_kind`, `actor_vendor`, `actor_family`, and
`actor_model` next to the untouched `role`.

## Task References

- [ORB-10888] — Added the canonical actor projection beside the unchanged raw role.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

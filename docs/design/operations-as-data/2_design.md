---
title: Operations as Data — Design
owner: claude
created_date: 2026-07-26
updated_date: 2026-12-29
last_validated: 2026-12-10
status: Accepted
feature: operations-as-data
doc_role: design
type: design
summary: The operation spec kernel v2, generic MCP/CLI adapters, and tool-entry validation are implemented for friction, auto-task, drain, workspace claim, task, workflow-run, search, codebase, agent scorecard, resident checkpoint operations, and the migration phases are complete with explicit verdicts for the remaining single-surface or wider CLI contracts.
tags: [operations-as-data, architecture]
paths: ["crates/orbit-common/src/governance/operation/**", "crates/orbit-common/src/governance/drain.rs", "crates/orbit-common/src/governance/workspace_claim.rs", "crates/orbit-common/src/governance/friction/**", "crates/orbit-common/src/governance/codebase.rs", "crates/orbit-tools/src/builtin/orbit/operation.rs", "crates/orbit-cli/src/command/operation/args.rs", "crates/orbit-cli/src/command/operation/spec/**", "crates/orbit-cli/src/command/friction/**", "crates/orbit-common/src/governance/auto_task/**", "crates/orbit-tools/src/builtin/orbit/auto_task.rs", "crates/orbit-cli/src/command/auto_task/**", "crates/orbit-cli/src/command/codebase.rs", "crates/orbit-core/src/adapter/tool_host/dispatch.rs", "crates/orbit-core/src/app/codebase/**", "crates/orbit-core/src/adapter/tool_host/artifact_redaction/policy.rs", "crates/orbit-core/src/adapter/tool_host/worker_tools.rs", "crates/orbit-common/src/protocol/tool_input.rs", "crates/orbit-web/src/api/frictions.rs", "crates/orbit-common/src/governance/task/**", "crates/orbit-tools/src/builtin/orbit/task/operation.rs", "crates/orbit-core/src/app/task/**", "crates/orbit-tools/src/builtin/orbit/task/guarded.rs", "crates/orbit-cli/src/command/task/operation.rs", "crates/orbit-common/src/governance/workflow.rs", "crates/orbit-tools/src/builtin/orbit/workflow.rs", "crates/orbit-common/src/governance/search.rs", "crates/orbit-common/src/governance/agents.rs", "crates/orbit-cli/src/command/agents/**", "crates/orbit-core/src/app/agent/**"]
related_features: [operations-as-data, orbit-core]
related_artifacts: [ORB-10358, ORB-15932, ORB-15933, ORB-15935, ORB-15936, ORB-15937, ORB-15938, ORB-15939, ORB-15940, ORB-15941, ORB-15942, ORB-16787, ORB-16957, ORB-23582, ORB-21243, ORB-21248, ORB-31428]
---

# Operations as Data — Design

This doc describes the friction implementation and the revisions accepted on
2026-10-12 for every noun that migrates after it. Each section says whether it
is **Implemented** (true of the code today, on the migrated nouns) or
**Planned** (accepted but not yet built). Kernel v2's structure, its richer
parameter kinds and its input validation are implemented. Every migrated noun
refuses unknown fields except drain (non-MCP cross-machine RPC),
`orbit.decision.answer`, and
`orbit.codebase.related`, which stay in warn mode and surface warnings in
stderr and JSON object results (§4). The decision answer keeps caller-supplied
policy fields from changing request classification; related keeps accepting
analytics-only fields as no-ops while disclosing them. Both modes follow the
rules in [4_decisions.md](./4_decisions.md). As a phase lands, its sections
move from Planned to Implemented. The order in which nouns migrate is in §9;
forward-looking questions are in
[3_vision.md](./3_vision.md).

## 1. Where a fact lives

**Implemented** for friction, auto-task, drain, workspace claim and the task
read verbs; the rule binds every noun that migrates.

The friction pilot put every fact it could into the spec, including the CLI's
rendering choice. Facts it could not express as data stayed behind on several
surfaces, sometimes in more than one place. Kernel v2 sorts every fact about a
verb into exactly one of two homes:

| Kind of fact | Home | Examples |
|---|---|---|
| Needed by two or more surfaces, or by the registered-tool entry | The spec, in `orbit-common` | names, parameters, effect, redaction class, MCP placement, aliases, retired fields and cross-field presence rules |
| Needed by one surface only | An exhaustive `match` on the verb enum, in that surface's crate | handlers (`orbit-core`), CLI renderers and CLI-only request shaping (`orbit-cli`), claimed-worker routing (`orbit-core`); later MCP schema extensions (`orbit-tools`) |

The second home keeps the property that makes the split table work: adding a
verb fails to compile in every surface table that has not decided what to do
with it. A wildcard arm (`_ =>`) in a surface table defeats that and is not
allowed for a migrated noun. Friction's tables in `app/friction/mod.rs`,
`worker_tools.rs`, `artifact_redaction/policy.rs` and `command/friction/command.rs` follow it,
as do auto-task's in `dispatch.rs`, the same two core tables,
`builtin/orbit/auto_task.rs` (MCP guarded modes) and `command/auto_task/`.
The task read verbs' tables are `app/task/operation.rs` (the handler
table; `list` and `eligible` are in `app/task/listing.rs`, `show` in
`app/task/show.rs` and `lint` in `app/task/lifecycle.rs`), the same
two core tables,
`builtin/orbit/task/operation.rs` (MCP guarded modes),
`command/task/operation.rs` and `task_operation` in `command/operation/spec/declare.rs`.
See
[The spec holds cross-surface facts; single-surface facts are an exhaustive match in that surface](./4_decisions.md#the-spec-holds-cross-surface-facts-single-surface-facts-are-an-exhaustive-match-in-that-surface).

## 2. The kernel

`orbit_common::governance::operation` holds the vocabulary and nothing else: no
clap types, no axum types, no runtime types. That is what lets it sit in the
leaf crate every surface can already read.

### 2.1 As built (Implemented)

```rust
pub struct NounSpec<V: 'static> {
    pub cli_name: &'static str,             // "friction", "auto-task"
    pub tool_prefix: &'static str,          // "orbit.friction", "orbit.auto_task"
    pub tool_only_registration: ToolOnlyRegistration, // Active | Inactive off MCP
    pub cli_about: &'static str,            // `orbit friction --help` summary
    pub audit_target_type: &'static str,    // "friction"
    pub audit_target_param: &'static str,   // "id"; auto-task's is "name"
    pub cli_groups: &'static [CliGroup],    // intermediate subcommands; task uses artifact and locks
    pub operations: &'static [OperationSpec<V>],
}

pub struct OperationSpec<V: 'static> {
    pub verb: V,                       // typed verb, joins spec ↔ every surface table
    pub cli_path: &'static [&'static str], // ["add"]; ["artifact", "get"]
    pub tool_name: &'static str,       // "orbit.friction.add"
    pub tool_description: &'static str,
    pub cli_about: &'static str,
    pub cli_help: CliHelp,             // long about, after-help, flag order (§2.2)
    pub effect: Effect,                // Read | Write
    pub params: &'static [&'static [ParamSpec]], // groups, concatenated in order
    pub at_least_one_of: &'static [&'static str],
    pub retired_fields: &'static [RetiredField], // name + where it went
    pub unknown_fields: UnknownFields,  // Warn | Refuse (§4)
    pub additional_properties: bool,  // advertised schema policy, independent of runtime refusal
    pub mcp_scope: Option<McpToolScope>,
    pub id_route: McpIdRouteDeclaration,
}

pub struct ParamSpec {
    pub name: &'static str,
    pub aliases: &'static [&'static str], // accepted wire spellings, resolved at the tool entry
    pub param_type: ParamType,         // String | Path | StringList | Integer | UnsignedInteger | Boolean
                                       // | Switch | Enum(&[EnumValue]) | EnumList(&[EnumValue]) | Object | Array (§2.2)
    pub required: bool,
    pub preserve_empty: bool,
    pub default: Option<&'static str>, // CLI default, shown as `[default: …]` (§2.2)
    pub redact: Redaction,             // None | FreeText | Path
    pub mcp_description: Option<Description>,
    pub cli: Option<CliBinding>,
}

pub trait OperationVerb: Copy + Eq + Debug + Send + Sync + 'static {
    fn noun() -> &'static NounSpec<Self>;
    fn spec(self) -> &'static OperationSpec<Self>;
    fn tool_name(self) -> &'static str { /* from spec */ }
}
```

A `ParamSpec` carries the wire field name, its `ParamType`, whether it is
required, whether an empty string is meaningful (`preserve_empty`), its
redaction class, an **optional** MCP description, and an **optional** CLI
binding. Both sides are optional independently, so a parameter can be MCP-only,
CLI-only, or both. The CLI binding carries its own help text because MCP and CLI
wording legitimately differ: `show`'s `id` is `friction ID` over MCP and
`Friction ID: FR-NNNN, <workspace>:FYYYY-MM-NNN, or FYYYY-MM-NNN in this
workspace` on the command line.

`Description` is either `Static(&'static str)` or `Computed(fn() -> String)`.
The computed form exists because some descriptions interpolate live
configuration (the friction taxonomy list). Both forms are const-constructible,
so a whole registry stays a `const` item.

What each kernel v2 piece is for:

- **`NounSpec`** holds the noun-level strings that friction used to restate by
  hand: the audit target type and noun name in the CLI registry arm, and the
  `#[command(about)]` on `FrictionCommand`, which now reads `FRICTION.cli_about`.
  It is what lets one generic CLI impl and one generic tool type serve every
  noun (§6, §7). `cli_name` and `tool_prefix` are separate because `auto-task`
  and `orbit.auto_task` already differ in shipped surfaces.
- **`cli_path`** replaces the old `name` so that nested commands (`task artifact
  get`, `task locks reserve`) can be declared and not hand-wired. The audit
  subcommand label is the path joined with `-`; each migration checks the
  derived labels against the hand-wired arm it replaces, because audit rows are
  queried by them. Friction's paths are all one segment, and its labels are
  unchanged.
- **`effect`** is §5.
- **Parameter groups** (`&[&[ParamSpec]]`) carry flags shared between verbs
  without functional record update, which `const` does not allow.
  `OperationSpec::params()` iterates every group in order. Friction and
  auto-task declare one group per verb: auto-task's `add` and `update` schedule
  and template flags differ in help text and requiredness, so they share
  nothing a group could carry.
- **`audit_target_param`** names the parameter whose value is the CLI audit
  row's `target_id`. It replaced the positional parameter, because auto-task
  `add` takes its name as `--name`.
- **`redact`** moves the per-verb field lists in
  [artifact_redaction/policy.rs](../../../crates/orbit-core/src/adapter/tool_host/artifact_redaction/policy.rs)
  onto the parameters they name, so a new free-text parameter is redacted where
  it is declared. Friction's `add` and `update` mark `body` and `title`
  `FreeText`, and an alias takes its parameter's class. Nested policies such as
  the auto-task `template` and `template_patch` objects' free text stay in the
  core surface table until a second noun needs them.
- **`aliases`** declares the alternative spellings a verb accepts: friction's
  `description` for `body`, `task_id` for `during_task`, and `tag` for `tags`.
  The tool entry (§4) renames them, so handlers read only canonical names.
- **`at_least_one_of`** declares the one cross-field rule that recurs: friction
  `update` refuses an edit that changes nothing. The tool entry names the input
  fields; the CLI adapter checks the same list first and names the flags
  instead. Richer cross-field rules stay in handlers.
- **`retired_fields`** replaces `rejects_agent_field`: a field that used to be
  accepted is refused with a message that names where it went. Friction `add`
  retires `agent` (`RETIRED_AGENT_FIELD`). Its `wording` keeps a shipped
  refusal's phrasing: `no_longer_accepts` (friction's), `unknown_field` (task
  `add`'s `plan`, `status`, `parent_id` and the other creation-time fields,
  which name `orbit.task.update`), or `verbatim` (task `update`'s
  `required_tools` spellings, `force` and `artifacts`).
- **`CliGroup`** names an intermediate subcommand and its `--help` summary.
  `task` declares two (`artifact` and `locks`), which the CLI adapter builds as
  nested groups.
- **`OperationVerb`** is what the generic adapters are generic over. The
  `operation_registry!` macro (§3) implements it.

`cli_render` left the spec: rendering is a single-surface fact (§7).

### 2.2 Kernel v2 parameter kinds (Implemented)

```rust
pub enum ParamType {
    String, RawString, Path, StringList, Integer, UnsignedInteger, Boolean,
    Switch,                          // presence flag on the CLI; boolean on the wire
    Enum(&'static [EnumValue]),      // fixed values; a string on the wire
    EnumList(&'static [EnumValue]),  // several fixed values; a string list on the wire
    Object,                          // a JSON object, for structured input
    Array,                           // a JSON array of structured entries
}

pub struct EnumValue {
    pub name: &'static str,          // CLI spelling
    pub help: Option<&'static str>,  // per-value `--help` line
    pub aliases: &'static [&'static str], // hidden spellings
    pub wire_name: Option<&'static str>, // override for the wire spelling
}

pub enum CliArgKind {
    Positional,
    Flag {
        long: &'static str,
        delimiter: Option<char>,
        aliases: &'static [&'static str],         // hidden, like derive's `alias`
        visible_aliases: &'static [&'static str], // listed, like `visible_alias`
        value_name: Option<&'static str>,         // when not the field name
        multiple: bool,                           // `--fields id title`: one flag, many values
    },
    Actions(&'static [CliAction]), // a multiplexed tool's action, one subcommand each
}

pub struct CliAction {
    pub name: &'static str,          // subcommand (`accept-baseline`)
    pub value: &'static str,         // the action value it sends (`accept_baseline`)
    pub cli_about: &'static str,
    pub params: &'static [ParamSpec], // the subcommand's own arguments
}

pub struct CliHelp {
    pub long_about: Option<&'static str>,  // `--help` description; `-h` keeps `cli_about`
    pub after_help: Option<&'static str>,  // examples printed after the options
    pub flag_order: &'static [&'static str], // `--help` order, when not declaration order
    pub constraints: &'static [CliConstraint], // conflicts and required-unless pairs of arguments
}
```

What each addition is for:

- **`default`**, **`Enum`**, **`Switch`**, and flag aliases are the clap
  features the auto-task (and later task) commands use and the friction kernel
  could not express: `value_enum` with `default_value_t`, presence flags such as
  `--force`, `alias = "required-tool"` and `visible_alias = "all"`. `Object` is
  a JSON value, for structured inputs such as auto-task's `schedule` and
  `template`. `short` was not needed by auto-task and is not built.
- **CLI-only parameters.** A parameter with a CLI binding and no MCP
  description is CLI-only: it is not a wire field. `wire_params()` leaves it
  out, so `parse_input` treats it as undeclared, and the noun's CLI `prepare`
  table consumes it before the call. Auto-task's `--cron`, `--every-minutes`
  and `--deliveries-landed` compose `schedule`; `--title`, `--body`,
  `--acceptance-criteria` and the other template flags compose `template` (`add`) or
  `template_patch` (`update`); `--waive-batch` and `--waiver-reason` compose
  `waive_batch`; `list`'s `--enabled` and `--disabled` filter the response.
  A parameter with neither binding is a hidden wire field: `update`'s
  `template_patch` is accepted by the tool and advertised nowhere.
- **`EnumList`, `multiple`, `CliHelp` and an optional positional** are what
  the task read verbs (phase 3a) needed. `list --status` and `eligible
  --status` take several enum values (`EnumList`, a `string_list` on the
  wire); `show --fields id title` takes several values after one flag
  (`multiple`); `lint [ID]` takes an optional positional. `CliHelp` carries
  the long description and examples that `list`, `eligible` and `lint` print,
  and `flag_order` keeps `--help` in the hand-written order where the MCP schema
  lists parameters differently. A spec with no help beyond its summary, such as
  `show`, declares `CliHelp::NONE`.
  The parameter builders (`both`, `mcp_only`, `cli_only`, `required` and the
  other modifiers) moved into the kernel from the auto-task registry, and the
  task enum value tables moved to the task registry, so both nouns share them.
- **`Array`, `CliBinding::required` and hidden option objects** are what the
  task writes (phase 3b) needed. `relations` is an array of typed entries
  (`Array`). `add --complexity` is enforced at the handler for ordinary
  creation, not by the usage line, because guarded creation over MCP may omit
  it and the wire schema must agree with the CLI's required flags. The operator command's options that
  other callers must not see (`add --plan`, `--status`, `--parent`; `update --approve`,
  `--force`, `--artifact`) travel in one `cli_options` object that is a
  hidden wire field, consumed by the core handler (§9, phase 3b).
- **`CliArgKind::Actions`** is what `orbit task reconcile-review` (phase 3d)
  needed: one tool multiplexes four actions behind an `action` enum, and the
  command line spells each action as a subcommand with its own arguments
  (`reconcile-review submit <ID> --request <REQUEST>`). It is a CLI binding
  only. The wire parameters stay one flat list, and which fields an action
  takes stays with the handler, as
  [the multiplexed-action decision](./4_decisions.md#a-multiplexed-tools-action-is-an-enum-parameter-per-action-rules-are-guarded-modes)
  requires. Each action's arguments are CLI-only parameters named after the
  wire field they fill.
- **Ordinary enum membership is a content rule.** The tool entry checks the
  shape of ordinary `Enum` values; the handler (or its serde type) owns the
  allowed set. A required standalone `action` selector is different: the spec
  checks its allowed wire names before ordinary required-field checks. Family
  selectors follow their separate family validation. The CLI spells values in kebab-case
  (`skip-if-open`, `in-progress`) and the wire in snake_case; the auto-task
  `prepare` table converts.

Friction's registry was the first thing ported to v2, with no change to its
wire surface: the friction help goldens and the MCP snapshot are byte-identical
across the port, so they checked the new kernel before any new noun relies on
it.

## 3. The split table

**Implemented.**

One literal table is not practical: handlers need runtime layers, which live
far above `orbit-common`. Co-locating them would either drag the runtime into the
leaf crate or push the specs above the surfaces that must read them. The shape
that works is **one table split across two crates, joined by the verb enum**:

| Half | Lives in | Form |
|------|----------|------|
| Spec | `orbit-common` | `NounSpec<V>` holding `&'static [OperationSpec<V>]` |
| Handler | `orbit-core` | one exhaustive `match` on `V` |

`FrictionVerb::spec()` is also an exhaustive `match`. Adding a verb therefore
breaks compilation in the spec lookup and in the handler table until it is
fully wired; under §1 it also breaks every other surface table for that noun.
See [Split spec/handler table joined by a typed verb enum](./4_decisions.md#split-spechandler-table-joined-by-a-typed-verb-enum).

The verb enum, its `spec()` match and the ordered operations list must agree.
`operation_registry!` emits all three, with the `OperationVerb` impl, from one
`Variant => SPEC` list, so the invariant holds by construction: list order is
enum order and `--help` order. The noun's `NounSpec` const sits beside it.

## 4. Input validation at the tool entry

**Implemented (refuse mode)** on friction, task, search, attention, workflow (`orbit.run`
and `orbit.workflow`), decision (except `orbit.decision.answer`), auto-task,
notice, agents, experiment, resident, codebase (except
`orbit.codebase.related`), automation, and workspace claim (plus direct and
federated `orbit.workspace.list`): every operation declares
`unknown_fields: Refuse` (or enforces `reject_unknown_tool_fields`). **Warn
mode** remains on drain (non-MCP
internal cross-machine RPC that tolerates additive follower fields across
rolling upgrades), `orbit.decision.answer` (caller-supplied policy fields do
not alter request classification), and `orbit.codebase.related` (analytics-only
fields remain no-ops). Warn-mode calls report ignored fields in stderr and
JSON object results. Task specs preserve the refusal previously enforced by a
second validator in the generic
tool registry. The shared refusal names each unknown field and suggests a close
match or prioritized synonym (`task` → `task_id`/`task_ids`/`id`, `run_id` →
`run`/`id`) when available. Otherwise it lists the declared schema fields when
the schema provides them. The registry carries no task-specific input
validation.

`OperationSpec::parse_input(&self, input: Value) -> Result<OperationInput,
OrbitError>` in `orbit-common` checks a call against its spec, reusing the
helpers in [tool_input.rs](../../../crates/orbit-common/src/protocol/tool_input.rs).
In order, it:

1. requires a JSON object (an absent input counts as `{}`);
2. resolves each declared alias to its canonical name, refusing input that sets
   both and naming both;
3. refuses retired fields with their hint;
4. collects unknown fields — anything that is not a parameter, an alias, a
   retired field, a transport wrapper key from `TOOL_INPUT_TRANSPORT_WRAPPER_KEYS`
   in [tool_input.rs](../../../crates/orbit-common/src/protocol/tool_input.rs),
   or the unadvertised `model` attribution key.
   This transport envelope is distinct from advertised parameters and accepted
   operational fields;
5. checks each present value against its `ParamType` (`StringList` keeps
   accepting a string, an array, or a comma-separated string) and drops `null`
   values, which mean "absent";
6. checks that required parameters are present, with the existing did-you-mean
   hint, and that `at_least_one_of` is met. An identity key that is a required
   parameter is left to identity resolution, because the session may supply it.

Apart from required standalone action membership, it checks presence and shape.
Content rules, such as refusing a
whitespace-only required value or validating a status name, stay in the handler
where the domain rules live; that preserves the trimming behaviour the friction
migration was careful to keep.

The generic operation tool (§6) applies the same parser in two phases before
dispatch: `parse_input_fields` canonicalizes and checks shapes, then
`require_input_fields` checks presence. The registry supplies the generic
`Tool::execute_with_input_check` hook with its family required-field diagnostic
between those phases. Unknown fields, with their structured suggestions, are
therefore refused before missing family fields, without a second shape check.
When there is no close match, the shared refusal lists the schema's accepted
fields in declaration order ([ORB-29169]).
Other tool implementations use the hook's default check before execution. Host
preparation and normalization precede spec parsing. Guarded-mode preemption can
run early or after parsing (§6). Task writes normalize selected boolean spellings
and a single relation object, and search normalizes string booleans for `all`
and its workspace aliases. MCP, `orbit tool run`, ordinary CLI app commands,
and the deterministic dispatcher use the tool port. Dashboard friction list
and rates use dedicated app read commands: local-store branches validate the
spec directly, while managed-owner branches use the tool port. Friction handlers
re-parse at their entry, so direct calls also get canonical input.

Refusing unknown fields is a wire change for any caller that sends extra fields
today. Each noun turns it on in two steps: first a `warn!` and an audit row per
unknown field, then refusal after the 30-day compatibility window. In warn mode
the tool entry logs `<public tool> ignored unknown input field `<field>``
(naming the caller's public family tool and action, plus any close-field
suggestion, rather than only the internal operation id), attaches the same
warning lines to `warnings` on JSON object results so callers see ignored
fields in the response itself, and writes one system audit row per field
(`command` `tool_input`, `subcommand` `unknown_field`, `tool_name` the
canonical operation id, arguments naming the tool, field and actor), then runs
the call. The field stays in the input during warn mode, so behaviour that
already read it, such as a claimed worker's argument binding check, is
unchanged. See
[Declare effect, aliases, and redaction in the spec, and validate input once at the tool entry](./4_decisions.md#declare-effect-aliases-and-redaction-in-the-spec-and-validate-input-once-at-the-tool-entry).

The claimed-worker artifact-put route removes the family action before parsing
the nested operation input ([ORB-24753]). Every friction operation refuses
undeclared fields (phase 0c, [ORB-31428]).

Before the switch, phase 0c read the friction `unknown_field` audit rows for
2026-10-13T00:00:00Z up to 2026-11-12T13:34:42Z on all three deployed hosts.
The owner held eight and the two other hosts none. No field became an alias or
a parameter:

| Field seen | Rows | Now refused because |
|---|---|---|
| `add.run_id` | 2 | a friction record stores no run |
| `add.source_task` | 1 | `during_task` (alias `task_id`) already names the task |
| `add.summary` | 2 | `title` is the one-line handle and `body` the text |
| `add.task_ids` | 2 | a record names one task, in `during_task` |
| `update.note` | 1 | `update` appends no note, and `body` replaces the text, so an alias would overwrite it |

In warn mode each of these was ignored, so refusing them loses no stored data.

## 5. Effect-derived runtime wiring

**Implemented** for the tool execution kind and the CLI runtime need.

Before kernel v2, whether a friction verb reads or writes was declared four
times:

| Site | What it said |
|---|---|
| `FrictionOperationTool::execution_kind` (orbit-tools, now deleted) | `list`, `show`, `stats`, `tags` are read-only; everything else (wildcard) is mutating |
| `Commands::Friction` arm ([registry.rs](../../../crates/orbit-cli/src/command/operation/registry.rs)) | only `list` opens the read-only runtime; every other verb opens the full runtime |
| Redaction policy ([artifact_redaction/policy.rs](../../../crates/orbit-core/src/adapter/tool_host/artifact_redaction/policy.rs)) | `add` and `update` redact free text; the rest do not |
| Claimed-worker routing ([worker_tools.rs](../../../crates/orbit-core/src/adapter/tool_host/worker_tools.rs)) | the four reads pass; `add` is rewritten as a claim mutation; other writes are refused |

The first two disagreed: `show`, `stats` and `tags` were read-only tools, but
the CLI opened the full runtime for them, including stale-run reconciliation on
open. Nothing recorded whether that was deliberate.

Each spec now declares `effect: Effect::{Read, Write}`, and two surfaces derive
from it:

- `OperationTool<V>::execution_kind` (§6): `Read` → `ReadOnly`, `Write` →
  `Mutating`;
- `registry_operation`, the generic CLI audit arm (§7): `Read` →
  `RuntimeNeed::ReadOnly`, `Write` → `RuntimeNeed::Required`.

Friction declares `list`, `show`, `stats` and `tags` as `Read`, and `add`,
`update`, `resolve` and `rehome` as `Write`. So `orbit friction show`, `stats`
and `tags` now open the read-only runtime, as `list` already did. None of them
relies on reconciliation on open. That reconciliation only finalizes orphaned
job runs: it marks them interrupted, releases their reservations and records the
interruption on coupled tasks. `show` reads one friction record and `tags` reads
the workspace's tag taxonomy file, neither of which reconciliation touches.
`stats` also reads task metadata, but counts only `done` and `archived` tasks by
implementer, and an interruption never moves a task into either status. Its
task read applies the same replica visibility rule in task access
under both runtimes, because the read-only open still binds the checkout's
replica owner.

`effect` gives the default, not the whole answer. The task arm shows what else
the CLI's runtime choice depends on: `task show` and `task artifact get` stay
read-only and resolve the workspace that owns the task ID through
`task_owner_id`, and `task lint` needs the full runtime only with
`--restore-pruned`. For the migrated task verbs both facts live in
`task_operation`
([declare.rs](../../../crates/orbit-cli/src/command/operation/spec/declare.rs)), the task
noun's CLI table around `registry_operation`. `lint` declares `Write`, because
`--restore-pruned` writes, and the table opens the read-only runtime without
the flag.

**ID routing is declared at the definition site.** Each builtin declares its
route in `OperationSpec::id_route`, or in `Tool::declared_id_route` for a
hand-written tool. The registry resolves these declarations into MCP rules;
its definition build rejects unclassified and misdeclared tools, and a boundary
test checks the builtin classifications. A task-routed call without a workspace
selector goes to the host named by its task-ID prefix in federated MCP and CLI
host preflight. A workspace-local declaration records why a required-ID tool
such as `orbit.friction.show` keeps selector behaviour. `lint` accepts an
optional ID for its workspace sweep and keeps the selected workspace.
Separately, `ID_RESOLVED_WORKSPACE_TOOLS` identifies calls that bind the
workspace owning the ID for MCP, `orbit tool run` and `task_operation`.

Redaction derives from the parameters' `redact` class (§2.1), not from the
effect. Claimed-worker routing stays a core surface table, an exhaustive `match`
on `FrictionVerb` in `worker_tools.rs`, because its write side carries real
logic (the `add` → claim rewrite) and its read side is one arm beside it.
Input-dependent guards also stay in the handler: friction `update` needs
coordination-write permission only when it moves a record, so it cannot be a
per-verb flag.

## 6. MCP adapter

**Implemented:** `orbit_tools::builtin::orbit::operation` holds the whole MCP
adapter. `OperationTool<V>(&'static OperationSpec<V>)` is the one `Tool` impl
every registry operation is served by, for any `V: OperationVerb` with
`From<V> for OrbitBuiltinAction`. Its schema projects the spec's MCP parameters
into a `ToolSchema` in declaration order; its `execution_kind` comes from
`effect` (§5); execution checks the input with the spec parser (§4), reports any
unknown fields, and dispatches the verb's action with the canonical input. `register_noun(registry, &NOUN)` registers
each operation of a noun at its `mcp_scope`, or keeps it off MCP when the value
is `None`, using the noun's `tool_only_registration` to preserve active versus
inactive local availability. The scope says only whether dispatch is global or
requires a workspace; it carries no placement or capability policy beyond that.

`OrbitBuiltinAction` collapsed friction's seven `Friction*` variants into one
`Friction(FrictionVerb)`, and auto-task's five into `AutoTask(AutoTaskVerb)`;
phase 2 similarly replaces six drain variants with `Drain(DrainVerb)` and three
workspace-claim variants with `WorkspaceClaim(WorkspaceClaimVerb)`, and phase
3a replaces the four task read variants with `Task(TaskVerb)`, and phase 3b
folds `TaskAdd` and `TaskUpdate` into it, and phases 3c and 3d fold the
remaining task variants, so `Task(TaskVerb)` is the only task variant.
`orbit-tools` implements `From<V>` for each. Downstream matches pattern-match
on the inner verb. Friction needs no module of its own in `orbit-tools`.

Auto-task has one MCP surface table, `GuardedModes` in
[auto_task.rs](../../../crates/orbit-tools/src/builtin/orbit/auto_task.rs), an
exhaustive match on `AutoTaskVerb` that `OperationTool::execute` consults after
`parse_input`. Three verbs have input-selected modes: `list` with `view: "bounded"` uses a
desktop projection, `update` with `expected_enabled` uses desktop automation,
and `mint` with `acknowledge_unconditional` calls `AutoTask(AutoTaskVerb::Mint)`
directly after its checks. Every other verb,
every friction verb, and every drain/workspace-claim verb keep the default of no mode.
The task table in
[task/operation.rs](../../../crates/orbit-tools/src/builtin/orbit/task/operation.rs)
does the same for `show` (`view: "bounded"`, and `snapshot: true` for the
versioned snapshot) and `list` (`view: "bounded"`); `eligible` and `lint`
return none. `GuardedModes::preempt` normally runs before `parse_input`, for a mode
whose input the spec's flat parameter list does not describe: guarded
creation and guarded update (`add` and `update` carrying `request_id`,
`expected_revision`, `verdict` or `complete`) keep their own field rules, and `update` refuses a managed
implementation activity setting `blocked`, and an explicit `crew: null`,
with their shipped messages. The hidden `cli_options` field is also refused here
unless the call says that it is the task command
(`ToolContext::from_task_command`). Guarded writes use the
spec's field-shape parser on their accepted fields, require string-list arrays
without normalization, and retain their own envelope and unknown-field remedies.
The authenticated preloaded artifact payload also keeps its own input contract
before ordinary parsing; ordinary artifact calls use the spec and family
required-field remedies. Resume delivery requests late preemption, after parsing
and required-field checks.

**Schema extensions** are the same table's `schema_extension(verb)`, an
exhaustive match applied after the derived schema. `orbit.task.add` and `orbit.task.update` use it for guarded creation and
update conditionals ([guarded.rs](../../../crates/orbit-tools/src/builtin/orbit/task/guarded.rs));
`orbit.attention` adds minimum 1 and maximum 500 to `limit`. Schema
`additional_properties` advertises extra-key policy independently of the
operation's runtime `unknown_fields` refusal.

The `list` spec also declares the tool-only `response_mode` parameter (no CLI
flag; `list` is not advertised over MCP, where agents list frictions with
`orbit.search`). Omitting it preserves the legacy record-array response. The
explicit `with_notes` mode has one stable object shape, `{records, notes}`.

**Decided (phase 1, amended by ORB-28222):** an `Enum` parameter's allowed
values come from its declaration alone. The spec-derived schema emits them as
the JSON Schema `enum` keyword, on `items` for an `EnumList`, so MCP
`tools/list` and `orbit tool show` advertise the set the handler accepts, and no
second per-tool table can drift from it. A value's wire spelling is its
`wire_name` when one is set (`skip_if_open` on the wire, `skip-if-open` on the
CLI). The schema emits no `default` keyword: a `default` affects only the CLI,
as before. `ParamType::Enum` maps to the `string` tool type. This change
re-blesses the MCP `tools/list` snapshot.
The migration cookbook's corresponding schema guidance was corrected in
[ORB-28277].

## 7. CLI adapter

**Implemented:** `orbit_cli::command::operation::args` builds a `clap::Command`
subcommand per registry entry and projects parsed matches back into the tool
input. It implements `Subcommand` and `FromArgMatches` once, for
`Invocation<V>` over every `V: OperationVerb`, reading the operations and noun
name from `V::noun()`; a migrated noun writes no clap impls. The noun's parent
struct holds `#[command(subcommand)] command: Invocation<FrictionVerb>` (or
`Invocation<AutoTaskVerb>`).

Byte-for-byte help compatibility is the load-bearing requirement. It holds
because the adapter reproduces what `#[derive(Args)]` generates:

- the arg id is the wire field name (`during_task`); the flag spelling comes from
  the binding (`--during-task`), and they may differ (`tags` ↔ `--tag`);
- the value name is the field name in SCREAMING_SNAKE (`<DURING_TASK>`), passed
  to clap as an owned `String` through the workspace's `string` feature, so
  nothing is interned or leaked;
- args are added in declaration order, and clap assigns display order from
  insertion order for non-positional args, which is why parameter order in the
  spec is contract;
- `Vec`-shaped params use `ArgAction::Append` plus the spec's value delimiter;
- `Enum` uses a `PossibleValuesParser` whose values carry their help and hidden
  aliases, so `--help` prints `[values: …]` on the option's line, or lists the
  values under a `--flag values:` heading when they do not fit or have help of
  their own, and a parsed alias is sent as its value's name;
- `Switch` is `ArgAction::SetTrue` and sends `true` only when present;
- `default` is `default_value`, rendering `[default: …]`, and the CLI sends it;
- flag `aliases` and `visible_aliases` are `.aliases()` and
  `.visible_aliases()`, and `value_name` overrides the SCREAMING_SNAKE name.

Input projection trims **optional** string parameters and drops blank values
unless the parameter declares `preserve_empty`. **Required** parameters pass
through verbatim so the handler reports "you passed only whitespace". The
friction CLI dispatches through `orbit_core::app::friction::exec`, which
routes through the tool invocation path, so the CLI and MCP reach the same
handler through the same audited capability chokepoint.

[friction/command.rs](../../../crates/orbit-cli/src/command/friction/command.rs) keeps only
friction's two CLI surface tables, both exhaustive matches on `FrictionVerb`:
`prepare(verb, &mut Map)` shapes the request (`list` injects `response_mode`)
and `render(verb, &Value)` picks the record, table, tag-list or JSON rendering.
The kernel carries no rendering vocabulary.
[command/auto_task/](../../../crates/orbit-cli/src/command/auto_task/) has the
same two tables over `AutoTaskVerb`: `prepare` composes the CLI-only flags into
structured fields and refuses conflicting schedule or waiver flags, and
`render` reproduces the text output of the hand-written commands it replaced.

**Implemented for task reads: a noun can be part migrated.** `orbit task`
keeps its hand-wired verbs beside the migrated ones: `TaskSubcommand` holds
a flattened `Operation(TaskInvocation)` variant; its `Registry` arm
(`Invocation<TaskVerb>`) contributes the registry's subcommands to the same clap
tree, and its `Contention` arm keeps the existing contention command, which has
no tool. Its comment must be `//`, not
`///`, because clap renders a doc comment on a flattened variant as help.
[command/task/operation.rs](../../../crates/orbit-cli/src/command/task/operation.rs)
holds `prepare` (`list` consumes `--all`, `--ops` and `--full`; `show` consumes
`--host`, which the host preflight already resolved) and `render`, which calls
each verb's text renderer in `list.rs`, `eligible.rs`, `show.rs` and `lint.rs`.
The renderers build text from the tool's JSON; the runtime lookups they still
make (relation statuses, the bound workspace identity) are presentation, not
the verb's answer.

Cross-field errors are named in CLI terms. Before the call,
`Invocation::require_at_least_one_of` checks the spec's `at_least_one_of` and,
when nothing is set, names each field by its flag spelling from the spec's
bindings (`tags` → `--tag`): `nothing to update; pass at least one of
`--status`, `--tag`, …`. The same call over MCP or `orbit tool run` is refused
by the tool entry naming the fields.

The `Commands::Friction` arm in
[registry.rs](../../../crates/orbit-cli/src/command/operation/registry.rs)
calls one helper, `registry_operation`, which derives `RuntimeNeed` from
`effect` and `admin_meta` from `cli_name`, `audit_target_type`, `cli_path` and
the `audit_target_param` value. The `Commands::AutoTask` arm is the same one
call. Arms that need more, such as a flag-gated `RuntimeNeed` override, add it
around the helper.

**Implemented for auto-task and the task reads: the CLI always goes through the
tool.** Every migrated verb executes by `run_tool`, including the CLI-only ones,
which are tools with `mcp_scope: None` (`orbit.task.lint` is one). For nouns
whose CLI called core services directly (auto-task, task, and later routine and
workflow run) this is a behaviour change, not a refactor: capability
resolution, audit rows, attribution (the tool path reads the `model` parameter)
and write screening move to the tool path. For CLI writes whose input omits a
non-empty `model`, `declared_write_model` in
[command/task/operation.rs](../../../crates/orbit-cli/src/command/task/operation.rs)
resolves the declared identity (explicit `model`, then `agent`, then
`ORBIT_AGENT_MODEL`, then `ORBIT_AGENT_NAME`): `insert_declared_model` writes
it as `model` for task writes (from the environment), and
`carry_declared_model` in
[host_route/request.rs](../../../crates/orbit-cli/src/command/host_route/request.rs)
does the same for other routed calls (passing explicit flags when present).
The measured differences
for auto-task and the task reads are in
[Migrated CLI verbs execute through the tool path](./4_decisions.md#migrated-cli-verbs-execute-through-the-tool-path).

**Implemented:** two-segment `cli_path` nesting builds intermediate commands
from `NounSpec::cli_groups`, including group help and inherited CLI-only
arguments (`task artifact --host`). The generic parser resolves the full path
and projects the leaf's parameters. `CliHelp::constraints` declares CLI
argument conflicts and required-unless relationships, preserving the lock
reservation's mutually exclusive `--task` and `--file` forms.
`ParamType::Path` keeps CLI output paths verbatim while retaining the string
wire type, so `--out` can name a file with leading or trailing whitespace.
`ParamType::RawString` likewise retains the string wire type and preserves
the CLI value exactly, including empty strings. Use it for signed payloads
such as a decision submission's `raw_message`; the handler reads these with
`OperationInput::optional_raw_string` so tool ingress preserves the same bytes.

**Implemented:** a parameter bound as `CliArgKind::Actions` becomes one
subcommand per action instead of an argument. The operation's other
command-line arguments are global, so every action inherits them, as a
flattened `#[command(subcommand)]` struct with `global = true` arguments did.
The parser sends the chosen action's `value` for the parameter and projects
that action's own arguments. Positional arguments take no display order, so a
leaf's flags interleave with the inherited ones exactly as the hand-written
command's did.

## 8. Dashboard adapter

**Implemented.** The dashboard is the partial case, and deliberately so.
`FrictionCall` takes tool names from `FrictionVerb::tool_name()` and validates
every field name it sets against the verb's spec, so a registry rename the
dashboard misses surfaces as HTTP 500 naming the field: this is a server-side
programming mismatch rather than a silently dropped filter. What stays hand-written is HTTP: the REST route shapes, the serde
request bodies, and dashboard defaults (the `limit` cap, the human-actor
fallback for `model`, the `tag_options` enrichment on GET). A REST path is an
interface design choice, not a property of the verb; see
[Renderers and HTTP routes stay hand-written](./4_decisions.md#renderers-and-http-routes-stay-hand-written).

The dashboard list adapter explicitly requests `with_notes`, maps `records` to
its `items` field, and forwards non-empty notes for the hint UI.

Request-body fields the verb's spec does not declare are kept by a flattened
`extra` map on the create and patch bodies and forwarded to the call, so the
tool entry refuses them (§4) as it does for every other surface. Declared
fields a route does not model stay out of the call, so forwarding adds no
dashboard capability.

Since phase 0c the tool entry refuses an undeclared field for every caller, so
`FrictionCall::set`'s own check is redundant. It stays as a thin builder; it is
not copied to other nouns.

## 9. Migration plan

**Implemented:** phases 0a–0c and 1–5 are complete. This plan replaces
the touch-it-move-it ratchet; see
[Migrate the remaining nouns on a plan, not on contact](./4_decisions.md#migrate-the-remaining-nouns-on-a-plan-not-on-contact).

Each phase is one Orbit task tagged `operations-as-data` (large nouns split per
slice); the task IDs follow the table. Each starts with cookbook Step 0 and puts its behaviour diff in the PR.

| Phase | Scope | Why here |
|---|---|---|
| 0a (done) | Kernel v2 structure, ported onto friction: noun spec, `cli_path`, `effect`, parameter groups, `redact`, the registry macro, generic tool and CLI adapters, CLI surface tables | Proves v2 against existing goldens with no new noun at stake; the only behaviour change is §5's read-only runtime for three verbs |
| 0b (warn mode done) | Kernel v2 input validation on friction: `parse_input`, aliases, retired fields, `at_least_one_of`, unknown-field warnings | Moves the friction handlers onto canonical names and the warn-then-refuse rollout onto the one migrated noun |
| 0c (done) | Audit the full friction warning window, then refuse undeclared fields | Preserves the 30-day compatibility window and resolves legitimate callers before tightening the tool contract |
| 1 (done) | auto-task: 5 tools (`show` inactive), 10 CLI verbs | Second pilot. First noun whose CLI calls core directly; exercises `Enum`, `default`, parameter groups, CLI-only verbs (`toggle`, `delete`, `restore`, `recover`, `reset` with `mcp_scope: None`) and the tool-path rule |
| 2 (done) | drain (6 tools) and workspace claim (3 inactive tools) | Tool-only, mechanical; collapses nine `OrbitBuiltinAction` variants; drain verbs keep their agent-floor rows in `GOVERNED_OPERATIONS` |
| 3 (done) | task, in slices: reads (`show`, `list`, `eligible`, `lint`); writes (`add`, `update`, with the guarded schema extension); `artifact get`/`put` (nested); `locks` (nested); review (`reconcile_review`, `review_reset`, `reject`); `delete` | Largest noun; slices keep each PR reviewable. `export`, `import`, `publication`, `reindex`, `recheck-blocked` and `archive` have no tool and are judged per subcommand, not migrated by default |
| 4 (done) | workflow run: `workflow.ship`, `workflow.run.show/list/resume`, `workflow.auto` | Operator-governed; the authorization matrix golden in `output_goldens.rs` must not move except as intended |
| 5 (done) | `search` with `orbit search`; the remaining builtin tools judged individually below | Routine pause/resume is host-local state, not a definition toggle. Wider agent/job CLIs and tool-only operations retain their contracts |

Tasks: phase 0a is [ORB-15932] (kernel v2 structure, done); phase 0b is
[ORB-15933] (input validation, warn mode, done); phase 0c is [ORB-31428]
(warning audit and refusal, done; [ORB-15934] was archived without
implementation); phase 1
[ORB-15935] (done); phase 2 [ORB-15936] (done); phase 3 [ORB-15937] (reads, done), [ORB-15938]
(add/update, done), [ORB-15939] (artifact and locks, done), [ORB-15940] (review and
lifecycle, done); phase 4 [ORB-15941] (done); phase 5 [ORB-15942] (done). [ORB-15943] verifies the
authorization golden that phases 1 and 4 rely on.

Out of scope: the `Desktop*` host actions (a separate host protocol), GitHub and
process tools, and plugin tools, which have their own declaration format.

Progress is measured, not remembered: the count of hand-written `impl Tool for`
under `crates/orbit-tools/src/builtin/orbit/`, and the number of `OrbitBuiltinAction`
variants other than the `Desktop*` host actions and the nouns' single
`Noun(Verb)` variants. On 2026-10-12 those were 41 and 36 (friction is the one collapsed
noun, and the generic `OperationTool<V>` is one of the 41). On 2026-10-13, after phase 1,
they are 36 and 32: auto-task's five tool impls and five variants are gone (37
variants were counted at phase 1's base). After phase 2 on the same date, they
are 27 and 23: nine per-verb tool impls and nine action variants are replaced by
the generic tool and two noun variants. After phase 3a on the same date, they
are 23 and 19: the four task read tool impls and action variants are replaced
by the generic tool and `Task(TaskVerb)`. After phase 3b on the same date,
they are 21 and 18: the `add` and `update` tool impls and action variants are
gone, and `orbit.task.artifact` action `put`, which dispatched `TaskUpdate`, has its own
`TaskArtifactPut` variant until its slice lands. After phase 3c, the counts
are 16 and 13: five artifact/lock tool impls and five action variants are gone. After phase 4,
they are 11 and 9: the five workflow tool impls are gone, and the four
workflow action variants and `DesktopDrain`, which only `orbit.workflow` action `auto`
dispatched, are replaced by `Workflow(WorkflowVerb)`. After phase 3d, they
are 7 and 5: the review, reject and delete tool impls and their four action
variants are gone, so `Task(TaskVerb)` covers every task tool. After phase 5,
they are 6 and 4: search's tool impl is gone and its
standalone action is `Search(SearchVerb)`. At that phase the five hand-wired implementations were routine control, agent
invocation, command execution and pipeline invoke/wait; the sixth was generic
`OperationTool<V>`. These are historical migration measurements, not the current
roster below. Neither count is a merge gate. The tracked code-health sweep is
disabled by default, runs every 4,320 minutes when enabled, and does not report
these counts.

### Phase 2: tool-only nouns (Implemented)

Drain and workspace claim use `OperationTool<V>` and one action variant per
noun. Their handler, guarded-mode, worker-route and redaction tables match
exhaustively on `DrainVerb` or `WorkspaceClaimVerb`; they derive no CLI or
dashboard surface. All nine tools stay off MCP. `NounSpec::tool_only_registration`
distinguishes drain's six active registrations from workspace claim's three
inactive registrations, and existing friction/auto-task non-MCP registrations
remain inactive. MCP-scoped operations still use `register_mcp`.

Drain uses the common `orbit` tool prefix, with each operation declaring its
full shipped name, so `orbit.task.pull` stays part of this noun without a rename.
The workspace-claim TTL retains its historical `u64` schema token via
`ParamType::UnsignedInteger`, with the same non-negative integer validation as
`Integer`, while the generic CLI adapter projects it as a `u64` when bound.
Its `ttlSeconds` and `ttl-seconds` aliases are declared on
`ttl_seconds`; probe's ignored legacy review-policy field stays hidden from the
schema. Workspace-claim show retains the old tool's conservative write effect.
No governed-operation row changes.

Unknown fields warn and audit at the generic tool entry, then handlers ignore
them. Pull still checks protocol fingerprint skew **before** input-shape
validation: `OrbitToolHost::prepare_operation_input` delegates to the drain's
exhaustive compatibility table before `parse_input`, and the drain handler
repeats this ordering for direct host calls. This preparation also preserves
`AdmissionRequest`'s historical omitted `caller_before_pr` → `false` default
without changing its advertised requiredness. Typed request decoding and replay
comparison remain in the owner application. Supplied structural claim values
are not redacted or rewritten.

### Phase 3a: task reads (Implemented)

`orbit.task.list`, `orbit.task.eligible`, `orbit.task.show` and the CLI-only
`orbit.task.lint` are declared in
[governance/task/operations.rs](../../../crates/orbit-common/src/governance/task/operations.rs)
and served by `OperationTool<TaskVerb>`. The handlers in
[app/task/operation.rs](../../../crates/orbit-core/src/app/task/operation.rs)
answer every surface, so the CLI and MCP read the same record: the full `show`
record (`task_show_json`) carries `next_step` for a run-blocked task and the
`final_recovery` decision (`run_id`, `decision`, `outcome`, `at`). The
dashboard task detail serves that record plus its own controls (pull-request
links, `status_transitions`, `job_run_navigable`, `readiness.preparing`). A
routed `orbit task show` prints the same `Next:` and `Final Recovery:` lines
as the local CLI when those keys are present. List rows do not carry either
field. The `lint` sweep and the blocked-task next step moved from the
CLI into `orbit-core` (`sweep_context_repairs`, `blocked_next_step`). The
help goldens under `crates/orbit-cli/tests/help_goldens/task/` were captured
before the migration and pass unchanged. The MCP snapshot moved only for
`orbit.task.list`, which now advertises the `external_ref` and `has_ref`
filters the CLI already had and describes `priority` as a filter in every view
rather than only the bounded one. The behaviour baseline's differences are
listed in
[Migrated CLI verbs execute through the tool path](./4_decisions.md#migrated-cli-verbs-execute-through-the-tool-path).

### Phase 3b: task writes (Implemented)

`orbit.task.add` and `orbit.task.update` are declared in
[write_operations.rs](../../../crates/orbit-common/src/governance/task/write_operations.rs)
and served by `OperationTool<TaskVerb>`. `orbit task add` and `orbit task
update` execute through `app::task::exec`, and the one handler in
[app/task/write/mod.rs](../../../crates/orbit-core/src/app/task/write/mod.rs)
assembles `TaskAddParams` and `TaskUpdateParams` for every surface. The help
goldens under `crates/orbit-cli/tests/help_goldens/task/` (`add.txt`,
`update.txt`) were captured before the migration and pass unchanged, and the
MCP snapshot, including the guarded-creation conditionals, is unchanged.

The operator command keeps options that MCP never had. The CLI `prepare`
table moves them into one `cli_options` object: `add`'s `--parent`,
`--plan`, `--ref`, `--status` and `--source-task`, and
`update`'s `--approve`, `--force`, `--discard-candidate` and `--artifact`. The
tool registry admits `cli_options` only from the task command itself, which
says so on its call. Every other caller that sends it (`orbit tool run`, an MCP
session, a run's broker, a plugin backend) gets `unknown field 'cli_options'`.
A request
carrying it is screened as the operator command was
(`TaskWriteScreen::from_process`, bound to a reservation owner
when there is one) and keeps the CLI's update semantics: `--approve` takes
the approval step, and other updates are lifecycle or forced writes without
the guarded start and approval transitions. A claimed worker's `add` refuses
`cli_options`.

What an update may do follows from who sent it, never from a field or from what
a call leaves out:

- Task writes, command rows and tool authorization resolve their caller through
  one function, `caller_envelope` in
  [base/policy.rs](../../../crates/orbit-runtime/src/base/policy.rs). A call the
  host runs for a plugin backend is the backend's, so the host's terminal and
  `ORBIT_OPERATOR` never decide it.
- A write is an operator's (`Base::is_operator_write`) when that caller holds
  operator capability, names no agent and is not confined. A brokered call and a
  plugin backend's call count as confined although the host that runs them is
  not. The dashboard passes its operator session instead, for an update, an
  approval, an archive and a comment alike. A comment keeps its author's label,
  which grants nothing.
- Any other surface caller is held to an agent's rules, whether or not it names
  one. The update itself refuses it a forced status, a discarded candidate, the
  light-delivery tags, `readiness-waived`, `no-pilot` on an assessed task, the
  removal of `security-state-review` and the close of a human crew's task. Its
  comments and criteria edits resolve no hold and record no post-deploy result,
  and its artifacts carry no operator stamp. Its comment is still stored, except
  on a task under an execution claim, which admits an operator's comment only
  ([distributed drain](../distributed-drain/2_design.md)).

`crates/orbit-core/tests/runtime/task_write_caller.rs` holds the table of
routes against these effects.

`--host` routing for `update` is unchanged: the preflight sends the derived
input to the owning host as `orbit.task.update`, refusing the flags with no
tool field, as before. For ordinary `orbit.task.add` calls over MCP and
`orbit tool run`, the registry admits declared retired fields so spec parsing
can return their replacement-specific refusal (§2.1, §4). Ordinary unknown
fields get the shared refusal (§4). Guarded creation preempts ordinary
parsing and keeps its separate field rules. The Step 0
baseline and its differences are in
[Migrated CLI verbs execute through the tool path](./4_decisions.md#migrated-cli-verbs-execute-through-the-tool-path).

### Phase 3c: task artifacts and locks (Implemented)

The artifact get/put and lock list/reserve/release specs live in
[nested_operations.rs](../../../crates/orbit-common/src/governance/task/nested_operations.rs).
Both intermediate commands and the five migrated verbs are registry-derived
and execute through `run_tool`. Contention has no tool in the baseline and
stays a hand-wired read-only diagnostic inside the spec-built locks group.
Adding a tool for it would expand the all-tools authorization golden, which
this slice must preserve. Its report, help and truncation remain unchanged.
The list tool retains
its shipped name `orbit.task.locks`, rather than introducing a `.list` rename.
There is no top-level `orbit locks` command: `command/locks.rs` was mounted
only under `task locks` in the migration's baseline.

Artifact tools remain MCP-scoped; lock tools remain inactive, and the governed
reserve/release rows are unchanged. Artifact put's authenticated preloaded
ssh-mcp/worker payload still preempts ordinary parsing. Source-file confinement,
bounded reads and review-report validation remain in its tool surface helper;
the core handler consumes the resulting path-free payload. Artifact get keeps
ID-global workspace routing and local binary export through `--out`.

The derived audit labels are unchanged: `artifact-put`, `artifact-get`,
`locks-list`, `locks-reserve`, `locks-release`. Contention retains its
hand-wired `locks-contention` label. The CLI surface table retains the old targets: artifacts name the task, list/contention/
reserve have no target, and release names its reservation. Lock listing keeps
write effect because it expires reservations and records expiry. The eight
group/leaf help goldens were captured before the migration.
MCP descriptions, parameters and placement and the authorization golden remain
unchanged. Nested public inputs refuse unknown fields in the spec;
authenticated private artifact payloads retain their strict allowlist.
Incomplete attachments retain source-file remedies and field suggestions.
The public task schemas still set `additionalProperties: false`.

Artifact put now follows the tool's workspace containment, byte limit and
attachment validation even from the local CLI, and its JSON write response
follows the migrated task-write renderer. Artifact get inherits the tool's
inline byte limit. These are tool-path behavior changes, with baseline and
candidate evidence attached to the task; help stability alone does not prove
behavior neutrality.

### Phase 3d: task review and lifecycle (Implemented)

`orbit.task.recover` action `reconcile_review`, `orbit.task.recover` action `review_reset`, `orbit.task.recover` action `requeue`
and `orbit.task.recover` action `retry_handoff`, the operator tools, and the inactive
`orbit.task.reject` and `orbit.task.delete` are declared in
[lifecycle_operations.rs](../../../crates/orbit-common/src/governance/task/lifecycle_operations.rs)
and served by `OperationTool<TaskVerb>`. The handler table in
[app/task/operation.rs](../../../crates/orbit-core/src/app/task/operation.rs)
calls the review application services, and the
[app/task/lifecycle.rs](../../../crates/orbit-core/src/app/task/lifecycle.rs)
module holds the reject and delete handlers. The CLI names stay hyphenated
(`review-reset`, `reconcile-review`) and the tool names underscored; reject
and delete have no CLI and no MCP placement.

`orbit task review-reset` and `orbit task reconcile-review` are
registry-derived and execute through `run_tool`, as they already did.
`reconcile-review`'s four action subcommands come from
`CliArgKind::Actions` (§2.2, §7). Their `prepare` arm drops `--host`, which
the host preflight already resolved, and binds the checkout's workspace; the
preflight delivers a routed call as the same tool with the same input. The six
help goldens were captured before the migration and pass unchanged; the MCP
snapshot and the authorization golden are unchanged, as are the governed rows.

The surface table in
[task/operation.rs](../../../crates/orbit-tools/src/builtin/orbit/task/operation.rs)
refuses a managed run before any field check with each review tool's shipped
refusal, and keeps delete's `"true"`/`"false"` string spelling of `force`. The
two review tools, reject and delete refuse unknown fields in the spec,
preserving their existing dispatch behavior. The behaviour baseline's two differences are in
[Migrated CLI verbs execute through the tool path](./4_decisions.md#migrated-cli-verbs-execute-through-the-tool-path).

The task subcommands with no tool were judged one by one. None migrates: each
has a single surface, so a spec would add a tool with nothing to share, and an
added tool would move the all-tools authorization golden.

| Subcommand | Verdict |
|---|---|
| `export` | Stays hand-wired. Writes a local archive file the operator names; a tool would hand a remote caller a path on this host. |
| `import` | Stays hand-wired. Reads a local archive and writes bundles under the operator's conflict policy; the same path concern as `export`. |
| `publication` | Stays hand-wired. Its own nested command (`publish`, `status`, `inspect`, `restore`) over the publication service, with `publish` governed on the CLI only; a tool would govern a second surface the baseline does not have. |
| `reindex` | Stays hand-wired. A local maintenance repair of the registry index. |
| `recheck-blocked` | Stays hand-wired. An operator sweep resolving provider launchers from this shell's `PATH` and `HOME`, which a tool caller does not share. |
| `archive` | Stays hand-wired. An operator lifecycle command with no MCP counterpart; giving it one is a placement decision, not a migration. |
| `settle-merged` | Stays hand-wired. Settles tasks to done whose delivery pull request was merged outside Orbit; an operator repair with no MCP counterpart, like `archive`. |
| `pilot-comment` | Not a subcommand. It is `show`'s rendering of task-pilot receipts, already on the migrated `show` path. |
| `blocked-next-step` | Not a subcommand. Phase 3a moved it into `orbit-core`, where it is part of `orbit.task.show`'s answer. |

### Phase 4: workflow run (Implemented)

The registry currently declares `orbit.workflow` actions `ship`, `auto`,
`land` and `refresh`, and `orbit.run` actions `show`, `list`, `resume` and
`observe` in
[governance/workflow.rs](../../../crates/orbit-common/src/governance/workflow.rs)
and served by `OperationTool<WorkflowVerb>`. The handler table in
[dispatch.rs](../../../crates/orbit-core/src/adapter/tool_host/dispatch.rs)
matches exhaustively on the verb; `auto` delegates to the drain control it
always reached. The noun is tool-only, like drain: every operation has an
empty `cli_path`, and no CLI or dashboard surface is derived from it. Run list
accepts `since` as an RFC 3339 instant, a naive UTC timestamp, or a relative
duration such as `24h` or `7d`; bounded view does not accept this filter.

The surface table in
[workflow.rs](../../../crates/orbit-tools/src/builtin/orbit/workflow.rs)
holds what the specs cannot:

- `preempt` refuses a managed run before any field check: ship and resume
  with the dispatch refusal, auto with the automation-control refusal.
- `guarded_mode` serves the bounded `view` of `run.show` and `run.list`
  as desktop projection reads. Only `orbit.run` action `list` accepts
  `include_catalog`, and only in bounded mode.
- `guarded_mode` also serves auto's `status` action as the drain readiness
  read, after its own settings check. `start`, `stop` and `resize` reach the
  verb's handler.

The workflow operations refuse unknown fields (§4). Auto's `agent` refusal
keeps its shipped wording as a verbatim retired field. The action shape this
tool sets for multiplexed tools is recorded in
[A multiplexed tool's action is an enum parameter; per-action rules are guarded modes](./4_decisions.md#a-multiplexed-tools-action-is-an-enum-parameter-per-action-rules-are-guarded-modes).

No `orbit run` or `orbit job` subcommand is registry-derived. Each overlapping
CLI subcommand is a wider operation than its tool: it is ungoverned on the
CLI, and it has inputs the tool refuses by contract (`run ship --complete`,
auto-selection with no task IDs). Executing any of them through `run_tool`
would either govern a CLI the baseline leaves open, or add a CLI-only tool
and move the authorization golden. Phase 3c kept contention hand-wired for
the same reason. The per-subcommand
inventory and the Step 0 differences are in
[Migrated CLI verbs execute through the tool path](./4_decisions.md#migrated-cli-verbs-execute-through-the-tool-path).
The MCP snapshot, the tool-list goldens and the authorization matrix golden are
unchanged.

### Phase 5: search and remaining-tool verdicts (Implemented)

`orbit.search` is declared in
[governance/search.rs](../../../crates/orbit-common/src/governance/search.rs)
and served by `OperationTool<SearchVerb>`. `orbit search <query>` derives its
arguments from that spec and executes through `run_tool`; the generic CLI
adapter can bind an operation at a command root without inventing a `query`
subcommand. The CLI surface retains its required query, rendering, inherited
reindex flags and `query:<kind>` audit label. Query effect remains read-only.
`search reindex` stays local maintenance: it has no tool counterpart, requires
the full runtime and keeps `reindex:<kind>` audit metadata.

Step 0 captured search and reindex help before editing, plus JSON/plain output,
capability outcomes and CLI audit rows on isolated fixtures. The existing
`search.txt` and the captured `search-reindex.txt` pass unchanged. MCP parameter
order, descriptions and scope, and the authorization matrix remain unchanged.
Accepted aliases and retired lexical-only fields live in the spec. Unknown
fields are refused at the generic entry (§4). The behaviour
comparison is recorded in [4_decisions.md](./4_decisions.md#migrated-cli-verbs-execute-through-the-tool-path).

After phase 5, the read-only `codebase` and agent scorecard nouns also adopted
the registry pattern ([ORB-16787], [ORB-16957]). The `codebase` operations `analytics`, `show`, and
`related` are declared by `CodebaseVerb` in
[governance/codebase.rs](../../../crates/orbit-common/src/governance/codebase.rs),
rendered by the CLI adapter in
[command/codebase.rs](../../../crates/orbit-cli/src/command/codebase.rs), and
dispatched by Orbit Core in
[dispatch.rs](../../../crates/orbit-core/src/adapter/tool_host/dispatch.rs).
Each operation has `Effect::Read` and a workspace-required MCP scope. The
`agents` operations `scorecard`, `show` and `ci_failures` use `AgentsVerb` in
[governance/agents.rs](../../../crates/orbit-common/src/governance/agents.rs),
the CLI renderer in [command/agents/](../../../crates/orbit-cli/src/command/agents/),
and the handler table in
[dispatch.rs](../../../crates/orbit-core/src/adapter/tool_host/dispatch.rs).
They are read-only and workspace-scoped over MCP. The deprecated
`orchestrator` `scorecard` and `show` aliases that once shared this registry
were removed with the orchestrators role ([ORB-23582]). The resident
checkpoint write also uses the shared registry ([ORB-21243]). These
later additions do not reopen the
original phase 0–5 migration plan or change the hand-wired tool verdicts below.

Every remaining hand-wired builtin was inspected rather than inferred from its
name. Similar CLI names do not establish equivalent operations:

| Tool | Verdict |
|---|---|
| `orbit.routine.control` | Keep hand-wired. Its operator-only `list` is a bounded workspace projection; `toggle` compare-and-sets a definition's enabled state and observed target. `routine pause/resume` instead changes host-local pause state, and `list/show` report host-wide catalog/definition/fire details. None shares its contract. The phase 4 enum-selector and guarded-mode shape applies if an equivalent second surface is added. |
| `orbit.command.exec` | Keep hand-wired. No equivalent CLI; `orbit tool run` is the generic tool transport, not an independent operation surface. The tool requires explicit argv, confined working directory, operator capability and a workspace claim. |
| `orbit.pipeline.invoke` | Keep hand-wired. `run job` is a wider catalog-or-local-YAML command with key=value inputs, optional waiting and failure exit behavior. The tool takes a registered job name and JSON input, with a distinct default-input guarded mode and managed-child admission. There is no equivalent standalone CLI operation. |
| `orbit.pipeline.wait` | Keep hand-wired. No independent wait CLI; the single-run `--wait` renderer in `run job` is not the multi-run tool's bounded polling operation. The tool remains off MCP. |
| `orbit.pipeline.cancel` | Keep hand-wired; it cancels a pipeline run. |
| `orbit.config.set` | Keep hand-wired; the resident reaches this configuration write through the cycle broker. |

All folder documents were already `Accepted`, reflecting the operator's accepted
kernel and migration decisions; that status is preserved. The scoped migration
is complete. The six hand-written builtins retain their current contracts, not an open
migration phase.

## 10. Concerns & Honest Limitations

- **The registry is a wall of contract strings.** Centralizing tool names,
  parameter names, flag spellings and help text makes one file a
  high-blast-radius edit. That is the intended trade, since the strings were
  always contract and only scattered, but a careless edit now fails differently.
- **The kernel grows with each noun.** Every new `ParamType` or `CliArgKind`
  variant has to be handled in the MCP adapter, the CLI adapter and
  `parse_input`. Kernel v2 started with auto-task and task and now also serves
  the codebase and agent scorecard registries. Add another variant only when
  the noun in hand needs it.
- **Surface tables spread a noun across files.** Under §1, one noun's behaviour
  lives in the spec plus one exhaustive match per surface that needs one. Every
  table is compiler-checked, but a reader still opens several files.
- **Refusing unknown fields is a wire change** (§4). The warn-then-refuse rollout
  costs a 30-day window per noun, during which a mistyped field is logged but
  still ignored.
- **The tool-path rule changes behaviour for task and auto-task** (§7). A
  migration PR for those nouns is not wire-neutral even when its help goldens and
  MCP snapshot are, and needs a behaviour baseline beyond the goldens.
- **Effect is two-valued.** It derives the cases that depend only on the verb.
  Guards that depend on input (friction `update` moving a record) stay in
  handlers and are visible to no surface.
- **Help stability is a convention, not a type.** The adapter matches
  `#[derive(Args)]`'s conventions because it was written to. The frozen
  `help_goldens/<noun>/*.txt` fixtures are the guard, and every noun migration
  captures its own before starting.
- **Dashboard routes are not derived** (§8). Adding a verb that should be
  reachable over HTTP still needs a route, and nothing catches a forgotten one.
- **The remaining hand-wired exceptions retain distinct contracts.** The scoped
  migration is complete, but six hand-written builtins remain outside the operation registry for the
  reasons recorded in phase 5. Future equivalent surfaces should revisit them.
- **There are no per-verb Rust request or response structs.** `serde_json::Value`
  stays on the wire, wrapped by `OperationInput` after validation. Declared
  aliases remove the main reason given for not deriving typed requests; whether
  to do so is [3_vision.md](./3_vision.md) question 2.

## Task References

- [ORB-10358] — built the friction kernel, registry and derived adapters
  described as Implemented above.
- [ORB-15932] — phase 0a: built kernel v2's structure and ported friction onto
  it.
- [ORB-15933] — phase 0b: built input validation at the tool entry in warn
  mode, with aliases, retired fields and `at_least_one_of`.
- [ORB-15934] — phase 0c: assigned the unknown-field refusal after the
  compatibility window; archived without implementing it.
- [ORB-31428] — phase 0c: audited the friction unknown-field warning history
  and switched friction to refusal.
- [ORB-15935] — phase 1: migrated auto-task and built the switch, enum, object
  and CLI-only parameter kinds.
- [ORB-15936] — phase 2, drain and workspace claim.
- [ORB-15937] — phase 3a: migrated the task read verbs and settled ID routing.
- [ORB-15938] — phase 3b: migrated task `add` and `update` with the guarded
  schema extension.
- [ORB-15939] — phase 3c, task artifacts and locks.
- [ORB-15940] — phase 3d: migrated the task review and lifecycle tools, built
  CLI action subcommands, and judged the tool-less task subcommands.
- [ORB-15941] — phase 4: migrated the workflow-run tools and settled the
  multiplexed-action shape.
- [ORB-15942] — phase 5, routine control and search.
- [ORB-15943] — verifies the authorization golden still catches placement and
  permission drift.
- [ORB-24753] — fixed claimed-worker artifact-put routing after strict
  operation parsing rejected the family-only action field.
- [ORB-28222] — derived MCP enum values from operation declarations rather
  than a separate per-tool table.
- [ORB-28277] — corrected the migration cookbook's generated enum guidance.
- [ORB-29169] — added declared schema fields to unknown-field refusals when no close match exists.
- [ORB-16787] — declared the read-only codebase noun in the registry after
  phase 5, with its CLI and MCP surfaces derived from it.
- [ORB-16957] — declared the agent scorecard registry behind the
  `orbit agent` CLI and MCP tools, with deprecated orchestrator aliases.
- [ORB-23582] — removed the orchestrator aliases and the orchestrators role.
- [ORB-21243] — added the governed resident checkpoint write through the
  shared operation registry.
- [ORB-21248] — added evolution ledger operations through the shared registry; removed in [ORB-33314].

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

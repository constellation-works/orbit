---
type: context
summary: "Full text of the AGENTS.md code rules that need more than one line."
created_date: 2026-11-22
---

# Code rules

The full text behind the `## Code` bullets of the root [`AGENTS.md`](../../AGENTS.md) that need more than a line.

- Names must be greppable. A `pub`/`pub(crate)` item used outside its module gets a name that says what it does and is near-unique in the repo (`role_styled_text`, not `text`; avoid bare `run`, `handle`, `process`, `new_state`). Never encode the file path in a name (`text_oc`); it lies after a move.
- Call such functions through their module (`use crate::output::common::color;` then `color::text(…)`), not `use …::{text}`, so `grep 'color::text('` finds every call site. Rename generic names when you touch them, not in bulk.
- User-facing CLI help and errors, MCP descriptions and UI text must stand alone: no Orbit source-tree paths or repo docs, only verified published docs or installed resources. Contributor docs may cite source paths; user-workspace paths like `.orbit/tmp/` are fine.
- A CLI option and its text share one help line of at most 100 columns: what it does, its values and its default, each once. A value list that does not fit moves under its own `--flag values:` heading automatically. Put longer explanation in the orbit skill's `references/cli-options-*.md`.
- Skill docs are canonical under `crates/orbit-core/assets/skills/`; after editing, run `scripts/plugins/sync-plugin-skills.sh` to regenerate `plugin/skills/`.
- A new POST or PATCH route in `crates/orbit-web` whose body denies unknown fields needs a probe body in `crates/orbit-web/tests/http_api/guards.rs`. Without it the guard test gets 422 before it reaches the 403 it checks (ORB-44474; the route itself lands with pull request 17259).

## Builtin MCP tool companions

When a plan adds, removes or renames a builtin MCP tool, or changes its
advertised placement, id route, description or input schema, inspect the
applicable companions at the revision being scoped (`rg -l` for the named test
or table and `rg --files` for a named golden). Declare an exact companion as a
`file:` selector only when its trigger below applies:

- The handwritten exact advertised-name list, asserted by
  `canonical_builtin_definitions_preserve_the_exact_workspace_surface`, changes
  with an advertised add, remove, rename or placement change. Its id-route
  tables, asserted by
  `every_builtin_id_route_is_declared_and_preserves_the_former_tables`, change
  with an id-route change. Declare the fixture for either change.
- The derived `authorization_matrix.json` golden, asserted by
  `authorization_matrix_matches_live_registry`, has one row per registered
  builtin, advertised or not, and governed operation. Declare it when a
  builtin tool is added, removed or renamed; placement and id-route changes alone do not change it.
  Regenerate it with the documented golden command and review the diff; never
  hand-edit it.
- Inspect the handwritten `GOVERNED_TOOL_PLACEMENT` table, asserted against the
  live registry in the same test module, for each such plan. Declare its file
  only when the table must change: a placement change, or a governed tool
  operation added, removed or renamed.
- The claimed-worker routing match is in
  `crates/orbit-core/src/adapter/tool_host/worker_tools.rs`, routed by the
  exhaustive `worker_route` match. The file header notes a new tool family or
  verb must be placed there before the crate compiles. Declare this file when a
  plan adds, removes or renames a builtin `orbit.*` tool or verb. A placement or
  id-route change alone does not change it.

A body-only tool edit that keeps the name, verbs, placement and id route
declares none of those four companions.

The handwritten per-role MCP surface budget is `mcp_role_budgets.json` in the
`orbit-mcp` crate's `tests/boundary/` directory; `role_surface_budget` in
`role_surface.rs` reads it. Locate it at the revision being scoped with
`rg --files -g 'mcp_role_budgets.json'`, verify the matching include in
`role_surface.rs`, and declare its exact workspace-relative path as a `file:`
selector when the trigger below applies.

Its ceilings bound each role's tool count and approximate tokens (serialized
name, description and input-schema byte count divided by four). Declare this
fixture when a plan adds, removes or renames a builtin MCP tool, or changes its
advertised description or input schema. A placement-only change, id-route-only
change, or implementation-only edit that leaves the advertised name,
description and input schema unchanged does not trigger it. Keep the measured
surface within the recorded ceilings. `make goldens` runs this check as
`role_surface_budget` through its golden script, so an overrun fails before
handoff. The golden script also runs the help row and MCP description length
bounds (`help_row::every_short_help_row_fits_one_short_line`,
`help_row::every_option_shares_one_line_with_its_text`,
`property_description::advertised_property_descriptions_stay_within_length_bound`
and `mcp_roundtrip::role_tools_list_descriptions_and_byte_budgets`), which have
no regeneration mode and run as checks even under `UPDATE=1`. If a change requires more surface, raise only the affected ceiling in
this file as a reviewed decision and explain in the PR why the role needs the
extra surface, as the file comment requires.

Each advertised builtin tool description is also bounded at 300 characters
(`chars().count()`). Move detailed policy or rules into the installed Orbit
skill references rather than lengthening a description, as the bound test
message directs. When a change edits a builtin tool's advertised description or
input schema, run these focused pre-handoff commands and record each outcome:

- `cargo test -p orbit-cli -p orbit-tools --test tools public_tool_surface::every_builtin_registry_description_is_within_length_bound`
  (`crates/orbit-tools/tests/tools/public_tool_surface.rs`)
- `cargo test -p orbit-cli --test tool tool_list::tool_list_json_bounds_builtin_description_length`
  (`crates/orbit-cli/tests/tool/tool_list.rs`)
- `cargo test -p orbit-cli -p orbit-mcp --test boundary role_surface`
  (the role budget check in `crates/orbit-mcp/tests/boundary/role_surface.rs`)

These five companions imply no other golden, snapshot, tool-list or routing
file; any further companion needs its own source evidence. Separate rules below
apply when their own triggers are met.

Resident tool rights, control actions and descriptions are defined in
`crates/orbit-common/src/governance/resident.rs`; include that source when a
change modifies a resident right, a control action or a `tool_description`. Any
MCP-visible change also affects the derived tool-list goldens in
`crates/orbit-cli/tests/output_goldens/tool_list.json` and
`crates/orbit-cli/tests/output_goldens/tool_list.plain.txt`. Include both and
regenerate them with `make goldens UPDATE=1`, never by hand.

## Removed-code guard companions

When a plan deletes a Rust `const`, `static`, `fn`, `struct`, `enum`, `trait` or
`type`, a crate-public `pub use`, or a CSS class that a live document still
names, declare each such document with `file:`. Live documents are `docs/`
(decision records under `docs/design/*/4_decisions.md`, RCAs under
`docs/agents/records/rca/` and `docs/standards/` excepted), `website/src/content`,
the shipped skills under `crates/orbit-core/assets/skills/` and their mirror
`plugin/skills/`, `ARCHITECTURE.md`, and each crate's `AGENTS.md` and `CLAUDE.md`.
Find candidate mentions by searching for the identifier text itself, without
requiring it to be the whole code span. Review each result against the live-
document set above. Use `rg -n -F '<name>' docs website/src/content ARCHITECTURE.md
crates/orbit-core/assets/skills plugin/skills` and `rg -n -F '<name>'
crates/*/AGENTS.md crates/*/CLAUDE.md`.

Declare `scripts/docs/removed-code-identifiers-allowlist.json` with `file:` when a
mention will stay as a legitimate keep. Also declare it when the plan renames or
moves a document it keys on. Find such entries with
`rg -n -F '<doc path>' scripts/docs/removed-code-identifiers-allowlist.json`. Declare
it as well when a diff removes a guarded identifier and removes its last matching
mention from a document keyed for that identifier, even if the document stays at
the same path; remove the now-stale allowlist entry. An unrelated existing entry
may remain and does not need cleanup. Add no companion without one of these
results.
`scripts/docs/check-removed-code-identifiers.py` fails an unrecorded stale name and
accepts only an `(identifier, doc)` entry with a reason.

Declaring the allowlist does not authorize weakening, bypassing or pre-filling
the guard: add an entry only for a stale name the guard reports in this diff, with
its reason, and never edit `scripts/docs/check-removed-code-identifiers.py` or its
fixtures to get past it. Its fixtures run with
`python3 scripts/ci/test-ci-fast-guards.py RemovedCodeIdentifierTests`.

This rule stays out of the shipped skill reference: its guard and allowlist exist
only in this checkout, so a consumer workspace has neither file.

## orbit-core module facades

`crates/orbit-core/AGENTS.md` makes each `app/<subject>/` and `unit/<name>/`
directory reach its callers only through its `mod.rs` facade. When a plan
does either of these, declare that `mod.rs` with `file:` and cite its
`path:line` evidence in `assessment_rationale`:

- adds a child module declaration (`mod x;`, any visibility), with or without
  a new file; or
- adds, changes or removes a `pub`, `pub(crate)` or `pub use` re-export in
  that file, including a `#[cfg(feature = "test-support")]` hook.

No declaration comes from these alone:

- body-only edits to a child module that leave the `mod` declarations and
  re-exports in `mod.rs` unchanged;
- a private item or private `use` in a child module or in `mod.rs`, since
  nothing outside the directory can name it through the facade;
- a caller that only uses an export the facade already has.

A plan that edits a facade without declaring it widens onto the `mod.rs`
mid-run, as `app/resident/mod.rs` has repeatedly. Declare it up front.

## Shipped skill reference companions

When a plan adds, removes, renames or splits a file under
`crates/orbit-core/assets/skills/<skill>/references/`, or moves content into
a new reference file there, declare these three `file:` selectors:

- `file:crates/orbit-core/assets/skills/<skill>/SKILL.md` (the canonical skill router)
- `file:plugin/skills/<skill>/SKILL.md` (the generated plugin mirror)
- `file:crates/orbit-core/src/app/skill/catalog.rs` (the embedded skill file catalog)

Also declare the same three selectors when a plan adds text to a shipped skill
Markdown file whose blob at the pinned source revision is over 15,000 bytes.
Read the byte size with `git cat-file -s <pinned-revision>:<path>`; count bytes,
not characters.

An edit that keeps the set of skill files unchanged and touches no shipped skill
Markdown file over 15,000 bytes at the pinned source revision declares none of
these companions from this rule. Never predict a new reference filename.

## RuntimeHost capability triples

When a plan adds a required method to, or changes a required method signature on, a `RuntimeHost` capability trait, declare three `file:` selectors with the same `<trait>` name (`dispatch`, `environment`, `lifecycle`, `recovery`, `review`):

- `crates/orbit-engine/src/context/hosts/runtime_host/<trait>.rs` (trait definition, e.g. `Dispatch`)
- `crates/orbit-core/src/adapter/engine_host/runtime_host/host/<trait>.rs` (`impl <Trait> for EngineHost`)
- `crates/orbit-engine/src/test_support/host/<trait>.rs` (`__orbit_test_host_<trait>` defaults via `test_support::impl_test_host!`)

The environment triple covers `HostEnvironment` and its `RuntimeHostRunSettings` supertrait. `HostEnvironment` is defined in `crates/orbit-engine/src/context/hosts/runtime_host/environment.rs`, but `RuntimeHostRunSettings` is defined in the facade `crates/orbit-engine/src/context/hosts/runtime_host/mod.rs`: a plan that changes its required method declares `crates/orbit-engine/src/context/hosts/runtime_host/mod.rs` as the definition file, plus the `EngineHost` impl and the `__orbit_test_host_run_settings` default in the two environment files (`crates/orbit-core/src/adapter/engine_host/runtime_host/host/environment.rs` and `crates/orbit-engine/src/test_support/host/environment.rs`).

No companion comes from these alone:

- a trait method with a default body;
- a body-only adapter edit that keeps the trait surface unchanged.

A plan that changes the trait surface without declaring all three widens mid-run, as recent `Dispatch` additions (`run_script_line`, `load_script_act`/`record_script_act`, `record_resident_conversation_ref`) have repeatedly. Declare them up front.

## Store migration companions

When a plan adds a host-store schema migration (a new entry in `MIGRATIONS`, a
feature-table change included), declare these four `file:` selectors:

- `crates/orbit-store/src/driver/sqlite/host/schema/mod.rs` (the registry entry)
- `crates/orbit-store/src/driver/sqlite/host/ledger/status.rs`
  (`SUPPORTED_SCHEMA_VERSION`)
- `crates/orbit-store/src/driver/sqlite/host/schema/tests/store_schema.golden`
  (regenerate with `make goldens UPDATE=1`, never by hand)
- `crates/orbit-store/tests/store/migration_freeze/ledger.rs` (the adoption
  ledger in `legacy_db_adopts_versioned_ledger`)

A body-only change to a shipped migration's code that adds no registry entry
declares none of these from this rule. This does not permit changing a shipped
shape, which needs a new entry. The ledger list stays handwritten: never derive
it from the registry. The migration and testing rules are owned by
[`crates/orbit-store/AGENTS.md`](../../crates/orbit-store/AGENTS.md).

## Config key companions

When a plan adds, removes or renames a config key (registered under
`crates/orbit-config/src/registry/settings/table/`), or changes its tier or
whether it has a built-in default, declare
`crates/orbit-cli/tests/output_goldens/config_show_effective.json` as a `file:`
selector. `config_show_effective_provenance_matches_golden` writes an entry with
tier and state for every registered key. Regenerate the golden with
`make goldens UPDATE=1` and never edit it by hand.

A change to a built-in default value alone, or to resolution code that leaves
the key set, tiers and states unchanged, does not trigger this declaration.

## OrbitError variant companions

`OrbitError` is `#[non_exhaustive]` in `crates/orbit-common/src/error/orbit_error/definition.rs`, which relaxes only matches in downstream crates. Inside `orbit-common`, three matches cover every variant with no wildcard arm, so a variant change fails to compile until each one is updated.

When a plan adds, removes or renames an `OrbitError` variant in `crates/orbit-common/src/error/orbit_error/definition.rs`, declare these four `file:` selectors:

- `crates/orbit-common/src/error/orbit_error/definition.rs` (the enum)
- `crates/orbit-common/src/error/orbit_error/method.rs` (`with_message_suffix`)
- `crates/orbit-common/src/error/classification.rs` (`wire_code`)
- `crates/orbit-common/src/security/redaction/error.rs` (`redact_error_with`, under the `security/**` path class)

When a plan changes only the payload fields of an existing variant:

- declare `definition.rs` and `security/redaction/error.rs`;
- declare `orbit_error/method.rs` when its `with_message_suffix` arm
  destructures the changed field, or when a newly added field belongs to a
  variant that arm names field by field without `..`: the pattern then fails
  to compile (E0027, the pattern does not mention the new field), and the
  reconstruction from it fails too (E0063, the initializer omits it), even
  though the arm does not yet destructure the new field;
- declare `classification.rs` when `wire_code`, `wire_details` or another
  classifier in it changes, or when it constructs or destructures the changed
  variant's fields: its constructors (e.g. `host_registry`, `not_found`,
  `host_configuration`) build struct variants field by field, so a newly added
  field breaks them (E0063) even when no classifier changes, and a destructure
  that names every field without `..` (e.g. `host_configuration_details` for
  `HostConfiguration`) breaks likewise (E0027).

Body-only edits to error helpers, `Display` text or `From` conversions that leave variant names and payloads unchanged declare none of these companions from this rule.

## CodeQL helper selection

Before prescribing helper filenames, check them against exclusions in
`.github/codeql/codeql-config.yml`; production helpers must remain in CodeQL's
source selection.

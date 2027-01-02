# Auto-tasks: adopting a current bundled body

## Contents

- [Adopting a current bundled body from a stale fork](#adopting-a-current-bundled-body-from-a-stale-fork)

## Adopting a current bundled body from a stale fork

A genuine custom body is preserved even if it names a retired tool: sync
recognizes historical shipped bodies only by exact body digest. Do not weaken
that matcher, delete/recreate the definition, or `restore` over a fork.

`run-failure-patterns` (a demoted default a workspace may keep locally) is
reconciled against its bundled reference body. If its body omits the bundled
host-aware deduplication rule (machine id, leaf run id and task id), `orbit
auto-task show` and `list` report a stale contract, `orbit doctor` flags it, and
minting is held.

`orbit auto-task update run-failure-patterns --adopt-bundled-contract` appends
only that paragraph and acceptance criterion, keeps every other field, cannot be
combined with another edit, and writes nothing if the rule is present. Other
stale forks use the procedure below.

Use the owning checkout and its registered workspace explicitly. This is an
operator change after review, separate from preparing or testing a repair:

1. Snapshot with `orbit auto-task show <name> --workspace <owner> --json`.
   Agents can read one effective definition via the granted `orbit.auto_task`
   action `list` tool with `name` (`list` without `name` returns compact rows);
   CLI `show` adds layering and source diagnostics. Confirm `definition_source` is the intended checkout.

   Save the complete response, including `layering.forked_fields`, not just the
   YAML or `layering.settings`: settings can live in the fork. Record enabled,
   the complete schedule, dedupe, crew, priority, complexity, all tags and other
   effective fields.
2. Take proposed fields from the **matching installed release's** bundle:
   initialize a fresh disposable workspace with that executable and the
   target's base branch, and run `auto-task show <name> --json` there. For
   candidate validation, use the candidate's bundle. Take
   `template.description`, not the top-level description; parse YAML if using
   bundled source.

   Render workspace branch placeholders for the target. Diff the effective
   template against the bundle and review every custom procedural difference.
   Decide explicitly what to replace and retain (title, criteria, context
   files, required tools, comments). Keep the before snapshot, proposed patch,
   readable diff and decision record together as review artifacts.
3. Replace only the approved fields with a field-scoped update. For a
   description-only adoption:

   ```bash
   # bundled-body.txt contains the parsed template.description, reviewed above.
   orbit auto-task update <name> --workspace <owner> --body "$(cat bundled-body.txt)"
   # Or write a JSON file and use the registered tool:
   orbit tool run orbit.auto_task --input-file reviewed-body-patch.json
   ```

   The JSON shape is
   `{"action":"update","name":"<name>","workspace":"<owner>","template_patch":{"description":"<reviewed bundled body>"}}`.
   Add another body field (e.g. `acceptance_criteria`) to `template_patch` only
   if separately reviewed. Omit operational fields. Never send a whole
   `template` through MCP (omitted fields get defaults), nor tags to add one tag
   (the field replaces the list).

Re-read immediately before applying; if the snapshot changed, review again.
   The update has no compare-and-swap, so coordinate with other editors and
   avoid concurrent edits.
4. Read back with `show --json` and compare every saved field: only approved
   body fields and edit stamps may differ. Stop on a settings mismatch; never
   replay an old full definition over a newer edit. Run `orbit workspace sync
   --workspace <owner> --check --json`, review the **whole** report (sync
   touches other managed assets), then apply `orbit workspace sync --workspace
   <owner> --json` once agreed.

   Inspect the named auto-task's action and read back again. A settings-only
   fork migrates to `layering.body: managed`; enabled, schedule, dedupe and
   template settings must equal the snapshot. Migration restores bundled
   creation metadata; keep the original stamps in the review record, not as
   settings. Retained custom body fields leave it `forked`: name them rather
   than claiming upstream refresh resumed.

   User-authored definitions stay user-authored; this does not give them
   bundled management.
5. Prove the patch first in a disposable workspace, in an isolated child
   process with inherited Orbit/Git authority cleared (see the repository
   development guide's safe mutable CLI fixtures). Seed the observed fork and
   full settings, apply the exact payload, sync, compare before/after, mint
   with `orbit auto-task mint <name>`, and verify the minted task's
   instructions and settings. Keep payload, snapshots, sync actions and mint
   evidence.

   Never mint on the live workspace to verify adoption: `mint` creates real
   work even when disabled. Existing minted tasks keep their old instructions
   and need a separate reviewed action if still active.

For a stale `friction-curation` fork, listing and group queries must use
`orbit.search` (`kind: friction`, `status: friction:open`, `scope: workspace`
for the open set). Start at `limit: 1000` and `offset: 0` with no `tag` filter
so untagged records are included, and advance `offset` by `limit` while `notes`
reports truncation; never narrow by tag.

Finish every page before any status change, deduplicate by `canonical_id` (else
`id`), and record incomplete coverage if a page fails, stops early, or `notes`
reports `incomplete friction coverage`. Review local resolution wording and
criteria too; replacing only the description may leave older criteria forked.
`orbit.friction.list` stays inactive; its refusal points to search.

After delivery the operator still approves the recorded custom-body decisions,
applies the reviewed patch on the owner, and verifies settings and sync. A
disposable proof is not evidence of live adoption.

`mint` ignores the schedule, the dedupe policy and `enabled`, and leaves the
scheduler's cursor untouched. `show` first; mint only when that task is wanted.

`list` and the dashboard read one state per definition. `skipped` is an enabled
delivery definition another machine owns, so this host never admits its work;
the reason goes to stderr and to `skipped_reason` in the MCP listing and
dashboard API, where its next evaluation reads `unavailable`. `enabled` and
`disabled` follow the definition's `enabled` flag.

Over MCP (opt-in in the operator profile via `--toolset automation` or
`machine.mcp.toolsets`; otherwise `orbit auto-task` or `orbit tool run
orbit.auto_task`): `orbit_auto_task` actions `add`, `list`, `update` and `mint`;
action `update` with `enabled` is the kill-switch.

Adding `expected_enabled` (the observed state) makes it a checked, atomic
toggle, refused if the definition no longer matches; it needs operator authority
and an explicit `workspace`, and accepts no other edits. `enable`, `disable`, `remove`,
`show`, `restore`, `recover` and `reset` are CLI-only (`orbit auto-task`).

`remove` and `reset` need operator authority on every surface; a non-interactive
caller sets `ORBIT_OPERATOR=1`, which is audited.

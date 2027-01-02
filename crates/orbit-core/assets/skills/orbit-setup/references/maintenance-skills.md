# Maintenance: skill management

## Skill management

Core skill management is split across three surfaces:

- **The catalog**: each shipped skill's files under the global Orbit root, by
  default `~/.orbit/skills/` (`orbit`, `orbit-orchestrate` and `orbit-setup`).
  `orbit workspace sync` reconciles them and preserves local edits. A missing
  catalog entry is a sync question, not a `link` one.
- **Health**: `orbit doctor` reports `artifacts-skills` catalog health and
  dangling symlinks in existing client link directories; it never reports an
  absent expected link, so a healthy result does not prove every expected link
  exists.
- **The client links**: a symlink per shipped skill in `~/.agents/skills/` and
  `~/.claude/skills/`, pointing at its catalog entry. Client CLIs discover
  skills through these. `orbit skill link` and `orbit skill unlink` remain
  available because neither `orbit workspace sync` nor `orbit plugin sync`
  links or unlinks core shipped skills.

The plugin skill bundle is a separate path these commands do not touch; see
[Managed resources and upgrades](maintenance-upgrades.md#managed-resources-and-upgrades).

| Command | What it does | When to run it | How to verify |
|---|---|---|---|
| `orbit doctor --check artifacts-skills` | Checks the skill catalog and diagnoses dangling symlinks in existing client link directories; a dangling symlink in `~/.agents/skills/` or `~/.claude/skills/` is a `warning` naming its path. | After an upgrade or interrupted run, or for catalog problems and dangling links. | The row reports `ok`. |
| `orbit skill link` | Creates the client links for each shipped skill in `~/.agents/skills/` and `~/.claude/skills/`, replacing a link that points elsewhere or dangles; no-op when current. Fails if a shipped skill's catalog entry is missing; never creates catalog entries. | When an expected link is absent, a client stops listing Orbit skills, or `doctor` reports a dangling link. | Prints `Linked N skill(s) in:` with both directories, or `Skill symlinks are already up to date.` Then `ls -l ~/.agents/skills ~/.claude/skills` shows each shipped skill linked to `~/.orbit/skills/<name>`. |
| `orbit skill unlink` | Removes only links `link` creates: entries named after a shipped skill pointing at its catalog entry. Plugin links, custom links, regular files and other symlinks stay; a discovery `skills` directory left empty is removed. The catalog under `~/.orbit/skills/` is unchanged. | When Orbit should stop offering shipped skills to clients on this host, e.g. before moving to the plugin distribution or retiring the host; clients stop finding them until `orbit skill link` runs again. Confirm with the operator first: it changes what clients load. | Prints `Removed N skill symlink(s).` or `No skill symlinks found to remove.` Then `ls -l ~/.agents/skills ~/.claude/skills` shows no `orbit`-named links, and `~/.orbit/skills/` still holds the catalog. |

### Repair a missing or broken client link

1. Run `orbit doctor --check artifacts-skills` for catalog problems and dangling links.
2. If a client cannot find a skill, inspect the expected links under
   `~/.agents/skills/` and `~/.claude/skills/`, and run `orbit skill link` to
   create absent links or repair ones that point elsewhere or dangle.
3. If a shipped skill's catalog entry is missing, `link` fails: restore the
   catalog with `orbit workspace sync` (see
   [Managed resources and upgrades](maintenance-upgrades.md#managed-resources-and-upgrades)),
   then rerun `orbit skill link`.
4. A dangling link not named after a shipped skill is not Orbit's to remove;
   delete it by hand, as the `doctor` message says.
5. Verify with `ls -l ~/.agents/skills ~/.claude/skills`, then `orbit doctor --check artifacts-skills`.

Do not use `unlink` as a repair: it removes the links clients use.

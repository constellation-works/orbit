# Maintenance: skill management

## Skill management

`orbit skill` handles two separate things on a host:

- **The catalog**: each shipped skill's files under the global Orbit root, by
  default `~/.orbit/skills/` (`orbit`, `orbit-orchestrate` and `orbit-setup`).
  `orbit workspace sync` reconciles them and preserves local edits. A missing
  catalog entry is a sync question, not a `link` one.
- **The client links**: a symlink per shipped skill in `~/.agents/skills/` and
  `~/.claude/skills/`, pointing at its catalog entry. Client CLIs discover
  skills through these.

The plugin skill bundle is a third path these commands do not touch; see
[Managed resources and upgrades](maintenance-upgrades.md#managed-resources-and-upgrades).

`orbit skill doctor` checks the catalog and dangling links but never reports an
absent expected link, so a healthy result does not prove every expected link
exists.

| Subcommand | What it does | When to run it | How to verify |
|---|---|---|---|
| `orbit skill list` | Lists each installed skill's ID, first ten characters of its content hash, tag count and summary. | After an upgrade or sync, to confirm every shipped skill is installed. | The three shipped IDs appear, each with a hash. A hash differing from the same skill on another host means different content. |
| `orbit skill show <name>` | Prints one skill's `Path`, full `Content hash`, SKILL.md behavioral contract and `meta.json` (or `(none)`). | To read what a skill tells agents, or which file a catalog entry resolves to. | Output starts with `Skill: <name>`; `Content hash` begins with the HASH `list` shows. An unknown name fails with `skill not found`, exit 1. |
| `orbit skill doctor [<name>]` | Without a name, checks each catalog skill and diagnoses dangling symlinks in existing client link directories; a dangling symlink in `~/.agents/skills/` or `~/.claude/skills/` is a `warning` naming its path. With a name, prints only that skill's findings. | After an upgrade or interrupted run, or for catalog problems and dangling links. If a client cannot find a skill, also inspect the expected links or run `orbit skill link`. | Healthy ends with `All skills healthy.` With findings, the table lists them and `N issue(s) found.` goes to stderr; exit stays 0, so read the STATUS column. An unknown name fails with `no skill diagnostic named '<name>'`, exit 1. |
| `orbit skill link` | Creates the client links for each shipped skill in `~/.agents/skills/` and `~/.claude/skills/`, replacing a link that points elsewhere or dangles; no-op when current. Fails if a shipped skill's catalog entry is missing; never creates catalog entries. | When an expected link is absent, a client stops listing Orbit skills, or `doctor` reports a dangling link. | Prints `Linked N skill(s) in:` with both directories, or `Skill symlinks are already up to date.` Then `ls -l ~/.agents/skills ~/.claude/skills` shows each shipped skill linked to `~/.orbit/skills/<name>`. |
| `orbit skill unlink` | Removes only links `link` creates: entries named after a shipped skill pointing at its catalog entry. Plugin links, custom links, regular files and other symlinks stay; a discovery `skills` directory left empty is removed. The catalog under `~/.orbit/skills/` is unchanged. | When Orbit should stop offering shipped skills to clients on this host, e.g. before moving to the plugin distribution or retiring the host; clients stop finding them until `orbit skill link` runs again. Confirm with the operator first: it changes what clients load. | Prints `Removed N skill symlink(s).` or `No skill symlinks found to remove.` Then `ls -l ~/.agents/skills ~/.claude/skills` shows no `orbit`-named links, and `orbit skill list` still lists the three skills. |

### Repair a missing or broken client link

1. Run `orbit skill doctor` for catalog problems and dangling links.
2. If a client cannot find a skill, inspect the expected links under
   `~/.agents/skills/` and `~/.claude/skills/`, and run `orbit skill link` to
   create absent links or repair ones that point elsewhere or dangle.
3. If a shipped skill's catalog entry is missing, `link` fails: restore the
   catalog with `orbit workspace sync` (see
   [Managed resources and upgrades](maintenance-upgrades.md#managed-resources-and-upgrades)),
   confirm with `orbit skill list`, and rerun `orbit skill link`.
4. A dangling link not named after a shipped skill is not Orbit's to remove;
   delete it by hand, as the `doctor` message says.
5. Verify with `ls -l ~/.agents/skills ~/.claude/skills`, then `orbit skill doctor`.

Do not use `unlink` as a repair: it removes the links clients use.

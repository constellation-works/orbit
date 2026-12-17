# Providers and CLI setup

## Contents

- [Provider identity and resolution](#provider-identity-and-resolution)
- [Provider setup](#provider-setup)
  - [Provider credentials](#provider-credentials)
  - [Copilot](#copilot)
  - [Antigravity](#antigravity)
  - [Muse](#muse)

## Provider identity and resolution

Choose the execution lane first. Canonical provider IDs: `claude`, `codex`,
`gemini`, `grok`, `copilot`, `antigravity`, `muse`, `ollama` and
`openai_compat`; the last two are recognized but unsupported at the Orbit CLI
entry point, and `openai-compat` is accepted for `openai_compat`. Case and
surrounding whitespace are ignored. Deprecated aliases resolve with an
`orbit.config.crew` warning: `anthropic` → `claude`, `openai`/`chatgpt` →
`codex`, `google` → `gemini`, `xai` → `grok`.

The warning says the provider
"uses a deprecated alias; resolving to the canonical id — update the config";
replace aliases with canonical IDs. Newer lanes have no aliases. A model vendor
routed through a lane never changes its provider: a Claude model through Copilot
is still `copilot`.

**Retired providers.** The `cursor`, `pi` and `opencode` lanes are retired. A crew naming one fails to load, naming the crew, the retired provider and the remedy: pick a supported provider (`claude`, `codex`, `gemini`, `grok`, `copilot`, `antigravity`, `muse`); `orbit doctor` reports the same refusal. Persisted records naming them still read and display. The Cursor editor MCP client (`orbit mcp init --cursor`) is separate and unaffected.

For task dispatch, the first applicable tier wins:

1. Explicit run `--crew` or run-input `crew`.
2. Task `crew`, including a still-valid pool or purpose assignment. Admission
   redraws stale automatic assignments per [crew selection](configuration-crews.md#crew-selection-and-actual-execution).
3. `workflow.default_crew` (workspace config over global config).
4. `CONSTELLATION_DEFAULT_PROVIDER`: a provider ID or alias; `claude` selects
   `opus`, `codex` selects `sol`, `antigravity` selects `neon` and
   `muse` selects `muse-spark` when defined, other IDs a same-named crew. Applies
   even without config files; unset/blank leaves the built-in default.
5. Built-in default: `opus`.

`orbit config show` gives the effective default and its source, task assignment
history the pool provenance, `orbit run show <run>` the recorded crew. A
configured default outranks the environment variable; otherwise an invalid
environment provider is refused at config admission.

An explicit lane that cannot run never silently switches runtime. Refusals include
`provider openai_compat is unsupported by the Orbit CLI entry point (HTTP-only)`,
`provider ollama is unsupported by the Orbit CLI entry point`, and
`unknown provider '<x>'; expected one of` followed by the canonical list.
Correct the provider ID or choose a supported lane. A missing binary fails
permanently, naming it: install it on the execution host and fix `PATH`.

An undefined default fails config load; a disabled selected crew refuses dispatch
naming the crew: correct the name or deliberately enable it, then recheck.

## Provider setup

1. On the execution host, choose the lane and follow its CLI notes below.
   Install only the requested CLI, authenticate interactively outside Orbit and
   list its current model IDs. Installers, auth stores and model catalogs vary
   by CLI version; check its help after upgrades rather than copying an old
   model pin. Orbit doesn't log in for an unattended run.
2. Inspect `orbit config get execution.env.pass`. Keep existing needed names
   when adding the credential or custom-home names below; `pass` replaces the
   array. It lists names, never secret values. Credentials aren't inherited
   automatically; a workspace policy must restate this allowlist. Claude and
   Codex credential names and per-crew mappings:
   [Provider credentials](#provider-credentials).
3. Run `orbit doctor providers --format table` and read the selected row:
   executor/type is the lane, CLI its binary, FOUND installation, SANDBOX the
   configured boundary, READY sandbox readiness (Linux), BWRAP the selected
   Bubblewrap source and version (`-` when the sandbox is not linux-bwrap),
   LAUNCHER the resolved CLI path, LIMITS usage readings. Neither FOUND nor
   READY proves authentication or tool access.

   Fix a missing CLI or sandbox first; see [Linux sandbox](linux-sandbox.md).
4. Add or update a named crew in the chosen config file with the model ID from
   that CLI, replacing the placeholder:

   ```toml
   [crews.copilot]
   provider = "copilot"
   model = "<id from the CLI model list>"
   enabled = true
   ```

   Crew names may not contain `:` (reserved by pool weights). For an existing
   one, follow
   [Crew names containing a colon](configuration-crews.md#crew-names-containing-a-colon).

   Make it default with `orbit config set workflow.default_crew copilot`
   (`--global` for user-wide) and check `orbit config show`; a task pin or pool
   assignment can still outrank it. Changing the default dispatches nothing.
5. Register MCP only for lanes below that support it. In the intended client,
   discover the intended workspace and exercise an audited read such as
   `orbit.task.show` on an existing task; shell lanes use
   `orbit tool run orbit.task.show --input '{"id":"<existing-task>"}'` with the
   inherited agent identity. Verify the returned workspace/task and audit record.
   Use a disposable fixture for execution checks; dispatch real work only when authorized.

### Provider credentials

Provider credentials are opt-in: neither the shipped config nor the built-in
`execution.env.pass` default includes `CLAUDE_CODE_OAUTH_TOKEN`,
`ANTHROPIC_API_KEY` or `CODEX_API_KEY`. Configure only the user's chosen
route; don't add all three everywhere.

| Authentication route | Agent variable |
|---|---|
| Claude dedicated worker token from `claude setup-token` | `CLAUDE_CODE_OAUTH_TOKEN` |
| Claude API key | `ANTHROPIC_API_KEY` |
| Codex noninteractive API-key override (`codex exec`) | `CODEX_API_KEY` |

For Codex's per-run override use `CODEX_API_KEY`; an exported `OPENAI_API_KEY`
alone is not the documented override for `codex exec`. See [OpenAI's noninteractive authentication guidance](https://developers.openai.com/codex/noninteractive#use-api-key-auth).

Choose the intended scope:

- **Shared:** add the name to the workspace's effective `execution.env.pass`,
  keeping existing names. The array replaces the default and is shared by every
  crew. A workspace config omitting this security key takes the built-in
  default, not the global list.
- **Per crew:** keep the source under a separate name and map it through global
  crew `env`; neither name needs to be in `pass`:

  ```toml
  # ~/.orbit/config.toml; add to the existing sol crew
  [crews.sol]
  env = ["CODEX_API_KEY=CODEX_CREDITS_API_KEY_1"]
  ```

  Orbit reads `CODEX_CREDITS_API_KEY_1` from the launching environment and gives
  that crew `CODEX_API_KEY`; the right-hand side is a source variable name, never
  a literal key. For Claude API credits use
  `ANTHROPIC_API_KEY=ANTHROPIC_CREDITS_API_KEY_1`. A
  [`file:` source](configuration-crews.md#crews) avoids depending on shell or
  service exports.

An unset or empty shared `pass` name warns but doesn't itself refuse the run;
the provider may use its saved login. On a host whose Claude (or Codex) crews
authenticate through `claude login` (`codex login`) rather than a token, set
`execution.env.login_auth = ["claude"]` with `orbit config set`: doctor,
`orbit attention` and drain starts then skip that provider's credential names.
It is a declaration; Orbit reads no credential.

A missing per-crew source instead excludes that crew from drains and refuses its
activities, so it cannot silently use another account.

Verify the actual launcher, not just an SSH login shell: run
`orbit config get execution.env.pass`, `orbit config get crews.sol.env`
(substitute the intended crew) and `orbit doctor --check env-pass --json`.
Doctor's `env-pass` row checks this process and counts a `pass` name supplied
by a non-empty `clock.env` value as held. It does not add values to the shell
running `orbit doctor` or inspect a particular job's resolved environment.

CLI-launched owner jobs, including a manual drain, and dashboard or
MCP-triggered owner jobs fill admitted names and crew sources missing or empty
in their launching process from owner-only `~/.orbit/clock.env`. A non-empty
process value wins. These are child-environment defaults; they do not change
the shell, web service or MCP server process.

The doctor's web-service process check still looks at that process alone, so
it can warn about a crew source a job will receive from the file. A service
started with `bash -lc` reads login exports at startup; a running process does
not receive later profile edits.

The file is read when the workspace runtime opens. A later edit applies to the
next CLI-launched job; a service or MCP job sees it after its runtime reopens,
usually when that service or MCP server restarts. Inspect the unit and its
start time, then restart that service when authorized.

Check credential presence by name only in the live launcher or worker; never
print environment values. Codex's `login status` describes the stored login and
alone doesn't establish which credential an environment-overridden worker uses.

### Copilot

Install `npm install -g @github/copilot`; verify `copilot --version`. The retired
`gh copilot` extension is not this lane. In interactive `copilot`, use `/login`;
`/model` lists IDs; Orbit passes the crew model explicitly, overriding
`COPILOT_MODEL` and a saved selection. Token precedence is `COPILOT_GITHUB_TOKEN`,
`GH_TOKEN`, `GITHUB_TOKEN`, then saved login: admit the chosen token name in
`execution.env.pass`. Preserve `COPILOT_HOME`/`XDG_CACHE_HOME` when customized.

Writes cover `COPILOT_HOME` (else `~/.copilot`) and `$XDG_CACHE_HOME/copilot`
(else `~/.cache/copilot`); macOS reads `~/Library/Keychains`, with no
`~/.config/gh` grant. Copilot has a native MCP client
(`~/.copilot/mcp-config.json`); Orbit init has no Copilot target, so configure
the client explicitly or use its shell and `orbit tool run`.

`Error: Authentication failed` can mean missing Copilot entitlement; a
`session.warning` with `warningType: "policy"` can mean org-disabled third-party
MCP. Check login/entitlement or ask the org admin to fix policy.

### Antigravity

Install `curl -fsSL https://antigravity.google/cli/install.sh | bash` per the
[CLI installer](https://antigravity.google/docs/getting-started/),
verify `agy --version`, launch `agy` once for interactive login, and list slugs
with `agy models`. Saved login is under `~/.gemini/antigravity-cli/`; this route
needs no token name in `execution.env.pass`. Writes cover `~/.gemini`; macOS
reads the keychain.

Version-dependent alternative key auth needs the CLI's Gemini model-provider
setting plus allowing `GEMINI_API_KEY`; see its
[authentication instructions](https://antigravity.google/docs/install?tab=cli).
Native MCP uses `orbit mcp init --antigravity` (`mcp_config.json` under `.agents/`, or
`~/.gemini/config/mcp_config.json` at home scope). `authentication required`
means finish login on that host.

This lane uses `agy`, separate from `gemini`; when migrating, change both
provider and model slug.

### Muse

Install `curl -fsSL https://dev.meta.ai/install.sh | sh` per the
[Muse Code installer](https://dev.meta.ai/docs/muse-code) and verify
`muse --version` on `PATH` (`~/.local/bin/muse` launcher). Run `muse login`
outside Orbit, or allow `META_API_KEY`, which takes precedence. In interactive
Muse, [`/models`](https://dev.meta.ai/docs/muse-code/configuration) lists choices;
`muse model-profile show <model>` resolves a
catalog ID.

These details vary by CLI version (Orbit's headless contract was checked with
Muse 1.4.10). Muse receives `XDG_CONFIG_HOME` and `XDG_DATA_HOME` as provider
inputs whenever they are exported in the launch environment, so a customized
pair needs no `execution.env.pass` entry; `pass` would admit those names to
every provider lane.

Writes cover the `muse` subdirectories of those two roots (defaults
`~/.config/muse`, `~/.local/share/muse`), plus macOS
`~/Library/Application Support/Muse`; macOS reads `~/Library/Keychains`.
`missing meta credentials`: check login/key availability and keychain access.

Orbit fixes `MUSE_NO_AUTO_UPDATE=1` and `MUSE_LOGIN=0` for runs; upgrade and
log in outside them. Muse has native MCP, but Orbit's per-run injection is
unverified and init has no Muse target: keep shell access for `orbit tool run`.

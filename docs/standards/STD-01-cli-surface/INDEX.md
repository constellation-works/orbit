<!-- canon index generator 4: written by canon from STD-01.md, its subgroups and rules.toml; do not edit -->

# STD-01 index

## common

### Command grammar

- R1 · review · Resource-specific verbs MUST use `<tool> <noun> <verb> [args] [flags]`, grouped by resource.
- R2 · review · A verb MUST mean the same thing on every noun, and verbs MUST come from one small shared vocabulary (`add`, `list`, `sh…
- R3 · local · Flags MUST be long-form kebab-case, and one concept MUST have one spelling across the whole command tree (`--workspace`…
- R4 · local · Cross-cutting options (context selection, data-root override, output mode) MUST be declared once as global flags that a…
- R26 · local · A subcommand's argument MUST NOT share its parser-internal identifier with a global argument.
- R5 · local · A destructive or irreversible command MUST NOT prompt or read stdin.
- R27 · local · An interactive prompt (allowed only for non-destructive commands, R5) SHOULD treat EOF or closed stdin as an error, nev…

### Inputs and effects

- R28 · local · Every flag, selector, or override a command accepts, whether as a flag or as an environment variable, MUST take effect…
- R29 · local · A command or write surface MUST apply every field and argument it accepts, or reject the whole request and name each of…
- R30 · local · A command MUST NOT report success unless the effect it was asked for actually happened.
- R31 · local · A command that only reports (`list`, `show`, `status`, a check without `--fix`, a scan) MUST NOT create files or direct…
- R32 · local · Every identifier or selector the tool prints, in any output mode or on any surface (CLI, JSON, MCP, API), MUST be accep…
- R33 · local · A `list` MUST NOT apply a filter the caller did not ask for.

### Output modes and streams

- R6 · local · A command that returns data MUST build one structured payload and derive every rendering from it, human and machine.
- R7 · local · Every data-returning command MUST offer a machine mode, at minimum `--json`.
- R8 · local · The output mode MUST be resolved once per invocation, in one place, with this precedence: explicit flag > environment v…
- R9 · local · When stdout is not a terminal, output MUST carry no ANSI escapes, no box-drawing or other decoration, and no width-base…
- R10 · local · Machine output is a public contract.
- R11 · review · Machine values MUST be typed by meaning:
- R12 · local · stdout MUST carry only the payload.
- R13 · local · A closed stdout (`EPIPE`, as in `tool list | head -1`) MUST end the process silently with exit code `0`: no panic and n…
- R34 · local · A list that returns fewer records than matched, because of a default or explicit limit, MUST say so explicitly in its m…
- R39 · review · A read tool MUST return a compact default and offer a projection (fields, ids, a limit) for more.

### Tables

- R14 · local · Human tables MUST be borderless, with one header row and exactly one line per record.
- R15 · local · A value cut to fit its column MUST end in a single `…`.
- R16 · local · A query that matches nothing MUST exit `0` and print one line to stderr naming what was searched.
- R37 · review · On a terminal, a human table MUST fit the terminal width so that no row wraps.
- R38 · review · A human view SHOULD print a time in one short form used across the whole CLI, in UTC, for example `HH:MM` for today and…

### Color and TTY

- R17 · local · Whether to emit color MUST be decided in exactly one place.
- R18 · review · Color MUST be semantic and MUST NOT be the only way meaning is carried:

### Errors and exit codes

- R19 · local · Errors MUST go to stderr in every mode.
- R20 · local · Exit codes MUST be `0` for success, `1` for a command failure, and `2` for a usage error (bad flag, unknown subcommand,…
- R21 · review · An error message MUST be actionable.
- R40 · review · An error or failure shown to a reader MUST say in one plain line what failed, why, and the next step.

### Help and public-surface stability

- R22 · local · Every command and every flag MUST have help text that says what it does.
- R23 · local · User-facing text MUST NOT contain internal tracker identifiers (task, issue, friction, or decision-record numbers) or r…
- R24 · local · The public surface MUST be golden-tested.
- R25 · local · Each command, flag, help string, environment variable and configuration key MUST be declared in exactly one place.
- R35 · local · Command names, flag names, accepted values, and config keys are public surface.
- R36 · local · Help, schemas, tool definitions, and docs MUST advertise only commands, parameters, and values that a runtime path actu…
- R41 · local · A help page that lists more than seven commands MUST show every one of them under a short group heading, not in one fla…
- R42 · local · The setup commands that constellation CLIs share MUST look the same on every tool's main help page.

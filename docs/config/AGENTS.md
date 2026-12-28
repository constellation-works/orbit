# Config documentation guide

`docs/config/` holds the reference pages for Orbit's `config.toml` settings and the runtime behaviour each one controls; [README.md](README.md) finds the page for a setting.

## Rules

- When editing `30-validation-holds.md` or its linked quota-hold runbooks and skills, verify every wait, resume, discard, and `StepFinished` claim against its owning Rust handler and existing test before changing prose; check each quota path independently.

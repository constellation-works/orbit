---
title: Contributing
description: "Where to find Orbit's contributor guides, and the few rules every pull request follows."
reader: "a contributor to Orbit"
question: "where are the contributor guides, and what does every pull request follow?"
---

The contributor guides live in the Orbit repository,
[constellation-works/orbit](https://github.com/constellation-works/orbit), next
to the code they describe:

| Guide | Covers |
|---|---|
| [Contributing guide](https://github.com/constellation-works/orbit/blob/main/CONTRIBUTING.md) | Prerequisites, the first build, and how to propose a change. |
| [Repository documentation start page](https://github.com/constellation-works/orbit/blob/agent-main/docs/README.md) | Find the Orbit repository guides by subject. |
| [Development guide](https://github.com/constellation-works/orbit/blob/main/docs/development/README.md) | Local commands, validation and CI, and which checks a change needs. |
| [Architecture](https://github.com/constellation-works/orbit/blob/main/ARCHITECTURE.md) | What each crate owns and which way dependencies point. |
| [Website guide](https://github.com/constellation-works/orbit/blob/main/website/README.md) | Building and editing this site. |

## Pull requests

- Target `agent-main`, the development branch. `main` is for releases.
- Keep each change focused, and update the affected docs in the same pull
  request.
- Start the commit message with a type: `feat:`, `fix:`, `docs:`, `refactor:`
  or `chore:`.
- When you change CLI behaviour, check the affected page on this site against
  `orbit <command> --help` from your build.

## Report a problem

Open an issue on
[GitHub](https://github.com/constellation-works/orbit/issues). To report a
vulnerability, follow
[`SECURITY.md`](https://github.com/constellation-works/orbit/blob/main/SECURITY.md).

# Previously shipped auto-task bodies

These are unedited bundled defaults from integration history:

- `run-failure-patterns.yaml`: `33633d71a`
- `delivery-code-review.yaml`: `09e60b075`
- `security-review.yaml`: `663f2a7da` (before the later context-selector guidance)

The CLI tests change operator settings over these bodies, then exercise doctor,
workspace sync and show. Their canonical body digests are in Core's compiled
`assets/auto_tasks/body-history.json`; they do not depend on a fixture manifest
claiming Orbit wrote the edited bytes.

`sources.json` contains YAML for entries in the compiled history, keyed by
default name and source integration revision. References to the removed issue
corpus in the retired pilot-block-patterns bodies use a generic corpus path.
Regenerating with `python3 scripts/update-auto-task-body-history.py` restores
the historical source text, including those references.
The script uses it as a fallback source when a shallow checkout lacks older
revisions, and CLI tests load representative historical bodies from it.

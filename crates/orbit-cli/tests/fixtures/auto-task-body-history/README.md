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
default name and source integration revision. When a historical body links to
a corpus directory that no longer exists, the generator writes a generic
corpus path in this fixture. It computes the compiled body digest from the
original source, so the fixture stays free of stale paths without changing
the recorded historical fingerprint. The script uses the fixture as a
fallback when a shallow checkout lacks older revisions. `substituted.json` lists
the revisions whose fixtures differ from their original source, so the generator
retains their recorded metadata rather than fingerprinting substituted bytes.
Intact fixtures, including literal placeholders, are recomputed. CLI tests load
representative historical bodies from it.

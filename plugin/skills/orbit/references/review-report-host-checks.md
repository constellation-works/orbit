# Review report: host sandbox checks

Apply this as the review-gate reviewer of a pinned candidate before naming a
`host_sandbox_test` in `external_evidence`: a test the agent lane sandbox
deferred, skipped or refused. The instruction's Unavailable evidence section
classifies the cause; this file gives the record shapes. The fields named
here are those of the review report schema in the activity instruction.

## Worked example: deferred host checks

Names are illustrative: copy the real test paths from the notices. Suppose
`cargo test -p orbit-exec --test sandbox` passed and printed two `DEFERRED:`
notices.

1. Keep one broad record with each exact notice in `deferred`:

   ```text
   validation: {"id":"V1","command":"cargo test -p orbit-exec --test sandbox","outcome":"passed","role":"required","deferred":["DEFERRED: agent lane sandbox cannot nest Bubblewrap: bwrap_child_gets_only_the_supplied_environment: No permissions to create new namespace","DEFERRED: agent lane sandbox cannot nest Bubblewrap: bwrap_child_cannot_read_host_secrets: No permissions to create new namespace"]}
   ```

2. Give each deferred test its own focused requirement and its own record,
   with the same command text in both:

   ```text
   validation: {"id":"V2","command":"cargo test -p orbit-exec --test sandbox bwrap_child_gets_only_the_supplied_environment","outcome":"not_run","role":"required","note":"Confined path deferred by V1; the Linux owner runs it natively at the candidate tree."}
   validation: {"id":"V3","command":"cargo test -p orbit-exec --test sandbox bwrap_child_cannot_read_host_secrets","outcome":"not_run","role":"required","note":"Confined path deferred by V1; the Linux owner runs it natively at the candidate tree."}
   external_evidence: {"kind":"host_sandbox_test","name":"bwrap_child_gets_only_the_supplied_environment","command":"cargo test -p orbit-exec --test sandbox bwrap_child_gets_only_the_supplied_environment","artifact":"host-checks/bwrap-child-environment.json","os":"linux"}
   external_evidence: {"kind":"host_sandbox_test","name":"bwrap_child_cannot_read_host_secrets","command":"cargo test -p orbit-exec --test sandbox bwrap_child_cannot_read_host_secrets","artifact":"host-checks/bwrap-child-secrets.json","os":"linux"}
   ```

3. Report `incomplete` with no open finding and an `escalation` that names
   the two checks for the Linux owner to run natively at the candidate tree.

macOS notices (`SKIP: sandbox-exec cannot apply a profile:`,
`DEFERRED: ps denied:`) use `os: macos` the same way.

## Owner question

- When that incomplete report also needs the owner to decide something other
  than running the host checks, put the ask on its own line of `escalation`,
  starting with `Owner decision:`. In JSON, write `\n` before it when other
  text comes first.
- Attaching the report refuses those words, in any case, when no line starts
  with them. If you only mention them and ask nothing, reword the mention.
- Settlement still records each admitted Linux `host_sandbox_test` and a
  Linux owner runs it while that decision stays open; the task resumes only
  after the decision is answered and the evidence is recorded.
- Do not use that prefix for a sandbox gap alone. A sandbox-gap sentence
  without it is an evidence-only hold and requeues when the host evidence
  arrives.

## Artifacts and logs

- Each `artifact` is its own `.json` path: never a `review-*` name, never
  shared. When two requirements share an artifact or a derived
  `<stem>.log.json` path, the whole requirement set is refused as evidence:
  no hold forms and no host run starts.
- The host writes the structured result at `artifact` after it runs the
  command natively at the candidate tree, outside the agent lane sandbox. You
  never write it, and nothing you attach counts as it.
- A log of your own sandbox run, attached for diagnosis (for example
  `host-checks/broad-run.txt`), is a reviewer log: it has no writer stamp, is
  never evidence, and must not reuse a path named above.
- A host result is the structured JSON the host writes at `artifact`,
  carrying the kind, name, command, outcome, os, candidate tree and log.

## Records

- A focused check is `not_run` until its host result arrives; never write it
  `passed`.
- Use `failed` when your focused run fails, and `denied` only when your own
  sandbox refused that run (quote the refusal in `note`).
- A filter that matches no test is refused as `no_tests_ran`, so it cannot
  pass.
- The filter is the exact token the notice prints: a module prefix or
  substring covers nothing, and each `command` must be identical in its
  record and its `external_evidence` entry.

## Test tokens and prose labels

- A notice names its test by the text between its prefix and the first `: `,
  and only a single whitespace-free token counts.
- Settlement coverage is token identity: a `host_sandbox_test` requirement
  covers the notice only when its cargo filter equals that exact printed
  token.
- Bare function-name tokens are valid as printed: use the token verbatim as
  both filter and requirement name, as the worked example does.
- `cargo test -p <crate> --test <target> -- --list` (or `--lib -- --list`)
  prints names and runs no test; it only helps confirm a token names a real
  test.
- Never rewrite the token to a listed full path (for example expanding a bare
  name to its `module::test` form): the rewritten filter no longer equals the
  notice token, so the notice stays uncovered.
- A prose label such as `sandbox boundary` is not a test token, so no
  requirement can cover its notice. Do not guess a name or invent a mapping:
  leave the notice in `deferred`, state the ambiguity in `summary`, and
  return `incomplete` with an `escalation` asking the owner to make the test
  print its own test path.
- None of this relaxes settlement: a failed, zero-test or unrecorded focused
  check still blocks.

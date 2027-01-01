# Retry a stopped landing on the owner

## Retry a stopped owner landing

A healthy accepted handoff can keep its native leaf binding while its owner
landing stops on a provider gate. A `BLOCKED` pull request with only running
checks and no review refusal keeps polling within the landing job's check-wait
budget, and lands without operator action once checks pass and the forge permits
merging. Running checks grant no merge authority, and the wait never extends the
configured deadline. A review or administrative refusal still stops the job.

After a stop or exhausted wait budget, inspect the owner's distributed claim
panel, original stop, latest landing attempt and provider state. `orbit.workflow`
action `land` reports the recorded stop cause and retry path while completion
authority is active, and an operator revoke only when that authority was
revoked. Never resume or rebind the foreign leaf just to retry landing.

Only a trusted operator may request a same-handoff retry. `orbit attention` and
the `land` refusal give this command with the stopped attempt's recorded values;
add the reason and request key. A placeholder left in it could not be read:

```bash
orbit task retry-handoff <handoff-id> --owner-workspace <owner-workspace-id> \
  --candidate <accepted-commit> --base <accepted-base> \
  --attempt <latest-attempt> --state stopped \
  --reason '<why the same candidate can land now>' --request <saved-request-key>
```

To target an owner on another registered host, add `--host <host>` (using the
workspace name or `ws_*` ID as that host lists it in `--owner-workspace`) or
pass a host-qualified `--owner-workspace <machine_id>/<ws_id>` selector (and
matching `--workspace`, if set) from `orbit host show` or federated
`orbit_workspace_list`. The command delivers through that host's registered
`orbit.task.retry_handoff` tool under your operator authority and includes the
answering `host` metadata in JSON output.

The MCP equivalent is `orbit.task.recover` action `retry_handoff` with `workspace`, `handoff_id`,
`expected_candidate_commit`, `expected_base_commit`, `expected_latest_attempt`,
`expected_latest_state`, `reason`, and `request_key`; the workspace is the
owner's logical workspace ID or absolute checkout path. It is operator-only and
unavailable inside a managed run. The dashboard's **Try landing again** uses the
same expectations and keeps its replay key in browser storage.

After a lost reply, reuse the key and exact inputs: the durable receipt reserves
one attempt atomically and resolves the same run on replay. Only a stopped
landing or an uncertain intent with no live owner job qualifies. The normal
landing job reconciles external intent before any merge, so an already-merged
exact candidate is observed and completed without merging again. Every native
certificate, review, required check, remote identity/head/base, lease and
merge-certainty gate still applies.

Original stopped evidence stays in history. Changed or invalidated work needs
its own repair and fresh handoff; the retry accepts no `auto_fix`, raw pipeline
input or head override.

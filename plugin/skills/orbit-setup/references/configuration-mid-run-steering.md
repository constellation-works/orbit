# Configuration: mid-run steering

## Mid-run steering

Mid-run steering delivers an operator's task comments to a run at a later
prompt and stops delivery from committing while an operator comment remains
undelivered. It does not widen the task's admitted scope or authority. A new
global config seeded by `orbit init` sets `workflow.mid_run_steering.enabled =
true`; an absent key resolves to `false`.

| Key | Default | Effect |
|---|---|---|
| `workflow.mid_run_steering.enabled` | `false` | Record steering watermarks and deliver later operator comments at task-context prompts; gate delivery while comments remain undelivered. |
| `workflow.mid_run_steering.max_rounds` | `2` | **Advanced.** Maximum steering rounds before a delivery with unconsumed comments is held. Accepts integers from `1` through `10`. |

For one workspace, run `orbit config set` (workspace scope by default) from
its registered checkout:

```bash
orbit config set workflow.mid_run_steering.enabled true
orbit config set workflow.mid_run_steering.max_rounds 2
```

Equivalent `<workspace>/.orbit/config.toml`:

```toml
[workflow.mid_run_steering]
enabled = true
max_rounds = 2
```

Read back both values and their source, then check the doctor row:

```bash
orbit config get workflow.mid_run_steering.enabled
orbit config get workflow.mid_run_steering.max_rounds
orbit config show --all
orbit doctor --check mid-run-steering
```

The doctor row reports `workflow.mid_run_steering.enabled` and `max_rounds`
and is `ok` either way, so inspect the values. Settings refresh at prompt and
gate checkpoints. Prefer enabling between drains: enabled mid-run, missing
watermarks stay absent, so comments since dispatch can be outstanding at the
next prompt or gate unless an inherited candidate or claim supplies a
baseline.

Disabling takes effect at the next checkpoint and leaves recorded watermarks
and round state inert, not deleted. While on, if comments remain undelivered
when rounds are exhausted or a round delivers none of them, delivery stops
before commit in the `steering_unconsumed` hold. See the
[mid-run steering operator procedure](../../orbit-orchestrate/references/mid-run-steering.md)
for posting and verifying steering comments.

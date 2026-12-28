# Read or answer a decision request on held work

## Decision requests on held work

Held work that waits for human judgment rather than a retry gets a
**decision request** on the task: a task-history entry naming its gate
(`block_triage`, `pilot_admission`, `proposed_approval`, `review_approval` or
`act_request`),
the allowed answers and each one's consequence, the binding it was raised
against, and an expiry. Open `act_request` items appear in `orbit attention` as
`act_open` across every registered host, linking to `orbit decision show <id>`.

Its effective state is one of:

- `open`: waiting for an answer.
- `answered`: an allowed answer was applied. Terminal.
- `superseded`: the hold changed before an answer (a new block episode, newer
  pilot assessment, newer request on the task, a moved task, or an answer on
  another surface). Terminal.
- `expired`: `expires_at` passed while the request was open. Terminal.

Supersession and expiry are derived on read, so a request can read
`superseded` before any sweeper runs.

### Find requests

```bash
orbit decision list                          # open requests in the active workspace
orbit decision list --gate pilot_admission   # one gate only
orbit decision list --task <task-id> --all   # one task, including closed requests
orbit decision show <request-id>             # allowed answers, binding, expiry, resolution
```

The task lists its open requests in `open_decisions`:

```bash
orbit tool run orbit.task.show --input '{"id":"<task-id>","fields":["status","open_decisions"]}'
```

Agent sessions read them through the read-only tools `orbit.decision` action
`list` (`gate`, `task_id`, `include_closed`) and `orbit.decision` action `show`
(`id`).

The dashboard's **Why stuck** card links each blocked or held task to the run or
finding that stopped it, with one-click requeue, settle-merged and
pilot-admission actions; answer the request as below. When a blocked task's
delivery history cannot be read, the card says its run evidence is unavailable
and why, instead of disappearing.

### Answer requests (operator only)

An operator answers from the CLI, or from a dashboard started with
`orbit web serve --operator`:

```bash
orbit decision answer <request-id> <answer-id> --note "<evidence>"
```

`<answer-id>` must be an allowed answer listed by `orbit decision show`; it
is applied as the human operator. A pilot-admission verdict's note is its
evidence, so give one. A superseded or expired request is refused, changing
nothing.

### Agents read, never answer

An agent session may read a request (reading never answers it) but may not
answer one: `orbit.decision.answer` is registered inactive, so only the operator
CLI and a dashboard with an operator session answer.

The one exception is a resident cycle granted `answer_triage`: it may answer a
final-recovery triage request with its recommended answer when the request and
its recommended answer are low risk and reversible, the recommended answer
archives, rejects or lands nothing, and none needs a human action; its answer
names the resident. Nor may an agent submit one: `orbit.decision.submit` is governed and
never callable from an agent session.

Submissions come from a registered decision channel's plugin presenting a
per-request token; `orbit decision submit` is its CLI form.

For a waiting request, report its id, gate and allowed answers to the operator
and leave the answer to them. Never route around it with a task update.

### Verify an answer applied

1. `orbit decision show <request-id>` reads `answered`; its `resolution` names
   the answer, answering human, note and application time.
2. Neither `orbit decision list --task <task-id>` nor `open_decisions` lists it
   as open.
3. Task history holds a `decision_answered` entry for it, beside the entry the
   answer produced (a pilot verdict, triage application or approval):

   ```bash
   orbit tool run orbit.task.show --input '{"id":"<task-id>","fields":["history"]}'
   ```

4. Check the requested outcome in the task's own state, such as its status.

If the command errored or the request still reads `open`, don't assume it
applied; re-read the request before answering again.

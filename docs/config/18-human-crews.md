---
type: context
summary: "How to track work a person does with a human crew: its tasks sit beside agent work, are never dispatched, and are closed by you."
created_date: 2026-12-10
reader: "a person who wants their own work tracked in Orbit beside agent work"
question: "how do I track work a person does?"
---

# Human crews

Give a task to a human crew and Orbit tracks it beside agent work, without ever dispatching it, and you close it yourself. A crew is a named provider and model; a human crew stands for a person instead. See [Define a crew](06-crews.md#define-a-crew).

<a id="human-crews"></a>

## Track work a person does

A human crew stands for a person, not an agent. Its tasks are ones the person does
themselves, such as approving a contract or renewing a domain. They are tracked beside
agent work, but never dispatched.

```toml
[crews.owner]
kind = "human"
description = "The owner's own work"
```

`kind` defaults to `"agent"`. Any other value than `"agent"` or `"human"` fails load.

| Rule | Detail |
|---|---|
| Keys | Only `description` and `tags`. Setting `provider`, `model`, `effort`, `env` or any other agent key fails load |
| Name | Must not match an agent crew, built-in ones included |
| A `[crews]` table with only human crews | Still gets the built-in agent crews, because human crews are kept apart from agent crews |
| Never drawn | Not allowed in `workflow.default_crew`, the complexity, type and purpose pools, `purpose_crews.review`, or an experiment arm's overlay. A redraw never selects one or moves a task onto one |
| Never admitted | See [Human-crew tasks are never run](21-crew-details.md#human-crew-tasks-are-never-run) |
| Never piloted | See [Human-crew tasks are never piloted](21-crew-details.md#human-crew-tasks-are-never-piloted) |
| Out of agent analytics | Crew analytics, performance rankings and provider usage leave human crews out |

Config load refuses a human crew in the first four places. `orbit experiment start`
refuses it in an arm.

### Close a human-crew task

Only the operator can close a human-crew task. The operator is you, working through the
CLI or the dashboard rather than an agent.

- `orbit task update <id> --status <status>` moves a human-crew task from any status to
  any other. So does the dashboard's status control, which offers every status for such a
  task.
- For example, it can go from `proposed` straight to `done`. No plan, review, completion
  evidence or `--force` is needed, and a note is optional.
- Orbit counts a write as yours when it comes from your own terminal, from a command with
  `ORBIT_OPERATOR=1`, or from a dashboard with an operator session
  (`orbit web serve --operator`).
- Any other caller cannot move the task to `done`, by a status or by an approval. That is an
  agent, a plugin, a dashboard without an operator session, or a script that says nothing
  about who runs it.
- `orbit.task.update` and MCP keep the normal lifecycle on the same task, so assigning a
  human crew never lets an agent skip review.

Each move is recorded as a `forced` status entry. It names the actor, the from and to
statuses, and the human crew in a note (`human-crew bypass`).

Two limits still apply. A local run that owns the task and has not finished still refuses
the move. Leaving `done` or `archived` still needs `--force`.

### Write a human-crew task body

The person doing the task reads each step, so write the body as a short card:

1. A one- or two-line summary.
2. Numbered steps, with each command in its own fenced shell block.
3. A `Verify:` line followed by one fenced command.

````markdown
Renew the domain before it lapses.

1. Open the registrar's renewal page and pay the fee.
2. Run the check below.

Verify:

```sh
whois example.com | grep -i "registry expiry"
```
````

Filing warns, and never refuses, when the body lacks one of those parts or runs past
2,000 characters. Attach long evidence as a task artifact instead.

### Where human crews show

- `orbit config show` lists a human crew with provider `human`.
  `orbit config get crews.<name>.kind` answers `human`. For an agent crew, `kind` is
  absent.
- The dashboard tags each human-crew task `for <name>`.
- The **Waiting on you** chip counts open human-crew tasks and tasks with open decisions.
  It never counts a `done`, `archived`, `rejected` or cancelled task. Above 760px it sits
  under **More** on the Tasks page, beside the **My work** chip. At 760px and below there
  are no chips and no **More**: it is a row in the Tasks filter menu, in its extra-filters
  group, and that row shows the count.
- The **My work** chip (`#tasks?crew=mine`) keeps the open tasks of the viewer's human
  crew. The viewer's human crew is the only human crew when there is one, or else the one
  matching the OS user that runs `orbit web serve`. Above 760px the chip sits under **More**
  beside **Waiting on you**. At 760px and below it is the first row of the same
  extra-filters group in the filter menu.

The dashboard classifies each task by the task's own workspace. Task reads and write
responses carry `human_crew` (`{name, description}`) for a task assigned to a human crew.
So the tag, the operator status control and the missing Ship control hold in the
All workspaces view too. They hold even when another workspace configures the same name
as an agent crew.

### The human crew `orbit init` adds

When the global config has no human crew, `orbit init` adds one named after the OS user.
The name is normalized to lowercase letters, digits, `_` and `-`.

- At a terminal, init prompts, with the OS user as the default.
- Without a terminal, or with `--non-interactive`, it takes the OS user as it is.
- `--human-name <NAME>` sets the name.
- A name an agent crew already holds is asked again at a terminal. Otherwise it is
  refused, before init writes anything.
- A re-run leaves an existing human crew unchanged.

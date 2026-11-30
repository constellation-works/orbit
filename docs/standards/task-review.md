# Standards review for this task

Read the newest `standards:` note in the task comments, including its `inputs:` and any `errors:`. If comments are truncated or the note is missing, read the task with `orbit.task.show`. Resolve citation errors against the pinned standard.

Check each cited rule first, opening it in `docs/standards/STD-nn-*/STD-nn.md`; report violations as `STD-nn §Rn` with file and line. For a bound standard with no cited rule, read its rule index. Then review as usual. Report a violated rule that the note did not cite as `STD-nn §Rn (not cited)` in that finding's summary, in exactly that form and only for such a rule: a step outside your run reads the marker, files the miss and adds the rule to the note, so call no tool for it. Check deviations against the repository's `AGENTS.md` standards block.

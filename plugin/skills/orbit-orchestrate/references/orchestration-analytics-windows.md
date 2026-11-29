# Choose count-based analytics windows

## Count-based analytics windows

A count-based window follows the newest records, whatever their age, so the
sample stays populated through quiet or uneven periods. Use a time window for
a specific period, such as before and after a change.

For admission forecast accuracy, `orbit run profiles --accuracy --last 500`
selects the newest 500 matching forecasts. `--since`, `--drain` and `--mode`
narrow the cohort first, then `--last N` keeps its newest N; the selectors
intersect. Without filters, the report uses the newest 5000 forecasts; with
`--since` and no `--last`, every matching forecast since that timestamp.

Check the reported selection and report time before reading the errors;
`--json` includes `selection`, `report_at` and `since`.

For per-task agent analysis, select a count window on the implementer
scorecard:

```bash
orbit agents scorecard --role implementers --window last500 --per-task --json
```

`last50`, `last200` and `last500` count the newest delivery attempts in the
scan, whatever their age; `--per-task` exports one row per implemented task.
Verify `requested_window`, `window_attempts`, `since` and `tasks_scanned` in
the JSON header before comparing or exporting. For a fixed elapsed period, use
the scorecard's calendar windows.

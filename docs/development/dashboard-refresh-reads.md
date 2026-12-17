---
type: context
summary: "How the dashboard's waiting-count refresh and its combined chrome endpoint read data, and how to measure a change to either."
created_date: 2026-12-10
reader: "a contributor changing how the dashboard refreshes the waiting count or its page chrome"
question: "what does each refresh read, and how do I measure a change to it?"
---

# Dashboard refresh reads

The waiting-count refresh and the combined chrome endpoint each limit what a dashboard refresh reads, and you measure a change to either with paired builds on a disposable store. The waiting count is how many tasks wait on a decision. The chrome is the notice, routine-health, failing-job and audit-summary readouts around a page.

## What the waiting-count refresh reads

`GET /api/decisions` refreshes the waiting count. A task bundle is a task's stored directory. The refresh works like this:

- It enumerates the registered bundle ids.
- Whole-bundle freshness proofs replace a separate envelope-index freshness pass and envelope hydration.
- It still probes every bundle, including terminal tasks, so corrupt-bundle warnings and `include_closed` keep the same population.
- It scans large bundle stamps with at most 16 helper threads. Bundle reads and request-state derivation stay on the caller.
- On Linux, probes share an open bundle directory, so each file avoids walking the workspace path prefix again. Other platforms keep ordinary metadata probes.

After the first clean scan, an unchanged bundle with no decision-request event needs no further bundle read. The remaining filesystem probes still scale with the workspace's task count.

## What the chrome endpoint reads

Scheduled refreshes on Tasks, Jobs Catalogue, Run detail, Frictions and Metrics combine four reads through `GET /api/dashboard/chrome`: the due notices, routine health, failing jobs and the audit summary. The endpoint behaves like this:

- It dispatches only those fixed read handlers.
- It returns each original JSON body and HTTP status separately, so a component refusal does not discard successful siblings.
- The summary keeps its selected `since` window.
- Routine and failure reads remain optional, so the Tasks five-minute cadence and the Metrics failure-peek cadence do not change.

Explicit refresh and change-stream recovery use fresh direct reads. An older forwarded host without the endpoint falls back to direct reads. The ten-read budget applies to hosts that serve the combined endpoint. Host resource and fleet timers remain independent.

## How to measure a change

Use paired base and candidate builds with identical optimization settings and the same disposable store. Never measure against a live workspace, and never generate competing load.

1. Stop any server from an earlier run, so each run starts alone.
2. Record the first observation.
3. Send at least 20 sequential warm requests, 250 ms apart.
4. Keep the raw responses and samples.
5. Compute nearest-rank p50 and p95.
6. Keep the measurement harness with that evidence.
7. Stop the server before the next run.

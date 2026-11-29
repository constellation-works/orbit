---
title: Corpus Issue Recency — Overview
owner: codex
created_date: 2026-11-29
updated_date: 2026-11-29
last_validated: 2026-11-29
status: Draft
stage: designing
next: Review the recency design before authorizing an implementation task.
feature: corpus-issue-recency
doc_role: overview
type: design
summary: Give recurring corpus issues priority within the dispatch budget while keeping older readers compatible.
tags: [corpus-issue-recency]
related_features: [workspace-agent-corpus]
---

# Corpus Issue Recency — Overview

An issue documented months ago can recur today and still fall below the 8 KiB
dispatch cutoff. This design gives recent occurrences priority while preserving
the numbered filenames and keeping the generated index readable by older Orbit
binaries.

## 1. Motivation

[ORB-30379] introduced corpus numbering. A number records when a document
entered the corpus. Dispatch currently treats higher issue numbers as newer,
so a recurrence leaves the issue's rank unchanged. The
[Workspace Agent Corpus design](../workspace-agent-corpus/2_design.md#8-concerns-and-honest-limitations)
records the gap.

## 2. Core Concepts

- **Last seen** is the UTC calendar day of the newest reviewed occurrence. If
  no occurrence can be dated, use a valid `first_seen` when available.
- **Inception order** is the stable order recorded in numbered filenames. It
  breaks ties between issues with the same effective day.
- **Generated order** is the priority of issue rows in the index read at the
  run's pinned revision. Decision rules and guidelines retain priority over
  issues when dispatch fills the budget.

## 3. At a Glance

| Concern | File | Task |
| --- | --- | --- |
| Derive the date from reviewed occurrences | [Design §1](./2_design.md#1-occurrence-source-and-publication) | [ORB-30470] |
| Keep the index compatible across versions | [Design §2](./2_design.md#2-generated-order-and-mixed-version-dispatch) | [ORB-30470] |
| Select the prefix that fits in 8 KiB | [Design §3](./2_design.md#3-selection-under-the-8-kib-limit) | [ORB-30470] |

## Task References

- [ORB-30379] — introduced numbered corpus filenames and inception-based dispatch order.
- [ORB-30470] — designs last-occurrence ranking and mixed-version dispatch.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

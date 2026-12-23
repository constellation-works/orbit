---
title: Corpus Issue Recency — Overview
id: DS-73
owner: codex
created_date: 2026-11-29
updated_date: 2026-12-23
last_validated: 2026-11-29
status: Deprecated
feature: corpus-issue-recency
doc_role: overview
type: design
summary: Historical proposal to rank corpus issues by their latest reviewed occurrence.
tags: [corpus-issue-recency]
---

# Corpus Issue Recency — Overview

Archived after [ORB-30529] removed its activity-dispatch consumer and [ORB-30547] deleted
the issue corpus it ranked; this folder preserves the historical proposal only.

## 1. Motivation

[ORB-30379] introduced corpus numbering. A number records when a document
entered the corpus. The former dispatch reader treated higher issue numbers as newer,
so a recurrence left the issue's rank unchanged.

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
- [ORB-30529] — removes the corpus runtime, including the dispatch consumer this design targeted.
- [ORB-30547] — deletes the issue corpus directory and its references.
- [ORB-31118] — archived this design after its consumer and source corpus were removed.

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

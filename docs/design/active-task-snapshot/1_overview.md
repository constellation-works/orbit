---
title: "Active task snapshot — Overview"
owner: codex
created_date: 2026-12-05
updated_date: 2026-12-05
status: Draft
stage: designing
next: "Review the baseline and certify the scoped read-path design in ORB-32116."
feature: active-task-snapshot
doc_role: overview
type: design
summary: "A shared read model for the dashboard’s active task board."
---

# Active task snapshot — Overview

The dashboard's default board shows in-progress, review, blocked, proposed and backlog tasks. A production sample found 58 such tasks among 18,928 in one workspace. The all-workspaces board took 10.142 seconds with normal section limits and 0.194 seconds with one row per section. Both requests selected the same statuses. The longer request returned 106 rows across several workspaces.

The proposed snapshot shares active task membership and ordering across dashboard requests. Writers keep using the owner task store. SQLite supplies indexed fields. Existing task readers supply titles and other bundle-backed fields. Each open dashboard uses the same workspace snapshot within its serving process.

[Design and evidence](2_design.md) explains the independent measurements, the limits of registry freshness and the decision required before building. The [SQLite task-store design](../task-store-sqlite/1_overview.md) owns storage migrations. The performance target here is an operator opening or refreshing the default board.

## Task References

- ORB-32116 records the measurements and owns this design review.

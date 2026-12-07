---
title: Application Approvals — Overview
owner: claude
created_date: 2026-11-01
updated_date: 2026-12-06
last_validated: 2026-12-03
status: Deprecated
feature: application-approvals
doc_role: overview
type: design
summary: "Retired: parameterised application consent scopes (typed per-field constraints bound to live task state, bound read callbacks, named transitions) so an app can carry a user's approvals without operator authority"
tags: [application-approvals, application-authority, plugins, security]
---

# Application Approvals — Overview

Retired in [ORB-33317] (2026-12-06): Orbit removed application consent
(the `orbit application` command), its inherited credential, its
host-route callbacks and its audit provenance after the consent table held no rows on any
host and no application used it. The consent rows were archived as empty exports before
removal. Nothing here describes current behaviour; use git history for the former
mechanisms. [Removal decision](./4_decisions.md#remove-application-consent)

The feature let an operator approve scoped, constrained tool calls for a host-local
application, so the application could carry a user's approvals without operator
authority. [4_decisions.md](./4_decisions.md) keeps the reasoning behind its design choices.

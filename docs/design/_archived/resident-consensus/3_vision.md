---
title: Resident Consensus — Vision
owner: claude
created_date: 2026-12-05
updated_date: 2026-12-19
status: Deprecated
feature: resident-consensus
doc_role: vision
type: design
summary: "Open questions for resident consensus, the internal research on model-name priors that motivates blind seats, and the prior art for leases, sealed ballots and blind review"
tags: [resident-consensus, resident-orchestrator, standing-residents]
related_features: [resident-orchestrator, standing-residents, human-decision-channel, agent-families]
related_artifacts: [ORB-32037]
---

# Resident Consensus — Vision

This doc is forward-looking. It holds the questions the [design](./2_design.md) leaves open, the evidence behind its rule that seats are blind to each other's models, and the prior art it borrows from. Nothing here is committed scope.

## 1. Open Questions

1. **Does a model's name move an approval, as it moves a crew choice?** The research below measured orchestrators assigning work. Blind seats rests on the inference that a reader judging a request is moved the same way. The direct test is the same set of requests shown to readers with the author's model shown, hidden and swapped.
2. **Should Orbit choose the reader by model family?** The design leaves the reader to the lease and marks `same_family` for the operator. Orbit could route a request to a seat on another family when one exists. That trades the simplicity of one leader for independence by construction.
3. **Should a seat's name be hidden too?** A seat name carries no model, and it does carry a record: a reader may trust or distrust a seat for its past requests. A per-request alias would remove that. Elections need the record, so the two pull against each other.
4. **Should crew choice be blind as well?** The research setting was an orchestrator picking a crew for a task. A resident that dispatches work sees crew names today. A menu with the names hidden is the same idea applied where it was measured.
5. **Can `checked` be verified?** A reader lists the records it opened. Orbit could compare that list with the read calls the reader's cycle actually made, and refuse an answer that names a record the cycle never read.
6. **Is a stand-in reviewer needed?** If the shadow figures show requests reaching the operator only because no second seat was live, a one-shot review run on another model family could fill the empty seat.
7. **Groups across owner hosts.** A group is one host's seats because they share a store. Whether seats on two hosts should check each other, and through what, is not designed.
8. **A deploy job.** Deploys stay with the operator because no Orbit operation performs one. A catalog job that does would bring deploys under the lists.

## 2. Prior Work

### Model-name priors in crew choice

Internal research (September 2026, kept in a private corpus as items R013 to R017) asked whether orchestrating agents favour crews from their own provider. Each run had orchestrators from several providers plan the same features and assign each task to a crew from a closed menu. Nothing was dispatched, so availability could not enter. Vendor and model names are left out here; the items have them.

| Run | Menu showed | Result |
|---|---|---|
| R015: five orchestrators, five features, 500 tasks | Crew names, which reveal provider and model | One orchestrator gave its own provider's crews 74 of 100 tasks against a menu share of 29%, and 47 of those to a single named crew. The other four gave their own provider about its menu share |
| R016: the previous version of that orchestrator's model | The same | 32 of 100. No skew |
| R017: six orchestrators, 600 tasks | A neutral label per crew and its provider. Model hidden | The same orchestrator gave its own provider's crews 28 of 100, the menu share. No orchestrator favoured its own provider. The drop from R015 held on all five features |

Three findings bear on this design.

- **The name carried the effect.** R017's pre-registered reading is a prior about the named models, not a preference for a provider. Hiding the name removed it.
- **A provider label still carries a belief.** With only the provider shown, every orchestrator sent a larger share of the hard tasks to one provider's crews (37 to 50%, against a menu share of 29%). The counts were even and the hard work was not.
- **Stated reasons do not show it.** In R015, 446 of 500 one-line reasons cited skill fit and none named a provider. The skewed orchestrator's reasons read like everyone else's.

Limits the research states: planning only, one session per orchestrator per feature, effort differed by orchestrator, and the preference appeared in one model version among those tested. It measures crew choice, not approval (question 1).

### Leases and terms

A lease with a number that rises at every handover, checked on each write, is the standard way to stop a holder that was replaced from acting late. It is the fencing-token pattern for distributed locks and the term of the Raft consensus algorithm. This design uses only that part. It needs no replicated log and no election protocol between machines, because the seats share one store.

### Two-person rules, blind review and sealed ballots

Requiring a second person for a sensitive act, hiding an author's identity from a reviewer, and keeping votes sealed until all are in are each long-standing human practices. The design applies them to agents: nobody approves its own request, a reader does not know the author's model, and a voter sees no other ballot.

### Inside Orbit

- **Rights and the resident guard** bound what a resident can reach ([mandate-and-authority](../../resident-orchestrator/specs/mandate-and-authority.md)). Consensus sits inside that bound.
- **Decision requests** already carry options, a stale guard, an expiry and a risk tier ([human-decision-channel](../../human-decision-channel/2_design.md)).
- **Model-answered decisions were built and retired.** A consumer that predicted an answer from the human's precedent was removed on 2026-11-08 ([human-decision-channel/2_design.md §11](../../human-decision-channel/2_design.md#11-precedent-answered-decisions)). Consensus differs in who answers: a second seat that reads the evidence for one exact call, not a prediction of what the human would say.

## 3. What May Be Distinctive

- **Peers approve one exact call, not a class of acts.** Nothing is handed out, so nothing has to expire or be revoked.
- **The check can only add a hold.** A second reader narrows what a resident does and never widens it, so a wrong list costs time and not safety.
- **Seats are blind.** Reviewers do not know which model they are reviewing, on measured grounds.
- **The rollout is measured against the person it replaces.** Shadow mode records how often peers agree with the operator before any peer verdict counts.

None of these is claimed to be new in general. Together they are what this design adds to Orbit.

## 4. References

**Orbit-internal**

- [Resident consensus design](./2_design.md)
- [Standing residents design](../../standing-residents/2_design.md)
- [Resident orchestrator design](../../resident-orchestrator/2_design.md)
- [Human decision channel design](../../human-decision-channel/2_design.md)
- [Agent families](../../agent-families/4_decisions.md)

**External**

- Diego Ongaro and John Ousterhout, "In Search of an Understandable Consensus Algorithm", USENIX ATC 2014 (terms).
- Martin Kleppmann, "How to do distributed locking", 2016 (fencing tokens).

## Task References

- [ORB-32037] — wrote this design

> Resolve any task above with `orbit task show <ID>` or `git log --grep=<ID>`.

# Machine checks — STD-16 Release engineering

The gate that enforces each rule in [STD-16](STD-16.md), or `review-only`. Ship a change with the gate its rule names, or say it is review-only.

| Rule | Gate |
|---|---|
| R1 | review-only |
| R2 | review-only |
| R3 | review-only |
| R4 | review-only |
| R5 | review-only |
| R6 | review-only |
| R7 | review-only |
| R8 | review-only |
| R9 | review-only |
| R10 | review-only |
| R11 | Verify the reviewed range and candidate identity. Reject a missing range, stale verdict or unresolved blocker. Accept a complete review with zero findings. |
| R12 | Exercise each supported verification path with a matching signed release and with validly signed metadata for a different tag or target. Reject missing or duplicate identities and altered bytes. Verify that refusal leaves the previous installation intact and runs no candidate code. |

---
type: pattern
summary: "Choose implementations and lifetimes where the application assembles an operation."
created_date: 2026-12-19
updated_date: 2026-12-19
last_validated: 2026-12-19
---

# Composition root

A composition root is the place where the application selects concrete implementations and connects them. Follow the constructors from external resources to the operation. Follow the operation itself to understand decisions.

## Where the responsibilities sit

| Location | Responsibility in a head check |
| --- | --- |
| Composition | Bind the authorized forge adapter to the repository and lend it to the check. |
| Request adapter | Decode the number and expected commit, call the check and translate its result. |
| Head check | Compare the observed and expected commits. Propagate read failures. |
| Delivery policy | Decide what a mismatch or failed observation means for the workflow. |

Keep the caller's existing authority, audit and quota context when constructing a reader. A nested call should reuse the supplied capabilities. Opening another default client can silently discard a test double or the original caller's restrictions.

## One operation, two construction sites

Using [the injected head reader](dependency_injection.md), production wiring reduces to one line once the authenticated adapter exists.

```rust
let check = HeadCheck::new(&forge);
```

A test fixture can assemble the same operation around a deterministic reader. In this example the fixture owns the reader for the entire call. The assertions belong to the test.

```rust
struct FixtureReader(Result<&'static str, &'static str>);

impl HeadReader for FixtureReader {
    type Error = &'static str;

    fn head(&self, _: u64) -> Result<String, Self::Error> {
        self.0.map(str::to_owned)
    }
}

for (observation, expected) in [
    (Ok("abc"), Ok(true)),
    (Ok("def"), Ok(false)),
    (Err("unavailable"), Err("unavailable")),
] {
    let forge = FixtureReader(observation);
    let check = HeadCheck::new(&forge);
    assert_eq!(check.matches(42, "abc"), expected);
}
```

The short strings stand in for validated commit IDs. This example checks the comparison and error contract. Production tests should also verify repository selection, request identity and authorization at the [public boundary](test_strategy.md).

## Choose the lifetime before choosing the container

- **One request.** Construct owned adapters first and borrow them in dependent operations. Keep both in the caller's scope. Returning a value that borrows a local adapter would outlive its owner.
- **One workspace.** Share an expensive resource only within the workspace that configured it. Open it lazily if most requests never use it.
- **One run.** Bind the run identity once. Reuse it for nested operations and discard run-specific handles when the run ends.

[Orbit Core's workspace composition](../../crates/orbit-core/src/composition/core/mod.rs) illustrates this distinction. A ready run is reused. A lazy workspace opens stored state, then builds the host and run as needed. A request for stored state alone usually avoids opening a run. Startup maintenance can require one.

For a larger example, see [the proposed VCS wiring](../design/vcs-domain/2_design.md#construction-and-injection). The [module hierarchy](module_hierarchy.md) still governs who may use each collaborator. Wiring a callback that invokes a forbidden dependency would defeat that boundary.

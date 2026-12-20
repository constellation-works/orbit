---
type: pattern
summary: "Give an operation the capabilities it uses and pass request data separately."
created_date: 2026-12-19
updated_date: 2026-12-19
last_validated: 2026-12-19
---

# Dependency injection

If a reviewer has to read a method body to discover which external systems it can call, inspect the constructor. A caller can supply a small capability directly. The constructor then tells the reader what the operation can do before any request arrives.

## Separate a collaborator from a request

Suppose a worker needs to check that a pull request still points at the expected commit. The forge reader can serve many checks. The pull request number and expected head belong to one check. This simplified example assumes a reader bound to one repository and already validated commit IDs.

```rust
pub(crate) trait HeadReader {
    type Error;
    fn head(&self, number: u64) -> Result<String, Self::Error>;
}

pub(crate) struct HeadCheck<'a, R: HeadReader + ?Sized> {
    reader: &'a R,
}

impl<'a, R: HeadReader + ?Sized> HeadCheck<'a, R> {
    pub(crate) fn new(reader: &'a R) -> Self {
        Self { reader }
    }

    pub(crate) fn matches(&self, number: u64, expected: &str) -> Result<bool, R::Error> {
        Ok(self.reader.head(number)? == expected)
    }
}
```

The reader can observe a head. It has no merge operation. A different head returns `Ok(false)`. A failed read propagates the original error. A match establishes one fact and grants no authority to merge.

## Choose the smallest useful interface

| Situation | Choice |
| --- | --- |
| A concrete collaborator already expresses the required capability | Borrow the concrete type. Keep internal business logic real in tests. |
| An external effect needs a substitute | Define the trait beside the caller. Implement it in an adapter using the existing audited path. |
| A capability serves one operation on a larger type | Pass it to that method. Keep it out of unrelated constructors. |
| Implementations are selected at runtime | Borrow a trait object such as `&dyn HeadReader<Error = OrbitError>` with the associated type fixed. |
| Work outlives its caller | Give the worker an owned handle. Use shared ownership only when independent owners actually share it. |

A pure comparison already has all its inputs. It needs no reader, container or new service type. If a constructor accepts a registry and looks up the reader later, the dependency is still hidden.

## In Orbit

[TaskPrForge](../../crates/orbit-runtime/src/host/forge/forge_type.rs) represents an existing external capability. [Host injection](../../crates/orbit-runtime/src/host/probes.rs) accepts a substitute, and the [external merge fixture](../../crates/orbit-core/tests/support/external_merge_fixture.rs) supplies one. The smaller reader above illustrates how a consumer can limit its own access.

Continue with the [composition root](composition_root.md) to see how a caller supplies the reader and exercises the three outcomes. See [STD-02 §R42](../standards/STD-02-architecture-and-errors/STD-02.md) for ownership of external interfaces.

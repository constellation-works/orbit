# orbit-auth

Orbit's credential code, so one crate carries the security review. Today that is the lease listener's bearer **lease tokens** ([path-leases design §7](../../docs/design/path-leases/2_design.md#7-authority-and-authentication)).

## Rules

- **Owns:** the token format (`orbl_` + 256 random bits from `getrandom`), generation, SHA-256 hashing and lease-token checks using the shared `orbit_common::security::token` minting and constant-time comparison primitives (`token`); principals, classes, verbs, workspace scope, priority ceilings, `hard` permission and the allow-or-deny decision with typed refusals (`scope`);
  - the listener user's own SQLite store `lease-tokens.db`, its schema, forward-only migrations and audit rows, including the listener's refusals (`store`); the execution-environment check every listener-user command and the listener run first (`environment`); the listener's client-address rule, the only reader of forwarding headers (`client_address`); and its bounded keyed request limiter and coalesced rejection audits (`limiter`).
- Any Rust code that creates, hashes, checks or stores a lease token lives here. Surfaces wrap this crate (`orbit-web`'s lease listener wraps verification, the client-address rule and the limiter); none reimplements it. Path leases are not configurable [ORB-22808], so no command mints tokens today.
- Internal dependencies are `orbit-common` and `orbit-types` only: no HTTP framework, runtime handle or Orbit store. The token store is a separate file opened through `orbit_common::storage::sqlite`, never a table in Orbit's main store.
- The store is never created here. Root provisions it in the listener user's `0700` Orbit home; a user without one is refused with how to run as the listener user. Opening refuses a store or home other users can access or own.
- STD-05: a secret appears once, in the mint result. Never put it, or its hash, in an error, log, audit row or `Debug` output; `LeaseTokenSecret` has no `Display` and a redacting `Debug`. The `orbl_` pattern in `orbit_common::security::redaction` is the backstop, not the control.
- Schema changes append to `store::schema::MIGRATIONS`; never edit a shipped entry.
- What each module owns: [architecture page](../../docs/architecture/orbit-auth.md#ownership-by-module).

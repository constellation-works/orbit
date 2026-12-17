---
type: pattern
summary: "Command Pattern"
last_validated: 2026-12-08
created_date: 2026-05-11
---
# Command Pattern

In this codebase, Command = the `Tool` trait at `crates/orbit-tools/src/tool.rs`:

```rust
pub trait Tool: Send + Sync {
    fn schema(&self) -> ToolSchema;
    fn input_schema(&self) -> Option<Value> { None }
    fn declared_id_route(&self) -> McpIdRouteDeclaration {
        McpIdRouteDeclaration::Unspecified
    }
    fn input_aliases(&self) -> Vec<(&'static str, &'static str)> {
        Vec::new()
    }
    fn execution_kind(&self) -> ToolExecutionKind { ToolExecutionKind::Mutating }
    fn execute_with_input_check(
        &self,
        ctx: &ToolContext,
        input: Value,
        check: &dyn Fn(&Value) -> Result<(), OrbitError>,
    ) -> Result<Value, OrbitError> {
        check(&input)?;
        self.execute(ctx, input)
    }
    fn execute(&self, ctx: &ToolContext, input: Value) -> Result<Value, OrbitError>;
}
```

`ToolRegistry::register_entry` in `crates/orbit-tools/src/registry.rs` stores `Arc<dyn Tool>` keyed by `ToolSchema::name`. Adding a tool means: writing a struct, `impl Tool`, registering in `builtin::register_builtins`. The dispatcher never changes.

## Destructive CLI confirmation

Destructive CLI commands never prompt or read stdin. New irreversible single actions expose
`--confirm` and refuse before mutation when it is absent. A migration or bulk
cleanup command is non-destructive by default (report/dry-run) and uses
`--confirm` to apply. Existing spellings may remain as compatibility aliases
(`--yes` for worktree, temporary-file and deployment GC, `--apply` for audit,
runs and journal GC, and `--yes` for plugin removal). New commands must not introduce
another confirmation spelling. Reversible mutations should
instead document and test their recovery command.

Two codebase-specific shapes carry non-obvious lessons; everything else is straightforward `impl Tool`.

## Reference: host-action dispatcher (`OrbitPipelineInvokeTool`)

The most common shape in the `orbit.*` namespace. The struct declares the schema; execution delegates to an `OrbitToolHost` via an action enum. Abridged from `crates/orbit-tools/src/builtin/orbit/pipeline/invoke.rs`, with the catalog-job branch and the managed-run admission guard in `execute` elided:

```rust
pub struct OrbitPipelineInvokeTool;

impl Tool for OrbitPipelineInvokeTool {
    fn schema(&self) -> ToolSchema { /* params + identity_params() */ }

    fn execute(&self, ctx: &ToolContext, input: Value) -> Result<Value, OrbitError> {
        // Elided: early returns for `default_input` catalog runs and for managed
        // runs without a sanctioned child admission.
        super::super::execute_host_action(ctx, input, OrbitBuiltinAction::PipelineInvoke)
    }
}
```

`execute_host_action` in `crates/orbit-tools/src/builtin/orbit/dispatch.rs` resolves the caller's identity, requires a host on the context, and forwards the action, input, identity, and reservation metadata into the runtime.

Patterns to copy:

- **A new tool of this kind lands in three places.** New struct in `orbit/<area>/<verb>.rs`, new variant in `OrbitBuiltinAction`, new match arm in the host's `execute()`. The dispatcher and registry are untouched.
- **Schema in `orbit-tools`; logic in `orbit-core`.** This is the rule that keeps `orbit-tools` free of runtime / store dependencies per the architecture diagram in `ARCHITECTURE.md`. If your tool needs the task store, the activity-job engine, or sandboxed exec, it must dispatch through the host — don't pull those deps into `orbit-tools`.
- **MCP-only adapters stay in `orbit-mcp`.** Global host/workspace discovery is not a generic `ToolRegistry` command. Its schema and projection live beside MCP framing and are composed with the caller-supplied host; adding one does not add an `OrbitBuiltinAction` or Core `run_tool` arm.

---

**Not Command — same code shape, different role.** The codebase also uses
`Box<dyn Trait>` where every implementation is a parallel algorithm for the
same operation. That is Strategy, not Command: selection is by configuration,
not by a caller naming an operation. The live example is
`AgentRuntimeFactory::build` in
`crates/orbit-agent/src/runtime/factory.rs`, with provider factories producing
the configured `Box<dyn AgentRuntime>`.

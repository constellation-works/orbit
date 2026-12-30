#![expect(
    clippy::arbitrary_source_item_ordering,
    reason = "macro re-export must follow its definition"
)]

/// Declares one `gh` tool. `execution_kind` is required: every tool states
/// whether it only reads (`ReadOnly`) or may change something (`Mutating`), so
/// a new tool cannot inherit the fail-closed default by omission.
macro_rules! gh_tool {
    (
        $vis:vis struct $name:ident;
        name: $tool_name:expr;
        description: $description:expr;
        parameters: [$($param:expr),* $(,)?];
        execution_kind: $kind:ident;
        request: |$request_ctx:ident, $request_input:ident| $request:block
        response: |$response_ctx:ident, $response_input:ident, $result:ident| $response:block
    ) => {
        $vis struct $name;

        impl $name {
            /// The `gh` request this tool executes for `input` under `ctx`.
            pub(crate) fn exec_request(
                &self,
                ctx: &crate::ToolContext,
                input: &serde_json::Value,
            ) -> Result<orbit_exec::ExecRequest, orbit_common::OrbitError> {
                let $request_ctx = ctx;
                let $request_input = input;
                $request
            }
        }

        impl crate::Tool for $name {
            fn schema(&self) -> orbit_types::tool::ToolSchema {
                crate::builtin::github::gh_schema($tool_name, $description, vec![$($param),*])
            }

            fn execution_kind(&self) -> crate::ToolExecutionKind {
                crate::ToolExecutionKind::$kind
            }

            fn execute(
                &self,
                ctx: &crate::ToolContext,
                input: serde_json::Value,
            ) -> Result<serde_json::Value, orbit_common::OrbitError> {
                let req = self.exec_request(ctx, &input)?;
                let exec_result = crate::github_quota::run_gh_request(
                    &ctx.env, crate::builtin::github::quota_caller(ctx),
                    &req,
                )?;
                let $response_ctx = ctx;
                let $response_input = &input;
                let $result = &exec_result;
                $response
            }
        }
    };
    (
        $vis:vis struct $name:ident;
        name: $tool_name:expr;
        description: $description:expr;
        parameters: [$($param:expr),* $(,)?];
        execution_kind: $kind:ident;
        execute: |$execute_ctx:ident, $execute_input:ident| $execute:block
    ) => {
        $vis struct $name;

        impl crate::Tool for $name {
            fn schema(&self) -> orbit_types::tool::ToolSchema {
                crate::builtin::github::gh_schema($tool_name, $description, vec![$($param),*])
            }

            fn execution_kind(&self) -> crate::ToolExecutionKind {
                crate::ToolExecutionKind::$kind
            }

            fn execute(
                &self,
                ctx: &crate::ToolContext,
                input: serde_json::Value,
            ) -> Result<serde_json::Value, orbit_common::OrbitError> {
                let $execute_ctx = ctx;
                let $execute_input = input;
                $execute
            }
        }
    };
}

pub(in crate::builtin::github) use gh_tool;

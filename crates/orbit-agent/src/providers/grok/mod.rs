mod grok_cli;
mod grok_output;
mod grok_runtime;

pub(crate) use grok_output::{
    normalize_grok_stdout, project_grok_response, recorded_grok_tool_calls,
};
pub(crate) use grok_runtime::GrokFactory;

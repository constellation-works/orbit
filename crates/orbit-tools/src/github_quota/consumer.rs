//! Which consumer a `gh` request's quota spend is attributed to.
//!
//! The record counts every admitted read under a label made of its caller
//! class and the request's shape: the `gh` subcommand and action, or for
//! `gh api` the method and the endpoint with its owner, repository, numbers,
//! commit SHAs, branch names and paths replaced by placeholders. Calls to one
//! endpoint from one class therefore share a label however many pull requests,
//! runs or commits they read, so the record shows which call site spent the
//! window's quota.

use orbit_exec::ExecRequest;

use super::GithubCaller;

/// The longest label the record keeps.
const MAX_LABEL_CHARS: usize = 120;

/// The consumer `caller`'s `request` is counted under, such as
/// `delivery api GET repos/{owner}/{repo}/pulls/{n}` or `agent run view`.
pub(crate) fn request_consumer(caller: GithubCaller, request: &ExecRequest) -> String {
    let mut args = request.args.iter().map(String::as_str);
    let shape = match args.next() {
        Some("api") => api_shape(&args.collect::<Vec<_>>()),
        Some(command) => match args.next().filter(|action| !action.starts_with('-')) {
            Some(action) => format!("{command} {action}"),
            None => command.to_string(),
        },
        None => "gh".to_string(),
    };
    let label = format!("{} {shape}", caller.as_str());
    label.chars().take(MAX_LABEL_CHARS).collect()
}

/// `METHOD endpoint` for the arguments after `gh api`.
fn api_shape(args: &[&str]) -> String {
    let mut method = None;
    let mut endpoint = None;
    let mut has_fields = false;
    let mut index = 0;
    while let Some(arg) = args.get(index) {
        match *arg {
            "-X" | "--method" => {
                method = args.get(index + 1).map(|value| value.to_ascii_uppercase());
                index += 1;
            }
            "-f" | "-F" | "--field" | "--raw-field" | "--input" => {
                has_fields = true;
                index += 1;
            }
            // Flags whose value is a separate argument.
            "-H" | "--header" | "-q" | "--jq" | "-t" | "--template" | "--hostname" | "--cache"
            | "-p" | "--preview" => index += 1,
            flag if flag.starts_with('-') => {
                if flag.starts_with("--method=") {
                    method = flag
                        .split_once('=')
                        .map(|(_, value)| value.to_ascii_uppercase());
                }
            }
            value if endpoint.is_none() => endpoint = Some(value),
            _ => {}
        }
        index += 1;
    }
    // `gh api` posts once any field is given without an explicit method.
    let method = method.unwrap_or_else(|| if has_fields { "POST" } else { "GET" }.to_string());
    match endpoint {
        Some(endpoint) if endpoint.trim_start_matches('/') == "graphql" => {
            "api graphql".to_string()
        }
        Some(endpoint) => format!("api {method} {}", endpoint_shape(endpoint)),
        None => format!("api {method}"),
    }
}

/// `endpoint` without its query and with every identifier replaced.
fn endpoint_shape(endpoint: &str) -> String {
    let path = endpoint
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_start_matches('/');
    let mut shaped = Vec::new();
    let mut segments = path.split('/');
    while let Some(segment) = segments.next() {
        let previous = shaped.last().copied();
        let placeholder = match previous {
            // `repos/<owner>/<repo>`: the two segments after `repos`.
            Some("repos") => Some("{owner}"),
            Some("{owner}") if shaped.len() >= 2 && shaped[shaped.len() - 2] == "repos" => {
                Some("{repo}")
            }
            // Everything after these is one branch name or file path.
            Some("contents" | "heads" | "branches" | "ref" | "refs") => {
                segments.by_ref().for_each(drop);
                Some(if previous == Some("contents") {
                    "{path}"
                } else {
                    "{ref}"
                })
            }
            Some("compare") => Some("{range}"),
            _ => None,
        };
        let shape = placeholder.unwrap_or_else(|| identifier_shape(segment));
        shaped.push(shape);
    }
    shaped.join("/")
}

/// `{n}` for a number, `{sha}` for a commit SHA, else the segment itself.
fn identifier_shape(segment: &str) -> &str {
    if !segment.is_empty() && segment.bytes().all(|byte| byte.is_ascii_digit()) {
        return "{n}";
    }
    let is_sha = (7..=64).contains(&segment.len())
        && segment.bytes().all(|byte| byte.is_ascii_hexdigit())
        && segment.bytes().any(|byte| byte.is_ascii_digit());
    if is_sha { "{sha}" } else { segment }
}

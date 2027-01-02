//! The one reading of a `gh api` command line. What a call spends, the label it
//! is counted under, and whether it is a plain read or a merge all follow from
//! the endpoint and method found here.

/// The endpoint and method of a `gh api` command.
pub(super) struct GhApiCall<'a> {
    /// The endpoint as written, or `None` when the command names none.
    pub(super) endpoint: Option<&'a str>,
    /// The upper-case HTTP method `gh` sends.
    pub(super) method: String,
}

impl GhApiCall<'_> {
    /// Whether the call's endpoint is `name`, with or without a leading slash.
    pub(super) fn is_endpoint(&self, name: &str) -> bool {
        self.endpoint
            .is_some_and(|endpoint| endpoint.trim_start_matches('/') == name)
    }
}

/// What a `gh api` flag that takes a value says about the call.
enum ValueFlag {
    Method,
    /// A field or an input file: `gh` posts unless a method is given.
    Body,
    /// The value changes neither the endpoint nor the method.
    Other,
}

/// Read `args`, the arguments of `gh`, as a `gh api` call; `None` for any other
/// command. Flags follow `gh`'s own syntax: a value is the next argument or is
/// attached (`--method=PUT`, `-XPUT`), and the last method given wins.
pub(super) fn parse_gh_api_args(args: &[String]) -> Option<GhApiCall<'_>> {
    let (command, rest) = args.split_first()?;
    if command != "api" {
        return None;
    }
    let mut endpoint = None;
    let mut method = None;
    let mut has_body = false;
    let mut rest = rest.iter().map(String::as_str);
    while let Some(arg) = rest.next() {
        if arg == "--" {
            endpoint = endpoint.or_else(|| rest.next());
            break;
        }
        let Some((flag, attached)) = split_flag(arg) else {
            endpoint = endpoint.or(Some(arg));
            continue;
        };
        let Some(kind) = value_flag(flag) else {
            continue;
        };
        let value = attached.or_else(|| rest.next());
        match kind {
            ValueFlag::Method => method = value.map(str::to_ascii_uppercase),
            ValueFlag::Body => has_body = true,
            ValueFlag::Other => {}
        }
    }
    let method = method.unwrap_or_else(|| if has_body { "POST" } else { "GET" }.to_string());
    Some(GhApiCall { endpoint, method })
}

/// `arg` as a flag name and its attached value, or `None` when it is not a
/// flag. A shorthand is named by its letter alone.
fn split_flag(arg: &str) -> Option<(&str, Option<&str>)> {
    if arg.starts_with("--") {
        return Some(match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg, None),
        });
    }
    let letters = arg.strip_prefix('-').filter(|rest| !rest.is_empty())?;
    // `-i` takes no value, so another shorthand may follow it: `-iXPUT`.
    let letters = letters.trim_start_matches('i');
    let name_len = letters.chars().next().map_or(0, char::len_utf8);
    let (name, value) = letters.split_at(name_len);
    let value = value.strip_prefix('=').unwrap_or(value);
    Some((name, (!value.is_empty()).then_some(value)))
}

/// The kind of value `flag` takes, or `None` when it takes none.
fn value_flag(flag: &str) -> Option<ValueFlag> {
    match flag {
        "X" | "--method" => Some(ValueFlag::Method),
        "f" | "F" | "--field" | "--raw-field" | "--input" => Some(ValueFlag::Body),
        "H" | "--header" | "q" | "--jq" | "t" | "--template" | "--hostname" | "--cache" | "p"
        | "--preview" => Some(ValueFlag::Other),
        _ => None,
    }
}

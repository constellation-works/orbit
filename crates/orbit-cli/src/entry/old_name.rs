//! Command names that moved: an old name runs the new command for one release.
//!
//! [`rewrite`] is asked only after the built-in tree refused argv, so a current
//! command never reaches it, and an old name is in no help page or completion.

use clap::Command;
use std::ffi::OsString;

// Each entry leaves with the release after the one that ships it.
const OLD_NAMES: &[(&[&str], Move)] = &[
    // compat-until: 2027-01-28 (ORB-42692)
    (&["job", "run"], Move::Path(&["run", "job"])),
    // compat-until: 2027-01-28 (ORB-42692)
    (&["routine", "init"], Move::ClockInstall),
    // compat-until: 2027-01-28 (ORB-42692)
    (&["clock", "pause"], Move::Path(&["clock", "disable"])),
    // compat-until: 2027-01-28 (ORB-42692)
    (
        &["experiment", "create"],
        Move::Path(&["experiment", "add"]),
    ),
    // compat-until: 2027-01-28 (ORB-42692)
    (
        &["experiment", "delete"],
        Move::Path(&["experiment", "remove"]),
    ),
    // compat-until: 2027-01-28 (ORB-42692)
    (
        &["auto-task", "delete"],
        Move::Path(&["auto-task", "remove"]),
    ),
    // compat-until: 2027-01-28 (ORB-42692)
    (&["auto-task", "toggle"], Move::AutoTaskState),
    // compat-until: 2027-01-28 (ORB-42692)
    (&["agents"], Move::Path(&["agent"])),
    // compat-until: 2027-01-28 (ORB-42692)
    (&["log", "tail"], Move::Path(&["log"])),
    // compat-until: 2027-02-01 (ORB-44845), removed at 1.0 with ORB-38957
    (&["act"], Move::Path(&["decision", "act"])),
    // compat-until: 2027-02-01 (ORB-44845), removed at 1.0 with ORB-38957
    (
        &["decision", "council-report"],
        Move::Path(&["decision", "council", "report"]),
    ),
];

/// How the words after an old command path become the new command's.
#[derive(Clone, Copy)]
enum Move {
    /// Only the path changes.
    Path(&'static [&'static str]),
    /// `routine init [--install-clock]`: without the flag it installed nothing.
    ClockInstall,
    /// `auto-task toggle NAME on|off`: the state names the command.
    AutoTaskState,
}

/// An old command line in the new command's words.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Renamed {
    pub args: Vec<OsString>,
    /// The one warning the caller prints.
    pub warning: String,
}

/// Rewrite `args` when their command path is an old name. `root` supplies its
/// options, which may stand before, between or after the path's words.
///
/// `auto-task toggle` without a readable `on` or `off` is not rewritten: no
/// command may be guessed for it.
pub(super) fn rewrite(root: &Command, args: &[OsString]) -> Option<Renamed> {
    let (words, path_limit) = positions(root, args);
    let (old, change) = OLD_NAMES.iter().find(|(old, _)| {
        words.len() >= old.len()
            && words[old.len() - 1] < path_limit
            && old.iter().zip(&words).all(|(word, at)| args[*at] == *word)
    })?;
    let after_path = &words[old.len()..];
    let mut dropped = words[..old.len()].to_vec();
    let mut new: Vec<&str> = Vec::new();
    match change {
        Move::Path(path) => new.extend(*path),
        Move::ClockInstall => {
            new.extend(["clock", "install"]);
            match options(args).position(|arg| arg == "--install-clock") {
                Some(at) => dropped.push(at),
                None => new.push("--dry-run"),
            }
        }
        Move::AutoTaskState => {
            let help = options(args).any(|arg| arg == "--help" || arg == "-h");
            let state = after_path.get(1).copied();
            new.push("auto-task");
            new.push(match state.map(|at| args[at].to_str()) {
                Some(Some("on")) => "enable",
                Some(Some("off")) => "disable",
                _ if help => "enable",
                _ => return None,
            });
            dropped.extend(state);
        }
    }
    let new_name = format!("orbit {}", new.join(" "));
    // The new path takes the place of the old path's last word, so a `--` or a
    // global option typed around it keeps its side.
    let path_end = words[old.len() - 1];
    let mut rewritten = Vec::with_capacity(args.len() + 1);
    for (at, arg) in args.iter().enumerate() {
        if at == path_end {
            rewritten.extend(new.iter().map(OsString::from));
        } else if !dropped.contains(&at) {
            rewritten.push(arg.clone());
        }
    }
    Some(Renamed {
        args: rewritten,
        warning: format!(
            "`orbit {}` is now `{new_name}`; the old name goes away in the next release",
            old.join(" ")
        ),
    })
}

/// The words of argv that a bare `--` does not make positional.
fn options(args: &[OsString]) -> impl Iterator<Item = &OsString> {
    args.iter().take_while(|arg| *arg != "--")
}

/// Where the words that are neither options nor a global option's value stand,
/// and where a command path must end: at the first option the root does not
/// have, since the word after it may be its value.
fn positions(root: &Command, args: &[OsString]) -> (Vec<usize>, usize) {
    // Every level accepts the root's options, so all of them may stand in a path.
    let root_option = |arg: &str| {
        let long = arg.split_once('=').map_or(arg, |(long, _)| long);
        root.get_arguments().find(|known| {
            known
                .get_long()
                .is_some_and(|name| long == format!("--{name}"))
        })
    };
    let mut words = Vec::new();
    let mut path_limit = args.len();
    let mut only_words = false;
    let mut at = 1;
    while at < args.len() {
        let arg = args[at].to_string_lossy();
        if only_words || !arg.starts_with('-') || arg == "-" {
            words.push(at);
        } else if arg == "--" {
            only_words = true;
            path_limit = path_limit.min(at);
        } else if let Some(option) = root_option(&arg) {
            at += usize::from(option.get_action().takes_values() && !arg.contains('='));
        } else {
            path_limit = path_limit.min(at);
        }
        at += 1;
    }
    (words, path_limit)
}

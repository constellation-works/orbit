//! Table macros for the PR landing scenarios. Declared with `#[macro_use]` before the
//! scenario support modules, so each of them and the scenario file can expand these.

/// One table row per line: expands to an array of `(name, fields...)` tuples.
macro_rules! rows_by_name {
    ($($name:expr => ($($field:expr),+));+ $(;)?) => {
        [$(($name, $($field),+)),+]
    };
}

macro_rules! fields {
    ($val:expr, $ctx:expr; $($key:expr => $exp:expr),+ $(,)?) => {{
        let (val, ctx) = (&$val, $ctx);
        $(assert_eq!(val[$key], $exp, "{ctx}: `{}`", $key);)+
    }};
}

macro_rules! has {
    ($text:expr, $ctx:expr; $($needle:expr),+ $(,)?) => {{
        let (text, ctx) = (&$text, $ctx);
        $(assert!(text.contains($needle), "{ctx}: missing {:?} in {text}", $needle);)+
    }};
}

macro_rules! lacks {
    ($text:expr, $ctx:expr; $($needle:expr),+ $(,)?) => {{
        let (text, ctx) = (&$text, $ctx);
        $(assert!(!text.contains($needle), "{ctx}: unexpected {:?} in {text}", $needle);)+
    }};
}

macro_rules! row_entry {
    (@fx $sc:ident) => {
        (
            stringify!($sc),
            (|sb: &Path| {
                let (fx, ht) = fx_host(sb);
                $sc(&fx, &ht);
            }) as fn(&Path),
        )
    };
    (@fx_sb $sc:ident) => {
        (
            stringify!($sc),
            (|sb: &Path| {
                let (fx, ht) = fx_host(sb);
                $sc(sb, &fx, &ht);
            }) as fn(&Path),
        )
    };
    (@open $sc:ident) => {
        (
            stringify!($sc),
            (|sb: &Path| {
                let (fx, ht) = fx_open_review(sb);
                $sc(&fx, &ht);
            }) as fn(&Path),
        )
    };
    (@batch $sc:ident) => {
        (
            stringify!($sc),
            (|sb: &Path| {
                let (fx, ht) = fx_approved_batch(sb);
                $sc(&fx, &ht);
            }) as fn(&Path),
        )
    };
    (@gate $sc:ident) => {
        (
            stringify!($sc),
            (|sb: &Path| {
                let (fx, ht, gt) = fx_host_gate(sb);
                $sc(&fx, &ht, &gt);
            }) as fn(&Path),
        )
    };
    ($sc:ident) => {
        (stringify!($sc), $sc as fn(&Path))
    };
}

macro_rules! scenario_rows {
    ($($(@$tag:ident)? $sc:ident),+ $(,)?) => {
        [$(row_entry!($(@$tag)? $sc)),+]
    };
}

// Wrapper tables: each `#[test]` runs its scenarios in one isolated child (see `isolated`);
// scenario names double as their row names.
macro_rules! container_groups {
    ($($name:ident => [$($(@$tag:ident)? $sc:ident),+ $(,)?]),+ $(,)?) => { $(
        fn $name(sandbox: &Path) { run_rows(sandbox, &scenario_rows![$($(@$tag)? $sc),+]); }
    )+ };
}

macro_rules! test_groups {
    ($($name:ident => [$($(@$tag:ident)? $sc:ident),+ $(,)?]),+ $(,)?) => { $(
        #[test]
        fn $name() {
            isolated(stringify!($name), |sandbox| {
                run_rows(sandbox, &scenario_rows![$($(@$tag)? $sc),+]);
            });
        }
    )+ };
}

macro_rules! row_groups {
    ($runner:ident; $($name:ident => [$($row:literal),+]),+ $(,)?) => { $(
        fn $name(_sandbox: &Path) { $runner(stringify!($name), &[$($row),+]); }
    )+ };
    (test $runner:ident; $($name:ident => [$($row:literal),+]),+ $(,)?) => { $(
        #[test]
        fn $name() { $runner(stringify!($name), &[$($row),+]); }
    )+ };
}

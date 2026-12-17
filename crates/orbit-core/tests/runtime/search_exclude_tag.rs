//! `exclude_tag` on the shared search: exact and namespace drops, composition
//! with `tag`, invalid input, friction listings and decision-only searches.
//! `tag` on friction searches matches tags stored in non-ASCII case the same
//! way `exclude_tag` does.

use orbit_common::OrbitError;
use orbit_core::app::search::{
    Command, GlobalSearchKind, GlobalSearchParams, Outcome, SearchRequest,
};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::Run;
use orbit_core::runtime::stored::friction::WorkspaceFrictions as FrictionStore;
use orbit_store::contract::FrictionAddParams;
use tempfile::TempDir;

const TERM: &str = "quasarbeacon";

/// Friction tags as the store keeps them: non-ASCII letters keep their case.
const FRICTION_TAGS: [&[&str]; 7] = [
    &["Équipe"],
    &["É:x"],
    &["tooling"],
    &["Équipe", "tooling"],
    &[],
    &["É:y", "docs"],
    &["Équipe"],
];

/// Friction tags with a word-final capital sigma. `str::to_lowercase` writes
/// it `ς` at a word end, while per-character folding writes `σ` everywhere.
const GREEK_FRICTION_TAGS: [&[&str]; 4] = [&[], &["AΣ"], &["ΟΔΟΣ"], &["AΣ:x"]];

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| (*value).to_string()).collect()
}

fn runtime(root: &TempDir) -> Run {
    orbit_core::composition::from_roots(
        &root.path().join("global"),
        &root.path().join("repo/.orbit"),
    )
    .unwrap()
}

/// One task per tag set, all sharing [`TERM`] in the title.
fn add_tasks(runtime: &Run, tag_sets: &[&[&str]]) {
    for (index, tags) in tag_sets.iter().enumerate() {
        task::add_task(
            runtime,
            TaskAddParams {
                title: format!("{TERM} task {index}"),
                description: "Exclude-tag fixture".into(),
                tags: strings(tags),
                ..Default::default()
            },
        )
        .unwrap();
    }
}

fn search(
    runtime: &Run,
    kind: GlobalSearchKind,
    tags: &[&str],
    exclude_tags: &[&str],
) -> Result<Vec<String>, OrbitError> {
    let response = orbit_core::app::search::global_search(
        runtime,
        GlobalSearchParams {
            query: Some(TERM.into()),
            kind,
            limit: 50,
            tags: strings(tags),
            exclude_tags: strings(exclude_tags),
            ..Default::default()
        },
    )?;
    let mut titles: Vec<String> = response
        .results
        .into_iter()
        .filter_map(|hit| hit.title)
        .map(|title| title.trim_start_matches("[auto-task] ").to_string())
        .collect();
    titles.sort();
    Ok(titles)
}

fn titles(indexes: &[usize]) -> Vec<String> {
    indexes
        .iter()
        .map(|index| format!("{TERM} task {index}"))
        .collect()
}

#[test]
fn exclude_tag_drops_namespaces_and_exact_tags_case_insensitively() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime(&root);
    // 0 untagged, 1 auto-task namespace, 2 exactly `design`, 3 `design-sync`.
    add_tasks(
        &runtime,
        &[
            &[],
            &["auto-task:design-sync"],
            &["Design"],
            &["design-sync"],
        ],
    );
    let task = GlobalSearchKind::Task;

    assert_eq!(
        search(&runtime, task, &[], &[]).unwrap(),
        titles(&[0, 1, 2, 3])
    );
    assert_eq!(
        search(&runtime, task, &[], &["AUTO-TASK:*"]).unwrap(),
        titles(&[0, 2, 3]),
        "a namespace entry drops its tags and keeps the untagged task"
    );
    assert_eq!(
        search(&runtime, task, &[], &["design"]).unwrap(),
        titles(&[0, 1, 3]),
        "an exact entry drops only that tag, whatever its case, not `design-sync`"
    );
    assert_eq!(
        search(
            &runtime,
            GlobalSearchKind::All,
            &[],
            &["auto-task:*", "design"]
        )
        .unwrap(),
        titles(&[0, 3]),
        "entries combine, and `all` applies them to tasks"
    );
}

#[test]
fn exclude_tag_composes_with_tag_and_refuses_contradictions() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime(&root);
    // 0 relevant, 1 relevant + noisy, 2 noisy only.
    add_tasks(
        &runtime,
        &[&["relevant"], &["relevant", "noisy"], &["noisy"]],
    );
    let task = GlobalSearchKind::Task;

    assert_eq!(
        search(&runtime, task, &["relevant"], &["noisy"]).unwrap(),
        titles(&[0]),
        "a hit carries every `tag` and none of `exclude_tag`"
    );
    for (tags, exclude, shown) in [
        (&["Relevant"][..], &["relevant"][..], "relevant"),
        (&["auto-task:x"][..], &["auto-task:*"][..], "auto-task:x"),
    ] {
        let error = search(&runtime, task, tags, exclude).unwrap_err();
        assert!(
            matches!(&error, OrbitError::InvalidInput(message)
                if message.contains(shown) && message.contains("`exclude_tag`")),
            "a tag required and dropped at once is invalid input: {error}"
        );
    }
}

#[test]
fn exclude_tag_folds_non_ascii_case_like_stored_tags() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime(&root);
    // 0 untagged, 1 stored as `équipe`, 2 stored as `é:x`.
    add_tasks(&runtime, &[&[], &["Équipe"], &["É:x"]]);
    let task = GlobalSearchKind::Task;

    for entry in ["Équipe", "équipe"] {
        assert_eq!(
            search(&runtime, task, &[], &[entry]).unwrap(),
            titles(&[0, 2]),
            "`{entry}` drops the task whose tag was stored lowercase"
        );
    }
    for entry in ["É:*", "é:*"] {
        assert_eq!(
            search(&runtime, task, &[], &[entry]).unwrap(),
            titles(&[0, 1]),
            "`{entry}` drops the namespace whatever its case"
        );
    }
    for (tags, exclude) in [
        (&["Équipe"][..], &["équipe"][..]),
        (&["équipe"][..], &["Équipe"][..]),
        (&["É:x"][..], &["é:*"][..]),
    ] {
        let error = search(&runtime, task, tags, exclude).unwrap_err();
        assert!(
            matches!(&error, OrbitError::InvalidInput(message)
                if message.contains("`exclude_tag`")),
            "requiring and dropping equivalent spellings is invalid input: {error}"
        );
    }
}

#[test]
fn exclude_tag_refuses_invalid_entries_naming_the_accepted_forms() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime(&root);
    add_tasks(&runtime, &[&[]]);
    for entry in ["*", "", "  ", "auto-task*", "*:*", ":*", "a*b", "a:*:*"] {
        let error = search(&runtime, GlobalSearchKind::Task, &[], &[entry]).unwrap_err();
        assert!(
            matches!(&error, OrbitError::InvalidInput(message)
                if message.contains("exact tag such as `design`")
                    && message.contains("namespace such as `auto-task:*`")),
            "entry {entry:?}: {error}"
        );
    }
}

#[test]
fn friction_listing_honors_exclude_tag_and_decision_search_is_unaffected() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime(&root);
    let store = FrictionStore::open(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
        orbit_core::runtime::data_root(runtime.base()).join("frictions"),
    )
    .unwrap();
    let tag_sets: [&[&str]; 3] = [&[], &["Docs"], &["tooling"]];
    for (index, tags) in tag_sets.iter().enumerate() {
        store
            .add(FrictionAddParams {
                actor: None,
                model: "codex".into(),
                title: Some(format!("{TERM} task {index}")),
                body: format!("Friction body {index}"),
                tags: strings(tags),
                status: orbit_types::record::FrictionStatus::Open,
                during_task: None,
                applicable_workspace_ids: Vec::new(),
                created_at: chrono::DateTime::from_timestamp(1_800_000_000 + index as i64, 0)
                    .unwrap(),
            })
            .unwrap();
    }
    let friction = GlobalSearchKind::Friction;
    assert_eq!(
        search(&runtime, friction, &[], &["DOCS"]).unwrap(),
        titles(&[0, 2])
    );
    assert_eq!(
        search(&runtime, friction, &[], &["auto-task:*"]).unwrap(),
        titles(&[0, 1, 2]),
        "a namespace no record carries drops nothing"
    );
    assert!(
        search(&runtime, friction, &["tooling"], &["tooling"]).is_err(),
        "a contradiction is refused for frictions too"
    );
    // A tag-less listing: no query, every friction the filters admit.
    let listing = orbit_core::app::search::global_search(
        &runtime,
        GlobalSearchParams {
            kind: friction,
            exclude_tags: strings(&["tooling"]),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(listing.results.len(), 2, "listing drops the tooling record");

    // Decision requests carry no tags: the filter neither skips the branch
    // nor errors.
    let decisions = orbit_core::app::search::global_search(
        &runtime,
        GlobalSearchParams {
            query: Some(TERM.into()),
            kind: GlobalSearchKind::Decision,
            exclude_tags: strings(&["auto-task:*"]),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(decisions.skipped_kinds.is_empty(), "{:?}", decisions.notes);
    assert!(decisions.results.is_empty());
}

/// Seeds `tag_sets` under a custom taxonomy that adds the non-ASCII
/// categories, since friction tags are validated against it on write.
fn seed_frictions(runtime: &Run, tag_sets: &[&[&str]]) {
    let frictions = orbit_core::runtime::data_root(runtime.base()).join("frictions");
    std::fs::create_dir_all(&frictions).unwrap();
    std::fs::write(
        frictions.join("tags.yaml"),
        "\"Équipe\": Team friction\n\"É:x\": Accented namespace\n\"É:y\": Accented namespace\n\"AΣ\": Greek friction\n\"ΟΔΟΣ\": Greek friction\n\"AΣ:x\": Greek namespace\n",
    )
    .unwrap();
    let store = FrictionStore::open(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
        frictions,
    )
    .unwrap();
    for (index, tags) in tag_sets.iter().enumerate() {
        store
            .add(FrictionAddParams {
                actor: None,
                model: "codex".into(),
                title: Some(format!("{TERM} task {index}")),
                body: format!("Friction body {index}"),
                tags: strings(tags),
                status: orbit_types::record::FrictionStatus::Open,
                during_task: None,
                applicable_workspace_ids: Vec::new(),
                created_at: chrono::DateTime::from_timestamp(1_800_000_000 + index as i64, 0)
                    .unwrap(),
            })
            .unwrap();
    }
}

/// Titles of one page of the shared friction branch, in response order. A
/// `scope` of `shared` takes that branch, and so does any positive `offset`.
fn shared_friction(
    root: &TempDir,
    offset: usize,
    limit: usize,
    exclude_tags: &[&str],
) -> Vec<String> {
    shared_friction_tagged(root, &[], offset, limit, exclude_tags)
}

/// [`shared_friction`] that also applies a `tag` filter.
fn shared_friction_tagged(
    root: &TempDir,
    tags: &[&str],
    offset: usize,
    limit: usize,
    exclude_tags: &[&str],
) -> Vec<String> {
    let core = orbit_core::composition::core_for_command(runtime(root));
    let Outcome::DashboardSearch(response) = orbit_core::app::search::exec(
        &core,
        Command::DashboardSearch(SearchRequest {
            query: Some(TERM.into()),
            kind: GlobalSearchKind::Friction,
            limit: Some(limit),
            tags: strings(tags),
            exclude_tags: strings(exclude_tags),
            scope: Some("shared".into()),
            offset,
            ..Default::default()
        }),
    )
    .unwrap() else {
        panic!("the dashboard search answers with a dashboard response");
    };
    response
        .results
        .into_iter()
        .filter_map(|hit| hit.title)
        .collect()
}

#[test]
fn exclude_tag_folds_non_ascii_case_on_shared_friction_pages() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime(&root);
    seed_frictions(&runtime, &FRICTION_TAGS);
    // Équipe sits on 0, 3 and 6; É:* on 1 and 5; tooling on 2 and 3.
    let cases: &[(&[&str], &[usize])] = &[
        (&[], &[0, 1, 2, 3, 4, 5, 6]),
        (&["Équipe"], &[1, 2, 4, 5]),
        (&["équipe"], &[1, 2, 4, 5]),
        (&["É:*"], &[0, 2, 3, 4, 6]),
        (&["é:*"], &[0, 2, 3, 4, 6]),
        (&["É:x"], &[0, 2, 3, 4, 5, 6]),
        (&["é:x"], &[0, 2, 3, 4, 5, 6]),
        (&["TOOLING", "É:*"], &[0, 4, 6]),
        (&["Équipe", "É:*"], &[2, 4]),
    ];
    for (exclude, kept) in cases {
        let expected = titles(kept);
        assert_eq!(
            search(&runtime, GlobalSearchKind::Friction, &[], exclude).unwrap(),
            expected,
            "local search, exclude {exclude:?}"
        );
        let mut shared = shared_friction(&root, 0, 50, exclude);
        shared.sort();
        assert_eq!(shared, expected, "shared search, exclude {exclude:?}");
    }

    // Pages slice the filtered rows: a skipped row never occupies an offset.
    let exclude = &["Équipe"];
    let all = shared_friction(&root, 0, 50, exclude);
    assert_eq!(all.len(), 4);
    for offset in 0..=4 {
        for limit in 1..=3 {
            let expected: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
            assert_eq!(
                shared_friction(&root, offset, limit, exclude),
                expected,
                "offset {offset}, limit {limit} pages the filtered rows"
            );
        }
    }
}

#[test]
fn tag_filter_folds_non_ascii_case_on_local_and_shared_friction() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime(&root);
    seed_frictions(&runtime, &FRICTION_TAGS);
    // Équipe sits on 0, 3 and 6; É:x on 1; tooling on 2 and 3; É:y on 5.
    let cases: &[(&[&str], &[&str], &[usize])] = &[
        (&["Équipe"], &[], &[0, 3, 6]),
        (&["équipe"], &[], &[0, 3, 6]),
        (&["ÉQUIPE"], &[], &[0, 3, 6]),
        (&["Équipe"], &["tooling"], &[0, 6]),
        (&["É:x"], &[], &[1]),
        (&["é:x"], &[], &[1]),
        (&["É:y"], &[], &[5]),
        (&["É"], &[], &[]),
        (&["TOOLING"], &[], &[2, 3]),
        (&["Équipe", "tooling"], &[], &[3]),
        (&["équipe", "TOOLING"], &[], &[3]),
    ];
    for (tags, exclude, kept) in cases {
        let expected = titles(kept);
        assert_eq!(
            search(&runtime, GlobalSearchKind::Friction, tags, exclude).unwrap(),
            expected,
            "local search, tag {tags:?}, exclude {exclude:?}"
        );
        let mut shared = shared_friction_tagged(&root, tags, 0, 50, exclude);
        shared.sort();
        assert_eq!(
            shared, expected,
            "shared search, tag {tags:?}, exclude {exclude:?}"
        );
    }

    // Pages slice the matching rows, as they do for the exclusion above.
    let tags = &["Équipe"];
    let all = shared_friction_tagged(&root, tags, 0, 50, &[]);
    assert_eq!(all.len(), 3);
    for offset in 0..=3 {
        for limit in 1..=2 {
            let expected: Vec<String> = all.iter().skip(offset).take(limit).cloned().collect();
            assert_eq!(
                shared_friction_tagged(&root, tags, offset, limit, &[]),
                expected,
                "offset {offset}, limit {limit} pages the tagged rows"
            );
        }
    }
}

#[test]
fn exclude_tag_folds_final_sigma_on_local_and_shared_friction() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime(&root);
    seed_frictions(&runtime, &GREEK_FRICTION_TAGS);
    // 0 untagged, 1 stored `AΣ`, 2 stored `ΟΔΟΣ`, 3 stored `AΣ:x`.
    let cases: &[(&[&str], &[usize])] = &[
        (&[], &[0, 1, 2, 3]),
        (&["AΣ"], &[0, 2, 3]),
        (&["aς"], &[0, 2, 3]),
        (&["ΟΔΟΣ"], &[0, 1, 3]),
        (&["AΣ:*"], &[0, 1, 2]),
        (&["aσ:*"], &[0, 1, 2]),
    ];
    for (exclude, kept) in cases {
        let expected = titles(kept);
        assert_eq!(
            search(&runtime, GlobalSearchKind::Friction, &[], exclude).unwrap(),
            expected,
            "local search, exclude {exclude:?}"
        );
        let mut shared = shared_friction(&root, 0, 50, exclude);
        shared.sort();
        assert_eq!(shared, expected, "shared search, exclude {exclude:?}");
    }
    assert!(
        search(&runtime, GlobalSearchKind::Friction, &["AΣ:x"], &["AΣ:*"]).is_err(),
        "a `tag` the namespace drops is refused for frictions too"
    );
}

/// Task tags are stored lowercased by `str::to_lowercase`: `ΟΔΟΣ` is kept as
/// `οδος` and `AΣ` as `aς`. An exclusion spelled with capitals must still
/// find them, and so must a namespace whose `*` follows the sigma.
#[test]
fn exclude_tag_folds_final_sigma_on_task_search() {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime(&root);
    // 0 untagged, 1 `AΣ:x`, 2 `ΟΔΟΣ`, 3 `AΣ`.
    add_tasks(&runtime, &[&[], &["AΣ:x"], &["ΟΔΟΣ"], &["AΣ"]]);
    let task = GlobalSearchKind::Task;
    let cases: &[(&[&str], &[usize])] = &[
        (&["AΣ:*"], &[0, 2, 3]),
        (&["aς:*"], &[0, 2, 3]),
        (&["ΟΔΟΣ"], &[0, 1, 3]),
        (&["AΣ"], &[0, 1, 2]),
        (&["aς"], &[0, 1, 2]),
    ];
    for (exclude, kept) in cases {
        assert_eq!(
            search(&runtime, task, &[], exclude).unwrap(),
            titles(kept),
            "exclude {exclude:?}"
        );
    }
    let error = search(&runtime, task, &["AΣ:x"], &["AΣ:*"]).unwrap_err();
    assert!(
        matches!(&error, OrbitError::InvalidInput(message)
            if message.contains("`exclude_tag`")),
        "a tag required and dropped by a sigma namespace is invalid input: {error}"
    );
}

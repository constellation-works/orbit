//! Fixture state built once per test process and copied into each row.
//!
//! A [`TreeTemplate`] holds a directory tree in memory, so a template leaves
//! nothing on disk once it is built. A row writes its own copy and never
//! shares a file or handle with the template or another row. The store
//! template is a migrated global `orbit.db`: a fixture seeds each fresh global
//! root with it and skips the schema migrations that dominate a first open,
//! preserving each file's permissions before the runtime bootstraps that root.
//! Git snapshots likewise retain executable and read-only file modes. The
//! control table below proves one fixture's writes reach neither another
//! fixture nor a later row.

use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::OrbitRuntime;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const STORE: &str = "orbit.db";

/// Every directory and file under a root, by path relative to that root.
pub(crate) struct TreeTemplate {
    dirs: Vec<PathBuf>,
    files: Vec<(PathBuf, Vec<u8>, std::fs::Permissions)>,
}

impl TreeTemplate {
    /// Read `root` into memory. Templates hold plain directories and files,
    /// captured only after every process that writes `root` has exited.
    pub(crate) fn capture(root: &Path) -> Self {
        let mut template = Self {
            dirs: Vec::new(),
            files: Vec::new(),
        };
        template.read(root, Path::new(""));
        template
    }

    fn read(&mut self, root: &Path, relative: &Path) {
        let mut entries = std::fs::read_dir(root.join(relative))
            .expect("template dir")
            .map(|entry| entry.expect("template entry"))
            .collect::<Vec<_>>();
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries {
            let path = relative.join(entry.file_name());
            let kind = entry.file_type().expect("template entry type");
            if kind.is_dir() {
                self.dirs.push(path.clone());
                self.read(root, &path);
            } else {
                assert!(kind.is_file(), "template entry {path:?} is not a file");
                // A lock file means a writer, such as a detached Git
                // maintenance run, still owns the tree; every row would
                // inherit its lock, or the file vanishes mid-capture.
                assert!(
                    path.extension() != Some("lock".as_ref()),
                    "template entry {path:?} is a lock file: a process still writes the captured tree"
                );
                let bytes = std::fs::read(entry.path())
                    .unwrap_or_else(|error| panic!("template file {path:?}: {error}"));
                let permissions = entry
                    .metadata()
                    .expect("template file metadata")
                    .permissions();
                self.files.push((path, bytes, permissions));
            }
        }
    }

    /// Write a private copy of the tree under `root`.
    pub(crate) fn write(&self, root: &Path) {
        std::fs::create_dir_all(root).expect("template copy root");
        for dir in &self.dirs {
            std::fs::create_dir_all(root.join(dir)).expect("template copy dir");
        }
        for (path, bytes, permissions) in &self.files {
            let copy = root.join(path);
            std::fs::write(&copy, bytes).expect("template copy file");
            // Each root is a fresh fixture with no live readers. Apply the
            // captured mode before callers open SQLite or use the Git tree;
            // neither online repair nor the ambient umask defines this copy.
            std::fs::set_permissions(copy, permissions.clone()).expect("template copy permissions");
        }
    }
}

/// The store a fresh open migrates, read back after its last connection
/// closed. A WAL or journal file left beside it would make a byte copy
/// unsafe, so the template refuses one instead of copying it.
fn store() -> &'static TreeTemplate {
    static TEMPLATE: OnceLock<TreeTemplate> = OnceLock::new();
    TEMPLATE.get_or_init(|| {
        let dir = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
            .expect("store template dir");
        drop(
            orbit_store::Store::open(&dir.path().join(STORE)).expect("migrate the template store"),
        );
        let template = TreeTemplate::capture(dir.path());
        assert!(
            template.dirs.is_empty()
                && template
                    .files
                    .iter()
                    .map(|(path, _, _)| path.as_path())
                    .eq([Path::new(STORE)]),
            "a closed template store must leave only its database file to copy"
        );
        template
    })
}

/// Give `global` a migrated store unless it already holds one. Call it only
/// before a fixture first opens that root; a reopen keeps the row's store.
pub(crate) fn seed_store(global: &Path) {
    if !global.join(STORE).exists() {
        store().write(global);
    }
}

/// Open a fresh workspace under `root`, seeded from the template when `seeded`.
fn open(root: &Path, seeded: bool) -> OrbitRuntime {
    let global = root.join("global");
    let workspace = root.join("repo/.orbit");
    std::fs::create_dir_all(&workspace).unwrap();
    if seeded {
        seed_store(&global);
    }
    orbit_core::composition::from_roots(&global, &workspace).unwrap()
}

fn add_task(runtime: &OrbitRuntime, title: &str) -> String {
    task::add_task(
        runtime.run(),
        TaskAddParams {
            title: title.into(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
}

/// A templated store starts as a freshly migrated one does, and a task written
/// into it stays in that fixture.
fn a_templated_store_is_a_private_fresh_store() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let fresh = open(&root.path().join("fresh"), false);
    let writer_root = root.path().join("writer");
    let writer_global = writer_root.join("global");
    seed_store(&writer_global);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        assert_eq!(
            std::fs::metadata(writer_global.join(STORE))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777,
            0o600,
            "a seeded database must be private before runtime open can repair it"
        );
    }
    let writer = open(&writer_root, true);
    let sibling = open(&root.path().join("sibling"), true);
    assert_eq!(
        add_task(&writer, "Written by one fixture"),
        add_task(&fresh, "Written by an unseeded fixture"),
        "a templated store allocates the first task id a migrated store does"
    );
    assert_eq!(task::list_tasks(writer.stored()).unwrap().len(), 1);
    assert!(
        task::list_tasks(sibling.stored()).unwrap().is_empty(),
        "another fixture's templated store must not see this fixture's task"
    );
}

/// Runs after the writing row in the same child process, so it observes any
/// write that reached the shared template instead of the row's copy.
fn a_later_row_starts_from_an_unwritten_template() {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = open(root.path(), true);
    assert!(
        task::list_tasks(runtime.stored()).unwrap().is_empty(),
        "an earlier row's task reached the shared store template"
    );
}

crate::scenario_table!(
    store_template_isolation_scenarios,
    a_templated_store_is_a_private_fresh_store,
    a_later_row_starts_from_an_unwritten_template,
);

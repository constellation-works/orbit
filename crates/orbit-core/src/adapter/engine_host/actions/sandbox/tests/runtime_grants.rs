/// The host cache is reached by joining a constant segment onto an already
/// canonical runtime root, so validating the root says nothing about it.
/// These cover that descendant boundary and the directory grant built on it.
#[cfg(target_os = "linux")]
mod runtime_store_grants {
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use crate::adapter::engine_host::actions::sandbox::runtime_paths::{
        open_or_create_runtime_directory, validated_linux_runtime_descendant,
    };

    fn canonical_root(root: &Path) -> std::path::PathBuf {
        root.canonicalize().expect("canonical runtime root")
    }

    #[test]
    fn rejects_a_store_that_traverses_or_escapes_the_root() {
        let parent = tempfile::tempdir().expect("runtime parent");
        let root = parent.path().join("root");
        std::fs::create_dir_all(&root).expect("create runtime root");
        let root = canonical_root(&root);

        for relative in ["../sibling", "state/../../sibling", "/etc"] {
            assert_eq!(
                validated_linux_runtime_descendant(&root, relative).expect("validate store"),
                None,
                "`{relative}` must not resolve to a grant"
            );
        }
    }

    #[test]
    fn directory_creation_rejects_parent_replaced_after_validation() {
        let root = tempfile::tempdir().expect("runtime root");
        let outside = tempfile::tempdir().expect("outside");
        let root = canonical_root(root.path());
        std::fs::create_dir(root.join("state")).expect("state");
        let validated = validated_linux_runtime_descendant(&root, "state/logs")
            .expect("validate")
            .expect("in-root path");
        std::fs::remove_dir(root.join("state")).expect("remove state");
        symlink(outside.path(), root.join("state")).expect("replace state");

        let error = open_or_create_runtime_directory(&root, &validated)
            .expect_err("descriptor walk must reject replacement");

        assert!(error.to_string().contains("without following links"));
        assert!(!outside.path().join("logs").exists());
    }
}

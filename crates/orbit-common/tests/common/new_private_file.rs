//  `write_new_private_text` publishes a whole file or nothing, and never
//  replaces one that is already there.

fn entries(dir: &Path) -> Vec<String> {
    let mut names = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    names
}

#[test]
fn publishes_a_private_file_once_and_never_replaces_an_existing_one() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().join("state").join("marker");

    write_new_private_text(&path, "first\n").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\n");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the published file is owner-only");
    }

    let error = write_new_private_text(&path, "second\n").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first\n");

    // An existing empty file is not overwritten either: deciding what an
    // incomplete file means is the caller's.
    let empty = temp.path().join("state").join("empty");
    std::fs::File::create(&empty).unwrap();
    let error = write_new_private_text(&empty, "filled\n").unwrap_err();
    assert_eq!(error.kind(), ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(&empty).unwrap(), "");

    assert_eq!(
        entries(&temp.path().join("state")),
        ["empty", "marker"],
        "no staging sibling outlives a call, published or refused"
    );
}

#[test]
fn a_creator_that_loses_the_race_reads_the_winners_complete_file() {
    // Whatever order the creators run in, a loser's `AlreadyExists` means the
    // whole winning file is already there. A create-then-write publication
    // let a loser of the typed decisions boundary read it empty and take the
    // wrong cutoff.
    const CREATORS: usize = 4;
    let temp = TempDir::new().unwrap();
    let path = Arc::new(temp.path().join("marker"));
    let start = Arc::new(Barrier::new(CREATORS));
    let content = |index: usize| format!("creator {index}: {}\n", "x".repeat(64 * 1024));
    let outcomes = (0..CREATORS)
        .map(|index| {
            let path = Arc::clone(&path);
            let start = Arc::clone(&start);
            std::thread::spawn(move || {
                start.wait();
                match write_new_private_text(&path, &content(index)) {
                    Ok(()) => (index, true, None),
                    Err(error) => {
                        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
                        (index, false, Some(std::fs::read_to_string(&*path).unwrap()))
                    }
                }
            })
        })
        .collect::<Vec<_>>()
        .into_iter()
        .map(|creator| creator.join().unwrap())
        .collect::<Vec<_>>();

    let winners = outcomes
        .iter()
        .filter(|(_, won, _)| *won)
        .map(|(index, _, _)| *index)
        .collect::<Vec<_>>();
    assert_eq!(winners.len(), 1, "exactly one creator publishes");
    let published = content(winners[0]);
    assert_eq!(std::fs::read_to_string(&*path).unwrap(), published);
    for (index, _, observed) in outcomes.iter().filter(|(_, won, _)| !won) {
        assert_eq!(
            observed.as_deref(),
            Some(published.as_str()),
            "creator {index} lost the race and must read the complete winning file"
        );
    }
    assert_eq!(entries(temp.path()), ["marker"]);
}

#[cfg(unix)]
#[test]
fn a_directory_that_cannot_be_opened_for_sync_fails_before_anything_is_published() {
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new().unwrap();
    let dir = temp.path().join("state");
    std::fs::create_dir(&dir).unwrap();
    // Writable and searchable but not readable: a name can be published here,
    // and the directory cannot be opened.
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o300)).unwrap();
    let opened = std::fs::File::open(&dir).map(drop);

    let result = write_new_private_text(&dir.join("marker"), "content\n");

    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(opened.is_err(), "needs a user that directory modes bind, not root");
    assert_eq!(result.unwrap_err().kind(), ErrorKind::PermissionDenied);
    assert_eq!(
        entries(&dir),
        Vec::<String>::new(),
        "a write that reports failure publishes nothing"
    );
}

#[cfg(feature = "test-support")]
#[test]
fn a_sync_failure_after_publication_is_not_reported_as_a_failed_write() {
    let temp = TempDir::new().unwrap();
    let path = temp.path().canonicalize().unwrap().join("marker");
    orbit_common::fs::io::fail_next_staged_commit(path.clone(), true);

    let error = write_new_private_text(&path, "content\n").unwrap_err();

    assert!(orbit_common::fs::io::is_published_not_synced(&error), "{error}");
    assert_ne!(error.kind(), ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "content\n");
    assert_eq!(entries(temp.path()), ["marker"]);

    // A refusal that published nothing is not mistaken for one.
    let refused = write_new_private_text(&path, "other\n").unwrap_err();
    assert!(!orbit_common::fs::io::is_published_not_synced(&refused));
}

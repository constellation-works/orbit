//! Comparing installed, backup and candidate executables without loading them.
//!
//! A debug `orbit` is about 700 MB. Reading one whole into a `Vec` to compare
//! it held two or three copies at once, and one case peaked near 2 GB. An
//! [`Image`] keeps only the length and SHA-256 of a file's bytes, streamed
//! from the file, so two images are equal exactly when the bytes are.

use orbit_common::fs::generation::executable_generation;
use orbit_types::identity::sha256_hex;
use std::fs;
use std::path::Path;

/// The length and SHA-256 of a file's bytes.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Image {
    len: u64,
    sha256: String,
}

impl Image {
    /// The image of the file at `path`, hashed in chunks.
    pub(super) fn of(path: &Path) -> Self {
        let len = fs::metadata(path)
            .unwrap_or_else(|error| panic!("image metadata {}: {error}", path.display()))
            .len();
        let sha256 = executable_generation(path)
            .unwrap_or_else(|error| panic!("image digest {}: {error:?}", path.display()));
        Self { len, sha256 }
    }

    /// The image of `bytes`, for a fixture held in memory.
    pub(super) fn of_bytes(bytes: &[u8]) -> Self {
        Self {
            len: bytes.len() as u64,
            sha256: sha256_hex(bytes),
        }
    }
}

/// Whether the file at `path` holds exactly `expected`. The length is checked
/// first, so a polled file of another size, such as a multi-megabyte image
/// checked against a small script, costs one stat.
pub(super) fn holds(path: &Path, expected: &[u8]) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.len() == expected.len() as u64)
        && Image::of(path) == Image::of_bytes(expected)
}

#[test]
fn an_image_detects_a_single_changed_byte_past_the_first_chunk() {
    let directory = tempfile::tempdir().expect("image fixture directory");
    let original = directory.path().join("original");
    let equal = directory.path().join("equal");
    let changed = directory.path().join("changed");
    // Larger than one hashing chunk, so the difference is read after the first chunk.
    let bytes: Vec<u8> = (0..200_000u32).map(|index| (index % 251) as u8).collect();
    let mut changed_bytes = bytes.clone();
    *changed_bytes.last_mut().expect("last byte") ^= 1;
    fs::write(&original, &bytes).expect("write original");
    fs::copy(&original, &equal).expect("copy original");
    fs::write(&changed, &changed_bytes).expect("write changed");

    assert_eq!(
        Image::of(&equal),
        Image::of(&original),
        "identical bytes must compare equal"
    );
    assert!(holds(&equal, &bytes), "identical bytes must be held");
    assert_ne!(
        Image::of(&changed),
        Image::of(&original),
        "one changed byte must not compare equal"
    );
    assert!(
        !holds(&changed, &bytes),
        "one changed byte must not be held"
    );
}

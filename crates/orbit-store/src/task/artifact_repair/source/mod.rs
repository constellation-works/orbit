//! Open recovery sources and match their verified bytes against missing blobs.

mod non_unix;
mod scan;
#[cfg(unix)]
mod unix;

use std::collections::BTreeMap;
#[cfg(unix)]
use std::fs::File;
use std::path::PathBuf;

#[cfg(unix)]
use scan::record_dir_file_scan;

pub(super) use scan::{open_validated_sources, scan_verified_sources};

/// One verified local source file whose bytes were read once via `O_NOFOLLOW`
/// from a kernel-pinned descriptor and hashed in memory.
pub(super) struct VerifiedSourceBlob {
    pub(super) display_path: String,
    pub(super) bytes: Vec<u8>,
}

pub(super) struct SourceScanResult {
    pub(super) matched: BTreeMap<(u64, String), VerifiedSourceBlob>,
    pub(super) mismatches: Vec<String>,
}

#[cfg(unix)]
pub(super) enum OpenedSource {
    File {
        display_path: String,
        file: File,
    },
    Directory {
        display_root: PathBuf,
        dir_fd: std::os::fd::OwnedFd,
    },
}

#[cfg(not(unix))]
pub(super) enum OpenedSource {
    File {
        display_path: String,
        canonical_path: PathBuf,
    },
    Directory {
        files: Vec<(String, PathBuf, u64)>,
    },
}

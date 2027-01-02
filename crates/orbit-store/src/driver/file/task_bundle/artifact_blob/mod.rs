//! Contained reads and no-replace publication for artifact payload blobs.

mod access;
pub(crate) mod journal;
#[cfg(unix)]
mod unix_fd;

use access::split_relative_blob_components;

pub(crate) use access::{
    BlobReadError, read_contained_artifact_blob, reject_symlink_artifact_blob_components,
    resolve_contained_artifact_blob, restored_blob_receipt, write_contained_restored_artifact_blob,
};
#[cfg(test)]
pub(crate) use fault_hook::blob_read_fault_hook;
#[cfg(all(test, unix))]
pub(crate) use fault_hook::{restored_blob_publish_hook, restored_blob_published_hook};

#[cfg(test)]
mod fault_hook;

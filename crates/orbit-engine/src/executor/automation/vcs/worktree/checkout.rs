//! A checkout observation is scoped to a path and a Git reader.

use orbit_common::OrbitError;
use std::path::Path;

use crate::context::{HostEnvironment, VcsEnvironment};
use crate::executor::automation::vcs::git;

pub(in crate::executor::automation::vcs) struct Checkout<'a> {
    source: Source<'a>,
    path: &'a Path,
}

enum Source<'a> {
    Bound(&'a dyn git::Reader),
    Local(git::LocalReader<'a>),
}

impl<'a> Checkout<'a> {
    pub(in crate::executor::automation::vcs) fn new(
        reader: &'a dyn git::Reader,
        path: &'a Path,
    ) -> Self {
        Self {
            source: Source::Bound(reader),
            path,
        }
    }

    /// Read `path` with this process's own Git.
    pub(in crate::executor::automation::vcs) fn local(
        process_env: &'a dyn VcsEnvironment,
        path: &'a Path,
    ) -> Self {
        Self {
            source: Source::Local(git::LocalReader::new(process_env)),
            path,
        }
    }

    /// Read `path` through the reader the run's host supplies, else with this
    /// process's own Git.
    pub(in crate::executor::automation::vcs) fn for_run<H: HostEnvironment + ?Sized>(
        host: &'a H,
        process_env: &'a dyn VcsEnvironment,
        path: &'a Path,
    ) -> Self {
        host.git_reader().map_or_else(
            || Self::local(process_env, path),
            |reader| Self::new(reader, path),
        )
    }

    fn reader(&self) -> git::ReadView<'_> {
        git::ReadView::new(match &self.source {
            Source::Bound(reader) => *reader,
            Source::Local(reader) => reader,
        })
    }

    pub(in crate::executor::automation::vcs) fn status(&self) -> Result<Vec<u8>, OrbitError> {
        self.reader().status(self.path)
    }

    pub(in crate::executor::automation::vcs) fn revision(
        &self,
        reference: &str,
    ) -> Result<String, OrbitError> {
        self.reader().revision(self.path, reference)
    }

    /// The paths `head` changes since it forked from `base`.
    pub(in crate::executor::automation::vcs) fn changed_paths(
        &self,
        base: &str,
        head: &str,
    ) -> Result<Vec<String>, OrbitError> {
        self.reader().changed_paths(self.path, base, head)
    }

    /// The commit `origin` reports for exactly `reference`.
    pub(in crate::executor::automation::vcs) fn remote_ref(
        &self,
        reference: &str,
        purpose: &str,
    ) -> Result<Option<String>, OrbitError> {
        self.reader().remote_ref(self.path, reference, purpose)
    }
}

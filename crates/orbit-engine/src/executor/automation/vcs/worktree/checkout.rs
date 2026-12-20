//! A checkout observation is scoped to a path and a Git reader.

use orbit_common::OrbitError;
use std::path::Path;

use crate::executor::automation::vcs::git;

pub struct Checkout<'a> {
    reader: git::ReadView<'a>,
    path: &'a Path,
}

impl<'a> Checkout<'a> {
    pub fn new(reader: &'a dyn git::Reader, path: &'a Path) -> Self {
        Self {
            reader: git::ReadView::new(reader),
            path,
        }
    }

    pub fn revision(&self, reference: &str) -> Result<String, OrbitError> {
        self.reader.revision(self.path, reference)
    }

    pub fn status(&self) -> Result<Vec<u8>, OrbitError> {
        self.reader.status(self.path)
    }
}

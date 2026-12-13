//! [`RuntimeKernel`]: shared runtime types and method groups for construction,
//! identity, host probes, persistence, configuration, and internal accessors.

mod build;
mod validation_warning;

use std::path::PathBuf;

use crate::base::Base;
use crate::host::Host;
use crate::run::Run;
use crate::stored::Stored;

pub use self::build::RuntimeOpenOptions;
pub use crate::base::RuntimeConfigLoader;
pub use crate::host::admission::AdmissionCrewSettings;

/// The whole runtime of one process: the four layers, reached through
/// [`Self::run`], [`Self::host`], [`Self::stored`] and [`Self::base`]. It
/// holds the top layer and nothing else.
#[derive(Clone)]
pub struct RuntimeKernel {
    /// The top layer, which holds the three below it.
    run: Run,
}

/// The four layers. Each is reached by its accessor; none dereferences to
/// another.
impl RuntimeKernel {
    /// The top layer: the run this process carries.
    pub fn run(&self) -> &Run {
        &self.run
    }

    /// This machine as a place work runs.
    pub fn host(&self) -> &Host {
        self.run.host()
    }

    /// The opened stores.
    pub fn stored(&self) -> &Stored {
        self.run.stored()
    }

    /// What every operation has.
    pub fn base(&self) -> &Base {
        self.run.base()
    }

    pub(crate) fn run_mut(&mut self) -> &mut Run {
        &mut self.run
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn host_mut(&mut self) -> &mut Host {
        self.run.host_mut()
    }

    pub(crate) fn stored_mut(&mut self) -> &mut Stored {
        self.run.host_mut().stored_mut()
    }

    pub(crate) fn base_mut(&mut self) -> &mut Base {
        self.run.host_mut().stored_mut().base_mut()
    }

    /// The top layer, owned: everything this runtime holds.
    pub fn into_run(self) -> Run {
        self.run
    }
}

/// The whole runtime a run is the top layer of, for a flow that holds
/// `&Run` and hands an owned runtime on.
impl From<Run> for RuntimeKernel {
    fn from(run: Run) -> Self {
        Self { run }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrbitRuntimeRoots {
    pub global_root: PathBuf,
    pub shared_root: PathBuf,
    pub local_root: PathBuf,
}

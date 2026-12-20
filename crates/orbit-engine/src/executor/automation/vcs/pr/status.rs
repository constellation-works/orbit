//! Read-only status observation for PR completion. Pin validation, retry
//! decisions and mutation provenance stay with the completion driver.

use orbit_common::OrbitError;

use crate::context::HostEnvironment;
use crate::context::pr_observation::{Reader, StatusAnswer, StatusQuery};
use crate::executor::automation::vcs::pr_answers::answer::{
    PullRequestStatus, read_pr_status_response,
};

/// A borrowed view with no publication or merge capability.
pub struct ReadView<'a> {
    reader: &'a dyn Reader,
}

impl<'a> ReadView<'a> {
    pub fn new(reader: &'a dyn Reader) -> Self {
        Self { reader }
    }

    pub fn status(&self, query: StatusQuery<'_>) -> Result<PullRequestStatus, OrbitError> {
        let answer = self.reader.observe(query)?;
        Ok(PullRequestStatus::from_status_response(&answer.0))
    }
}

/// Adapt the existing private status operation without changing its decoder,
/// deadline handling or quota class. Used by core and by older custom hosts.
pub struct HostReader<'a, H: ?Sized> {
    host: &'a H,
}

impl<'a, H: HostEnvironment + ?Sized> HostReader<'a, H> {
    pub fn new(host: &'a H) -> Self {
        Self { host }
    }
}

impl<H: HostEnvironment + ?Sized> Reader for HostReader<'_, H> {
    fn observe(&self, query: StatusQuery<'_>) -> Result<StatusAnswer, OrbitError> {
        read_pr_status_response(self.host, query)
    }
}

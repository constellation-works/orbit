//! Landing's adapter for the review-owned dispatch port.

use crate::runtime::Run;

pub(crate) struct ReviewPort<'a>(pub(crate) &'a Run);

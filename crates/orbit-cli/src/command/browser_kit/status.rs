use clap::Args;
use orbit_common::EnvSnapshot;
use orbit_core::app::host::KitLayout;
use orbit_core::app::host::browser_kit;

use super::support::{status_json, status_text};
use crate::command::{CommandOut, Payload};

#[derive(Args)]
pub struct BrowserKitStatusArgs {}

impl BrowserKitStatusArgs {
    pub(super) fn execute(self, layout: &KitLayout, env: &EnvSnapshot) -> CommandOut {
        let status = browser_kit::kit_status(layout, env);
        Ok(Payload::detail(status_json(&status)?, status_text(&status)).into())
    }
}

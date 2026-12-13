//! Plugin broker start and worker process registration at the engine boundary.

use orbit_common::OrbitError;
use orbit_engine::{PluginBrokerHandle, PluginBrokerRun};

use crate::runtime::Run;

pub(super) fn start_plugin_broker(
    runtime: &Run,
    run: &PluginBrokerRun,
) -> Result<Option<Box<dyn PluginBrokerHandle>>, OrbitError> {
    #[cfg(unix)]
    {
        let dispatch = std::sync::Arc::new(crate::adapter::command::RunDispatch::new(
            runtime.clone(),
            run.clone(),
        ));
        let broker = runtime.host().plugin_broker(&run.run_id, dispatch)?;
        Ok(Some(Box::new(broker)))
    }
    #[cfg(not(unix))]
    {
        let _ = (runtime, run);
        Ok(None)
    }
}

pub(super) fn register_worker_pid_namespace(runtime: &Run, pid: u32) -> Result<(), OrbitError> {
    #[cfg(target_os = "linux")]
    if let Some(owner) = runtime.claim_owner() {
        runtime
            .stored()
            .recovery_authority()?
            .bind_worker_namespace(pid, owner.binding())?;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (runtime, pid);
    Ok(())
}

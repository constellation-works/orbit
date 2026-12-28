use orbit_common::OrbitError;
use serde_json::{Value, json};
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};

use crate::host::plugin::broker::{BrokerDispatch, BrokerRequest};

/// The tool [`EchoDispatch`] refuses, as a run's policy would.
const REFUSED_TOOL: &str = "fixture.refused";

/// A dispatch that answers each request with its tool and the peer that sent
/// it, refuses [`REFUSED_TOOL`], and keeps every request it was handed.
#[derive(Default)]
pub(super) struct EchoDispatch {
    calls: Mutex<Vec<(BrokerRequest, u32)>>,
}

impl EchoDispatch {
    pub(super) fn shared() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(super) fn calls(&self) -> Vec<(BrokerRequest, u32)> {
        self.calls.lock().expect("calls").clone()
    }
}

impl BrokerDispatch for EchoDispatch {
    fn call(
        &self,
        request: BrokerRequest,
        peer_pid: u32,
        _cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Value, OrbitError> {
        let tool = request.tool.clone();
        self.calls.lock().expect("calls").push((request, peer_pid));
        if tool == REFUSED_TOOL {
            return Err(OrbitError::PolicyDenied(format!("{tool} is not allowed")));
        }
        Ok(json!({"tool": tool, "peer_pid": peer_pid}))
    }
}

/// Keep broker socket fixtures inside the Unix socket path limit on macOS.
pub(super) fn short_tempdir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("obk")
        .tempdir_in("/tmp")
        .expect("short broker test root")
}

/// Read one frame, as a fake peer on either end of the socket does.
pub(super) fn read_frame(reader: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut header = [0u8; 4];
    reader.read_exact(&mut header)?;
    let mut body = vec![0u8; u32::from_be_bytes(header) as usize];
    reader.read_exact(&mut body)?;
    Ok(body)
}

/// Write one frame, as a fake peer on either end of the socket does.
pub(super) fn write_frame(writer: &mut impl Write, body: &[u8]) -> io::Result<()> {
    let length = u32::try_from(body.len()).expect("test frame fits a length prefix");
    writer.write_all(&length.to_be_bytes())?;
    writer.write_all(body)?;
    writer.flush()
}

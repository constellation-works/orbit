//! CLI rendering for task artifacts; declaration and execution are registry-derived.

use orbit_common::OrbitError;
use orbit_core::app::task::TaskArtifactRead;
use serde_json::Value;
use std::path::Path;

use crate::command::{CommandOut, Payload};
use crate::output::common::payload::Block;

pub(super) fn render_get(value: Value, out: Option<&str>) -> CommandOut {
    let read = TaskArtifactRead::from_answer(&value);
    let doc = read.json(out);
    let TaskArtifactRead {
        id,
        path,
        media_type,
        size,
        ..
    } = &read;
    if let Some(out) = out {
        read.export_to(Path::new(out))?;
        return Ok(Payload::detail(
            doc,
            format!("Wrote {size} bytes of '{path}' ({media_type}) to {out}"),
        )
        .into());
    }
    let Some(text) = read.printable_text() else {
        return Err(OrbitError::InvalidInput(format!(
            "artifact '{path}' on task '{id}' is {media_type} ({size} bytes) and is not printable; re-run with --out <FILE> to save it"
        )));
    };
    Ok(Payload::blocks(doc, vec![Block::content(text)]).into())
}

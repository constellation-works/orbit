//! Generic command-reported diagnostic bytes, captured before temporary storage
//! ends and retained through the existing trusted validation artifact boundary.
//! These bytes never decide coverage, a command result or baseline equivalence.

use orbit_common::security::redaction::redact_all;
use orbit_common::security::release::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path};

use super::{MAX_BYTES, MAX_FILES};

const MAX_MANIFEST_BYTES: usize = 16 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema_version: u32,
    invocation: String,
    files: Vec<ReportedFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReportedFile {
    name: String,
    source: String,
    bytes: usize,
    sha256: String,
    complete: bool,
}

/// Captured payloads are private until retention publishes references.
#[derive(Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(in crate::executor::automation::vcs::validation) enum CommandEvidence {
    NotReported {
        complete: bool,
    },
    Refused {
        complete: bool,
        reason: String,
    },
    Captured {
        invocation: String,
        source_workspace: String,
        files: Vec<Value>,
        complete: bool,
    },
}

impl CommandEvidence {
    pub(in crate::executor::automation::vcs::validation) fn capture(
        anchor: &File,
        invocation: &str,
        workspace: &Path,
    ) -> Self {
        Self::read(anchor, invocation, workspace).unwrap_or_else(|reason| Self::Refused {
            complete: false,
            reason: redact_all(&reason),
        })
    }

    fn read(anchor: &File, invocation: &str, workspace: &Path) -> Result<Self, String> {
        let bytes = match read_at(anchor, "manifest.json", MAX_MANIFEST_BYTES) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self::NotReported { complete: false });
            }
            Err(error) => return Err(error.to_string()),
        };
        let report: Manifest =
            serde_json::from_slice(&bytes).map_err(|_| "command evidence manifest is invalid")?;
        if report.schema_version != 1 || report.invocation != invocation {
            return Err("command evidence schema or invocation does not match".into());
        }
        if report.files.is_empty() || report.files.len() > MAX_FILES {
            return Err("command evidence file count is outside its fixed ceiling".into());
        }
        let mut remaining = MAX_BYTES;
        let mut names = BTreeSet::new();
        let mut files = Vec::new();
        for report in report.files {
            if !flat_name(&report.name)
                || report.name == "manifest.json"
                || !source_path(&report.source)
                || !names.insert(report.name.clone())
            {
                return Err("command evidence name/source is not confined or is repeated".into());
            }
            if report.bytes > remaining {
                return Err("command evidence exceeds its fixed total byte ceiling".into());
            }
            let bytes =
                read_at(anchor, &report.name, remaining).map_err(|error| error.to_string())?;
            if bytes.len() != report.bytes || sha256_hex(&bytes) != report.sha256 {
                return Err("command evidence bytes/digest do not match the report".into());
            }
            remaining -= bytes.len();
            // A reported prefix can end before a credential pattern's minimum
            // length or closing delimiter, including in a multiline value or
            // UTF-8 scalar. No suffix/window proves the earlier bytes safe.
            // Withhold the entire partial payload before memory/cache retention;
            // keep its verified source identity and honest incompleteness.
            let retained = if report.complete {
                let text =
                    std::str::from_utf8(&bytes).map_err(|_| "command evidence is not UTF-8")?;
                redact_all(text)
            } else {
                String::new()
            };
            let redacted = retained.as_bytes() != bytes;
            if retained.len() > MAX_BYTES {
                return Err("redacted command evidence exceeds its fixed byte ceiling".into());
            }
            files.push(json!({
                "name": redact_all(&report.name), "source": redact_all(&report.source),
                "source_authority": "command_reported",
                "source_bytes": bytes.len(), "source_sha256": report.sha256,
                "complete": report.complete,
                "raw_complete": report.complete && !redacted,
                "redacted": redacted,
                "partial_source_withheld": !report.complete,
                "retained_bytes": retained.len(),
                "retained_sha256": sha256_hex(retained.as_bytes()),
                // Private in-memory/cache payload, removed before artifact attachment.
                "payload": retained,
            }));
        }
        // Redaction can expand short credentials. The aggregate retention
        // ceiling applies to the stored bytes as well as to the source reads.
        if files
            .iter()
            .filter_map(|file| file["retained_bytes"].as_u64())
            .sum::<u64>()
            > MAX_BYTES as u64
        {
            return Err("redacted command evidence exceeds its fixed total byte ceiling".into());
        }

        let complete = files.iter().all(|file| file["complete"] == true);
        Ok(Self::Captured {
            invocation: invocation.to_owned(),
            source_workspace: redact_all(&workspace.to_string_lossy()),
            files,
            complete,
        })
    }
}

fn flat_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        && name != "."
        && name != ".."
}

fn source_path(source: &str) -> bool {
    !source.is_empty()
        && source.len() <= 512
        && Path::new(source)
            .components()
            .all(|part| matches!(part, Component::Normal(_)))
        && !source.contains(['\\', '\0', '\n', '\r'])
}

#[cfg(unix)]
fn read_at(anchor: &File, name: &str, limit: usize) -> io::Result<Vec<u8>> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    let name = CString::new(name).map_err(io::Error::other)?;
    // SAFETY: the anchor remains live and name is NUL terminated. Flat names
    // cannot traverse parents; NOFOLLOW and NONBLOCK refuse symlinks and FIFOs.
    let fd = unsafe {
        libc::openat(
            anchor.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new descriptor exclusively owned here.
    let file = unsafe { File::from_raw_fd(fd) };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("command evidence is not a regular file"));
    }
    if file.metadata()?.len() > limit as u64 {
        return Err(io::Error::other(
            "command evidence exceeds its fixed byte ceiling",
        ));
    }
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::other(
            "command evidence grew beyond its fixed byte ceiling",
        ));
    }
    Ok(bytes)
}

#[cfg(not(unix))]
fn read_at(_anchor: &File, _name: &str, _limit: usize) -> io::Result<Vec<u8>> {
    Err(io::Error::other(
        "anchored command evidence reads unavailable on this platform",
    ))
}

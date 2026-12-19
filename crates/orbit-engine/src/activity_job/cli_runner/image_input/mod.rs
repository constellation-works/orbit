//! Image input for a CLI provider run (`spec.image_input`).
//!
//! An activity input that carries `image_input` asks for images. Before any
//! session starts, the run is admitted against its executor's declaration and
//! its crew's `vision` setting, and refused with
//! [`DispatchError::ImageInputUnavailable`] when either rules images out.
//! At launch a fresh canary is rendered and staged first, beside copies of
//! the requested images, in a private directory under the run's scratch
//! directory; only those scratch paths reach the prompt or argv. After the
//! provider finishes, a result that does not return the canary code is
//! `image_not_seen`. A delivery fails the step, so work is not treated as
//! having seen its images. The image-input probe records the same check and
//! leaves the run successful, so one crew's miss does not fail the probe
//! batch. The check is audited either way, and two misses in a row hold the
//! crew for visual purposes.

mod canary;

use orbit_types::workflow::activity_job::{AgentLoopSpec, V2AuditEventKind};
use orbit_types::workflow::{
    ExecutorImageInput, IMAGE_CANARY_RESULT_FIELD, IMAGE_NOT_SEEN_MARKER, ImageFormat,
    ImageInputMode, StepFailureCode, requested_images,
};
use serde_json::Value;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use crate::activity_job::audit_writer::V2AuditWriter;
use crate::activity_job::dispatcher::{DispatchError, DispatchOutcome};

/// The canary probe activity. A miss here is that crew's probe result.
const PROBE_ACTIVITY: &str = "image_input_probe";

/// An admitted image-input request: the lane's declaration and the images
/// to stage after the canary.
pub(super) struct ImageInputPlan {
    declaration: ExecutorImageInput,
    images: Vec<PathBuf>,
}

impl ImageInputPlan {
    /// Render the canary and stage it, then a copy of each requested image
    /// relative to `cwd`, in a new private directory under `scratch`.
    pub(super) fn stage(
        &self,
        scratch: &Path,
        cwd: Option<&Path>,
    ) -> Result<StagedImages, DispatchError> {
        let permanent = |message: String| DispatchError::CliInvocationPermanent(message);
        let directory = tempfile::Builder::new()
            .prefix("images-")
            .tempdir_in(scratch)
            .map_err(|error| permanent(format!("create image staging directory: {error}")))?;
        let code = canary::random_code()
            .ok_or_else(|| permanent("no randomness source for the image canary".to_string()))?;
        let canary_path = directory.path().join("01-canary.png");
        std::fs::File::create(&canary_path)
            .and_then(|mut file| file.write_all(&canary::render_png(&code)))
            .map_err(|error| permanent(format!("write the image canary: {error}")))?;
        let mut paths = vec![canary_path.display().to_string()];
        for (index, image) in self.images.iter().enumerate() {
            let source = match cwd {
                Some(cwd) if image.is_relative() => cwd.join(image),
                _ => image.clone(),
            };
            let name = source
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let target = directory.path().join(format!("{:02}-{name}", index + 2));
            copy_image_file(&source, &target, &image.display().to_string()).map_err(permanent)?;
            paths.push(target.display().to_string());
        }
        let args = self.declaration.attach_argv(&paths);
        let instruction = instruction(self.declaration.mode, &paths);
        Ok(StagedImages {
            _directory: directory,
            mode: self.declaration.mode,
            code,
            paths,
            args,
            instruction,
        })
    }
}

/// The staged images of one invocation. Dropping it removes them.
pub(super) struct StagedImages {
    _directory: tempfile::TempDir,
    mode: ImageInputMode,
    code: String,
    paths: Vec<String>,
    /// argv appended at launch (`attach_args` only).
    pub(super) args: Vec<String>,
    /// The prompt section that tells the agent where the images are.
    pub(super) instruction: String,
}

impl StagedImages {
    /// Audit whether the finished turn returned the canary code. A delivery
    /// that missed fails the step with the typed
    /// [`StepFailureCode::ImageNotSeen`], the only producer of that code. The
    /// image-input probe records the miss and stays successful, so one crew
    /// does not fail the probe batch. A run that already failed is left as it
    /// is: its failure is not a canary miss.
    pub(super) fn verify(
        &self,
        outcome: &mut DispatchOutcome,
        audit: &V2AuditWriter,
        step_id: &str,
        activity_name: &str,
        provider: &str,
        crew: Option<&str>,
    ) {
        if !outcome.success {
            return;
        }
        let returned = outcome
            .output
            .get(IMAGE_CANARY_RESULT_FIELD)
            .and_then(Value::as_str)
            .map(|code| code.trim().to_string());
        let seen = returned
            .as_deref()
            .is_some_and(|code| code.eq_ignore_ascii_case(&self.code));
        audit.emit_lossy(V2AuditEventKind::ImageCanaryChecked {
            step_id: step_id.to_string(),
            activity_name: activity_name.to_string(),
            provider: provider.to_string(),
            crew: crew.map(ToOwned::to_owned),
            mode: self.mode,
            seen,
        });
        if let Some(object) = outcome.output.as_object_mut() {
            object.insert(
                "image_canary".to_string(),
                serde_json::json!({
                    "seen": seen,
                    "mode": self.mode,
                    "images": self.paths.len(),
                }),
            );
        }
        if !seen && activity_name != PROBE_ACTIVITY {
            outcome.success = false;
            outcome.failure_code = Some(StepFailureCode::ImageNotSeen);
            outcome.message = Some(format!(
                "{IMAGE_NOT_SEEN_MARKER} provider `{provider}` finished without returning the \
                 canary code in `result.{IMAGE_CANARY_RESULT_FIELD}` ({}); the model may not \
                 have seen the staged images",
                match returned.as_deref() {
                    Some(code) if !code.is_empty() => "it returned a different code",
                    _ => "it returned none",
                }
            ));
        }
    }
}

/// Admit an image-input run before executor work begins. `None` when the
/// input asks for no images.
pub(super) fn admit_image_input(
    provider: &str,
    spec: &AgentLoopSpec,
    input: &Value,
    declared: Option<&ExecutorImageInput>,
) -> Result<Option<ImageInputPlan>, DispatchError> {
    let Some(images) =
        requested_images(input).map_err(|error| unavailable(provider, &error.to_string()))?
    else {
        return Ok(None);
    };
    let crew = input.get("crew").and_then(Value::as_str).unwrap_or("");
    if spec.crew_vision_disabled {
        return Err(unavailable(
            provider,
            &format!(
                "crew `{crew}` sets `vision = false` in [crews.{crew}], so it is never given \
                 images; select a crew that may see them"
            ),
        ));
    }
    let declaration = declared.ok_or_else(|| {
        unavailable(
            provider,
            "it declares no `spec.image_input`, so its crews cannot take images; declare one \
             on the executor definition if its CLI can present staged images to the model, \
             or select another crew",
        )
    })?;
    let staged = images.len().saturating_add(1);
    if staged > declaration.max_images as usize {
        return Err(unavailable(
            provider,
            &format!(
                "{staged} images (the canary included) exceed its `spec.image_input.max_images` \
                 of {}",
                declaration.max_images
            ),
        ));
    }
    let mut paths = Vec::with_capacity(images.len());
    for image in images {
        let path = PathBuf::from(&image);
        let format = path
            .extension()
            .and_then(|extension| extension.to_str())
            .and_then(ImageFormat::from_extension);
        if !format.is_some_and(|format| declaration.accepts(format)) {
            return Err(unavailable(
                provider,
                &format!(
                    "image `{image}` is not one of its `spec.image_input.formats` ({})",
                    declaration
                        .formats
                        .iter()
                        .map(|format| format.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            ));
        }
        paths.push(path);
    }
    Ok(Some(ImageInputPlan {
        declaration: declaration.clone(),
        images: paths,
    }))
}

fn unavailable(executor: &str, reason: &str) -> DispatchError {
    DispatchError::ImageInputUnavailable {
        executor: executor.to_string(),
        reason: reason.to_string(),
    }
}

/// Copy one requested image to its staged path. Only regular files are
/// staged: the source is opened with `O_NONBLOCK` so a FIFO (or another
/// blocking special file) without a writer cannot block preparation before
/// provider supervision starts, and the open handle's type is checked before
/// any byte is copied. `symlink_metadata` is not consulted: the open follows
/// a symlink, so a symlink to a regular image stages while a symlink to a
/// FIFO is refused as a FIFO.
#[cfg(unix)]
fn copy_image_file(source: &Path, target: &Path, display: &str) -> Result<(), String> {
    use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    options.custom_flags(libc::O_NONBLOCK);
    let mut reader = options
        .open(source)
        .map_err(|error| format!("stage image `{display}`: {error}"))?;
    let file_type = reader
        .metadata()
        .map_err(|error| format!("stage image `{display}`: {error}"))?
        .file_type();
    if !file_type.is_file() {
        let kind = if file_type.is_dir() {
            "directory"
        } else if file_type.is_fifo() {
            "FIFO"
        } else if file_type.is_socket() {
            "socket"
        } else if file_type.is_char_device() {
            "character device"
        } else if file_type.is_block_device() {
            "block device"
        } else {
            "non-regular file"
        };
        return Err(format!(
            "stage image `{display}`: not a regular file (found {kind}); only regular image \
             files are staged"
        ));
    }
    let mut writer = std::fs::File::create(target)
        .map_err(|error| format!("stage image `{display}`: {error}"))?;
    std::io::copy(&mut reader, &mut writer)
        .map_err(|error| format!("stage image `{display}`: {error}"))?;
    Ok(())
}

/// Copy one requested image without blocking on special files. Non-Unix
/// hosts have no FIFOs; a metadata kind check before the copy is enough.
#[cfg(not(unix))]
fn copy_image_file(source: &Path, target: &Path, display: &str) -> Result<(), String> {
    let metadata =
        std::fs::metadata(source).map_err(|error| format!("stage image `{display}`: {error}"))?;
    if !metadata.file_type().is_file() {
        return Err(format!(
            "stage image `{display}`: not a regular file; only regular image files are staged"
        ));
    }
    std::fs::copy(source, target).map_err(|error| format!("stage image `{display}`: {error}"))?;
    Ok(())
}

fn instruction(mode: ImageInputMode, paths: &[String]) -> String {
    let delivery = match mode {
        ImageInputMode::NativeRead => {
            "Open each file below with your own file-read tool, which presents image files to \
             you as images, before you answer. Do not describe an image you did not open."
        }
        ImageInputMode::AttachArgs => {
            "They are attached to this prompt as images, in the order below."
        }
    };
    let mut text = format!(
        "Image input: {} image file(s) are staged for this run. {delivery}\n\nThe first image \
         is a canary showing a six-character code. Return that code, exactly as shown, as \
         `result.{IMAGE_CANARY_RESULT_FIELD}` in your response envelope. If you cannot see the \
         image, return `\"{IMAGE_CANARY_RESULT_FIELD}\": null`; never guess.\n",
        paths.len()
    );
    for (index, path) in paths.iter().enumerate() {
        let label = if index == 0 { " (canary)" } else { "" };
        text.push_str(&format!("\n{}. {path}{label}", index + 1));
    }
    text
}

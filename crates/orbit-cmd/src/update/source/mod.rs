//! Where published release artifacts are read from.
//!
//! Two implementations sit behind one trait so the update flow never branches
//! on transport: [`HttpReleaseSource`] against GitHub Releases, and
//! [`DirectoryReleaseSource`] against a local mirror. The mirror is a real
//! operator feature for air-gapped and staged rollouts, and it is also what
//! lets the update tests exercise download, signature, and checksum handling
//! against fixtures instead of the network.

mod directory;
mod http;
mod unpack;

use orbit_common::EnvSnapshot;
use std::ffi::OsStr;
use std::path::PathBuf;

pub use directory::DirectoryReleaseSource;
pub use http::HttpReleaseSource;
#[cfg(test)]
pub(super) use http::validated_release_url;
/// Environment variable naming the GitHub repository to read releases from.
/// Shares its name with the variable `install.sh` reads.
pub use orbit_common::env_vars::ORBIT_INSTALL_REPO as RELEASE_REPO_ENV;
/// Environment variable naming a local release mirror directory.
pub use orbit_common::env_vars::ORBIT_UPDATE_RELEASE_DIR as RELEASE_DIR_ENV;
pub(super) use orbit_core::app::update::source::MAX_METADATA_BYTES;
pub use orbit_core::app::update::source::ReleaseSource;

/// Repository the HTTP source reads releases from unless overridden.
pub const DEFAULT_RELEASE_REPO: &str = "constellation-works/orbit";

/// File in a mirror directory naming the newest published version.
pub const MIRROR_LATEST_FILE: &str = "latest-version.txt";

/// Build the release source this process should use.
///
/// A configured mirror wins over the network so an air-gapped host never
/// silently reaches out.
pub fn release_source_from_env(env: &EnvSnapshot) -> Box<dyn ReleaseSource> {
    if let Some(dir) = env
        .orbit_update_release_dir()
        .filter(|value| !value.is_empty())
    {
        return Box::new(DirectoryReleaseSource::new(PathBuf::from(dir)));
    }
    let repo = env
        .orbit_install_repo()
        .and_then(OsStr::to_str)
        .filter(|value| !value.is_empty())
        .map_or_else(|| DEFAULT_RELEASE_REPO.to_string(), str::to_string);
    #[cfg(all(feature = "test-release-api-base", debug_assertions))]
    let test_api_base = env
        .orbit_test_release_api_base()
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string_lossy().into_owned());
    let source = HttpReleaseSource::new(repo);
    #[cfg(all(feature = "test-release-api-base", debug_assertions))]
    let source = source.with_test_api_base(test_api_base);
    Box::new(source)
}

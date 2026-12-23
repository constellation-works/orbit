//! Authentication of one asset of a signed release.

use chrono::NaiveDate;
use orbit_common::OrbitError;
use orbit_common::security::release::{
    RELEASE_CHECKSUMS_FILENAME, RELEASE_CHECKSUMS_SIGNATURE_FILENAME, TrustedReleaseKey,
    checksum_for_asset, sha256_hex, verify_checksum_signature, verify_release_version,
    verify_sha256_digest,
};

use super::source::ReleaseSource;

/// A release asset whose bytes match the signed checksum manifest of the
/// requested release.
#[derive(Debug)]
pub struct AuthenticatedAsset {
    /// The verified bytes.
    pub bytes: Vec<u8>,
    /// SHA-256 of [`Self::bytes`].
    pub sha256: String,
    /// ID of the release signing key that authenticated the manifest.
    pub signing_key_id: String,
}

/// Fetch `asset` as published with `version` and authenticate it.
///
/// Nothing is used before the manifest signature verifies and the manifest names
/// `version`, and the asset is fetched only once the manifest lists it.
/// `unlisted` rewords the error for a manifest entry that cannot be read, and no
/// other failure.
pub fn fetch_release_asset(
    source: &dyn ReleaseSource,
    version: &str,
    asset: &str,
    trusted_keys: &'static [TrustedReleaseKey],
    today: NaiveDate,
    unlisted: impl FnOnce(OrbitError) -> OrbitError,
) -> Result<AuthenticatedAsset, OrbitError> {
    let manifest_bytes = source.fetch(version, RELEASE_CHECKSUMS_FILENAME)?;
    let signature = source.fetch(version, RELEASE_CHECKSUMS_SIGNATURE_FILENAME)?;
    let signing_key_id =
        verify_checksum_signature(&manifest_bytes, &signature, trusted_keys, today)?;
    let manifest = std::str::from_utf8(&manifest_bytes).map_err(|error| {
        OrbitError::Execution(format!(
            "{RELEASE_CHECKSUMS_FILENAME} is not UTF-8: {error}"
        ))
    })?;
    verify_release_version(manifest, version)?;
    let expected = checksum_for_asset(manifest, asset).map_err(unlisted)?;

    let bytes = source.fetch(version, asset)?;
    let sha256 = sha256_hex(&bytes);
    verify_sha256_digest(&sha256, &expected, asset)?;

    Ok(AuthenticatedAsset {
        bytes,
        sha256,
        signing_key_id: signing_key_id.to_string(),
    })
}

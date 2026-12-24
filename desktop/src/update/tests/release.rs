use serde_json::{Value, json};

use crate::update::release::{
    MANIFEST, SIGNATURE, VERSION_FILE, Version, confirm_version, newest_update,
};
use crate::update::trust::sha256_hex;

const BUNDLE: &str = "orbit-desktop-universal-apple-darwin.dmg";

fn release(tag: &str, assets: &[&str]) -> Value {
    json!({
        "tag_name": tag,
        "draft": false,
        "prerelease": false,
        "assets": assets.iter().map(|name| json!({ "name": name })).collect::<Vec<_>>(),
    })
}

fn desktop(tag: &str) -> Value {
    release(
        tag,
        &[
            "orbit-checksums.txt",
            MANIFEST,
            SIGNATURE,
            VERSION_FILE,
            BUNDLE,
        ],
    )
}

fn version(text: &str) -> Version {
    Version::parse(text).unwrap()
}

#[test]
fn skips_releases_without_desktop_assets() {
    // The newest releases were cut with the desktop jobs off, or before
    // publish-desktop finished; the older one still has a full set.
    let releases = json!([
        release("v0.31.0", &["orbit-checksums.txt"]),
        release("v0.30.0", &[MANIFEST, SIGNATURE, BUNDLE]),
        desktop("v0.29.0"),
    ]);
    assert_eq!(
        newest_update(&releases, version("0.28.3"), BUNDLE),
        Some(version("0.29.0"))
    );
    assert_eq!(
        newest_update(
            &releases,
            version("0.28.3"),
            "orbit-desktop-x86_64-unknown-linux-gnu.deb"
        ),
        None
    );
}

#[test]
fn a_linux_only_release_updates_linux_while_macos_keeps_looking() {
    // Cut without the Apple signing secrets: full signed metadata, no DMG.
    let linux = "orbit-desktop-x86_64-unknown-linux-gnu.AppImage";
    let releases = json!([
        release(
            "v0.30.0",
            &[
                MANIFEST,
                SIGNATURE,
                VERSION_FILE,
                linux,
                "orbit-desktop-x86_64-unknown-linux-gnu.deb",
            ],
        ),
        release(
            "v0.29.0",
            &[MANIFEST, SIGNATURE, VERSION_FILE, BUNDLE, linux]
        ),
    ]);
    assert_eq!(
        newest_update(&releases, version("0.28.3"), linux),
        Some(version("0.30.0"))
    );
    assert_eq!(
        newest_update(&releases, version("0.28.3"), BUNDLE),
        Some(version("0.29.0"))
    );
}

#[test]
fn picks_the_newest_stable_release_above_the_running_version() {
    let mut draft = desktop("v0.40.0");
    draft["draft"] = json!(true);
    let mut prerelease = desktop("v0.39.0");
    prerelease["prerelease"] = json!(true);
    let releases = json!([
        draft,
        prerelease,
        desktop("v0.38.0-rc.1"),
        desktop("v0.9.0"),
        desktop("v0.10.0"),
    ]);
    assert_eq!(
        newest_update(&releases, version("0.9.5"), BUNDLE),
        Some(version("0.10.0"))
    );
    assert_eq!(newest_update(&releases, version("0.10.0"), BUNDLE), None);
}

#[test]
fn parses_only_stable_versions() {
    assert!(version("v1.2.3") > version("1.2.0"));
    assert!(version("0.10.0") > version("0.9.9"));
    for invalid in ["1.2", "1.2.3.4", "1.2.3-rc.1", "v1.2.x", "1..3", "+1.2.3"] {
        assert_eq!(Version::parse(invalid), None, "{invalid}");
    }
}

#[test]
fn refuses_assets_signed_for_another_version() {
    let file = b"0.62.0\n";
    let digest = sha256_hex(file);
    assert_eq!(confirm_version(version("0.62.0"), file, &digest), Ok(()));
    let error = confirm_version(version("0.63.0"), file, &digest).unwrap_err();
    assert!(error.contains("assets of another version"), "{error}");
    let error = confirm_version(version("0.63.0"), b"0.63.0\n", &digest).unwrap_err();
    assert!(
        error.contains("doesn't match its signed checksum"),
        "{error}"
    );
}

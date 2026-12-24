//! A complete fake installation and release mirror on disk, driven through
//! `orbit_cmd::update`'s public entry points rather than a built binary.
//!
//! Nothing here touches a real Orbit installation: the "executable" is a shell
//! script in a temp directory and the "release" is a signed archive in another
//! one. That is what makes the replacement, rollback, and convergence paths
//! testable at all — the flow runs the installed binary, so the installed
//! binary has to be something a test can write and observe.

use chrono::NaiveDate;
use orbit_cmd::update::channel::{InstallChannel, release_archive_name};
use orbit_cmd::update::source::{DirectoryReleaseSource, MIRROR_LATEST_FILE};
use orbit_cmd::update::{UpdateEnvironment, UpdateRequest, UpdateWorkspace};
use orbit_common::security::release::{
    RELEASE_CHECKSUMS_FILENAME, RELEASE_CHECKSUMS_SIGNATURE_FILENAME, RELEASE_VERSION_FILENAME,
    TrustedReleaseKey,
};
use rsa::PrivateKey;
use rsa::pkcs1v15::SigningKey;
use rsa::pkcs8::DecodePrivateKey;
use rsa::signature::{SignatureEncoding, Signer};
use sha2::Sha256;
use std::io::Write;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

/// A throwaway keypair generated for these tests. It is not the release
/// signing key and no published artifact will ever verify against it.
const TEST_PRIVATE_KEY_PEM: &str = "-----BEGIN PRIVATE KEY-----
MIIEvAIBADANBgkqhkiG9w0BAQEFAASCBKYwggSiAgEAAoIBAQDMI5n7ZrLkVUBN
p2yBs07QGUg9WzN5k6kH4FGEoaN4nxmQEBpRfBIdt2OmWyOGKp7wsnwsSSwmoCgz
q1dc4WV5U3Vr93tKY/KhZB0wVvu886LrOy0pXK6FYxR80b572Cfz/Sy62lFFtsV/
VysYXxtHt1MRrubWs8bBLuMEwL5q9vsQ4+ZXJm4hGofDMMhNN4KlP5HVha7QPIUl
1nK8+8H6UZgPDwrnzI53miY3c/72EUpZzreRJLB02B/AUIwtqjoZh0OpQ6WnCzcS
u3pGYJ7beg7QMn+66ySV/N+M6y2gX/8J/1A59af918BLUM3sG2YKwBQyfu4fEBsl
fc7WAOvpAgMBAAECggEACDY6ayw4xV9POeXNQ0kU7OFyJX22DA2jlBHdqvSG9e2N
2Adod59XvzhHBZnO9lu1OcDZppJpo0LNZd6zofnd3MvoV6fZ9CZ3IS+SI7ABanAb
5/3hFYkz6rZkoZdyY9r7KHZ7xnx3ySfOuWOmnnwHmz1FqzAaUHK6QRUuGV0uNnFB
8nDt5Eu6tU5eoqrU6I6WtDWIMrUcINz5JEoFuuEaTRZRp2x+8oow2WvBWPWVazPH
l4xbalkRpcoQdoiNtKr8/aYAHuKBJ45NobWOvex8wIdh+t635ztczv+jwtFxSlb7
gCbQtU0ZnPJEHJ9k/3zJYowdcUnBs2JAcJbhYo0IXQKBgQDovKxKEDf1srsI5kFL
ZQcfi+3tPzxRXM/i5yKpgCMMrrNVn2Yfu9uYUxoglhHGV5sN2mmNcEM67Lik/XVf
mgRVhvqT5CCrJaYusc+THuhARPPcaZfJr+zKW3Rk+Olqj9lMNtmCarMzoRaC+RXo
5P3vlVzfkhpE8nd3x/cPI11HSwKBgQDgiyh2UdgSPcfjffyS0Jvr133RfagnsJ9r
Qh4Mimq8Zd+SP6z2AvMf72wbDbG+1pn1Wlaqycus/gDmQzoN71gtd/GZxVW6YNH3
QS6qxewulZrUq5w42P3EEeZesnIRrPet07tkFXPTCOaN7cZXXRscu96Hg8KovWI+
jcniB+vVGwKBgHCICaYmAWjDarv62UdjKfaO6hP0p22PutSzfYcHdesD7aJQ2Egv
xRX52IA5D48ffNFN8gt5ZIhxPTZJdx8qkT3pbe9kNoeKRLf/MaapIxMwQ9knFUVn
0s5lOfo4gGQN+btoKfNtNAiasw/Q8E8TqdTWG3neYuVDd5BrF4IyTz/RAoGAWb/l
fV17QtdE1S4fTUNqfxrT5G8YTjzvi3yS7CpLPWBuu1MOPAqzyNj22d1gZUn7obDp
ITylV1DzZRYL11QKZ6ogfHj+qg9W/UAlegbAP2J2z3iEach5rewFq2Yh5+S93tHZ
fciBUiGlnacjdvn1A0goSvwkSzPfV+dugRTvc28CgYANo3fEgAhbNRPxw7mwzOiM
wr4k9J6JlveGjqPgqsBkv6rPPIBH2zAMAWm+siroAhB2yaTmdhOWFI3AWJa8X5t0
WRP9OgmB7BQzr0pxxoNzNTq0+5Im6p4plpf7J/wQ7JhBTn1rUNsJh8kSZDtyrk4D
kfcgZmDk20JOE7uLH9Mx5g==
-----END PRIVATE KEY-----";

const TEST_PUBLIC_KEY_PEM: &str = "-----BEGIN PUBLIC KEY-----
MIIBIjANBgkqhkiG9w0BAQEFAAOCAQ8AMIIBCgKCAQEAzCOZ+2ay5FVATadsgbNO
0BlIPVszeZOpB+BRhKGjeJ8ZkBAaUXwSHbdjplsjhiqe8LJ8LEksJqAoM6tXXOFl
eVN1a/d7SmPyoWQdMFb7vPOi6zstKVyuhWMUfNG+e9gn8/0sutpRRbbFf1crGF8b
R7dTEa7m1rPGwS7jBMC+avb7EOPmVyZuIRqHwzDITTeCpT+R1YWu0DyFJdZyvPvB
+lGYDw8K58yOd5omN3P+9hFKWc63kSSwdNgfwFCMLao6GYdDqUOlpws3Ert6RmCe
23oO0DJ/uusklfzfjOstoF//Cf9QOfWn/dfAS1DN7BtmCsAUMn7uHxAbJX3O1gDr
6QIDAQAB
-----END PUBLIC KEY-----";

/// The release target the fixture publishes for.
pub(super) const TEST_TARGET: &str = "x86_64-unknown-linux-gnu";

/// What the fake binary's `clock repair` reports on stdout, standing in for a
/// real rewrite of a unit whose program had moved.
const CLOCK_REPAIR_REPORT: &str = "rewrote clock unit ~/Library/LaunchAgents/com.orbit.sweep.plist: it ran /opt/homebrew/bin/orbit, which no longer exists, and now runs ~/.orbit/bin/orbit (reloaded)";

/// How the fake replacement binary behaves when it is run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FakeBinary {
    /// Reports its version and succeeds at every subcommand.
    Healthy,
    /// Inspection succeeds but the older candidate can only read the store.
    ReadOnlyStore,
    /// Candidate cannot coordinate with protected clients.
    NoAdmissionContract,
    /// Post-replacement convergence step `migrate --confirm` fails until repaired.
    FailsMigrationConfirm,
}

/// A fake installation plus the release mirror it updates from.
pub(super) struct Fixture {
    _root: TempDir,
    /// The installed executable `orbit update` will replace.
    pub(super) executable: PathBuf,
    /// The file the fake binaries append their argv to.
    invocation_log: PathBuf,
    /// The workspace the convergence steps run in.
    workspace: PathBuf,
    mirror: PathBuf,
    installed_version: String,
}

impl Fixture {
    /// Build a fixture whose installed binary reports `installed_version`.
    pub(super) fn new(installed_version: &str) -> Self {
        let root = tempfile::tempdir().expect("fixture root");
        let bin = root.path().join("bin");
        let mirror = root.path().join("mirror");
        let workspace = root.path().join("workspace");
        for directory in [&bin, &mirror, &workspace] {
            std::fs::create_dir_all(directory).expect("fixture directory");
        }
        let invocation_log = root.path().join("invocations.log");
        let executable = bin.join("orbit");
        write_script(
            &executable,
            &script(installed_version, &invocation_log, FakeBinary::Healthy),
        );
        Self {
            _root: root,
            executable,
            invocation_log,
            workspace,
            mirror,
            installed_version: installed_version.to_string(),
        }
    }

    /// Publish `version` to the mirror, and make it the mirror's latest.
    pub(super) fn publish(&self, version: &str, behavior: FakeBinary) {
        self.publish_script(version, &script(version, &self.invocation_log, behavior));
    }

    /// Publish a candidate with a case-specific probe rendezvous.
    pub(super) fn publish_script(&self, version: &str, body: &[u8]) {
        let archive = tar_gz(body);
        let directory = self.mirror.join(format!("v{version}"));
        std::fs::create_dir_all(&directory).expect("release directory");
        let asset = release_archive_name(TEST_TARGET);
        std::fs::write(directory.join(&asset), &archive).expect("write archive");

        let digest = orbit_common::security::release::sha256_hex(&archive);
        let manifest = format!("{digest}  {asset}\n{}", version_entry(version));
        std::fs::write(directory.join(RELEASE_CHECKSUMS_FILENAME), &manifest)
            .expect("write manifest");
        std::fs::write(
            directory.join(RELEASE_CHECKSUMS_SIGNATURE_FILENAME),
            sign(manifest.as_bytes()),
        )
        .expect("write signature");
        std::fs::write(
            self.mirror.join(MIRROR_LATEST_FILE),
            format!("v{version}\n"),
        )
        .expect("write latest");
    }

    /// Publish arbitrary assets under one manifest, signed correctly or not.
    pub(super) fn publish_assets(
        &self,
        version: &str,
        assets: &[(&str, &[u8])],
        sign_correctly: bool,
    ) {
        self.publish_listed(version, &version_entry(version), assets, sign_correctly);
    }

    /// [`Self::publish_assets`] with the manifest's first lines given.
    pub(super) fn publish_listed(
        &self,
        version: &str,
        listed: &str,
        assets: &[(&str, &[u8])],
        sign_correctly: bool,
    ) {
        let directory = self.mirror.join(format!("v{version}"));
        std::fs::create_dir_all(&directory).expect("release directory");
        let mut manifest = listed.to_string();
        for (name, bytes) in assets {
            std::fs::write(directory.join(name), bytes).expect("write asset");
            let digest = orbit_common::security::release::sha256_hex(bytes);
            manifest.push_str(&format!("{digest}  {name}\n"));
        }
        std::fs::write(directory.join(RELEASE_CHECKSUMS_FILENAME), &manifest)
            .expect("write manifest");
        let signed = if sign_correctly {
            manifest
        } else {
            format!("{manifest}# not what was published\n")
        };
        std::fs::write(
            directory.join(RELEASE_CHECKSUMS_SIGNATURE_FILENAME),
            sign(signed.as_bytes()),
        )
        .expect("write signature");
    }

    /// A source reading this fixture's release mirror.
    pub(super) fn source(&self) -> DirectoryReleaseSource {
        DirectoryReleaseSource::new(self.mirror.clone())
    }

    /// Path of a published mirror input, including the latest-version marker.
    pub(super) fn mirror_input(&self, version: &str, asset: &str) -> PathBuf {
        if asset == MIRROR_LATEST_FILE {
            self.mirror.join(asset)
        } else {
            self.mirror.join(format!("v{version}")).join(asset)
        }
    }

    /// Build the update environment for this fixture.
    pub(super) fn environment(&self) -> UpdateEnvironment {
        let cwd = self.workspace.clone();
        UpdateEnvironment {
            env: orbit_common::EnvSnapshot::capture(),
            admission_roots: vec![self._root.path().join("global")],
            install_channel: InstallChannel::Managed {
                install_dir: self.executable.parent().expect("bin dir").to_path_buf(),
            },
            executable: self.executable.clone(),
            current_version: self.installed_version.clone(),
            target_triple: TEST_TARGET.to_string(),
            source: Box::new(self.source()),
            trusted_keys: test_trusted_keys(),
            today: NaiveDate::from_ymd_opt(2026, 9, 5).expect("valid date"),
            workspace: Some(UpdateWorkspace {
                root_argument: Some(cwd.join(".orbit")),
                root: cwd.join(".orbit"),
                cwd,
            }),
            bundled_bwrap_installed: false,
            probe_timeout: std::time::Duration::from_secs(30),
        }
    }

    /// What the installed executable reports for `--version`.
    pub(super) fn installed_reports(&self) -> String {
        format!(
            "orbit {}",
            orbit_cmd::update::converge::probe_version(
                &self.executable,
                std::time::Duration::from_secs(30),
            )
            .expect("run installed binary")
        )
    }

    /// Every argv the fake binaries have been invoked with, in order.
    pub(super) fn invocations(&self) -> Vec<String> {
        std::fs::read_to_string(&self.invocation_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// Whether the flow left a staged executable in the install directory.
    pub(super) fn staging_file_remains(&self) -> bool {
        std::fs::read_dir(self.executable.parent().expect("bin dir"))
            .expect("read install dir")
            .filter_map(Result::ok)
            .any(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".orbit-update-staged")
            })
    }

    /// Allow subsequent `migrate --confirm` calls for `FakeBinary::FailsMigrationConfirm` to succeed.
    pub(super) fn repair_migration(&self) {
        std::fs::write(format!("{}.repaired", self.invocation_log.display()), b"")
            .expect("write repaired marker");
    }
}

/// The manifest line that names `version` as the release.
pub(super) fn version_entry(version: &str) -> String {
    let digest = orbit_common::security::release::sha256_hex(format!("{version}\n").as_bytes());
    format!("{digest}  {RELEASE_VERSION_FILENAME}\n")
}

/// Materialize the throwaway signing pair in one isolated installation. These
/// cases exercise release verification, not key generation; retain real RSA
/// signatures without paying for fresh random primes for each contract row.
pub(super) fn write_signing_keypair(directory: &Path) -> (PathBuf, PathBuf) {
    let private = directory.join("release-test.pem");
    let public = directory.join("release-test.pub");
    std::fs::write(&private, TEST_PRIVATE_KEY_PEM).expect("test private key");
    std::fs::write(&public, TEST_PUBLIC_KEY_PEM).expect("test public key");
    (private, public)
}

/// Make each contract row observable in libtest and isolated-child output.
/// A thread-scoped subscriber avoids changing other fixtures' tracing state.
pub(super) fn trace_contract_rows() -> tracing::subscriber::DefaultGuard {
    tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::INFO)
            .without_time()
            .with_ansi(false)
            .with_writer(std::io::stderr)
            .finish(),
    )
}

/// Test trust set carrying the throwaway key above.
pub(super) fn test_trusted_keys() -> &'static [TrustedReleaseKey] {
    &[TrustedReleaseKey {
        id: "orbit-test-key-1",
        not_after: "2099-12-31",
        revoked_at: None,
        public_key_pem: TEST_PUBLIC_KEY_PEM,
    }]
}

/// A default request: latest version, apply, no downgrade.
pub(super) fn request() -> UpdateRequest {
    UpdateRequest::default()
}

fn sign(message: &[u8]) -> Vec<u8> {
    let key = PrivateKey::from_pkcs8_pem(TEST_PRIVATE_KEY_PEM).expect("test private key");
    SigningKey::<Sha256>::new(key).sign(message).to_vec()
}

/// A `sh` stand-in for the `orbit` binary: it answers `--version` and records
/// every other invocation so a test can assert the convergence order.
fn script(version: &str, log: &Path, behavior: FakeBinary) -> Vec<u8> {
    let contract = if behavior == FakeBinary::NoAdmissionContract {
        "{}"
    } else {
        r#"{"schema_version":1,"contract":"executable-generation-v1"}"#
    };
    let inspection = if behavior == FakeBinary::ReadOnlyStore {
        // Keep every other compatibility check satisfied so only read_only
        // can prevent this candidate from authorizing a downgrade.
        r#"{"up_to_date":true,"schema":{"current":21,"supported":21},"layout":{"current":3,"supported":3},"forward_compatible":{"read_only":true}}"#
    } else {
        r#"{"up_to_date":true,"schema":{"current":21,"supported":21},"layout":{"current":3,"supported":3},"forward_compatible":{"read_only":false}}"#
    };
    let migration_confirm = if behavior == FakeBinary::FailsMigrationConfirm {
        format!(
            "if [ \"$1\" = migrate ] && [ \"$2\" = --confirm ] && [ ! -f '{log}.repaired' ]; then exit 1; fi\n",
            log = log.display()
        )
    } else {
        String::new()
    };
    format!(
        "#!/bin/sh\n\
         if [ \"$1\" = --version ]; then echo 'orbit {version}'; exit 0; fi\n\
         if [ \"$1\" = update ] && [ \"$2\" = --contract ]; then echo '{contract}'; exit 0; fi\n\
         all_args=\"$*\"\n\
         if [ \"$1\" = --root ]; then shift 2; fi\n\
         echo \"{version}: $all_args\" >> '{log}'\n\
         if [ \"$1\" = clock ]; then echo '{CLOCK_REPAIR_REPORT}'; fi\n\
         if [ \"$1\" = migrate ] && [ \"$2\" = --dry-run ]; then echo '{inspection}'; fi\n\
         {migration_confirm}\
         exit 0\n",
        log = log.display()
    )
    .into_bytes()
}

fn write_script(path: &Path, body: &[u8]) {
    use std::os::unix::fs::PermissionsExt;

    std::fs::write(path, body).expect("write script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("chmod script");
}

/// Pack `body` as the single `orbit` member of a gzipped tar, the shape every
/// published release archive has.
fn tar_gz(body: &[u8]) -> Vec<u8> {
    let mut header = tar::Header::new_ustar();
    header.set_size(body.len() as u64);
    header.set_mode(0o755);
    header.set_entry_type(tar::EntryType::Regular);
    header.set_path("orbit").expect("member name");
    header.set_cksum();
    let mut builder = tar::Builder::new(Vec::new());
    builder.append(&header, body).expect("append member");
    let tar = builder.into_inner().expect("finish tar");
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    encoder.write_all(&tar).expect("gzip");
    encoder.finish().expect("finish gzip")
}

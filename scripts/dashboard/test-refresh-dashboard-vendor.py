#!/usr/bin/env python3
"""Exercise the vendor refresh offline with hostile and ordinary npm tarballs."""

import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
import self_test_hang
import shutil
import tarfile
import tempfile
import unittest


SCRIPTS = Path(__file__).resolve().parent
SPEC = importlib.util.spec_from_file_location("vendor_checker", SCRIPTS / "check-dashboard-vendor.py")
CHECKER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECKER)
PAYLOAD = b"refreshed fixture asset\n"


class RefreshTests(unittest.TestCase):
    def setUp(self):
        scratch = SCRIPTS.parents[1] / ".orbit" / "tmp"
        scratch.mkdir(parents=True, exist_ok=True)
        temporary = tempfile.TemporaryDirectory(prefix="vendor-refresh-", dir=scratch)
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.repo = self.root / "repo"
        self.scripts = self.repo / "scripts/dashboard"
        self.scripts.mkdir(parents=True)
        for name in ("refresh-dashboard-vendor.sh", "check-dashboard-vendor.py"):
            shutil.copy2(SCRIPTS / name, self.scripts / name)
        CHECKER.write_fixture(self.repo)
        self.package = self.repo / CHECKER.PACKAGE_DIR
        self.vendor = self.repo / CHECKER.VENDOR_DIR
        self.manifest = self.vendor / CHECKER.MANIFEST_NAME
        self.assets = json.loads(self.manifest.read_text())["assets"]
        self.before = {path: path.read_bytes() for path in self.package.rglob("*") if path.is_file()}
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.tmp = self.root / "tmp"
        self.tmp.mkdir()
        self.sentinel = self.tmp / "escaped"
        self.tarball = self.root / "fixture.tgz"
        self.extraction_log = self.root / "extraction.log"
        self.npm_log = self.root / "npm.log"
        self.write_program("npm", """import json, os, shutil, sys
from pathlib import Path
with open(os.environ['VENDOR_TEST_NPM_LOG'], 'a') as log:
    log.write(sys.argv[1] + '\\n')
if sys.argv[1] == 'pack':
    destination = Path(sys.argv[sys.argv.index('--pack-destination') + 1])
    shutil.copyfile(os.environ['VENDOR_TEST_TARBALL'], destination / 'fixture.tgz')
    print(json.dumps([{'filename': 'fixture.tgz'}]))
elif sys.argv[1] == 'install':
    # Lock generation runs in a private directory holding the package
    # identity; record it so the test can check it is not the checkout.
    with open(os.environ['VENDOR_TEST_NPM_LOG'] + '.cwd', 'a') as log:
        log.write(os.getcwd() + '\\n')
    if 'VENDOR_TEST_LOCK' in os.environ:
        Path('package-lock.json').write_text(os.environ['VENDOR_TEST_LOCK'])
    if os.environ.get('VENDOR_TEST_INSTALL_STATUS'):
        raise SystemExit(int(os.environ['VENDOR_TEST_INSTALL_STATUS']))
else:
    raise SystemExit('unexpected npm command')
""")
        # The old signature rejects filter before entering the function. With
        # no filter it reproduces older Python's unsafe extraction behavior.
        self.write_program("python3", """import errno, os, sys, tarfile
if sys.argv[1] != '-':
    os.execv(sys.executable, [sys.executable, *sys.argv[1:]])
from pathlib import Path as _PatchedPath
if os.environ.get('VENDOR_TEST_INJECT_EXDEV') == '1':
    def _exdev_replace(self, target):
        raise OSError(errno.EXDEV, 'Invalid cross-device link')
    _PatchedPath.replace = _exdev_replace
if os.environ.get('VENDOR_TEST_FAIL_PUBLISH'):
    _real_replace = _PatchedPath.replace
    def _failing_replace(self, target):
        if _PatchedPath(target).name == os.environ['VENDOR_TEST_FAIL_PUBLISH']:
            raise OSError(errno.EIO, 'injected publication failure')
        return _real_replace(self, target)
    _PatchedPath.replace = _failing_replace
if os.environ.get('VENDOR_TEST_FAIL_RESTORE'):
    import shutil as _shutil
    _real_copyfile = _shutil.copyfile
    _refuse_restore = set(os.environ['VENDOR_TEST_FAIL_RESTORE'].split(','))
    def _failing_copyfile(src, dst, *, follow_symlinks=True):
        if _PatchedPath(dst).name in _refuse_restore and _PatchedPath(src).parent.name == 'backups':
            if os.environ.get('VENDOR_TEST_RESTORE_LOG'):
                with open(os.environ['VENDOR_TEST_RESTORE_LOG'], 'a') as log:
                    log.write(_PatchedPath(dst).name + '\\n')
            raise PermissionError(errno.EACCES, 'injected read-only restore refusal', str(dst))
        return _real_copyfile(src, dst, follow_symlinks=follow_symlinks)
    _shutil.copyfile = _failing_copyfile
original = tarfile.TarFile.extractall
tarfile.TarFile.extraction_filter = staticmethod(lambda member, destination: member)
def legacy_extractall(self, path='.', members=None, *, numeric_owner=False):
    with open(os.environ['VENDOR_TEST_EXTRACTION_LOG'], 'a') as log:
        log.write('unfiltered extraction\\n')
    return original(self, path, members, numeric_owner=numeric_owner)
tarfile.TarFile.extractall = legacy_extractall
sys.argv = sys.argv[1:]
exec(compile(sys.stdin.read(), '<refresh-dashboard-vendor>', 'exec'))
""")

    def write_program(self, name, body):
        path = self.bin / name
        path.write_text(f"#!{sys.executable}\n" + body)
        path.chmod(0o755)

    def write_tarball(self, extra=(), include_assets=True):
        with tarfile.open(self.tarball, "w:gz") as archive:
            directory = tarfile.TarInfo("package")
            directory.type = tarfile.DIRTYPE
            archive.addfile(directory)
            if include_assets:
                for asset in self.assets:
                    member = tarfile.TarInfo(f"package/{asset['npm_file']}")
                    member.size = len(PAYLOAD)
                    archive.addfile(member, io.BytesIO(PAYLOAD))
            for member in extra:
                data = io.BytesIO(b"escape") if member.isfile() else None
                if data is not None:
                    member.size = len(data.getvalue())
                archive.addfile(member, data)

    def refresh(self, extra_env=None):
        env = dict(os.environ, PATH=f"{self.bin}:{os.environ['PATH']}", TMPDIR=str(self.tmp),
                   VENDOR_TEST_TARBALL=str(self.tarball), VENDOR_TEST_NPM_LOG=str(self.npm_log),
                   VENDOR_TEST_EXTRACTION_LOG=str(self.extraction_log))
        if extra_env:
            env.update(extra_env)
        return self_test_hang.run(
            ["bash", str(self.scripts / "refresh-dashboard-vendor.sh")],
            step="refresh-dashboard-vendor",
            cwd=self.repo, env=env, text=True, capture_output=True)

    def assert_refused(self, result):
        self.assertFalse(self.sentinel.exists(), "archive wrote outside its extraction directory")
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(self.extraction_log.exists(), "refresh called unfiltered extractall")
        for path, content in self.before.items():
            self.assertEqual(path.read_bytes(), content, f"failed refresh changed {path}")
        self.assertNotIn("install", self.npm_log.read_text().splitlines())

    def assert_unchanged(self, result, step):
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(step, result.stderr)
        self.assertIn("vendor blobs, manifest and lockfile are unchanged", result.stderr)
        after = {path: path.read_bytes() for path in self.package.rglob("*") if path.is_file()}
        self.assertEqual(after, self.before)

    def assert_refused_without_unchanged_suffix(self, result, message):
        self.assert_refused(result)
        self.assertIn("refresh-dashboard-vendor:", result.stderr)
        self.assertIn(message, result.stderr)
        self.assertNotIn("vendor blobs, manifest and lockfile are unchanged", result.stderr)

    def refreshed_lock(self):
        lock = json.loads((self.package / CHECKER.LOCKFILE_NAME).read_text())
        lock["packages"]["node_modules/dompurify"]["integrity"] = "sha512-fixture"
        return json.dumps(lock, indent=2) + "\n"

    def test_failed_lock_generation_leaves_every_record_unchanged(self):
        # Valid assets are packed and staged; npm then fails after writing a
        # partial lockfile. Nothing may be published.
        self.write_tarball()
        result = self.refresh(extra_env={"VENDOR_TEST_INSTALL_STATUS": "7",
                                         "VENDOR_TEST_LOCK": "{ partial"})
        self.assert_unchanged(result, "lockfile generation failed (npm install --package-lock-only exited 7)")
        self.assertEqual(self.npm_log.read_text().splitlines(), ["pack", "pack", "install"])
        install_cwd = Path(Path(str(self.npm_log) + ".cwd").read_text().strip())
        self.assertNotEqual(install_cwd.resolve(), self.package.resolve())

    def test_inconsistent_staged_lockfile_is_refused_before_publication(self):
        self.write_tarball()
        lock = json.loads(self.refreshed_lock())
        lock["packages"]["node_modules/dompurify"]["version"] = "1.0.0"
        result = self.refresh(extra_env={"VENDOR_TEST_LOCK": json.dumps(lock)})
        self.assert_unchanged(result, "staged records failed check-dashboard-vendor.py (exit 1)")
        self.assertIn("node_modules/dompurify is '1.0.0'", result.stderr)

    def test_failed_publication_restores_every_record(self):
        self.write_tarball()
        for name in (CHECKER.LOCKFILE_NAME, CHECKER.MANIFEST_NAME, self.assets[-1]["path"]):
            with self.subTest(failing=name):
                result = self.refresh(extra_env={"VENDOR_TEST_FAIL_PUBLISH": name,
                                                 "VENDOR_TEST_LOCK": self.refreshed_lock()})
                self.assert_unchanged(result, "publication failed")

    def test_failed_publication_on_readonly_readable_target_rolls_back_earlier_records(self):
        # A readable destination (e.g. package-lock.json) whose publication and
        # restoration both refuse writes must be left alone so earlier blobs
        # and the manifest still roll back cleanly.
        self.write_tarball()
        restore_log = self.root / "restore-attempts.log"
        result = self.refresh(extra_env={
            "VENDOR_TEST_FAIL_PUBLISH": CHECKER.LOCKFILE_NAME,
            "VENDOR_TEST_FAIL_RESTORE": CHECKER.LOCKFILE_NAME,
            "VENDOR_TEST_RESTORE_LOG": str(restore_log),
            "VENDOR_TEST_LOCK": self.refreshed_lock(),
        })
        self.assert_unchanged(result, "publication failed")
        self.assertFalse(restore_log.exists(), "unchanged destination should not be overwritten on rollback")

    def test_rollback_continues_past_restore_failure_and_reports_inconsistency(self):
        # If an earlier replaced destination (vendor-manifest.json) fails to
        # restore, rollback must still restore every remaining prior blob,
        # leave the unchanged lockfile untouched, and report inconsistency.
        self.write_tarball()
        result = self.refresh(extra_env={
            "VENDOR_TEST_FAIL_PUBLISH": CHECKER.LOCKFILE_NAME,
            "VENDOR_TEST_FAIL_RESTORE": CHECKER.MANIFEST_NAME,
            "VENDOR_TEST_LOCK": self.refreshed_lock(),
        })
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("rollback left inconsistent state", result.stderr)
        self.assertIn(CHECKER.MANIFEST_NAME, result.stderr)
        self.assertNotIn("vendor blobs, manifest and lockfile are unchanged", result.stderr)
        for asset in self.assets:
            path = self.vendor / asset["path"]
            self.assertEqual(path.read_bytes(), self.before[path], f"blob {path} was stranded")
        lock_path = self.package / CHECKER.LOCKFILE_NAME
        self.assertEqual(lock_path.read_bytes(), self.before[lock_path])
        self.assertNotEqual(self.manifest.read_bytes(), self.before[self.manifest])

    def test_successful_refresh_publishes_the_generated_lockfile(self):
        self.write_tarball()
        lock = self.refreshed_lock()
        result = self.refresh(extra_env={"VENDOR_TEST_LOCK": lock})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((self.package / CHECKER.LOCKFILE_NAME).read_text(), lock)
        manifest = json.loads(self.manifest.read_text())
        for asset in manifest["assets"]:
            self.assertEqual((self.vendor / asset["path"]).read_bytes(), PAYLOAD)
            self.assertEqual(asset["sha256"], hashlib.sha256(PAYLOAD).hexdigest())
        self.assertEqual(CHECKER.check_vendor(self.repo), [])
        # The guard ran on the staged set and again on the published tree.
        self.assertEqual(result.stdout.count("vendored dashboard JS matches recorded pins"), 2)

    def test_escaping_member_with_expected_assets_is_refused(self):
        # ../../../ escapes both extract-<package> and the mktemp directory,
        # leaving a sentinel that the refresh's EXIT trap cannot clean up.
        for name in ("package/../../../escaped", str(self.sentinel)):
            with self.subTest(name=name):
                self.write_tarball([tarfile.TarInfo(name)])
                self.assert_refused_without_unchanged_suffix(
                    self.refresh(), f"has unsafe member {name!r}"
                )

    def test_links_and_special_members_are_refused(self):
        for kind in (tarfile.SYMTYPE, tarfile.LNKTYPE, tarfile.FIFOTYPE):
            with self.subTest(kind=kind):
                member = tarfile.TarInfo("package/link")
                member.type = kind
                member.linkname = str(self.tmp)
                follow = tarfile.TarInfo("package/link/escaped")
                self.write_tarball([member, follow])
                self.assert_refused_without_unchanged_suffix(
                    self.refresh(), "has unsupported member 'package/link'"
                )

    def test_missing_asset_is_refused(self):
        self.write_tarball(include_assets=False)
        self.assert_refused_without_unchanged_suffix(
            self.refresh(), f"is missing {self.assets[0]['npm_file']}"
        )

    def test_safe_archive_refreshes_assets_without_extraction(self):
        self.write_tarball()
        result = self.refresh()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(self.extraction_log.exists())
        manifest = json.loads(self.manifest.read_text())
        for asset in manifest["assets"]:
            self.assertEqual((self.vendor / asset["path"]).read_bytes(), PAYLOAD)
            self.assertEqual(asset["sha256"], hashlib.sha256(PAYLOAD).hexdigest())
        self.assertEqual(self.npm_log.read_text().splitlines(), ["pack", "pack", "install"])

    def test_cross_device_install_succeeds(self):
        # Simulate TMPDIR on another filesystem by forcing every staged
        # Path.replace to raise EXDEV; the refresh must still install the
        # validated bytes (copy fallback) instead of failing like the
        # pre-fix bare replace did.
        self.write_tarball()
        result = self.refresh(extra_env={"VENDOR_TEST_INJECT_EXDEV": "1"})
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(self.extraction_log.exists())
        manifest = json.loads(self.manifest.read_text())
        for asset in manifest["assets"]:
            self.assertEqual((self.vendor / asset["path"]).read_bytes(), PAYLOAD)
            self.assertEqual(asset["sha256"], hashlib.sha256(PAYLOAD).hexdigest())
        self.assertEqual(self.npm_log.read_text().splitlines(), ["pack", "pack", "install"])
        leftovers = [path for path in self.vendor.iterdir()
                     if path.name.startswith(".vendor-refresh-")]
        self.assertEqual(leftovers, [])


if __name__ == "__main__":
    unittest.main()

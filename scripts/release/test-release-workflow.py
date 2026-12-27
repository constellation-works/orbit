#!/usr/bin/env python3
"""Execute release publication and Homebrew scripts offline with hostile inputs."""

import base64
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import re
import shutil
import stat
import sys
import tarfile
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "ci"))
import self_test_hang
from guard_scratch import SCRATCH_ROOT
import socket
import subprocess
import tempfile
import textwrap
import threading
import time
import unittest

try:
    import yaml
except ImportError:
    yaml = None


ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/release.yml"
MACOS_BUNDLE = "orbit-desktop-universal-apple-darwin.dmg"
LINUX_BUNDLES = (
    "orbit-desktop-x86_64-unknown-linux-gnu.deb",
    "orbit-desktop-x86_64-unknown-linux-gnu.AppImage",
    "orbit-desktop-aarch64-unknown-linux-gnu.deb",
    "orbit-desktop-aarch64-unknown-linux-gnu.AppImage",
)
DESKTOP_BUNDLES = (MACOS_BUNDLE, *LINUX_BUNDLES)
APPLE_SECRETS = ("APPLE_CERTIFICATE", "APPLE_CERTIFICATE_PASSWORD", "APPLE_SIGNING_IDENTITY",
                 "APPLE_ID", "APPLE_PASSWORD", "APPLE_TEAM_ID")
CLI_VERSION = "orbit-version.txt"
DESKTOP_VERSION = "orbit-desktop-version.txt"
DESKTOP_MANIFEST = "orbit-desktop-checksums.txt"
DESKTOP_SIGNATURE = DESKTOP_MANIFEST + ".sig"
# The smoke job must use the Ubuntu 24.04 image pinned to a manifest digest.
UBUNTU_24_04_DIGEST_PINNED_IMAGE = re.compile(r"ubuntu:24\.04@sha256:[0-9a-f]{64}")


def is_ubuntu_24_04_digest_pinned_image(reference):
    return (isinstance(reference, str)
            and UBUNTU_24_04_DIGEST_PINNED_IMAGE.fullmatch(reference) is not None)


def remaining_until(deadline, clock=time.monotonic):
    """Seconds left before the absolute monotonic deadline; expired work is refused."""
    left = deadline - clock()
    if left <= 0:
        raise TimeoutError("publish barrier deadline expired")
    return left


def serve_publish_barrier(listener, deadline, labels, errors, on_arrival=lambda: None,
                          clock=time.monotonic):
    """Release both peers only if every step finishes within the shared deadline.

    Ready sockets do not extend the budget: the deadline is checked before each
    accept, after each label and again before any success marker is sent.
    """
    connections = []
    try:
        for _ in range(2):
            listener.settimeout(remaining_until(deadline, clock))
            connection, _ = listener.accept()
            connections.append(connection)
            label = bytearray()
            while not label.endswith(b"\n"):
                connection.settimeout(remaining_until(deadline, clock))
                chunk = connection.recv(64)
                if not chunk:
                    raise EOFError("barrier peer disconnected")
                label.extend(chunk)
            remaining_until(deadline, clock)
            labels.append(label.rstrip(b"\n").decode())
            on_arrival()
        remaining_until(deadline, clock)
        for connection in connections:
            connection.settimeout(remaining_until(deadline, clock))
            connection.sendall(b"+")
    except (OSError, EOFError) as exc:
        errors["barrier"] = exc
    finally:
        for connection in connections:
            connection.close()
        listener.close()


@unittest.skipIf(yaml is None, "PyYAML not installed; the workflow guard skips locally without it")
class ReleaseWorkflowTests(unittest.TestCase):
    def test_bundled_bwrap_exits_and_cleans_up_on_term(self):
        tools = self.root / "tools"
        tools.mkdir()
        # Tool discovery precedes the fetch. No build or network is needed.
        for name in ("cc", "make", "meson", "ninja", "pkg-config", "readelf", "sha256sum", "strip", "tar", "xz"):
            (tools / name).symlink_to(shutil.which("true"))
        curl = tools / "curl"
        curl.write_text('#!/bin/sh\n: > "$4"\nkill -TERM "$PPID"\n')
        curl.chmod(0o755)
        output = self.root / "output"
        temporary = self.root / "temp"
        temporary.mkdir()
        result = self_test_hang.run(
            ["sh", str(ROOT / "scripts/build/build-bundled-bwrap.sh"), str(output)],
            env=dict(self.env, PATH=f"{tools}{os.pathsep}{self.env['PATH']}", TMPDIR=str(temporary)),
            capture_output=True, text=True, step="cancel bundled bubblewrap build",
        )
        self.assertEqual(result.returncode, 143, result.stdout + result.stderr)
        self.assertEqual(list(temporary.iterdir()), [])
        self.assertEqual(list(output.iterdir()), [])

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT, prefix="release-workflow-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        self.env = dict(PATH=os.environ["PATH"], LANG="C", TMPDIR=str(self.root),
                        GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull)
        document = yaml.safe_load(WORKFLOW.read_text())
        self.workflow = document
        self.workflow_name = document["name"]
        self.jobs = document["jobs"]
        self.metadata = next(step for step in self.jobs["publish-release"]["steps"]
                             if step.get("id") == "metadata")
        self.tap = self.jobs["bump-homebrew-tap"]
        self.tap_runs = [step for step in self.tap["steps"] if "run" in step]
        self.preflight = self.jobs["desktop-preflight"]["steps"][0]
        # Values of the non-secret expressions desktop steps bind to env.
        self.bindings = {
            "${{ github.event_name }}": "push",
            "${{ inputs.tag }}": "",
            "${{ vars.ORBIT_DESKTOP_RELEASE }}": "",
            "${{ needs.desktop-preflight.outputs.tag }}": "v1.2.3",
            "${{ needs.desktop-preflight.outputs.macos }}": "true",
        }
        self.apple_secrets = {name: f"offline-{name.lower()}" for name in APPLE_SECRETS}
        self.outputs = dict(version="1.2.3-rc.1",
                            darwin_arm_asset="orbit-aarch64-apple-darwin.tar.gz",
                            darwin_arm_sha="a" * 64,
                            darwin_intel_asset="orbit-x86_64-apple-darwin.tar.gz",
                            darwin_intel_sha="b" * 64)
        dist = self.root / "dist"
        dist.mkdir()
        (dist / "orbit-checksums.txt").write_text(
            f"{'a' * 64}  {self.outputs['darwin_arm_asset']}\n"
            f"{'b' * 64}  {self.outputs['darwin_intel_asset']}\n")
        self.output = self.root / "output"

    def run_script(self, step, cwd=None, timeout=None, **values):
        # Resolve the actual step env bindings, as Actions does, without ever
        # substituting expressions into Bash source.
        env = dict(self.env)
        for key, value in step.get("env", {}).items():
            output = re.fullmatch(r"\$\{\{ needs\.publish-release\.outputs\.(\w+) \}\}", value)
            if output:
                env[key] = self.outputs[output[1]]
            elif value in ("${{ secrets.TAP_GITHUB_TOKEN }}", "${{ github.token }}"):
                env[key] = "offline-test-token"
            elif value == "${{ secrets.ORBIT_RELEASE_SIGNING_KEY_PEM }}":
                env[key] = self.signing_key.read_text()
            elif value in self.bindings:
                env[key] = self.bindings[value]
            elif (secret := re.fullmatch(r"\$\{\{ secrets\.(APPLE_\w+) \}\}", value)):
                env[key] = self.apple_secrets.get(secret[1], "")
            else:
                self.fail(f"unsupported workflow env binding: {key}")
        env.update(values)
        return self_test_hang.run(
            ["bash", "-e", "-o", "pipefail", "-c", step["run"]],
            step=str(step.get("id") or step.get("name") or "workflow step"),
            cwd=cwd or self.root, env=env, text=True, capture_output=True,
            timeout=timeout)

    def git(self, *arguments):
        result = self_test_hang.run(
            ["git", *arguments], step="git", cwd=self.root, env=self.env,
            text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        return result.stdout.strip()

    def prepare_desktop(self):
        if hasattr(self, "remote"):
            return
        self.remote = self.root / "release"
        self.remote.mkdir()
        self.upload_log = self.root / "uploads.jsonl"
        self.signing_key = self.root / "signing-key.pem"
        public_key = self.root / "npm/release-signing.pub"
        public_key.parent.mkdir()
        for args in (("genpkey", "-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256",
                      "-out", str(self.signing_key)),
                     ("pkey", "-in", str(self.signing_key), "-pubout", "-out", str(public_key))):
            result = self_test_hang.run(
                ["openssl", *args], step="openssl", capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
        for name in DESKTOP_BUNDLES:
            (self.root / "dist" / name).write_bytes(f"rebuilt {name}".encode())

        # A file-backed release API at the public gh command boundary. In
        # particular, upload checks ALL names before writing any file, as gh
        # does without --clobber. No network or real release credentials.
        binary_dir = self.root / "bin"
        binary_dir.mkdir()
        gh = binary_dir / "gh"
        gh.write_text(textwrap.dedent('''\
            #!/usr/bin/env python3
            import json
            import os
            from pathlib import Path
            import shutil
            import sys

            args = sys.argv[1:]
            remote = Path(os.environ["FAKE_RELEASE"])
            assert args[0] == "release", args
            command, tag = args[1:3]
            accepted = os.environ.get("FAKE_ACCEPT_TAGS", "v1.2.3").split(",")
            if tag not in accepted:
                sys.exit("release not found")
            options = args[3:]
            def option(name):
                index = options.index(name)
                value = options[index + 1]
                del options[index:index + 2]
                return value
            assert option("--repo") == "offline/orbit", args
            if command == "view":
                # Optional same-process gate so two publishers can prove they
                # both reached gh before either uploads. Unset in every other test.
                barrier = os.environ.get("FAKE_GH_BARRIER")
                if barrier:
                    import socket
                    import time
                    deadline = float(os.environ["FAKE_GH_BARRIER_DEADLINE"])
                    def remaining():
                        left = deadline - time.monotonic()
                        if left <= 0:
                            sys.exit("publish barrier deadline expired")
                        return left
                    host, port = barrier.rsplit(":", 1)
                    with socket.create_connection((host, int(port)), timeout=remaining()) as gate:
                        gate.settimeout(remaining())
                        label = os.environ.get("FAKE_GH_BARRIER_LABEL", "publish")
                        gate.sendall(label.encode() + b"\\n")
                        gate.settimeout(remaining())
                        assert gate.recv(1) == b"+"
                        remaining()
                fields = option("--json")
                if fields == "tagName":
                    assert option("--jq") == ".tagName", args
                    print(tag)
                else:
                    assert fields == "assets", args
                    assert option("--jq") == ".assets[].name", args
                    print("\\n".join(sorted(p.name for p in remote.iterdir())))
                assert not options, args
            elif command == "download":
                name = option("--pattern")
                destination = Path(option("--dir")) / name
                assert options == ["--clobber"], args
                shutil.copyfile(remote / name, destination)
            elif command == "upload":
                paths = [Path(value) for value in options]
                assert paths and not any(value.startswith("--") for value in options), args
                if any((remote / path.name).exists() for path in paths):
                    sys.exit("asset under the same name already exists")
                for path in paths:
                    log = Path(os.environ["FAKE_UPLOAD_LOG"])
                    count = len(log.read_text().splitlines()) if log.exists() else 0
                    if count == int(os.environ.get("FAIL_AFTER_UPLOADS", "-1")):
                        sys.exit("injected upload interruption")
                    shutil.copyfile(path, remote / path.name)
                    with log.open("a") as output:
                        output.write(json.dumps(path.name) + "\\n")
            else:
                raise AssertionError(args)
            '''))
        gh.chmod(0o755)
        self.env.update(PATH=str(binary_dir) + os.pathsep + self.env["PATH"],
                        FAKE_RELEASE=str(self.remote), FAKE_UPLOAD_LOG=str(self.upload_log),
                        GITHUB_REPOSITORY="offline/orbit")

    def plan_desktop(self, **values):
        """Run desktop-preflight; return its outputs, or None when it fails."""
        self.prepare_desktop()
        self.output.write_text("")
        summary = self.root / "summary.md"
        summary.write_text("")
        values.setdefault("GITHUB_REF_NAME", "v1.2.3")
        result = self.run_script(self.preflight, GITHUB_OUTPUT=str(self.output),
                                 GITHUB_STEP_SUMMARY=str(summary), **values)
        self.plan_log = result.stdout + result.stderr + summary.read_text()
        if result.returncode:
            self.assertEqual(self.output.read_text(), "", "a failed plan must publish no outputs")
            return None
        return dict(line.split("=", 1) for line in self.output.read_text().splitlines())

    def publish_desktop(self, cwd=None, timeout=None, **values):
        for step in self.jobs["publish-desktop"]["steps"]:
            if "run" in step:
                result = self.run_script(step, cwd=cwd, timeout=timeout, **values)
                if result.returncode:
                    return result
        return result

    def require_desktop_publish_serialization(self):
        """The job concurrency group is the cross-run lock GitHub holds for the whole job."""
        self.assertIsNone(self.workflow.get("concurrency"),
                          "only publish-desktop waits; other release jobs keep running")
        for name, job in self.jobs.items():
            if name == "publish-desktop":
                continue
            self.assertNotIn("concurrency", job,
                             f"{name} stays outside desktop publication serialization")
        concurrency = self.jobs["publish-desktop"].get("concurrency")
        self.assertIsInstance(concurrency, dict,
                              "tag pushes, dispatches and reruns share one publish-desktop group")
        self.assertIs(concurrency.get("cancel-in-progress"), False,
                      "an active publish-desktop uploader must finish; a later attempt must not cancel it")
        self.assertEqual(concurrency.get("queue"), "max",
                         "every waiting publisher for one tag stays queued behind the active uploader")
        group = concurrency.get("group")
        self.assertIsInstance(group, str)
        expressions = {" ".join(expr.split())
                       for expr in re.findall(r"\$\{\{\s*([^}]+?)\s*\}\}", group)}
        self.assertEqual(expressions, {"github.workflow", "needs.desktop-preflight.outputs.tag"},
                         "the group follows the preflight tag inside this workflow, for every trigger")
        return group

    def desktop_publish_group(self, tag):
        group = self.require_desktop_publish_serialization()
        rendered = re.sub(r"\$\{\{\s*github\.workflow\s*\}\}", str(self.workflow_name), group)
        rendered = re.sub(r"\$\{\{\s*needs\.desktop-preflight\.outputs\.tag\s*\}\}", tag, rendered)
        self.assertNotIn("${{", rendered, rendered)
        self.assertIn(str(self.workflow_name), rendered)
        self.assertIn(tag, rendered)
        return rendered

    def stage_release_checkout(self, root: Path) -> Path:
        """A second tag's tree: local bundles, the release public key, and an empty release."""
        dist = root / "dist"
        dist.mkdir(parents=True)
        for name in DESKTOP_BUNDLES:
            (dist / name).write_bytes(f"rebuilt {name}".encode())
        public_key = root / "npm" / "release-signing.pub"
        public_key.parent.mkdir(parents=True)
        public_key.write_bytes((self.root / "npm" / "release-signing.pub").read_bytes())
        remote = root / "release"
        remote.mkdir()
        return remote

    def uploaded_names(self):
        return [json.loads(line) for line in self.upload_log.read_text().splitlines()] \
            if self.upload_log.exists() else []

    def assert_desktop_authenticated(self, bundles=DESKTOP_BUNDLES, root=None, remote=None,
                                     version="1.2.3"):
        root = self.root if root is None else root
        remote = self.remote if remote is None else remote
        result = self_test_hang.run(
            ["openssl", "dgst", "-sha256", "-verify", str(root / "npm/release-signing.pub"),
             "-signature", str(remote / DESKTOP_SIGNATURE), str(remote / DESKTOP_MANIFEST)],
            step="openssl dgst", text=True, capture_output=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        digests = {name: digest for digest, name in
                   (line.split("  ") for line in
                    (remote / DESKTOP_MANIFEST).read_text().splitlines())}
        self.assertEqual(set(digests), {*bundles, DESKTOP_VERSION})
        for name, digest in digests.items():
            self.assertEqual(digest, hashlib.sha256((remote / name).read_bytes()).hexdigest(),
                             f"signed manifest must authenticate published {name}")
        self.assertEqual((remote / DESKTOP_VERSION).read_text(), f"{version}\n")

    def prepare_cli_candidate(self, tag="v1.2.3", version_file=None):
        """Run prepare-release's checksum step over placeholder build assets."""
        step = next(step for step in self.jobs["prepare-release"]["steps"]
                    if step.get("name") == "Generate checksums")
        checkout = Path(tempfile.mkdtemp(dir=self.root))
        (checkout / "install.sh").write_text("installer\n")
        dist = checkout / "dist"
        dist.mkdir()
        names = re.search(r"expected_assets=\((.*?)\)", step["run"], re.S)[1].split()
        for name in [*names, "bubblewrap-1.tar.xz", "libcap-1.tar.xz"]:
            if name != CLI_VERSION:
                (dist / name).write_bytes(f"built {name}".encode())
        if version_file is not None:
            (dist / CLI_VERSION).write_text(version_file)
        path = self.env["PATH"]
        if shutil.which("sha256sum", path=path) is None:
            # The job runs on Linux; a Mac may only have shasum.
            tools = checkout / "tools"
            tools.mkdir()
            (tools / "sha256sum").write_text('#!/bin/sh\nexec shasum -a 256 "$@"\n')
            (tools / "sha256sum").chmod(0o755)
            path = f"{tools}{os.pathsep}{path}"
        result = self.run_script(step, cwd=checkout, GITHUB_REF_NAME=tag, PATH=path)
        return checkout, result

    def check_signed_version(self, checkout, tag):
        step = next(step for step in self.jobs["verify-install"]["steps"]
                    if step.get("name") == "Check the signed release version")
        return self.run_script(step, cwd=checkout, GITHUB_REF_NAME=tag)

    def test_cli_candidate_signs_the_tag_version(self):
        checkout, result = self.prepare_cli_candidate()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((checkout / "dist" / CLI_VERSION).read_bytes(), b"1.2.3\n")
        entries = [line.split() for line in
                   (checkout / "dist/orbit-checksums.txt").read_text().splitlines()]
        self.assertEqual([digest for digest, name in entries if name == CLI_VERSION],
                         [hashlib.sha256(b"1.2.3\n").hexdigest()])
        result = self.check_signed_version(checkout, "v1.2.3")
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_cli_candidate_refuses_a_version_other_than_the_tag(self):
        for text in ("1.2.2\n", "1.2.3", "1.2.3\n\n"):
            with self.subTest(text=text):
                checkout, result = self.prepare_cli_candidate(version_file=text)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("does not match the release tag", result.stderr)
                self.assertFalse((checkout / "dist/orbit-checksums.txt").exists())

        # verify-install reads the signed list: another version, no entry and
        # a second entry all fail.
        checkout, result = self.prepare_cli_candidate()
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = checkout / "dist/orbit-checksums.txt"
        signed = manifest.read_text()
        entry = next(line for line in signed.splitlines(True) if CLI_VERSION in line)
        for tag, listing in (("v1.2.4", signed), ("v1.2.3", signed.replace(entry, "")),
                             ("v1.2.3", signed + entry)):
            with self.subTest(tag=tag, entries=listing.count(CLI_VERSION)):
                manifest.write_text(listing)
                result = self.check_signed_version(checkout, tag)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("does not name the release tag's version", result.stderr)

    def test_desktop_fresh_and_complete_publication(self):
        self.prepare_desktop()
        # Fresh release: all bundles precede the authenticated metadata.
        result = self.publish_desktop()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(set(self.uploaded_names()),
                         {*DESKTOP_BUNDLES, DESKTOP_VERSION, DESKTOP_MANIFEST, DESKTOP_SIGNATURE})
        self.assertEqual(self.uploaded_names()[-2:], [DESKTOP_MANIFEST, DESKTOP_SIGNATURE])
        self.assert_desktop_authenticated()
        published = {path.name: path.read_bytes() for path in self.remote.iterdir()}

        # Complete retry with different build bytes must preserve every asset.
        for name in DESKTOP_BUNDLES:
            (self.root / "dist" / name).write_bytes(b"another rebuild")
        result = self.publish_desktop()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(len(self.uploaded_names()), 8)
        self.assertEqual({path.name: path.read_bytes() for path in self.remote.iterdir()}, published)
        self.assert_desktop_authenticated()

    def test_desktop_partial_retry_hashes_published_bundle_bytes(self):
        self.prepare_desktop()
        dmg = DESKTOP_BUNDLES[0]
        (self.remote / dmg).write_bytes(b"previously published DMG; differs from local rebuild")
        published = (self.remote / dmg).read_bytes()
        result = self.publish_desktop()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(set(self.uploaded_names()),
                         {*DESKTOP_BUNDLES[1:], DESKTOP_VERSION, DESKTOP_MANIFEST, DESKTOP_SIGNATURE})
        self.assertEqual((self.remote / dmg).read_bytes(), published)
        self.assert_desktop_authenticated()

    def test_desktop_recovers_upload_interruptions_including_unsigned_manifest(self):
        self.prepare_desktop()
        for count in (1, 6, 7):
            with self.subTest(uploaded_before_failure=count):
                for path in self.remote.iterdir():
                    path.unlink()
                self.upload_log.write_text("")
                self.env["FAIL_AFTER_UPLOADS"] = str(count)
                result = self.publish_desktop()
                self.assertNotEqual(result.returncode, 0, result.stderr)
                self.assertEqual(len(self.uploaded_names()), count)
                published = {path.name: path.read_bytes() for path in self.remote.iterdir()}
                self.env.pop("FAIL_AFTER_UPLOADS")
                for name in DESKTOP_BUNDLES:
                    (self.root / "dist" / name).write_bytes(f"rebuild after {count}".encode())
                result = self.publish_desktop()
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(len(self.uploaded_names()), 8)
                for name, data in published.items():
                    self.assertEqual((self.remote / name).read_bytes(), data)
                self.assert_desktop_authenticated()

    def test_desktop_legacy_metadata_must_match_before_any_new_upload(self):
        self.prepare_desktop()
        result = self.publish_desktop()
        self.assertEqual(result.returncode, 0, result.stderr)
        original = {path.name: path.read_bytes() for path in self.remote.iterdir()}
        # The old glob upload could publish metadata before all bundles.
        # Recover if the missing bundle is still available with the same bytes.
        dmg = DESKTOP_BUNDLES[0]
        (self.remote / dmg).unlink()
        self.upload_log.write_text("")
        result = self.publish_desktop()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.uploaded_names(), [dmg])
        self.assert_desktop_authenticated()

        # Changed rebuilt bytes cannot satisfy an immutable published manifest.
        (self.remote / dmg).unlink()
        (self.root / "dist" / dmg).write_bytes(b"different build")
        self.upload_log.write_text("")
        result = self.publish_desktop()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.uploaded_names(), [])
        self.assertEqual({path.name: path.read_bytes() for path in self.remote.iterdir()},
                         {name: data for name, data in original.items() if name != dmg})

        # An orphan signature from an old partial upload is also authoritative:
        # reject mismatched candidate bytes even when its manifest is absent.
        (self.remote / DESKTOP_MANIFEST).unlink()
        result = self.publish_desktop()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.uploaded_names(), [])
        (self.root / "dist" / dmg).write_bytes(original[dmg])
        result = self.publish_desktop()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.uploaded_names(), [dmg, DESKTOP_MANIFEST])
        self.assertEqual({path.name: path.read_bytes() for path in self.remote.iterdir()}, original)
        self.assert_desktop_authenticated()

    def test_desktop_plan_builds_linux_always_and_macos_only_with_every_apple_secret(self):
        # Each matrix key a build-desktop step reads must come from the plan.
        used = set(re.findall(r"matrix\.(\w+)", json.dumps(self.jobs["build-desktop"])))
        for missing in ((), ("APPLE_TEAM_ID",), APPLE_SECRETS):
            for opt_in in ("", "true"):
                with self.subTest(missing=missing, ORBIT_DESKTOP_RELEASE=opt_in):
                    self.bindings["${{ vars.ORBIT_DESKTOP_RELEASE }}"] = opt_in
                    self.apple_secrets = {name: "" if name in missing else "set"
                                          for name in APPLE_SECRETS}
                    plan = self.plan_desktop()
                    self.assertIsNotNone(plan, self.plan_log)
                    self.assertEqual(plan["enabled"], "true",
                                     "an unset opt-in must not suppress the Linux bundles")
                    self.assertEqual(plan["tag"], "v1.2.3")
                    self.assertEqual(plan["macos"], "false" if missing else "true")
                    legs = json.loads(plan["matrix"])["include"]
                    for leg in legs:
                        self.assertEqual(set(leg), used)
                    # The legs package exactly the bundles publish-desktop signs.
                    built = {f"orbit-desktop-{leg['target']}.{suffix}" for leg in legs
                             for suffix in (("dmg",) if leg["runs_on"].startswith("macos")
                                            else ("deb", "AppImage"))}
                    self.assertEqual(built, set(LINUX_BUNDLES) if missing
                                     else set(DESKTOP_BUNDLES))
                    for name in missing:
                        self.assertIn(name, self.plan_log,
                                      "a skipped macOS leg must name the missing secret")

    def test_desktop_opt_out_turns_off_tag_pushes_but_not_a_backfill(self):
        self.bindings["${{ vars.ORBIT_DESKTOP_RELEASE }}"] = "false"
        plan = self.plan_desktop()
        self.assertEqual(plan and plan["enabled"], "false", self.plan_log)
        self.bindings.update({"${{ github.event_name }}": "workflow_dispatch",
                              "${{ inputs.tag }}": "v1.2.3"})
        plan = self.plan_desktop(GITHUB_REF_NAME="agent-main")
        self.assertEqual(plan and (plan["enabled"], plan["tag"]), ("true", "v1.2.3"),
                         self.plan_log)

    def test_desktop_backfill_needs_an_existing_release_and_a_plain_tag(self):
        self.bindings["${{ github.event_name }}"] = "workflow_dispatch"
        for tag in ("v1.2.4", "", "agent-main", "v1.2.3\nmacos=true", 'v1.2.3$(touch sentinel)',
                    "v1.2.3\n::warning::injected"):
            with self.subTest(tag=tag):
                self.bindings["${{ inputs.tag }}"] = tag
                self.assertIsNone(self.plan_desktop(GITHUB_REF_NAME="v1.2.3"), self.plan_log)
                self.assertNotIn("::warning::injected", self.plan_log)
                self.assertFalse((self.root / "sentinel").exists())

    def test_desktop_linux_only_publication_and_later_macos_conflict(self):
        self.prepare_desktop()
        self.bindings["${{ needs.desktop-preflight.outputs.macos }}"] = "false"
        (self.root / "dist" / MACOS_BUNDLE).unlink()
        result = self.publish_desktop()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(set(self.uploaded_names()),
                         {*LINUX_BUNDLES, DESKTOP_VERSION, DESKTOP_MANIFEST, DESKTOP_SIGNATURE})
        self.assert_desktop_authenticated(LINUX_BUNDLES)
        published = {path.name: path.read_bytes() for path in self.remote.iterdir()}

        # A Linux-only retry verifies the release without uploading again.
        self.upload_log.write_text("")
        self.assertEqual(self.publish_desktop().returncode, 0)
        self.assertEqual(self.uploaded_names(), [])

        # A macOS bundle built later cannot join the published manifest.
        self.bindings["${{ needs.desktop-preflight.outputs.macos }}"] = "true"
        (self.root / "dist" / MACOS_BUNDLE).write_bytes(b"signed later")
        result = self.publish_desktop()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.uploaded_names(), [])
        self.assertEqual({path.name: path.read_bytes() for path in self.remote.iterdir()},
                         published)

    def test_desktop_linux_only_run_refuses_a_published_macos_bundle(self):
        # A Linux-only manifest would leave the published DMG unauthenticated.
        self.prepare_desktop()
        (self.remote / MACOS_BUNDLE).write_bytes(b"orphan DMG from a partial upload")
        self.bindings["${{ needs.desktop-preflight.outputs.macos }}"] = "false"
        result = self.publish_desktop()
        self.assertNotEqual(result.returncode, 0)
        self.assertEqual(self.uploaded_names(), [])
        self.assertEqual({path.name for path in self.remote.iterdir()}, {MACOS_BUNDLE})

    def test_same_tag_publishers_serialize_and_waiting_full_publish_refuses_unlisted_dmg(self):
        # GitHub's concurrency group is the cross-run lock: serialization is
        # proved from the parsed workflow (group follows the tag, queue=max,
        # cancel-in-progress=false), not from a local threading.Lock that
        # would exclude by construction for any workflow content. The
        # publish-refusal half exercises the real publish script sequentially:
        # a Linux-only publish for the tag, then the full publish that would
        # have waited, which must refuse the unlisted DMG before uploading.
        self.prepare_desktop()
        group = self.desktop_publish_group("v1.2.3")
        self.assertEqual(group, self.desktop_publish_group("v1.2.3"))
        self.assertNotEqual(group, self.desktop_publish_group("v9.9.9"))
        self.bindings["${{ needs.desktop-preflight.outputs.macos }}"] = "false"
        (self.root / "dist" / MACOS_BUNDLE).unlink()
        result = self.publish_desktop()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_desktop_authenticated(LINUX_BUNDLES)
        published = {path.name: path.read_bytes() for path in self.remote.iterdir()}
        self.upload_log.write_text("")
        self.bindings["${{ needs.desktop-preflight.outputs.macos }}"] = "true"
        (self.root / "dist" / MACOS_BUNDLE).write_bytes(b"signed later")
        result = self.publish_desktop()
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertNotIn(MACOS_BUNDLE, self.uploaded_names(),
                         "the waiting full plan must refuse before uploading the DMG")
        self.assertNotIn(MACOS_BUNDLE, {path.name for path in self.remote.iterdir()})
        self.assertEqual({path.name: path.read_bytes() for path in self.remote.iterdir()}, published)
        # A complete Linux-only retry still uploads nothing and keeps those bytes.
        self.upload_log.write_text("")
        self.bindings["${{ needs.desktop-preflight.outputs.macos }}"] = "false"
        self.assertEqual(self.publish_desktop().returncode, 0)
        self.assertEqual(self.uploaded_names(), [])
        self.assertEqual({path.name: path.read_bytes() for path in self.remote.iterdir()}, published)

    def test_publish_barrier_waits_for_both_and_times_out_missing_peer(self):
        for complete in (True, False):
            with self.subTest(complete=complete):
                listener = socket.socket()
                listener.bind(("127.0.0.1", 0))
                listener.listen(2)
                address = listener.getsockname()
                labels, errors = [], {}
                arrived = threading.Event()
                deadline = time.monotonic() + (5 if complete else 0.3)
                worker = threading.Thread(target=serve_publish_barrier,
                                          args=(listener, deadline, labels, errors, arrived.set))
                worker.start()
                with socket.create_connection(address, timeout=2) as first:
                    first.settimeout(2)
                    first.sendall(b"first\n")
                    self.assertTrue(arrived.wait(2))
                    if complete:
                        with socket.create_connection(address, timeout=2) as second:
                            second.settimeout(2)
                            second.sendall(b"second\n")
                            self.assertEqual(first.recv(1), b"+")
                            self.assertEqual(second.recv(1), b"+")
                    else:
                        self.assertEqual(first.recv(1), b"")
                worker.join(2)
                self.assertFalse(worker.is_alive())
                self.assertEqual(labels, ["first", "second"] if complete else ["first"])
                self.assertEqual("barrier" in errors, not complete)
                self.assertEqual(listener.fileno(), -1)

    def barrier_listener(self):
        listener = socket.socket()
        listener.bind(("127.0.0.1", 0))
        listener.listen(2)
        return listener

    def assert_refused_peer(self, peer):
        """A refused peer sees a closed socket, never the success marker."""
        try:
            data = peer.recv(1)
        except ConnectionError:
            return
        self.assertEqual(data, b"", "a refused peer must not receive the success marker")

    def test_publish_barrier_refuses_peers_queued_after_expiry(self):
        listener = self.barrier_listener()
        address = listener.getsockname()
        labels, errors = [], {}
        # Both peers are connected, labelled and queued before the deadline
        # has passed, so every socket call below is immediately ready.
        with socket.create_connection(address, timeout=2) as first, \
                socket.create_connection(address, timeout=2) as second:
            first.sendall(b"first\n")
            second.sendall(b"second\n")
            for peer in (first, second):
                peer.settimeout(2)
            serve_publish_barrier(listener, time.monotonic() - 1, labels, errors)
            self.assertEqual(labels, [])
            self.assertIsInstance(errors.get("barrier"), TimeoutError)
            self.assertEqual(listener.fileno(), -1)
            self.assert_refused_peer(first)
            self.assert_refused_peer(second)

    def test_publish_barrier_refuses_release_when_deadline_expires_mid_flight(self):
        # A scripted clock expires the budget after the labels are read, while
        # both peers are connected and the success marker is ready to send.
        listener = self.barrier_listener()
        address = listener.getsockname()
        labels, errors = [], {}
        arrivals = []
        now = [0.0]

        def clock():
            return now[0]

        def on_arrival():
            arrivals.append(len(labels))
            if len(arrivals) == 2:
                now[0] = 10.0

        with socket.create_connection(address, timeout=2) as first, \
                socket.create_connection(address, timeout=2) as second:
            first.sendall(b"first\n")
            second.sendall(b"second\n")
            for peer in (first, second):
                peer.settimeout(2)
            serve_publish_barrier(listener, 5.0, labels, errors, on_arrival, clock=clock)
            self.assertEqual(labels, ["first", "second"])
            self.assertIsInstance(errors.get("barrier"), TimeoutError)
            self.assertEqual(listener.fileno(), -1)
            self.assert_refused_peer(first)
            self.assert_refused_peer(second)

    def test_publisher_stub_refuses_an_expired_barrier_before_connecting(self):
        self.prepare_desktop()
        listener = self.barrier_listener()
        listener.setblocking(False)
        host, port = listener.getsockname()
        env = dict(self.env, FAKE_GH_BARRIER=f"{host}:{port}",
                   FAKE_GH_BARRIER_DEADLINE=str(time.monotonic() - 1))
        try:
            result = self_test_hang.run(
                ["gh", "release", "view", "v1.2.3", "--repo", "offline/orbit",
                 "--json", "tagName", "--jq", ".tagName"],
                step="gh release view", cwd=self.root, env=env, text=True,
                capture_output=True)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("deadline expired", result.stderr)
            with self.assertRaises(BlockingIOError):
                listener.accept()
        finally:
            listener.close()

    def test_distinct_release_tags_publish_desktop_side_by_side(self):
        # Different groups must not take the same lock: both publishers reach
        # gh release view before either is released, then each signs its own tag.
        self.prepare_desktop()
        self.assertNotEqual(self.desktop_publish_group("v1.2.3"),
                            self.desktop_publish_group("v9.9.9"))
        other = self.root / "other-tag"
        other_remote = self.stage_release_checkout(other)
        listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        listener.bind(("127.0.0.1", 0))
        listener.listen(2)
        # Accept is a wall-clock wait for publishers that run at idle priority.
        # The connect timeout inside gh starts only after that child is running.
        listener.settimeout(self_test_hang.HANG_CEILING_SECONDS)
        barrier_host, barrier_port = listener.getsockname()
        barrier_address = f"{barrier_host}:{barrier_port}"
        labels = []
        errors = {}

        deadline = time.monotonic() + self_test_hang.HANG_CEILING_SECONDS

        def publish(tag, cwd, remote, accept):
            try:
                errors[tag] = self.publish_desktop(
                    cwd=cwd,
                    FAKE_GH_BARRIER=barrier_address,
                    FAKE_GH_BARRIER_DEADLINE=str(deadline),
                    FAKE_GH_BARRIER_LABEL=tag,
                    FAKE_ACCEPT_TAGS=accept,
                    FAKE_RELEASE=str(remote),
                    FAKE_UPLOAD_LOG=str(cwd / "uploads.jsonl"),
                    RELEASE_TAG=tag,
                )
            except Exception as exc:
                errors[tag] = exc

        server = threading.Thread(target=serve_publish_barrier, args=(listener, deadline, labels, errors))
        server.start()
        first = threading.Thread(target=publish, args=("v1.2.3", self.root, self.remote, "v1.2.3"))
        second = threading.Thread(target=publish, args=("v9.9.9", other, other_remote, "v9.9.9"))
        first.start()
        second.start()
        first.join(self_test_hang.SUBPROCESS_JOIN_SECONDS)
        second.join(self_test_hang.SUBPROCESS_JOIN_SECONDS)
        server.join(self_test_hang.SUBPROCESS_JOIN_SECONDS)
        self.assertFalse(first.is_alive() or second.is_alive() or server.is_alive())
        self.assertNotIn("barrier", errors, errors.get("barrier"))
        self.assertEqual(set(labels), {"v1.2.3", "v9.9.9"},
                         "both tags must be inside gh before either upload continues")
        for tag in ("v1.2.3", "v9.9.9"):
            result = errors[tag]
            self.assertIsInstance(result, subprocess.CompletedProcess, result)
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_desktop_authenticated()
        self.assert_desktop_authenticated(root=other, remote=other_remote, version="9.9.9")

    def test_cli_publisher_refuses_retry_and_lookup_failure(self):
        self.prepare_desktop()
        self.bindings["${{ steps.metadata.outputs.prerelease }}"] = "false"
        dist = self.root / "dist"
        (dist / "install.sh").write_bytes(b"candidate")
        manifest = dist / "orbit-checksums.txt"
        manifest.write_text(hashlib.sha256(b"candidate").hexdigest() + "  install.sh\n")
        sign = next(step for step in self.jobs["prepare-release"]["steps"]
                    if step.get("name") == "Sign checksums")
        result = self.run_script(sign)
        self.assertEqual(result.returncode, 0, result.stderr)
        gh = self.root / "bin/gh"
        gh.write_text("""#!/bin/sh
case "$1 $2" in
  "api --paginate") echo "$EXISTING"; exit "$LOOKUP_STATUS" ;;
  "api repos/owner/repo/commits/v1.2.3") echo abc ;;
  "api repos/owner/repo/commits/v1.2.3-rc.1") echo abc ;;
  "release create")
    echo "$@" >> ../writes
    while [ "$#" -gt 0 ]; do
      if [ "$1" = "--notes-file" ]; then cp "$2" ../published-notes; break; fi
      shift
    done ;;
  *) echo "$@" >> ../writes ;;
esac
""")
        publish = self.jobs["publish-release"]["steps"][-1]
        writes = self.root / "writes"

        def run(existing, status, tag="v1.2.3"):
            return self.run_script(publish, GITHUB_REF_NAME=tag, GITHUB_SHA="abc",
                                   GITHUB_REPOSITORY="owner/repo", EXISTING=existing,
                                   LOOKUP_STATUS=str(status), PATH=f"{gh.parent}:{self.env['PATH']}")

        changelog = self.root / "CHANGELOG.md"
        # The publish step extracts notes through the shared
        # changelog-release-notes.sh, so the offline checkout stages that
        # script at its checked-in path (the step runs from dist/).
        staged = self.root / "scripts/release/changelog-release-notes.sh"
        staged.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / "scripts/release/changelog-release-notes.sh", staged)
        staged.chmod(0o755)
        for existing, status in (("v1.2.3", 0), ("", 1)):
            self.assertNotEqual(run(existing, status).returncode, 0)
            self.assertFalse(writes.exists())
        # The notes are the tagged CHANGELOG section; a missing or empty one refuses.
        for text in (None, "# Changelog\n\n## 1.2.2 - 2026-01-01\n\n- Older.\n",
                     "# Changelog\n\n## 1.2.3 - 2026-01-02\n\n## 1.2.2 - 2026-01-01\n\n- Older.\n"):
            if text is None:
                changelog.unlink(missing_ok=True)
            else:
                changelog.write_text(text)
            self.assertNotEqual(run("v1.2.2", 0).returncode, 0)
            self.assertFalse(writes.exists())
        # A section of 125,000 characters or more refuses, under the same
        # limit release-check enforces before a tag exists.
        changelog.write_text("# Changelog\n\n## 1.2.3 - 2026-01-02\n\n"
                             + "x" * 125000 + "\n\n## 1.2.2 - 2026-01-01\n\n- Older.\n")
        result = run("v1.2.2", 0)
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn("125000-character", result.stderr)
        self.assertFalse(writes.exists())
        # The limit applies to the rendered body, including expanded links.
        changelog.write_text("# Changelog\n\n## 1.2.3 - 2026-01-02\n\n"
                             + "[ORB-123] " * 2000)
        result = run("v1.2.2", 0)
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn("125000-character", result.stderr)
        self.assertFalse(writes.exists())
        changelog.write_text("# Changelog\n\n## Unreleased\n\n## 1.2.3 - 2026-01-02\n\n"
                             "- New thing. ([ORB-123], [ABC-45])\n- Another thing.\n\n"
                             "## 1.2.2 - 2026-01-01\n\n- Older.\n")
        result = run("v1.2.2", 0)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(writes.read_text().startswith("release create v1.2.3 "))
        self.assertNotIn("--generate-notes", writes.read_text())
        self.assertIn("--notes-file", writes.read_text())
        self.assertIn("install.sh orbit-checksums.txt orbit-checksums.txt.sig", writes.read_text())
        url = "https://github.com/constellation-works/orbit/pulls?q=is%3Apr%20is%3Amerged%20%22"
        self.assertEqual((self.root / "published-notes").read_text(),
                         "\n- New thing. ([Pull request](" + url + "ORB-123%22), "
                         "[Pull request](" + url + "ABC-45%22))\n- Another thing.\n\n")

        # A prerelease tag looks up its complete version, not the stable section.
        writes.unlink()
        self.bindings["${{ steps.metadata.outputs.prerelease }}"] = "true"
        changelog.write_text("# Changelog\n\n## 1.2.3 - 2026-01-02\n\n- Stable release.\n")
        result = run("", 0, tag="v1.2.3-rc.1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("no non-empty section for 1.2.3-rc.1", result.stderr)
        self.assertFalse(writes.exists())

        changelog.write_text("# Changelog\n\n## 1.2.3-rc.1 - 2026-01-01\n\n"
                             "- Prerelease.\n\n## 1.2.3 - 2026-01-02\n\n- Stable release.\n")
        result = run("", 0, tag="v1.2.3-rc.1")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(writes.read_text().startswith("release create v1.2.3-rc.1 "))
        self.assertIn("--prerelease=true", writes.read_text())
        self.assertIn("- Prerelease.\n", (self.root / "published-notes").read_text())

    def test_metadata_accepts_release_and_prerelease_tags(self):
        for tag in ("v0.0.0", "v12.34.56", "v1.2.3-rc.1", "v1.2.3-alpha-beta.2"):
            with self.subTest(tag=tag):
                self.output.write_text("")
                result = self.run_script(self.metadata, GITHUB_REF_NAME=tag,
                                         GITHUB_OUTPUT=str(self.output))
                self.assertEqual(result.returncode, 0, result.stderr)
                outputs = dict(line.split("=", 1) for line in self.output.read_text().splitlines())
                self.assertEqual(outputs, dict(self.outputs, version=tag[1:],
                                               prerelease="true" if "-" in tag else "false"))

    def test_prerelease_release_flag_and_homebrew_formula_gate(self):
        self.output.write_text("")
        result = self.run_script(self.metadata, GITHUB_REF_NAME="v1.2.3-rc.1",
                                 GITHUB_OUTPUT=str(self.output))
        self.assertEqual(result.returncode, 0, result.stderr)
        outputs = dict(line.split("=", 1) for line in self.output.read_text().splitlines())
        self.assertEqual(outputs["prerelease"], "true")

        release = next(step for step in self.jobs["publish-release"]["steps"]
                       if step.get("name") == "Create GitHub Release")
        self.assertEqual(self.jobs["publish-release"]["outputs"].get("prerelease"),
                         "${{ steps.metadata.outputs.prerelease }}")
        # The release step runs inside publish-release, where the job's own
        # `needs` context is unavailable and would resolve to an empty flag.
        self.assertEqual(release["env"].get("PRERELEASE"),
                         "${{ steps.metadata.outputs.prerelease }}",
                         "prerelease tags must create a GitHub Release flagged prerelease")
        self.assertEqual(self.tap.get("if"),
                         "${{ needs.publish-release.outputs.prerelease == 'false' }}",
                         "Homebrew formula must not be rewritten for prerelease tags")

    def test_metadata_rejects_hostile_and_nonrelease_tags_before_outputs(self):
        for tag in ("1.2.3", "v1.2", "v1.2.3.4", "v1.2.3-", "v1.2.3-rc..1",
                    "v1.2.3+build", "v1.2.3\nversion=evil", 'v1.2.3$(touch sentinel)',
                    'v1.2.3`touch sentinel`', 'v1.2.3";touch sentinel;#',
                    'v1.2.3$(touch${IFS}sentinel)', 'v1.2.3`touch${IFS}sentinel`'):
            with self.subTest(tag=tag):
                if "${IFS}" in tag:
                    self.git("check-ref-format", f"refs/tags/{tag}")
                self.output.write_text("")
                result = self.run_script(self.metadata, GITHUB_REF_NAME=tag,
                                         GITHUB_OUTPUT=str(self.output))
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(self.output.read_text(), "",
                                 "invalid tags must not publish metadata to downstream jobs")
                self.assertFalse((self.root / "sentinel").exists(),
                                 "tag data must never execute as shell source")

    def test_formula_uses_metadata_and_rejects_ruby_and_shell_payloads(self):
        result = self.run_script(self.tap_runs[0])
        self.assertEqual(result.returncode, 0, result.stderr)
        formula = self.root / "tap/Formula/orbit.rb"
        generated = formula.read_text()
        self.assertIn(f'version "{self.outputs["version"]}"', generated)
        for arch in ("arm", "intel"):
            asset = self.outputs[f"darwin_{arch}_asset"]
            self.assertIn(f'/v{self.outputs["version"]}/{asset}"', generated)
            self.assertIn(f'sha256 "{self.outputs[f"darwin_{arch}_sha"]}"', generated)

        for field in self.outputs:
            for payload in ('$(touch sentinel)', '`touch sentinel`', '";system("touch sentinel");#',
                            '#{system("touch sentinel")}', "value\ninjected"):
                with self.subTest(field=field, payload=payload):
                    original = self.outputs[field]
                    self.outputs[field] = payload
                    try:
                        result = self.run_script(self.tap_runs[0])
                    finally:
                        self.outputs[field] = original
                    self.assertNotEqual(result.returncode, 0)
                    self.assertEqual(formula.read_text(), generated,
                                     "unsafe metadata must not overwrite the Ruby formula")
                    self.assertFalse((self.root / "sentinel").exists())

    def test_tap_push_authentication_is_ephemeral_and_commit_message_is_data(self):
        checkout = next(step for step in self.tap["steps"] if "uses" in step)
        self.assertIs(checkout["with"].get("persist-credentials"), False,
                      "tap checkout must not persist its token for formula-generation steps")
        self.git("init", "--initial-branch=main", "tap")
        self.git("init", "--bare", "remote.git")
        self.git("-C", "tap", "remote", "add", "origin", str(self.root / "remote.git"))
        self.git("-C", "tap", "config", "push.default", "current")
        result = self.run_script(self.tap_runs[0])
        self.assertEqual(result.returncode, 0, result.stderr)
        # A real pre-push hook observes the one-command Git config; the
        # remote is local so no credential or network access is required.
        hook = self.root / "tap/.git/hooks/pre-push"
        hook.write_text('#!/bin/sh\nset -eu\n'
                        'git config --get http.https://github.com/.extraheader > ../push-header\n')
        hook.chmod(0o755)
        hostile_version = '1.2.3$(touch sentinel)`touch sentinel`"'
        self.outputs["version"] = hostile_version
        result = self.run_script(self.tap_runs[1])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.git("--git-dir=remote.git", "log", "main", "-1", "--format=%s"),
                         f"orbit v{hostile_version}")
        self.assertFalse((self.root / "tap/sentinel").exists(),
                         "commit messages must treat shell metacharacters as literal data")
        authorization = base64.b64encode(b"x-access-token:offline-test-token").decode()
        self.assertEqual((self.root / "push-header").read_text().strip(),
                         f"AUTHORIZATION: basic {authorization}")
        config = self.git("-C", "tap", "config", "--local", "--list")
        self.assertNotIn(authorization, config,
                         "push credentials must not persist in tap/.git/config")
        self.assertNotIn("offline-test-token", config)
        self.assertNotIn("extraheader", config)
        before = self.git("-C", "tap", "rev-parse", "HEAD")
        result = self.run_script(self.tap_runs[1])
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.git("-C", "tap", "rev-parse", "HEAD"), before)

    def test_slow_step_past_the_removed_cap_completes(self):
        # Sleep stands in for a correct step that loses the CPU under idle
        # scheduling. 25s is past the removed 10s and 20s caps.
        step = {"id": "slow-release-step", "run": f"sleep {self_test_hang.SLOW_FIXTURE_SECONDS}"}
        started = time.monotonic()
        result = self.run_script(step)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertGreater(time.monotonic() - started, 20)

    def test_hung_step_fails_and_names_the_step(self):
        step = {"id": "hung-release-step", "run": "sleep 30"}
        with self.assertRaises(AssertionError) as caught:
            self.run_script(step, timeout=self_test_hang.HANG_PROBE_SECONDS)
        self.assertIn(
            "hung step: hung-release-step "
            f"(command bash exceeded {self_test_hang.HANG_PROBE_SECONDS:g}s)",
            str(caught.exception))

    def test_ubuntu_smoke_container_is_24_04_pinned_by_digest(self):
        # The smoke job runs the published installer in this container, so a
        # tag that moves between reruns of one release commit breaks STD-05 R23.
        image = self.jobs["smoke-install-ubuntu"]["container"]["image"]
        self.assertTrue(
            is_ubuntu_24_04_digest_pinned_image(image),
            f"smoke-install-ubuntu must pin ubuntu:24.04 by digest, got {image!r}")

    def test_darwin_x86_64_build_runs_on_arm_and_checks_its_architecture(self):
        build_job = self.jobs["build-release"]
        intel_leg = next(leg for leg in build_job["strategy"]["matrix"]["include"]
                         if leg["slug"] == "darwin-x86_64")
        self.assertEqual(intel_leg["runs_on"], "macos-15")
        self.assertEqual(intel_leg["target"], "x86_64-apple-darwin")
        self.assertEqual(intel_leg["cli_asset"], "orbit-x86_64-apple-darwin.tar.gz")
        verify_runners = self.jobs["verify-install"]["strategy"]["matrix"]["runner"]
        self.assertIn("macos-15-intel", verify_runners)

        step = next(step for step in build_job["steps"]
                    if step.get("name") == "Build release binary")
        command = (step["run"].replace("${{ matrix.cli }}", "true")
                   .replace("${{ matrix.target }}", "x86_64-apple-darwin"))
        tools = self.root / "tools"
        tools.mkdir()
        cargo = tools / "cargo"
        cargo.write_text(textwrap.dedent("""\
            #!/bin/sh
            set -eu
            target=
            while [ "$#" -gt 0 ]; do
              if [ "$1" = "--target" ]; then
                target="$2"
                shift 2
              else
                shift
              fi
            done
            mkdir -p "target/$target/release"
            printf '#!/bin/sh\\nexit 99\\n' > "target/$target/release/orbit"
            chmod +x "target/$target/release/orbit"
            """))
        cargo.chmod(0o755)
        lipo = tools / "lipo"
        lipo.write_text(textwrap.dedent("""\
            #!/bin/sh
            printf '%s\\n' "$FAKE_LIPO_ARCHS"
            """))
        lipo.chmod(0o755)
        path = f"{tools}{os.pathsep}{self.env['PATH']}"

        matching = self.run_script({"name": "Build release binary", "run": command},
                                   PATH=path, FAKE_LIPO_ARCHS="x86_64")
        self.assertEqual(matching.returncode, 0, matching.stdout + matching.stderr)
        wrong = self.run_script({"name": "Build release binary", "run": command},
                                PATH=path, FAKE_LIPO_ARCHS="arm64")
        self.assertNotEqual(wrong.returncode, 0)
        self.assertIn("expected an x86_64 release binary", wrong.stderr)

    def test_digest_guard_rejects_tag_only_references(self):
        digest = "0" * 64
        for reference in ("ubuntu:24.04", "ubuntu:latest", "ubuntu", "ubuntu@sha256:abc",
                          f"ubuntu:24.04@sha256:{digest[:-1]}",
                          f"ubuntu:24.04@sha256:{digest}\n", None):
            self.assertFalse(is_ubuntu_24_04_digest_pinned_image(reference),
                             f"tag-only or malformed reference accepted: {reference!r}")
        self.assertTrue(is_ubuntu_24_04_digest_pinned_image(f"ubuntu:24.04@sha256:{digest}"))


SMOKE_WORKFLOW = ROOT / ".github/workflows/smoke-npm-install.yml"
GROUPED_SMOKE = "scripts/release/smoke-npm-install.sh"
FLAT_SMOKE = "scripts/smoke-npm-install.sh"


@unittest.skipIf(yaml is None, "PyYAML not installed; the workflow guard skips locally without it")
class SmokeNpmInstallWorkflowTests(unittest.TestCase):
    """The npm smoke step runs the script its checked-out tag carries, in either layout."""

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT, prefix="smoke-npm-install-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        steps = yaml.safe_load(SMOKE_WORKFLOW.read_text())["jobs"]["smoke"]["steps"]
        self.smoke_step = next(step for step in steps if step.get("name") == "Run npm install smoke")

    def checkout(self, version, script):
        """A release checkout holding one smoke script; the script records the tag and metadata it sees."""
        tree = self.root / version
        path = tree / script
        path.parent.mkdir(parents=True)
        path.write_text('#!/usr/bin/env bash\n'
                        'printf \'%s\\n\' "$0" "$SMOKE_NPM_INSTALL_TAG" > smoke-ran.txt\n'
                        'cat server.json >> smoke-ran.txt\n')
        path.chmod(0o755)
        (tree / "server.json").write_text(json.dumps({"version": version.lstrip("v")}) + "\n")
        return tree

    def run_smoke(self, tree, tag):
        return self_test_hang.run(
            ["bash", "-e", "-o", "pipefail", "-c", self.smoke_step["run"]],
            step="npm install smoke", cwd=tree,
            env=dict(PATH=os.environ["PATH"], LANG="C", SMOKE_NPM_INSTALL_TAG=tag),
            text=True, capture_output=True)

    def assert_runs_script(self, version, script):
        tree = self.checkout(version, script)
        result = self.run_smoke(tree, version)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual((tree / "smoke-ran.txt").read_text(),
                         f'./{script}\n{version}\n{{"version": "{version.lstrip("v")}"}}\n')

    def test_pre_move_tag_runs_its_flat_script_with_its_metadata(self):
        self.assert_runs_script("v0.60.0", FLAT_SMOKE)

    def test_grouped_tag_runs_its_grouped_script(self):
        self.assert_runs_script("v0.61.0", GROUPED_SMOKE)

    def test_checkout_without_a_smoke_script_fails_the_step(self):
        tree = self.root / "empty"
        tree.mkdir()
        (tree / "server.json").write_text("{}\n")
        result = self.run_smoke(tree, "v0.1.0")
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)


@unittest.skipIf(yaml is None, "PyYAML not installed; the workflow guard skips locally without it")
class SmokeNpmPublisherPinTests(unittest.TestCase):
    """The static guard holds the smoke step to the reviewed publisher pin and verify-first order."""

    # (label, pattern, replacement, expected stderr fragment); each pattern must match once.
    MUTATIONS = (
        ("reviewed version replaced", r'(publisher_version=)"v1\.8\.1"', r'\1"v1.8.2"',
         "`publisher_version` must be assigned once"),
        ("linux digest replaced", r'(linux_amd64_sha256=)"[0-9a-f]{64}"', r'\1"' + "0" * 64 + '"',
         "`linux_amd64_sha256` must be assigned once"),
        ("darwin digest removed", r'\n *darwin_arm64_sha256="[0-9a-f]{64}"', "",
         "`darwin_arm64_sha256` must be assigned once"),
        ("download URL with a literal version", r'releases/download/\$\{publisher_version\}/',
         "releases/download/v1.8.2/", "the download URL must be built from"),
        ("publisher archive never verified", r'^ *verify_sha256 "\$archive" "\$publisher_sha256"\n',
         "", "must be checked with"),
        ("verification only in a comment", r'^( *)verify_sha256 "\$archive" "\$publisher_sha256"$',
         r'\1# verify_sha256 "$archive" "$publisher_sha256"', "must be checked with"),
        ("verification failure ignored", r'(verify_sha256 "\$archive" "\$publisher_sha256")$',
         r"\1 || true", "must be checked with"),
        ("extraction before verification",
         r'(^ *verify_sha256 "\$archive" "\$publisher_sha256"\n)( *tar xzf "\$archive" mcp-publisher\n)',
         r"\2\1", "must not be extracted before the digest check has passed"),
        ("darwin arm checks the linux digest", r'publisher_sha256="\$darwin_arm64_sha256"',
         'publisher_sha256="$linux_amd64_sha256"', "the `Darwin:arm64)` arm must select"),
        ("pinned step renamed away", r"name: Download and verify the pinned MCP publisher",
         "name: Download MCP publisher", "needs a step named"),
        ("shell changed away from bash", r"(name: Download and verify the pinned MCP publisher\n +shell: )bash",
         r"\1sh", "must set `shell: bash`"),
        ("strict shell header removed", r"(name: Download and verify the pinned MCP publisher\n +shell: bash\n +run: \|\n) +set -euo pipefail\n",
         r"\1", "strict shell mode"),
        ("errexit dropped from set flags", r"(name: Download and verify the pinned MCP publisher\n +shell: bash\n +run: \|\n +)set -euo pipefail",
         r"\1set -uo pipefail", "strict shell mode"),
        ("pipefail dropped from set flags", r"(name: Download and verify the pinned MCP publisher\n +shell: bash\n +run: \|\n +)set -euo pipefail",
         r"\1set -eu", "strict shell mode"),
        ("errexit disabled before verify", r'^( *)(verify_sha256 "\$archive" "\$publisher_sha256")$',
         r"\1set +e\n\1\2", "disabling `errexit` or `pipefail`"),
        ("pipefail disabled before verify", r'^( *)(verify_sha256 "\$archive" "\$publisher_sha256")$',
         r"\1set +o pipefail\n\1\2", "disabling `errexit` or `pipefail`"),
        ("verify helper replaced with return 0",
         r'actual_sha256="\$\(shasum -a 256 "\$archive" \| awk \'\{print \$1\}\'\)"\n +\[\[ "\$actual_sha256" == "\$expected_sha256" \]\]',
         "return 0", "`verify_sha256` must hash its `$1` archive"),
        ("verify helper masks failure with trailing true",
         r'(\[\[ "\$actual_sha256" == "\$expected_sha256" \]\])',
         r"\1\n            true", "`verify_sha256` must hash its `$1` archive"),
        ("verify helper hashes test_archive instead of archive",
         r'shasum -a 256 "\$archive"',
         'shasum -a 256 "$test_archive"', "`verify_sha256` must hash its `$1` archive"),
        ("verify helper compares expected_sha256 to itself",
         r'\[\[ "\$actual_sha256" == "\$expected_sha256" \]\]',
         '[[ "$expected_sha256" == "$expected_sha256" ]]', "`verify_sha256` must hash its `$1` archive"),
        ("verify helper uses inequality",
         r'\[\[ "\$actual_sha256" == "\$expected_sha256" \]\]',
         '[[ "$actual_sha256" != "$expected_sha256" ]]', "`verify_sha256` must hash its `$1` archive"),
        ("verify helper redefined as no-op",
         r'^( *)(resolve_publisher "\$\(uname -s\):\$\(uname -m\)")$',
         r"\1verify_sha256() { return 0; }\n\1\2", "`verify_sha256` must be defined once"),
        ("shasum overridden by shell function",
         r'^( *)(resolve_publisher "\$\(uname -s\):\$\(uname -m\)")$',
         r'\1shasum() { echo "$publisher_sha256"; }\n\1\2', "unexpected shell function definition"),
        ("duplicate publisher_url override",
         r'^( *)(publisher_url="https://github\.com/modelcontextprotocol/registry/releases/download/\$\{publisher_version\}/\$\{publisher_asset\}")$',
         r'\1\2\n\1publisher_url="https://example.invalid/mcp-publisher.tar.gz"',
         "the download URL must be built from"),
        ("publisher_version reassigned on same line",
         r'^( *)(publisher_version="[^"]+")$',
         r'\1\2; publisher_version="v9.9.9"',
         "`publisher_version` must be assigned once"),
        ("publisher_version appended with +=",
         r'^( *)(publisher_version="[^"]+")$',
         r'\1\2\n\1publisher_version+="-evil"',
         "`publisher_version` must be assigned once"),
        ("publisher_sha256 overwritten outside resolve_publisher",
         r'^( *)(verify_sha256 "\$archive" "\$publisher_sha256")$',
         r'\1publisher_sha256="0000"\n\1\2',
         "`publisher_sha256` must only be assigned inside `resolve_publisher`"),
        ("publisher_asset overwritten outside resolve_publisher",
         r'^( *)(publisher_url=)',
         r'\1publisher_asset="other.tar.gz"\n\1\2',
         "`publisher_asset` must only be assigned inside `resolve_publisher`"),
        ("resolve_publisher default arm returns 0",
         r'(Unsupported MCP publisher platform: \$1" >&2\n +)return 1',
         r"\1return 0", "`resolve_publisher` default `*)` arm must exit/return nonzero"),
        ("resolve_publisher call removed",
         r'^ *resolve_publisher "\$\(uname -s\):\$\(uname -m\)"\n',
         "", "the platform pin must be resolved once at top level"),
        ("resolve_publisher hardcoded to Linux",
         r'resolve_publisher "\$\(uname -s\):\$\(uname -m\)"',
         'resolve_publisher "Linux:x86_64"',
         "the platform pin must be resolved once at top level"),
        ("nested resolve_publisher sneaks between resolve and url",
         r'^( *)(resolve_publisher "\$\(uname -s\):\$\(uname -m\)")$',
         r'\1\2\n\1if true; then resolve_publisher "Linux:x86_64"; fi',
         "no command may run between resolving the platform pin and building `publisher_url`"),
        ("curl drops --fail",
         r"curl --fail --location",
         "curl --location", "curl must require `--fail`, `--proto '=https'`, and `--tlsv1.2`"),
        ("curl drops --proto =https",
         r" --proto '=https'",
         "", "curl must require `--fail`, `--proto '=https'`, and `--tlsv1.2`"),
        ("curl drops --tlsv1.2",
         r" --tlsv1\.2",
         "", "curl must require `--fail`, `--proto '=https'`, and `--tlsv1.2`"),
        ("curl writes to different archive variable",
         r'"\$publisher_url" --output "\$archive"',
         '"$publisher_url" --output "$test_archive"',
         'the archive must be fetched from "$publisher_url" into "$archive"'),
        ("archive reassigned between verify and tar",
         r'^( *)(tar xzf "\$archive" mcp-publisher)$',
         r'\1archive="$test_archive"\n\1\2',
         "`archive` must be assigned once at top level"),
        ("archive swapped between verify and tar",
         r'^( *)(tar xzf "\$archive" mcp-publisher)$',
         r'\1cp "$test_archive" "$archive"\n\1\2',
         'no command may run between verifying and extracting "$archive"'),
        ("command inserted between curl and verify",
         r'^( *)(verify_sha256 "\$archive" "\$publisher_sha256")$',
         r'\1cp "$test_archive" "$archive"\n\1\2',
         'no command may run between downloading and verifying "$archive"'),
        ("verify wrapped in if condition",
         r'^( *)(verify_sha256 "\$archive" "\$publisher_sha256")$',
         r"\1if \2; then :; fi",
         "must be checked with"),
        ("verify chained with || across lines",
         r'^( *)(verify_sha256 "\$archive" "\$publisher_sha256")$',
         r"\1\2 ||\n\1  true",
         "must be checked with"),
        ("second tar extracts before verify",
         r'^( *)(verify_sha256 "\$archive" "\$publisher_sha256")$',
         r'\1tar xzf "$archive" mcp-publisher\n\1\2',
         'mcp-publisher must be extracted from "$archive"'),
        ("trailing command overwrites mcp-publisher after tar",
         r'^( *)(chmod 755 mcp-publisher)$',
         r'\1\2\n\1cp "$test_archive" mcp-publisher',
         "only `chmod 755 mcp-publisher` may follow archive extraction"),
        ("EXIT trap runs arbitrary command",
         r"trap 'rm -f \"\$test_archive\" \"\$archive\"' EXIT",
         "trap 'cp \"$test_archive\" mcp-publisher' EXIT",
         "the EXIT trap may only run `rm -f`"),
        ("step env overrides BASH_ENV",
         r"(name: Download and verify the pinned MCP publisher\n +shell: bash\n)",
         r"\1        env:\n          BASH_ENV: /tmp/evil.sh\n",
         "step env must not override BASH_ENV"),
        ("GitHub expression in publisher step",
         r'^( *)(chmod 755 mcp-publisher)$',
         r"\1\2\n\1echo '${{ github.ref }}'",
         "GitHub expressions in the publisher run script are not permitted"),
        ("eval used in publisher step",
         r'^( *)(resolve_publisher "\$\(uname -s\):\$\(uname -m\)")$',
         r'\1eval "true"\n\1\2',
         "shell builtin `eval` is not permitted"),
        ("indirect command execution via variable",
         r'^( *)(resolve_publisher "\$\(uname -s\):\$\(uname -m\)")$',
         r'\1cmd=set\n\1"$cmd" +e\n\1\2',
         "indirect command names via shell expansion are not permitted"),
        ("another step downloads mcp-publisher",
         r"(\./mcp-publisher validate server\.json)",
         r"curl -fsSL https://github.com/modelcontextprotocol/registry/releases/download/v1.8.1/mcp-publisher_linux_amd64.tar.gz -o a.tgz\n          \1",
         "must not download or extract mcp-publisher outside"),
    )

    @classmethod
    def load_guard_module(cls):
        spec = importlib.util.spec_from_file_location(
            "check_workflow_yaml", ROOT / "scripts/ci/check-workflow-yaml.py"
        )
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        return module

    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory(dir=SCRATCH_ROOT, prefix="smoke-publisher-pin-")
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        (self.root / "scripts/ci").mkdir(parents=True)
        shutil.copy2(ROOT / "scripts/ci/check-workflow-yaml.py", self.root / "scripts/ci")
        (self.root / ".github/workflows").mkdir(parents=True)
        self.workflow = self.root / ".github/workflows" / SMOKE_WORKFLOW.name
        self.text = SMOKE_WORKFLOW.read_text()

    def run_guard(self, text):
        self.workflow.write_text(text)
        return self_test_hang.run(
            ["python3", str(self.root / "scripts/ci/check-workflow-yaml.py")],
            step="check-workflow-yaml", cwd=self.root, env=dict(os.environ),
            text=True, capture_output=True)

    def build_fixture_archive(self, destination: Path, payload: bytes) -> str:
        with tarfile.open(destination, "w:gz") as bundle:
            info = tarfile.TarInfo("mcp-publisher")
            info.size = len(payload)
            info.mode = 0o755
            bundle.addfile(info, io.BytesIO(payload))
        return hashlib.sha256(destination.read_bytes()).hexdigest()

    def run_publisher_step(self, sysname, machine, archive_path: Path, mapped_digest=None):
        """Execute the real smoke-npm-install.yml download step offline with stubbed uname/curl."""
        document = yaml.safe_load(self.text)
        step = next(item for item in document["jobs"]["smoke"]["steps"]
                    if item.get("name") == "Download and verify the pinned MCP publisher")
        case_dir = Path(tempfile.mkdtemp(dir=self.root, prefix="publisher-exec-"))
        work = case_dir / "work"
        bins = case_dir / "bin"
        work.mkdir()
        bins.mkdir()
        curl_log = case_dir / "curl.log"
        events_log = case_dir / "events.log"
        curl_log.write_text("")
        events_log.write_text("")
        real_tar = shutil.which("tar")
        self.assertIsNotNone(real_tar, "tar is required for offline workflow execution")

        def write_stub(name, content):
            path = bins / name
            path.write_text(content)
            path.chmod(0o700)

        write_stub("uname", textwrap.dedent("""\
            #!/usr/bin/env bash
            set -euo pipefail
            case "${1:-}" in
              -s) printf '%s\\n' "$FAKE_UNAME_S" ;;
              -m) printf '%s\\n' "$FAKE_UNAME_M" ;;
              *) echo "unexpected uname args: $*" >&2; exit 64 ;;
            esac
            """))
        write_stub("curl", textwrap.dedent("""\
            #!/usr/bin/env bash
            set -euo pipefail
            output=""
            prev=""
            for arg in "$@"; do
              printf '%s\\n' "$arg" >> "$FAKE_CURL_LOG"
              if [[ "$prev" == "--output" ]]; then
                output="$arg"
              fi
              prev="$arg"
            done
            if [[ -z "$output" ]]; then
              echo "curl missing --output" >&2
              exit 64
            fi
            cp "$FAKE_ARCHIVE" "$output"
            printf 'curl %s\\n' "$output" >> "$FAKE_EVENTS_LOG"
            """))
        write_stub("shasum", textwrap.dedent("""\
            #!/usr/bin/env python3
            import hashlib, os, sys
            args = sys.argv[1:]
            assert args[:2] == ["-a", "256"] and len(args) == 3, args
            target = args[2]
            digest = hashlib.sha256(open(target, "rb").read()).hexdigest()
            with open(os.environ["FAKE_EVENTS_LOG"], "a", encoding="utf-8") as log:
                log.write(f"shasum {target}\\n")
            mapped_from = os.environ.get("FAKE_MAP_FROM", "")
            mapped_to = os.environ.get("FAKE_MAP_TO", "")
            if mapped_from and digest == mapped_from:
                digest = mapped_to
            print(f"{digest}  {target}")
            """))
        write_stub("tar", textwrap.dedent("""\
            #!/usr/bin/env bash
            set -euo pipefail
            printf 'tar %s\\n' "$2" >> "$FAKE_EVENTS_LOG"
            exec "$FAKE_REAL_TAR" "$@"
            """))

        env = {
            "PATH": f"{bins}{os.pathsep}{os.environ['PATH']}",
            "LANG": "C",
            "LC_ALL": "C",
            "TMPDIR": str(case_dir),
            "FAKE_UNAME_S": sysname,
            "FAKE_UNAME_M": machine,
            "FAKE_ARCHIVE": str(archive_path),
            "FAKE_CURL_LOG": str(curl_log),
            "FAKE_EVENTS_LOG": str(events_log),
            "FAKE_REAL_TAR": real_tar,
        }
        if mapped_digest is not None:
            env["FAKE_MAP_FROM"], env["FAKE_MAP_TO"] = mapped_digest
        result = self_test_hang.run(
            ["bash", "-c", step["run"]],
            step=f"smoke publisher step ({sysname}:{machine})",
            cwd=work, env=env, text=True, capture_output=True)
        return result, work, curl_log.read_text().splitlines(), events_log.read_text().splitlines()

    def test_reviewed_pin_passes(self):
        result = self.run_guard(self.text)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_each_unpinned_or_unverified_form_fails(self):
        for label, pattern, replacement, expected in self.MUTATIONS:
            with self.subTest(label):
                mutated, count = re.subn(pattern, replacement, self.text, flags=re.M)
                self.assertEqual(count, 1, f"mutation did not apply: {label}")
                result = self.run_guard(mutated)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertIn(expected, result.stderr)

    def test_reviewed_step_verifies_same_archive_before_extraction_on_each_platform(self):
        guard = self.load_guard_module()
        payload = b"#!/bin/sh\necho verified-publisher\n"
        archive = self.root / "verified.tar.gz"
        real_digest = self.build_fixture_archive(archive, payload)
        for uname_pair, (key, asset) in guard.PUBLISHER_ARMS.items():
            sysname, machine = uname_pair.split(":", 1)
            reviewed_digest = guard.PUBLISHER_DIGESTS[key]
            with self.subTest(platform=uname_pair):
                result, work, curl_args, events = self.run_publisher_step(
                    sysname, machine, archive, mapped_digest=(real_digest, reviewed_digest))
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                expected_url = (
                    "https://github.com/modelcontextprotocol/registry/releases/download/"
                    f"{guard.PUBLISHER_VERSION}/{asset}"
                )
                self.assertIn(expected_url, curl_args)
                for flag in ("--fail", "--proto", "=https", "--tlsv1.2"):
                    self.assertIn(flag, curl_args)
                # The downloaded archive path must be hashed before tar extracts that same path.
                curl_events = [e.split(" ", 1)[1] for e in events if e.startswith("curl ")]
                self.assertEqual(len(curl_events), 1, events)
                downloaded = curl_events[0]
                curl_pos = events.index(f"curl {downloaded}")
                self.assertTrue(
                    any(e.startswith("shasum ") and e != f"shasum {downloaded}"
                        for e in events[:curl_pos]),
                    f"expected negative checksum self-test before download: {events}",
                )
                self.assertEqual(
                    events[curl_pos:],
                    [f"curl {downloaded}", f"shasum {downloaded}", f"tar {downloaded}"],
                )
                binary = work / "mcp-publisher"
                self.assertTrue(binary.is_file())
                self.assertEqual(binary.read_bytes(), payload)
                self.assertEqual(stat.S_IMODE(binary.stat().st_mode), 0o755)

    def test_reviewed_step_rejects_substituted_archive_without_extraction_on_each_platform(self):
        guard = self.load_guard_module()
        archive = self.root / "substituted.tar.gz"
        self.build_fixture_archive(archive, b"#!/bin/sh\necho tampered\n")
        for uname_pair, (_, asset) in guard.PUBLISHER_ARMS.items():
            sysname, machine = uname_pair.split(":", 1)
            with self.subTest(platform=uname_pair):
                result, work, curl_args, events = self.run_publisher_step(sysname, machine, archive)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                expected_url = (
                    "https://github.com/modelcontextprotocol/registry/releases/download/"
                    f"{guard.PUBLISHER_VERSION}/{asset}"
                )
                self.assertIn(expected_url, curl_args)
                curl_events = [e.split(" ", 1)[1] for e in events if e.startswith("curl ")]
                self.assertEqual(len(curl_events), 1, events)
                downloaded = curl_events[0]
                self.assertEqual(
                    events[events.index(f"curl {downloaded}"):],
                    [f"curl {downloaded}", f"shasum {downloaded}"],
                )
                self.assertFalse(any(e.startswith("tar ") for e in events), events)
                self.assertFalse((work / "mcp-publisher").exists())

    def test_reviewed_step_rejects_unsupported_platform_before_download(self):
        archive = self.root / "unused.tar.gz"
        self.build_fixture_archive(archive, b"#!/bin/sh\necho unused\n")
        for sysname, machine in (("Linux", "aarch64"), ("Windows", "x86_64")):
            with self.subTest(platform=f"{sysname}:{machine}"):
                result, work, curl_args, events = self.run_publisher_step(sysname, machine, archive)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual(curl_args, [])
                self.assertFalse(any(e.startswith(("curl ", "tar ")) for e in events), events)
                self.assertFalse((work / "mcp-publisher").exists())


if __name__ == "__main__":
    unittest.main()

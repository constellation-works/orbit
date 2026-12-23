"""Isolated environments, the website install, and browser, sandbox and observation probes."""

from __future__ import annotations

import errno
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

from .process import _proc_snapshot, observe_local_command, ProcessObservationUnavailable, run
from .evidence import execution_notices, finalize_result

# The file the process-observation probe runs, fixed before a fixture can
# point __file__ at a copied repository.
_HARNESS_PATH = Path(__file__).with_name("test-qa-full-sweep.py")
if not _HARNESS_PATH.is_file():
    _HARNESS_PATH = Path(__file__).parents[1] / "test-qa-full-sweep.py"
_HARNESS_PATH = _HARNESS_PATH.resolve()


def isolated_environment(temp: Path, host_env=None):
    keep = ["PATH", "USER", "LOGNAME", "LANG", "LC_ALL", "RUSTUP_TOOLCHAIN",
            "CARGO_BUILD_JOBS", "RUST_TEST_THREADS", "NEXTEST_TEST_THREADS"]
    host_env = os.environ if host_env is None else host_env
    env = {key: host_env[key] for key in keep if key in host_env}
    user_home = Path.home()
    env.update({"HOME": str(temp / "home"), "USERPROFILE": str(temp / "home"),
                "XDG_CONFIG_HOME": str(temp / "xdg"), "TMPDIR": str(temp / "tmp"),
                "CARGO_HOME": host_env.get("CARGO_HOME", str(user_home / ".cargo")),
                "RUSTUP_HOME": host_env.get("RUSTUP_HOME", str(user_home / ".rustup"))})
    for path in (temp / "home", temp / "xdg", temp / "tmp"):
        path.mkdir(parents=True, exist_ok=True)
    return env


def browser_environment(base: dict, playwright_browsers_path: Path | None,
                        browser_ld_library_path: str | None,
                        browser_fontconfig_file: Path | None = None,
                        playwright_module: Path | None = None):
    """Add only declared browser capability paths to the disposable child env."""
    env = dict(base)
    if playwright_module:
        env["PLAYWRIGHT_MODULE"] = str(playwright_module)
    if playwright_browsers_path:
        env["PLAYWRIGHT_BROWSERS_PATH"] = str(playwright_browsers_path)
    if browser_ld_library_path:
        env["LD_LIBRARY_PATH"] = browser_ld_library_path
    if browser_fontconfig_file:
        env["FONTCONFIG_FILE"] = str(browser_fontconfig_file)
    return env


# Install diagnostics keep only the newest lines of npm output and debug log.
# Registry URLs, addresses and credential-bearing lines are redacted before they
# reach the report, since a private registry can appear in any of them.
_INSTALL_TAIL_LINES = 12
_INSTALL_LINE_CHARS = 240
_INSTALL_LOG_READ_BYTES = 65_536
_INSTALL_CREDENTIAL = re.compile(
    r"(?i)authorization|cookie|_auth|token[=:\s]|password|passwd|secret|bearer|api[-_]?key")
_INSTALL_URL = re.compile(r"[A-Za-z][A-Za-z0-9+.-]*://[^\s'\"<>]+")
_INSTALL_ADDRESS = re.compile(r"\[[0-9A-Fa-f:.]+\]|\b(?:\d{1,3}\.){3}\d{1,3}\b")


def redacted_install_line(line: str) -> str:
    """Return one npm output line with URLs (and their userinfo and query) and addresses removed.

    A line that still names a credential after that is replaced whole, so the
    package name in an ordinary progress line survives the redaction.
    """
    line = _INSTALL_ADDRESS.sub("<address>", _INSTALL_URL.sub("<url>", line))
    if _INSTALL_CREDENTIAL.search(line):
        return "<redacted: credential-bearing line>"
    return line[:_INSTALL_LINE_CHARS]


_INSTALL_NOTICE = re.compile(r"(?i)^(?:SKIP:|DEFERRED:|skipping\b)")


def redacted_install_output(text: str) -> str:
    """Redact every line of raw npm output, keeping a capability notice's prefix.

    A notice whose line is replaced whole still opens with its `SKIP:`,
    `DEFERRED:` or `skipping` marker, so classification survives the redaction
    while no URL, address or credential-bearing text does."""
    lines = []
    for line in text.splitlines():
        if not line.strip():
            continue
        redacted = redacted_install_line(line)
        notice = _INSTALL_NOTICE.match(line)
        if notice and not _INSTALL_NOTICE.match(redacted):
            redacted = f"{notice.group(0)} {redacted}"
        lines.append(redacted)
    return "\n".join(lines)


def redact_install_evidence(install: dict) -> dict:
    """Apply the install redactor to the record in place, before any projection.

    The same dict is held by the local-command cleanup registry, so redacting
    here also covers `scratch_cleanup.unverified_commands`. Command identity,
    status and cleanup truth are untouched."""
    for field in ("stdout", "stderr"):
        install[field] = redacted_install_output(install.get(field) or "")
    return install


def install_last_progress(cache: Path, finished: float):
    """Describe the newest npm debug log: when it last advanced and its redacted tail."""
    try:
        newest = max(cache.glob("_logs/*.log"), key=lambda path: path.stat().st_mtime, default=None)
        if newest is None:
            return {"available": False, "reason": "npm wrote no debug log"}
        status = newest.stat()
        with newest.open("rb") as handle:
            handle.seek(max(0, status.st_size - _INSTALL_LOG_READ_BYTES))
            lines = handle.read().decode(errors="replace").splitlines()
    except OSError as error:
        return {"available": False, "reason": f"npm debug log unreadable: {error.strerror}"}
    if status.st_size > _INSTALL_LOG_READ_BYTES:
        lines = lines[1:]  # the first line may begin inside an earlier record
    return {"available": True, "log_bytes": status.st_size,
            "last_write_at": datetime.fromtimestamp(status.st_mtime, timezone.utc).isoformat(),
            "idle_seconds_at_finish": round(max(0.0, finished - status.st_mtime), 3),
            "lines": [redacted_install_line(line) for line in lines if line.strip()][-_INSTALL_TAIL_LINES:]}


def install_record(install: dict, cache: Path, duration_seconds: float, timeout_seconds: int):
    """Project one `npm ci` run into bounded, redacted report fields.

    The caller has already redacted `install` in place (`redact_install_evidence`),
    so its stdout and stderr hold only redacted lines and raw output is not kept on
    the in-memory record. The report gets the attribution (duration, timeout,
    outcome), the capability notices read from that redacted output (their
    `SKIP:`, `DEFERRED:` and `skipping` prefixes survive redaction), and redacted
    tails of its stdout, stderr and debug log.
    """
    def tail(text: str):
        return [redacted_install_line(line) for line in text.splitlines() if line.strip()][-_INSTALL_TAIL_LINES:]

    return {"command": install["command"], "started_at": install["started_at"],
            "duration_seconds": round(duration_seconds, 3), "timeout_seconds": timeout_seconds,
            "timed_out": install["timed_out"], "exit_code": install["exit_code"],
            "outcome": install["outcome"], "cleanup_verified": install["cleanup_verified"],
            "output_truncated": install["output_truncated"],
            "capability_notices": execution_notices(install),
            "stdout_tail": tail(install["stdout"]), "stderr_tail": tail(install["stderr"]),
            "last_progress": install_last_progress(cache, time.time())}


def website_build_evidence(repo: Path, temp: Path, env: dict, command, install_timeout=1800):
    """Install and build a scratch copy, leaving candidate dependencies untouched.

    `install_timeout` is the hard limit on `npm ci`; its record attributes that
    step's duration, outcome and timeout separately from the build.
    """
    root = temp / "website-validation"
    root.mkdir()
    shutil.copytree(repo / "website", root / "website",
                    ignore=shutil.ignore_patterns("node_modules", "dist", ".astro"))
    # The website imports the repository changelog one directory above its root.
    shutil.copyfile(repo / "CHANGELOG.md", root / "CHANGELOG.md")
    website_env = {**env, "npm_config_cache": str(root / "npm-cache"),
                   "ASTRO_TELEMETRY_DISABLED": "1"}
    started = time.monotonic()
    install = redact_install_evidence(observe_local_command(
        run(["npm", "--prefix", "website", "ci"], cwd=root, env=website_env, timeout=install_timeout)))
    preparation = install_record(install, root / "npm-cache", time.monotonic() - started, install_timeout)
    if preparation["outcome"] == "PASS":
        evidence = observe_local_command(run(command, cwd=root, env=website_env, timeout=1800))
    else:
        evidence = {"command": command, "exit_code": preparation["exit_code"],
                    "stdout": "", "stderr": "website dependency preparation failed; build not run",
                    "outcome": "FAIL", "cleanup_verified": preparation["cleanup_verified"]}
    evidence["preparation"] = preparation
    evidence["working_directory"] = str(root)
    return evidence


def inspect_browser_capability(playwright_module: Path, env: dict, repo: Path):
    probe = observe_local_command(run([
        "node", "--input-type=module", "-e",
        "import { pathToFileURL } from 'node:url'; "
        "const { chromium } = await import(pathToFileURL(process.argv[1]).href); "
        "const browser = await chromium.launch({ headless: true }); "
        "console.log(browser.version()); await browser.close();",
        str(playwright_module),
    ], cwd=repo, env=env, timeout=180))
    version = probe["stdout"].strip() if probe["exit_code"] == 0 else None
    return probe, version


def inspect_nested_sandbox_capability(capability, env, repo):
    """Probe the fixture operation itself, never infer availability from scenario errors."""
    if capability == "sandbox-apply":
        command = ["/usr/bin/sandbox-exec", "-p", "(version 1) (allow default)", "/usr/bin/true"]
    else:
        # Use the same TMPDIR and protected spellings as the Cargo fixtures.
        # All bytes are synthetic and stay under the disposable sweep root.
        command = [sys.executable, "-c", """
import errno, json, sys, tempfile
from pathlib import Path
denied = []
with tempfile.TemporaryDirectory(prefix="qa-protected-write-", dir=sys.argv[1]) as directory:
    for name in [".env", ".ENV.local", ".Orbit/state.json", ".orbit/private.json", ".Env.local", ".ENVRC"]:
        path = Path(directory) / name
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text("synthetic capability probe\\n")
        except OSError as error:
            if error.errno not in (errno.EPERM, errno.EACCES):
                raise
            denied.append({"path": name, "errno": error.errno, "error": str(error)})
print(json.dumps({"denied": denied}))
sys.exit(77 if denied else 0)
""", env["TMPDIR"]]
    evidence = observe_local_command(run(command, cwd=repo, env=env))
    unavailable = False
    if capability == "sandbox-apply":
        unavailable = (evidence["exit_code"] == 71 and
                       "sandbox_apply: Operation not permitted" in evidence.get("stderr", ""))
    elif evidence["exit_code"] == 77:
        try:
            denied = json.loads(evidence["stdout"])["denied"]
            unavailable = bool(denied) and all(item["errno"] in (errno.EPERM, errno.EACCES)
                                               for item in denied)
        except (ValueError, KeyError, TypeError):
            pass
    # A timeout, truncated log or unverified cleanup is a probe failure, not
    # permission to conceal a harness defect as an unavailable capability.
    if (unavailable and not evidence.get("output_truncated")
            and evidence.get("cleanup_verified") is True):
        evidence["outcome"] = "NOT_RUN"
    else:
        finalize_result(evidence, [], "capability-probe")
    return {"capability": capability, **evidence}


_PROBE_REFUSED_EXIT = 77


def probe_process_observation():
    """Read the process table once, as cleanup supervision does.

    Exit 77 for a refused read. A failed, empty or truncated listing is a
    failed probe, never a missing capability."""
    try:
        table = _proc_snapshot()
    except ProcessObservationUnavailable as error:
        print(error, file=sys.stderr)
        refusals = (os.strerror(errno.EPERM), os.strerror(errno.EACCES))
        return _PROBE_REFUSED_EXIT if str(error).endswith(refusals) else 1
    if os.getpid() not in table:
        print("process listing omits the probe itself", file=sys.stderr)
        return 1
    return 0


def inspect_process_observation_capability():
    """Probe whether this environment allows process observation; None off macOS.

    A plain subprocess: the probe spawns nothing, and supervising it would need
    the very capability it asks about."""
    if platform.system() != "Darwin":
        return None
    command = [sys.executable, str(_HARNESS_PATH), "--probe-process-observation"]
    evidence = {"capability": "process-observation", "command": command, "exit_code": None,
                "stdout": "", "stderr": ""}
    try:
        completed = subprocess.run(command, capture_output=True, text=True, timeout=60)
        evidence.update(exit_code=completed.returncode, stdout=completed.stdout, stderr=completed.stderr)
    except (OSError, subprocess.TimeoutExpired) as error:
        evidence["stderr"] = str(error)
    evidence["outcome"] = {0: "PASS", _PROBE_REFUSED_EXIT: "NOT_RUN"}.get(evidence["exit_code"], "FAIL")
    return evidence


def scenario_sandbox_probe(scenario, temp, env, repo, probes):
    capability = {
        "definition-policy-boundary": "sandbox-apply",
        "distributed-drain-owner-roundtrip": "protected-fixture-write",
        "workflow-process-boundary": "protected-fixture-write",
    }.get(scenario)
    if platform.system() != "Darwin" or capability is None:
        return None
    if capability not in probes:
        probes[capability] = inspect_nested_sandbox_capability(capability, env, repo)
    return probes[capability]


def sandbox_capability_gate(scenario, command, candidate_id, probe):
    if probe is None or probe["outcome"] == "PASS":
        return None
    reason = f"{probe['capability']}: preflight {probe['outcome']}; scenario was not executed"
    result = {"scenario": scenario, "command": command, "exit_code": None,
              "stdout": "", "stderr": reason, "outcome": probe["outcome"],
              "assertions": [], "candidate_id": candidate_id, "capability_probe": probe}
    if probe["outcome"] == "NOT_RUN":
        result["missing_capabilities"] = [reason]
    return result


def add_result(results, scenario, evidence):
    evidence["scenario"] = scenario
    results.append(evidence)

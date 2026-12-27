#!/usr/bin/env python3
"""Parse GitHub Actions workflows and guard the Homebrew shell boundary.

GitHub creates no jobs for a workflow it cannot parse. A platform leg
such as the macOS sandbox job then disappears from the PR checks instead of
failing, so a syntax error there stays silent until someone notices red on
the branch tip (a trailing `generation_root::` once disabled it for every
merge).

The npm smoke step must download the MCP publisher only at its reviewed version
and digest, and must verify the archive before it extracts anything. The
reviewed pin and those rules are checked here too.

PyYAML is required under GitHub Actions; a local run without it warns and
skips, mirroring the soft-presence of the other optional guardrail tools.
"""

from pathlib import Path
import os
import re
import sys

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github" / "workflows"
SMOKE_WORKFLOW = "smoke-npm-install.yml"
PUBLISHER_STEP = "Download and verify the pinned MCP publisher"
# The reviewed MCP publisher: its release and the SHA-256 of each archive the
# smoke step may download. Bumping the publisher is a reviewed change here.
PUBLISHER_VERSION = "v1.8.1"
PUBLISHER_DIGESTS = {
    "linux_amd64": "a06c9096dcb9727c13555b6be26c7effa707b01f06a4c561ba7a3635443cf2cc",
    "darwin_arm64": "e45e520892460732a4bdf37255576415d4a53ec171f8b913faf15bb1aef7cb77",
}
# Each uname pair maps to its digest key and archive name in the step's case arms.
PUBLISHER_ARMS = {
    "Linux:x86_64": ("linux_amd64", "mcp-publisher_linux_amd64.tar.gz"),
    "Darwin:arm64": ("darwin_arm64", "mcp-publisher_darwin_arm64.tar.gz"),
}
PUBLISHER_URL = ('publisher_url="https://github.com/modelcontextprotocol/registry/'
                 'releases/download/${publisher_version}/${publisher_asset}"')
VERIFY = 'verify_sha256 "$archive" "$publisher_sha256"'


def case_arm(commands, label):
    """The command lines of one `case` arm, from its `label)` line up to `;;`."""
    body = []
    inside = False
    for line in commands:
        if inside:
            if line == ";;":
                break
            body.append(line)
        elif line == f"{label})":
            inside = True
    return body


def check_publisher_pin(relative, document):
    """Return the errors of the smoke step's MCP publisher pin; none when it holds."""
    smoke = document["jobs"].get("smoke")
    steps = smoke.get("steps") if isinstance(smoke, dict) else None
    step = next((item for item in steps or []
                 if isinstance(item, dict) and item.get("name") == PUBLISHER_STEP), None)
    script = step.get("run") if step else None
    if not isinstance(script, str):
        return [f"{relative}: job smoke needs a step named `{PUBLISHER_STEP}` with a run "
                "script; the MCP publisher is downloaded only there"]
    # A comment is never a command, so a disabled check cannot satisfy a rule.
    commands = [line.strip() for line in script.splitlines()
                if line.strip() and not line.strip().startswith("#")]
    errors = []

    def require(ok, problem):
        if not ok:
            errors.append(f"{relative}: {PUBLISHER_STEP}: {problem}")

    pins = {"publisher_version": PUBLISHER_VERSION,
            **{f"{key}_sha256": digest for key, digest in PUBLISHER_DIGESTS.items()}}
    for name, value in pins.items():
        assignments = [line for line in commands if line.startswith(f"{name}=")]
        require(assignments == [f'{name}="{value}"'],
                f'`{name}` must be assigned once, to the reviewed value "{value}"')
    for uname, (key, asset) in PUBLISHER_ARMS.items():
        arm = case_arm(commands, uname)
        require(f'publisher_asset="{asset}"' in arm and f'publisher_sha256="${key}_sha256"' in arm,
                f"the `{uname})` arm must select {asset} and its reviewed {key}_sha256")

    require(PUBLISHER_URL in commands,
            "the download URL must be built from `publisher_version` and `publisher_asset`")
    download = next((i for i, line in enumerate(commands)
                     if line.startswith('"$publisher_url"') and line.endswith('--output "$archive"')),
                    None)
    require(download is not None,
            'the archive must be fetched from "$publisher_url" into "$archive"')
    verify = [i for i, line in enumerate(commands) if line == VERIFY]
    extract = [i for i, line in enumerate(commands)
               if line.startswith("tar ") and '"$archive"' in line]
    require(bool(verify), f"the download must be checked with `{VERIFY}`")
    require(bool(extract), 'mcp-publisher must be extracted from "$archive"')
    if verify and download is not None:
        require(verify[0] > download, "the archive must be verified after it is downloaded")
    if verify and extract:
        require(extract[0] > verify[0],
                "the archive must not be extracted before the digest check has passed")
    return errors


def main() -> int:
    try:
        import yaml
    except ImportError:
        if os.environ.get("GITHUB_ACTIONS") == "true":
            print("check-workflow-yaml: PyYAML is required in CI (python3 -m pip install pyyaml)",
                  file=sys.stderr)
            return 1
        print("check-workflow-yaml: PyYAML not installed; skipping workflow parse "
              "(install: python3 -m pip install pyyaml)", file=sys.stderr)
        return 0

    workflows = sorted(
        path for pattern in ("*.yml", "*.yaml") for path in WORKFLOWS.glob(pattern)
    )
    errors = []
    for path in workflows:
        relative = path.relative_to(ROOT)
        try:
            document = yaml.safe_load(path.read_text(encoding="utf-8"))
        except yaml.YAMLError as error:
            mark = getattr(error, "problem_mark", None)
            location = f"{relative}:{mark.line + 1}" if mark is not None else str(relative)
            problem = getattr(error, "problem", None) or str(error)
            errors.append(f"{location}: invalid YAML: {problem}")
            continue
        if not isinstance(document, dict) or not isinstance(document.get("jobs"), dict):
            errors.append(f"{relative}: a workflow must be a mapping with a `jobs` mapping")
            continue
        if path.name == SMOKE_WORKFLOW:
            errors.extend(check_publisher_pin(relative, document))
        # Tag-derived metadata must enter Bash as environment data. GitHub
        # expressions in script source are substituted before Bash parses it.
        jobs = document["jobs"]
        if "bump-homebrew-tap" not in jobs:
            continue
        tap = jobs["bump-homebrew-tap"]
        if not isinstance(tap, dict):
            errors.append(f"{relative}: bump-homebrew-tap must be a mapping")
            continue
        steps = tap.get("steps", [])
        if not isinstance(steps, list):
            errors.append(f"{relative}: bump-homebrew-tap steps must be a sequence")
            continue
        for index, step in enumerate(steps, start=1):
            if not isinstance(step, dict):
                errors.append(f"{relative}: bump-homebrew-tap step {index} must be a mapping")
                continue
            run = step.get("run", "")
            if isinstance(run, str) and "${{" in run:
                errors.append(
                    f"{relative}: bump-homebrew-tap step {index}: GitHub expressions "
                    "in run scripts allow shell injection; pass values through env instead"
                )

    for error in errors:
        print(f"check-workflow-yaml: {error}", file=sys.stderr)
    if errors:
        return 1
    print(f"check-workflow-yaml: {len(workflows)} workflow files parsed")
    return 0


if __name__ == "__main__":
    sys.exit(main())

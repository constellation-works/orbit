#!/usr/bin/env python3
"""Parse GitHub Actions workflows and guard the Homebrew shell boundary.

GitHub creates no jobs for a workflow it cannot parse. A platform leg
such as the macOS sandbox job then disappears from the PR checks instead of
failing, so a syntax error there stays silent until someone notices red on
the branch tip (a trailing `generation_root::` once disabled it for every
merge).

The npm smoke step that downloads the MCP publisher, pins and digest check
included, must be the reviewed copy in `smoke-publisher-step.sh` exactly.

PyYAML is required under GitHub Actions; a local run without it warns and
skips, mirroring the soft-presence of the other optional guardrail tools.
"""

from pathlib import Path
import difflib
import os
import sys

ROOT = Path(__file__).resolve().parents[2]
WORKFLOWS = ROOT / ".github" / "workflows"
SMOKE_WORKFLOW = "smoke-npm-install.yml"
PUBLISHER_STEP = "Download and verify the pinned MCP publisher"
# The reviewed run script of that step. Changing the step, a publisher bump
# included, means changing this file in the same reviewed diff.
PUBLISHER_COPY = Path(__file__).with_name("smoke-publisher-step.sh")
# The keys the reviewed workflow has around that step. Another one, such as `env`,
# `defaults` or `container`, can change what the step does without changing its
# text, so each set must match exactly. PyYAML reads the `on:` key as True.
WORKFLOW_KEYS = {"name", True, "permissions", "jobs"}
JOB_KEYS = {"name", "runs-on", "strategy", "steps"}
STEP_KEYS = {"name", "shell", "run"}


def check_publisher_step(relative, document):
    """Return how the smoke step that downloads the MCP publisher differs from its review."""
    smoke = document["jobs"].get("smoke")
    smoke = smoke if isinstance(smoke, dict) else {}
    steps = smoke.get("steps", [])
    if not isinstance(steps, list):
        return [f"{relative}: job smoke steps must be a sequence"]
    steps = [item for item in steps
             if isinstance(item, dict) and item.get("name") == PUBLISHER_STEP]
    if len(steps) != 1:
        return [f"{relative}: job smoke needs exactly one step named `{PUBLISHER_STEP}`; "
                "the MCP publisher is downloaded only there"]
    step = steps[0]
    errors = []
    for scope, mapping, keys in (("the workflow", document, WORKFLOW_KEYS),
                                 ("job smoke", smoke, JOB_KEYS),
                                 ("the step", step, STEP_KEYS)):
        differences = sorted(
            [f"unexpected `{key}`" for key in set(mapping) - keys]
            + [f"missing `{'on' if key is True else key}`" for key in keys - set(mapping)])
        if differences:
            errors.append(f"{relative}: {scope} must hold the reviewed keys only: "
                          + ", ".join(differences))
    if step.get("shell") != "bash":
        errors.append(f"{relative}: {PUBLISHER_STEP}: the step must set `shell: bash`")
    reviewed = PUBLISHER_COPY.read_text(encoding="utf-8")
    script = str(step.get("run", ""))
    if script != reviewed:
        diff = "\n".join(difflib.unified_diff(
            reviewed.splitlines(), script.splitlines(), PUBLISHER_COPY.name,
            "workflow step", n=0, lineterm=""))
        errors.append(f"{relative}: {PUBLISHER_STEP}: the run script differs from "
                      f"scripts/ci/{PUBLISHER_COPY.name}; a reviewed change edits both\n{diff}")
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
            errors.extend(check_publisher_step(relative, document))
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

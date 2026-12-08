"""Origin-case loading, Git snapshots, and field-based scoring."""

import os
import re
import subprocess
from pathlib import Path, PurePosixPath

import yaml


HERE = Path(__file__).resolve().parent
ROOT = HERE.parent.parent
ACTIVITY = ROOT / "crates/orbit-core/assets/activities/task_pilot.yaml"
REPEATS = 3
DISPOSITIONS = ("selectors", "verified_no_diff", "host_operational")
HOLD_FIELDS = ("start_prerequisites", "blocked_by", "adr_conflicts", "contract_conflicts")
REFERENCE = re.compile(r"@\{([a-z_]+)\}")
ASSERTIONS = {"holds", "equals", "one_of", "contains", "excludes", "present", "absent"}


def load_cases():
    document = yaml.safe_load((HERE / "cases.yaml").read_text(encoding="utf-8"))
    cases = document["cases"]
    exclusions = document["exclusions"]
    if document["schema_version"] != 1 or not cases or cases.keys() & exclusions.keys():
        raise ValueError("Invalid fixture inventory")
    if any(not reason.strip() for reason in exclusions.values()):
        raise ValueError("Every excluded origin needs a reason")
    for origin, case in cases.items():
        validate_case(origin, case, document["tree"])
    return cases, exclusions


def validate_case(origin, case, common_tree):
    if not case["rule"].strip():
        raise ValueError(f"{origin}: missing rule")
    tree = case["tree"] = common_tree | case.get("tree", {})
    for path, content in tree.items():
        names = PurePosixPath(path).parts
        if not names or PurePosixPath(path).as_posix() != path or any(
            name in {"/", "..", ".git", ".orbit"} for name in names
        ):
            raise ValueError(f"{origin}: invalid tree path {path}")
        if not isinstance(content, str):
            raise ValueError(f"{origin}: {path} must contain text")
    for name, task in [*case.get("related", {}).items(), ("task", case["task"])]:
        if not all(task.get(key) for key in ("title", "description", "acceptance_criteria")):
            raise ValueError(f"{origin}: incomplete task {name}")
    references = {name: name for name in ["task", "revision", *case.get("related", {})]}
    expand(case, references)
    assertions = case["expect"]
    if not assertions or assertions.keys() - ASSERTIONS:
        raise ValueError(f"{origin}: missing or unsupported assertions")
    if "holds" in assertions and type(assertions["holds"]) is not bool:
        raise ValueError(f"{origin}: holds must be a boolean")
    for operator in assertions.keys() - {"holds"}:
        fields = assertions[operator]
        expected_type = list if operator in {"present", "absent"} else dict
        if not isinstance(fields, expected_type) or not fields:
            raise ValueError(f"{origin}: {operator} needs field assertions")
        if operator in {"contains", "excludes", "one_of"} and any(
            not isinstance(values, list) or not values for values in fields.values()
        ):
            raise ValueError(f"{origin}: {operator} expects nonempty lists")


def expand(value, bindings):
    if isinstance(value, str):
        return REFERENCE.sub(lambda match: bindings[match[1]], value)
    if isinstance(value, list):
        return [expand(item, bindings) for item in value]
    if isinstance(value, dict):
        return {expand(key, bindings): expand(item, bindings) for key, item in value.items()}
    return value


def materialize(path, files):
    """Commit a fixture with stable identity, contents and timestamps."""
    path.mkdir()
    environment = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    environment.update(
        GIT_CONFIG_GLOBAL=os.devnull,
        GIT_CONFIG_NOSYSTEM="1",
        GIT_AUTHOR_DATE="2000-01-01T00:00:00Z",
        GIT_COMMITTER_DATE="2000-01-01T00:00:00Z",
    )

    def git(*args):
        return subprocess.run(
            ["git", "-c", "user.name=Pilot fixtures", "-c", "user.email=pilot-fixtures@example.invalid",
             *args],
            cwd=path, env=environment, capture_output=True, text=True, check=True,
        ).stdout.strip()

    git("init", "--quiet", "--initial-branch=fixture", "--object-format=sha1", "--template=")
    for name, content in files.items():
        target = path / name
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(content, encoding="utf-8")
    git("add", "--force", "--", *files)
    git("commit", "--quiet", "--message", "Pin the pilot fixture")
    return git("rev-parse", "HEAD"), git("rev-parse", "HEAD^{tree}")


def field_at(value, field):
    for key in field.split("."):
        value = value.get(key) if isinstance(value, dict) else None
    return value


def present(value):
    return value is not None and value != [] and value != {} and value != ""


def contains(actual, expected):
    if isinstance(actual, dict) and isinstance(expected, dict):
        return all(key in actual and contains(actual[key], value) for key, value in expected.items())
    return type(actual) is type(expected) and actual == expected


def promoted_hold(verdict, partition, task_id):
    """Interpret pilot fields before apply can add, reconcile or clear findings."""
    if any(verdict.get(field) for field in HOLD_FIELDS):
        return True
    for field in ("utility_warnings", "surface_warnings"):
        for warning in verdict.get(field, []):
            if not isinstance(warning, dict) or warning.get("holds_promotion") is not False:
                return True
    if any(verdict.get(field) for field in ("duplicate_of", "already_landed", "finding_invalid",
                                            "release_action_required")):
        return True
    if any(item.get("status") in {"still_holds", "changed"}
           for item in verdict.get("recheck_findings", []) if isinstance(item, dict)):
        return True
    classifications = verdict.get("operator_tool_classifications", [])
    candidates = partition.get("operator_tool_candidates", {}).get(task_id, [])
    return any(
        not any(
            contains(answer, candidate | {"classification": "subject"})
            and isinstance(answer.get("reason"), str)
            and answer["reason"].strip()
            for answer in classifications
        )
        for candidate in candidates
    )


def score(output, expected, task_id, revision, tree, partition):
    """Return failed assertion labels without copying model prose into evidence."""
    if not isinstance(output, dict):
        return ["missing_output"]
    if output.get("observed_revision") != revision or output.get("observed_tree") != tree:
        return ["pinned_source"]
    if output.get("partition_index") != 0 or output.get("task_ids") != [task_id]:
        return ["partition_identity"]
    tasks = output.get("tasks")
    if not isinstance(tasks, list) or len(tasks) != 1 or not isinstance(tasks[0], dict):
        return ["task_identity"]
    verdict = tasks[0]
    if verdict.get("task_id") != task_id:
        return ["task_identity"]
    is_recheck = task_id in partition.get("rechecks", {}) and bool(verdict.get("recheck_findings"))
    if not is_recheck and verdict.get("disposition") not in DISPOSITIONS:
        return ["disposition"]
    if not is_recheck and (
        not isinstance(verdict.get("context_files_after"), list)
        or verdict.get("recommended_complexity") not in ("low", "medium", "hard", "xhard", "unassessed")
    ):
        return ["assessment_shape"]
    errors = []
    if "holds" in expected and promoted_hold(verdict, partition, task_id) != expected["holds"]:
        errors.append("holds")
    for operator in ("equals", "one_of", "contains", "excludes", "present", "absent"):
        fields = expected.get(operator, {})
        items = fields.items() if isinstance(fields, dict) else ((field, None) for field in fields)
        for field, wanted in items:
            actual = field_at(verdict, field)
            if operator == "equals":
                matches = type(actual) is type(wanted) and actual == wanted
            elif operator == "one_of":
                matches = any(type(actual) is type(option) and actual == option for option in wanted)
            elif operator in {"contains", "excludes"}:
                values = actual if isinstance(actual, list) else []
                found = [any(contains(item, value) for item in values) for value in wanted]
                matches = all(found) if operator == "contains" else not any(found)
            else:
                matches = present(actual) == (operator == "present")
            if not matches:
                errors.append(f"{operator}:{field}")
    return errors


def majority(attempts):
    """Distinguish an incomplete sample from a measured failure."""
    if sum(item["outcome"] == "pass" for item in attempts) >= 2:
        return "pass"
    if sum(item["outcome"] == "fail" for item in attempts) >= 2:
        return "fail"
    return "inconclusive"


def comparison(old, new):
    regressions, prior_failures, inconclusive = [], [], []
    for origin, crews in old.items():
        for crew, before in crews.items():
            after = new[origin][crew]
            pair = {"origin": origin, "crew": crew}
            if before["outcome"] == "pass" and after["outcome"] == "fail":
                regressions.append(pair)
            if before["outcome"] == "fail":
                prior_failures.append(pair)
            if "inconclusive" in (before["outcome"], after["outcome"]):
                inconclusive.append(pair)
    return {"regressions": regressions, "prior_failures": prior_failures, "inconclusive": inconclusive}

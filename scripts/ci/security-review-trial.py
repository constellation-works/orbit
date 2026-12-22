#!/usr/bin/env python3
"""Record, and later compare, what a "Security review" gate would decide.

`record` reads one pull request through `gh`, decides whether the gate would
hold it, and posts the decision as a passing commit status. It never posts any
other state. `compare` lists what merged in a period beside those statuses.

Only names, labels and refs are read. No pull request content is checked out.
"""

import argparse
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timedelta, timezone
import hashlib
import json
import os
import subprocess
import sys

CONTEXT = "Security review (trial)"
LABEL = "security"
# The same paths as the `orbit-security-paths` completion hold rule. `dir/**`
# is everything beneath `dir`; any other entry is one exact file.
PATHS = (
    ".github/workflows/**",
    "crates/orbit-common/src/governance/authorization/**",
    "crates/orbit-common/src/security/**",
    "crates/orbit-core/src/adapter/engine_host/actions/sandbox/**",
    "crates/orbit-core/src/app/plugin/**",
    "crates/orbit-core/src/app/task/external_merge/**",
    "crates/orbit-core/src/app/update/**",
    "crates/orbit-engine/src/executor/automation/vcs/candidate/freshness/base_merge.rs",
    "crates/orbit-engine/src/executor/automation/vcs/candidate/publication.rs",
    "crates/orbit-engine/src/executor/automation/vcs/checks/**",
    "crates/orbit-engine/src/executor/automation/vcs/commit/evidence_tree.rs",
    "crates/orbit-engine/src/executor/automation/vcs/delivery/**",
    "crates/orbit-engine/src/executor/automation/vcs/pr/**",
    "crates/orbit-engine/src/executor/automation/vcs/review/**",
    "crates/orbit-engine/src/executor/automation/vcs/worktree/integrate.rs",
    "crates/orbit-engine/src/executor/automation/vcs/worktree/observation.rs",
    "crates/orbit-exec/src/build_sandbox/**",
    "crates/orbit-exec/src/credential_paths.rs",
    "crates/orbit-exec/src/linux_landlock/**",
    "crates/orbit-exec/src/linux_sandbox/**",
    "crates/orbit-exec/src/macos_sandbox/**",
    "crates/orbit-exec/src/sandbox.rs",
    "crates/orbit-runtime/src/host/forge/**",
    "crates/orbit-runtime/src/host/plugin/**",
    "crates/orbit-tools/src/github_auth/**",
    "crates/orbit-tools/src/plugin/**",
    "install.sh",
)
# GitHub's limit for a status description, and for the files it lists.
DESCRIPTION_LIMIT = 140
READ_ATTEMPTS = 3


class ReadError(Exception):
    """GitHub could not be read, or gave an answer this script cannot use."""


def gh(*args, body=None):
    """Run `gh api` and return its parsed answer."""
    command = ["gh", "api", *args]
    if body is not None:
        command += ["--input", "-"]
    result = subprocess.run(command, input=None if body is None else json.dumps(body),
                            capture_output=True, text=True, check=False)
    if result.returncode != 0:
        raise ReadError(f"gh api {args[0]} failed: {result.stderr.strip()[:300]}")
    try:
        return json.loads(result.stdout)
    except json.JSONDecodeError as error:
        raise ReadError(f"gh api {args[0]} gave unreadable JSON: {error}") from None


def gh_pages(path):
    """Every item of a paginated list."""
    return [item for page in gh("--paginate", "--slurp", path) for item in page]


def listed(path):
    """Whether a path is on the security list."""
    return any(path.startswith(entry[:-2]) if entry.endswith("/**") else path == entry
               for entry in PATHS)


def base_prefix(outcome, base):
    """The start of a record. It ties the decision to one target branch."""
    if len(base) > 60:
        base = f"{base[:40]}~{hashlib.sha256(base.encode()).hexdigest()[:12]}"
    return f"Would {outcome} ({base}): "


def printable(text):
    """Untrusted text on one line, with nothing that could end a code span."""
    return "".join(c if c.isprintable() and c != "`" else "?" for c in text)


def decide(base, labels, files, changed_files, earlier):
    """The text of the record for one commit and target branch.

    `files` is GitHub's file list, `changed_files` its own count of them, and
    `earlier` every record already on the commit, in any order.
    """
    hold = base_prefix("hold", base)
    # A hold for a path or label stays, even when its cause is gone. One for an
    # unread file list does not: the list is read again.
    for record in earlier:
        if record.startswith((f"{hold}path ", f"{hold}label ")):
            return record
    names = [name for file in files
             for name in (file["filename"], file.get("previous_filename")) if name]
    match = next((name for name in names if listed(name)), None)
    if match is not None:
        text = f"{hold}path {printable(match)}"
    elif LABEL in labels:
        text = f"{hold}label {LABEL}"
    elif len(files) != changed_files:
        text = f"{hold}file list incomplete, {len(files)} of {changed_files} read"
    else:
        text = f"{base_prefix('pass', base)}no listed path or label"
    return text if len(text) <= DESCRIPTION_LIMIT else f"{text[:DESCRIPTION_LIMIT - 3]}..."


def read_decision(repo, number):
    """Decide for the live head. Returns its SHA, the record and the latest one."""
    for _ in range(READ_ATTEMPTS):
        before = gh(f"repos/{repo}/pulls/{number}")
        head, base = before["head"]["sha"], before["base"]["ref"]
        earlier = [status["description"] or ""
                   for status in gh_pages(f"repos/{repo}/commits/{head}/statuses?per_page=100")
                   if status["context"] == CONTEXT]
        try:
            files = gh_pages(f"repos/{repo}/pulls/{number}/files?per_page=100")
        except ReadError as error:
            print(f"file list unread: {error}", file=sys.stderr)
            files = []
        after = gh(f"repos/{repo}/pulls/{number}")
        # The file list has no commit of its own, so it belongs to this head
        # and base only if neither moved while it was read.
        if (after["head"]["sha"], after["base"]["ref"]) == (head, base):
            labels = {label["name"] for label in after["labels"]}
            text = decide(base, labels, files, after["changed_files"], earlier)
            return head, text, earlier[0] if earlier else None
    raise ReadError(f"pull request {number} kept changing while it was read")


def record(args):
    """Post the decision, unless the latest record already says the same."""
    head, text, latest = read_decision(args.repo, args.pr)
    if text != latest:
        gh("--method", "POST", f"repos/{args.repo}/statuses/{head}", body={
            "state": "success", "context": CONTEXT, "description": text,
            "target_url": args.run_url})
    line = f"{head} {text}{' (already recorded)' if text == latest else ''}"
    print(line)
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a", encoding="utf-8") as handle:
            handle.write("### Security review trial\n\nThis blocks nothing. "
                         f"The gate's decision would have been:\n\n`{line}`\n")
    return 0


MERGED = """query($search: String!, $cursor: String) {
  search(type: ISSUE, query: $search, first: 50, after: $cursor) {
    issueCount
    pageInfo { hasNextPage endCursor }
    nodes { ... on PullRequest {
      number title mergedAt baseRefName headRefOid changedFiles
      labels(first: 50) { nodes { name } }
      commits(last: 1) { nodes { commit { oid status { contexts {
        context description createdAt } } } } }
    } }
  }
}"""


def merged_pulls(repo, since, until):
    """Every pull request merged in the period. Search stops at 1,000 results,
    so the period is read one hour at a time."""
    def hour(start):
        end = min(start + timedelta(hours=1), until) - timedelta(seconds=1)
        span = f"{start:%Y-%m-%dT%H:%M:%SZ}..{end:%Y-%m-%dT%H:%M:%SZ}"
        found, cursor = [], None
        while True:
            fields = ["-f", f"query={MERGED}",
                      "-f", f"search=repo:{repo} is:pr is:merged merged:{span}"]
            if cursor:
                fields += ["-f", f"cursor={cursor}"]
            page = gh("graphql", *fields)["data"]["search"]
            found += page["nodes"]
            if not page["pageInfo"]["hasNextPage"]:
                if len(found) != page["issueCount"]:
                    raise ReadError(f"search gave {len(found)} of {page['issueCount']} for {span}")
                return found
            cursor = page["pageInfo"]["endCursor"]

    starts = []
    while since < until:
        starts.append(since)
        since += timedelta(hours=1)
    with ThreadPoolExecutor(8) as pool:
        return sorted((pull for pulls in pool.map(hour, starts) for pull in pulls),
                      key=lambda pull: pull["mergedAt"])


def compare_one(pull, files):
    """One merged pull request beside the trial's answer for its merged head."""
    commit = pull["commits"]["nodes"][0]["commit"]
    status = next((entry for entry in (commit["status"] or {"contexts": []})["contexts"]
                   if entry["context"] == CONTEXT), None)
    if commit["oid"] != pull["headRefOid"]:
        status = None
    labels = {label["name"] for label in pull["labels"]["nodes"]}
    # What the rule says today from the files and labels alone. It cannot see a
    # label that was removed, so a recorded hold may be stricter.
    expected = decide(pull["baseRefName"], labels, files, pull["changedFiles"], [])
    answer = status["description"] if status else None
    if answer is None:
        verdict = "none"
    elif answer.startswith(base_prefix("hold", pull["baseRefName"])):
        verdict = "hold"
    elif answer.startswith(base_prefix("pass", pull["baseRefName"])):
        verdict = "pass"
    else:
        verdict = "other base"
    return {
        "number": pull["number"], "title": pull["title"], "base": pull["baseRefName"],
        "head": pull["headRefOid"], "merged_at": pull["mergedAt"], "trial": verdict,
        "answer": answer, "expected": expected,
        "late": bool(status) and status["createdAt"] > pull["mergedAt"],
        "agrees": answer == expected,
    }


def compare(args):
    """Print the comparison, as JSON lines or as a short report."""
    until = args.until or datetime.now(timezone.utc)
    pulls = [pull for pull in merged_pulls(args.repo, args.since, until)
             if pull["baseRefName"] in ("agent-main", "main")]
    with ThreadPoolExecutor(8) as pool:
        files = pool.map(lambda pull: gh_pages(
            f"repos/{args.repo}/pulls/{pull['number']}/files?per_page=100"), pulls)
        rows = [compare_one(pull, listing) for pull, listing in zip(pulls, files)]
    if args.json:
        for row in rows:
            print(json.dumps(row))
        return 0
    counts = Counter(row["trial"] for row in rows)
    print(f"merged {args.since:%Y-%m-%d %H:%MZ} to {until:%Y-%m-%d %H:%MZ}: {len(rows)}")
    print(f"trial would pass {counts['pass']}, would hold {counts['hold']}, "
          f"no answer {counts['none']}, answer for another base {counts['other base']}")
    print(f"answered only after the merge: {sum(row['late'] for row in rows)}")
    sections = (
        ("Merged, and the trial would have held it", lambda row: row["trial"] == "hold"),
        ("Merged with no usable answer", lambda row: row["trial"] in ("none", "other base")),
        ("The answer differs from the rule applied now",
         lambda row: row["trial"] in ("pass", "hold") and not row["agrees"]),
    )
    for heading, chosen in sections:
        print(f"\n{heading}:")
        for row in filter(chosen, rows):
            print(f"  #{row['number']} {row['merged_at']} {printable(row['title'])[:70]}\n"
                  f"    trial: {row['answer']}\n    rule:  {row['expected']}")
    return 0


def utc(text):
    """An ISO 8601 time; one without an offset is UTC."""
    moment = datetime.fromisoformat(text)
    return moment.replace(tzinfo=timezone.utc) if moment.tzinfo is None else \
        moment.astimezone(timezone.utc)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(required=True)
    recorder = commands.add_parser("record", help="decide for one pull request and post it")
    recorder.add_argument("--repo", required=True)
    recorder.add_argument("--pr", type=int, required=True)
    recorder.add_argument("--run-url", required=True)
    recorder.set_defaults(run=record)
    comparer = commands.add_parser("compare", help="compare the records with what merged")
    comparer.add_argument("--repo", default="constellation-works/orbit")
    comparer.add_argument("--since", type=utc, required=True, help="ISO 8601, UTC by default")
    comparer.add_argument("--until", type=utc, help="default: now")
    comparer.add_argument("--json", action="store_true", help="one JSON object per line")
    comparer.set_defaults(run=compare)
    args = parser.parse_args()
    try:
        return args.run(args)
    except ReadError as error:
        print(f"security-review-trial: {error}", file=sys.stderr)
        return 3


if __name__ == "__main__":
    raise SystemExit(main())

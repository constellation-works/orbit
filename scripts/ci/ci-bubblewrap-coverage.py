"""Record exact hosted test passes for landing Bubblewrap deferrals."""

import json
import os
from pathlib import Path
import re
import sys
from xml.etree import ElementTree


def passing_tests(report):
    """Use actual results, excluding harness skips and fixture self-deferrals."""
    for suite in ElementTree.parse(report).getroot().iter("testsuite"):
        for case in suite.findall("testcase"):
            if any(case.find(tag) is not None for tag in ("failure", "error", "skipped")):
                continue
            streams = [case.find(tag) for tag in ("system-out", "system-err")]
            if any(stream is None for stream in streams):
                continue
            output = "\n".join(stream.text or "" for stream in streams)
            if any(re.match(r"\s*(SKIP:|DEFERRED:|skipping[: ])", line, re.IGNORECASE)
                   for line in output.splitlines()):
                continue
            yield f"{suite.attrib['name']} {case.attrib['name']}"


def main():
    output, head, *reports = sys.argv[1:]
    Path(output).write_text(json.dumps(dict(
        schema_version=1,
        head=head,
        run_id=int(os.environ["GITHUB_RUN_ID"]),
        attempt=int(os.environ["GITHUB_RUN_ATTEMPT"]),
        tests=sorted({test for report in reports for test in passing_tests(report)}),
    )), encoding="utf-8")


if __name__ == "__main__":
    main()

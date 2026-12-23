#!/usr/bin/env python3
"""Download one artifact of this workflow run, dropping and resuming stalled transfers.

Usage: ci-download-artifact.py NAME FILE DESTINATION [--budget-seconds N] [--stall-seconds N]
Reads GITHUB_API_URL, GITHUB_REPOSITORY, GITHUB_RUN_ID and GITHUB_TOKEN (which
needs `actions: read`); no argument can name another run.

`actions/download-artifact` has no progress limit, so a silent connection holds
its step until the step timeout. Here a connection that delivers no byte for
--stall-seconds is dropped, and the next try asks for the bytes still missing.
A transfer that keeps delivering bytes is limited only by --budget-seconds,
one wall-clock limit over every try, backoff and check.

The artifact's zip must match the SHA-256 digest GitHub recorded at upload and
hold exactly FILE. Only then is DESTINATION/FILE created; a short or altered
zip is never unpacked.
"""

import argparse
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import signal
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import zipfile

READ_BYTES = 1024 * 1024
MAX_BACKOFF_SECONDS = 5
TRANSIENT_STATUSES = {408, 429, 500, 502, 503, 504}


class Refused(Exception):
    """A failure another try cannot clear."""


class BudgetSpent(Exception):
    """The budget ended while the artifact was still incomplete."""


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """Surface the redirect, so the token never follows it to the storage host."""

    def redirect_request(self, *_args):
        return None


OPENER = urllib.request.build_opener(NoRedirect)


def log(message):
    print(f"ci-artifact: {message}", file=sys.stderr, flush=True)


def api_get(url, stall_seconds):
    """Open an authenticated API URL; the caller reads the body or the redirect."""
    request = urllib.request.Request(url, headers={
        "Accept": "application/vnd.github+json",
        "Authorization": f"Bearer {os.environ['GITHUB_TOKEN']}",
        "X-GitHub-Api-Version": "2022-11-28",
    })
    try:
        return OPENER.open(request, timeout=stall_seconds)
    except urllib.error.HTTPError as error:
        if 300 <= error.code < 400 or error.code in TRANSIENT_STATUSES:
            raise
        raise Refused(f"GitHub API answered HTTP {error.code}; the job needs `actions: read`") from error


def find_artifact(name, stall_seconds):
    """Return (download URL, SHA-256) of this run's newest artifact called `name`."""
    base = f"{os.environ['GITHUB_API_URL']}/repos/{os.environ['GITHUB_REPOSITORY']}/actions"
    query = urllib.parse.urlencode({"name": name, "per_page": 100})
    with api_get(f"{base}/runs/{os.environ['GITHUB_RUN_ID']}/artifacts?{query}", stall_seconds) as response:
        artifacts = [item for item in json.load(response)["artifacts"] if item["name"] == name]
    if not artifacts:
        raise Refused("this run has no such artifact")
    # A rerun of the build uploads the name again; the action also takes the newest.
    newest = max(artifacts, key=lambda item: item["id"])
    digest = re.fullmatch(r"sha256:([0-9a-f]{64})", newest.get("digest") or "")
    if not digest:
        raise Refused("GitHub recorded no SHA-256 digest for the artifact")
    return f"{base}/artifacts/{int(newest['id'])}/zip", digest.group(1)


def signed_url(download_url, stall_seconds):
    """Resolve the short-lived storage URL; each try needs a fresh one."""
    try:
        with api_get(download_url, stall_seconds):
            raise Refused("GitHub API sent no storage redirect")
    except urllib.error.HTTPError as error:
        location = error.headers.get("Location") or ""
        if not 300 <= error.code < 400:
            raise
    if urllib.parse.urlsplit(location).scheme != urllib.parse.urlsplit(download_url).scheme:
        raise Refused("the storage redirect changes the URL scheme")
    return location


def fetch_missing(url, partial, stall_seconds):
    """Append the bytes `partial` lacks. Return once the response's full length has arrived."""
    held = partial.stat().st_size if partial.exists() else 0
    request = urllib.request.Request(url, headers={"Range": f"bytes={held}-"} if held else {})
    with OPENER.open(request, timeout=stall_seconds) as response:
        if response.status == 206:
            span = re.fullmatch(r"bytes (\d+)-\d+/(\d+)", response.headers.get("Content-Range") or "")
            if not span or int(span.group(1)) != held:
                raise ValueError("storage answered with another byte range")
            total = int(span.group(2))
        else:
            # The server ignored the range: start over.
            held = 0
            total = int(response.headers["Content-Length"])
        with partial.open("ab" if held else "wb") as output:
            # read1 returns what has arrived, so the socket timeout measures silence.
            while chunk := response.read1(READ_BYTES):
                output.write(chunk)
                held += len(chunk)
    if held != total:
        raise ValueError(f"connection closed at {held} of {total} bytes")


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def publish(archive, file, destination, scratch):
    """Unpack the verified zip's only member and move it into place."""
    with zipfile.ZipFile(archive) as bundle:
        if bundle.namelist() != [file]:
            raise Refused(f"the artifact does not hold exactly {file}")
        with bundle.open(file) as source, (scratch / "member").open("xb") as output:
            shutil.copyfileobj(source, output, READ_BYTES)
    (scratch / "member").rename(destination / file)


def download(args, scratch):
    partial = scratch / "artifact.zip"
    artifact = None
    attempt = 0
    while True:
        attempt += 1
        try:
            if artifact is None:
                artifact = find_artifact(args.name, args.stall_seconds)
            download_url, digest = artifact
            fetch_missing(signed_url(download_url, args.stall_seconds), partial, args.stall_seconds)
            if sha256(partial) == digest:
                publish(partial, args.file, args.destination, scratch)
                log(f"{args.name} try={attempt} outcome=verified")
                return
            partial.unlink()
            reason = "SHA-256 mismatch; discarding the bytes"
        except TimeoutError:
            reason = f"stalled: no data for {args.stall_seconds:g} s"
        except urllib.error.HTTPError as error:
            # Its text can carry no URL, but the storage URL is signed: log only the status.
            reason = f"HTTP {error.code}"
            if error.code == 416:
                partial.unlink(missing_ok=True)
        except (OSError, ValueError, TypeError, KeyError, http.client.HTTPException) as error:
            reason = f"{type(error).__name__}: {error}"
        held = partial.stat().st_size if partial.exists() else 0
        delay = min(attempt - 1, MAX_BACKOFF_SECONDS)
        log(f"{args.name} try={attempt} outcome=retry reason={reason!r} held_bytes={held} delay_seconds={delay}")
        time.sleep(delay)


def positive(text):
    value = float(text)
    if not 0 < value < float("inf"):
        raise argparse.ArgumentTypeError("expected a positive number of seconds")
    return value


def spend_budget(_signal, _frame):
    raise BudgetSpent


def main():
    parser = argparse.ArgumentParser(description="Download one artifact of this workflow run")
    parser.add_argument("name", help="artifact name")
    parser.add_argument("file", help="the only file the artifact holds")
    parser.add_argument("destination", type=Path, help="existing directory that receives the file")
    parser.add_argument("--budget-seconds", type=positive, default=240,
                        help="limit over all tries (default: %(default)s)")
    parser.add_argument("--stall-seconds", type=positive, default=30,
                        help="drop a connection silent for this long (default: %(default)s)")
    args = parser.parse_args()
    # An alarm also ends a response that trickles its headers. A blocked name
    # lookup outlasts it, so the workflow step keeps its own timeout.
    signal.signal(signal.SIGALRM, spend_budget)
    try:
        with tempfile.TemporaryDirectory(prefix=".ci-artifact-", dir=args.destination) as scratch:
            signal.setitimer(signal.ITIMER_REAL, args.budget_seconds)
            try:
                download(args, Path(scratch))
            finally:
                signal.setitimer(signal.ITIMER_REAL, 0)
    except BudgetSpent:
        log(f"{args.name} outcome=failed reason='{args.budget_seconds:g} s budget spent'")
        return 1
    except (Refused, zipfile.BadZipFile) as error:
        log(f"{args.name} outcome=failed reason={str(error)!r}")
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())

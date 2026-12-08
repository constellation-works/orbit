#!/usr/bin/env python3
"""Wait for other jobs of this workflow run and fail unless each succeeds.

usage: ci-await-jobs.py --job NAME [--job NAME ...] [--step NAME]
                        [--artifact NAME ...]
                        [--poll-seconds S] [--timeout-seconds S]
                        [--absent-grace-seconds S]

The Check / Clippy / Test job runs this after its own checks, naming the test
build and every nextest shard job. The Check job therefore completes only when
the whole split test gate has, so its elapsed time stays the gate's wall time
and its conclusion stays the gate's result. It reads the run's jobs through
`gh api` (GH_TOKEN, GITHUB_REPOSITORY and GITHUB_RUN_ID from the runner), using
the latest attempt of each job. A job that completes with any conclusion but
success fails the wait at once. API errors are retried until the timeout.

Single-page job listings use ETag conditional requests at three-second intervals.
Authenticated 304 responses do not consume GitHub's primary rate limit.
Without an ETag, on API errors, with fewer than 100 primary requests left,
or when pagination is needed, --poll-seconds (default 15) is the fallback
interval. The artifact listing has no ETag fast path: every artifact request
is an unconditional GET that consumes primary quota, so it always uses the
fallback interval while a part is missing, when the listing is paginated
(one quota-consuming request per page per cycle), on API errors, or with
fewer than 100 primary requests left. The server's X-Poll-Interval, Retry-After
and, once the primary quota is exhausted, X-RateLimit-Reset minimums raise both
intervals. A 403 or 429 without Retry-After sets a 60-second minimum for
single-page and paginated listings alike, jobs and artifacts. The artifact
listing applies the same minimums to every page it reads, whether or not the
response succeeded.

--timeout-seconds is one absolute budget for the whole wait. Each `gh api`
listing runs under the remaining budget, and the poll sleep is clipped to it. A
listing still running at expiry is killed and reaped (at most
CLEANUP_SECONDS more), and the wait fails naming the unavailable listing. A
listing that returns after expiry is not accepted as success: the wait fails
with a timeout even when every awaited job succeeded.

With --step, a job also counts as done once its step of that name succeeds,
while its later steps still run. A step that concludes without success, or a
job that completes without success before the step succeeded, fails the wait
at once.

GitHub lists a job only once every job in its `needs` has completed, and
creates it shortly after the last one does. A named job omitted from a complete
listing therefore stays pending while any other listed job, apart from the
waiter's own (ORBIT_DEPENDENCY_JOB_NAME), has not completed, and then for
--absent-grace-seconds (default 120) after the first listing in which every
other job has completed. A job listed within that time is awaited normally.
One still omitted after it is absent: the wait fails and names it (`ci-await:
<job> is absent from the run`). Several omitted names use `are`. Without
ORBIT_DEPENDENCY_JOB_NAME, a waiter whose own job is listed keeps an omitted
job pending until the timeout. An API error or a partial page is not absence
and is retried until the timeout.

--artifact NAME (repeatable) applies only after every named job is done. The
wait then lists the run's artifacts and returns only once each name is present,
unexpired and non-empty. A missing part stays pending until the timeout, which
names it (`archive parts <name>`). A failed artifact listing is retried the
same way and is never treated as an empty set.

When a job or artifact listing fails (a non-200 or malformed, partial or
total_count-mismatched page, or a failed `gh` call), the wait tracks
consecutive failures. At the deadline it reports the listing as unavailable
(`listing has been unavailable for <duration> (<n> consecutive failures, last
error <signature>)`) instead of reporting a stale job status from the last
successful listing as current; a listing killed at the deadline likewise
reports every job as unknown. A 304 response only reuses the cached listing
because GitHub's conditional-request semantics say a 304 confirms the cached
representation is still current: a completed job changes that representation
and its ETag, so the next poll returns 200. When a 403 or 429 response's
explicit Retry-After, or its X-RateLimit-Reset once the primary quota is
exhausted, lies beyond the remaining --timeout-seconds budget, the wait fails
promptly with a distinct `ci-await: rate limit:` message for job and artifact
listings alike instead of sleeping out the budget. A rate-limited or failed
listing is never read as success.
"""

import argparse
import math
from datetime import datetime
import json
import os
import subprocess
import sys
import time

# Bound on reaping a listing killed at the deadline, added to --timeout-seconds.
CLEANUP_SECONDS = 5

# How long a named job may stay unlisted once every other listed job has
# completed. GitHub lists a job only once its `needs` have completed, and
# creates it shortly after the last one does, not atomically with it.
ABSENT_GRACE_SECONDS = 120

def usable_jobs(rows):
    """Map each job name to its row, or None when any row is not a usable job.

    The waiter reads `name`, `status` and `steps` from every row, so a row that
    is not an object, or whose name, status or steps have another shape, makes
    the whole listing unusable: a partial listing would report a job absent."""
    jobs = {}
    for row in rows:
        if not isinstance(row, dict):
            return None
        name, steps = row.get("name"), row.get("steps")
        if not isinstance(name, str) or not name or not isinstance(row.get("status"), str):
            return None
        if steps is not None and not (isinstance(steps, list)
                                      and all(isinstance(step, dict) for step in steps)):
            return None
        jobs[name] = row
    return jobs


class ListingTimeout(Exception):
    """The job listing was still running when the wait budget ran out."""


def request_job_listing(arguments, remaining, kind="job listing"):
    """Run a listing under the remaining deadline, killing and reaping it at expiry."""
    child = subprocess.Popen(
        ["gh", "api", *arguments],
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
    try:
        stdout, stderr = child.communicate(timeout=max(remaining, 0))
    except subprocess.TimeoutExpired:
        child.kill()
        try:
            child.communicate(timeout=CLEANUP_SECONDS)
        except subprocess.TimeoutExpired:
            print(f"ci-await: {kind} child {child.pid} did not exit within "
                  f"{CLEANUP_SECONDS} s of being killed", file=sys.stderr)
        raise ListingTimeout from None
    finally:
        if child.poll() is None:
            child.kill()
    status = child.returncode
    # gh exits 1 for HTTP 304 even with --include. It is a successful
    # conditional response, not a transport error that should slow polling.
    status_line = stdout.partition("\n")[0].split()
    if ("--include" in arguments and len(status_line) >= 2
            and status_line[0].startswith("HTTP/") and status_line[1] == "304"):
        status = 0
    if status != 0:
        print(f"ci-await: {kind} failed (exit {status}): {stderr.strip()}",
              file=sys.stderr)
    return status, stdout


def artifact_is_available(artifact):
    """An uploaded part is available once it is unexpired and non-empty."""
    if not isinstance(artifact, dict) or artifact.get("expired"):
        return False
    size = artifact.get("size_in_bytes")
    if isinstance(size, bool):
        return False
    try:
        return int(size) > 0
    except (TypeError, ValueError):
        return False


class JobListingPoller:
    """Cache only a complete latest-attempt listing, never a partial page."""

    def __init__(self, repository, run_id, poll_seconds):
        self.repository = repository
        self.run_id = run_id
        self.endpoint = f"repos/{repository}/actions/runs/{run_id}/jobs?filter=latest&per_page=100"
        self.fallback_seconds = poll_seconds
        self.poll_seconds = poll_seconds
        self.etag = None
        self.jobs = None
        self.paginated = False
        self.requests = 0
        self.not_modified = 0
        self.server_minimum = 0
        self.primary_remaining = 1000
        self.job_failures = 0
        self.job_failure_since = None
        self.job_last_error = ""
        self.job_rate_wait = None
        self.artifact_failures = 0
        self.artifact_failure_since = None
        self.artifact_last_error = ""
        self.artifact_rate_wait = None
        self._page_rate_wait = None
        self._last_http_status = ""
        self._malformed_rows = False

    def _backoff_minimum(self, headers, http_status):
        """Fold one response's backoff headers into the poll interval floor."""
        self._last_http_status = http_status or self._last_http_status
        try:
            self.server_minimum = float(headers.get("x-poll-interval", str(self.server_minimum)))
            minimum = max(self.server_minimum, float(headers.get("retry-after", "0")))
            self.primary_remaining = int(headers.get("x-ratelimit-remaining", str(self.primary_remaining)))
            if self.primary_remaining == 0 and "x-ratelimit-reset" in headers:
                minimum = max(minimum, float(headers["x-ratelimit-reset"]) - time.time())
            if http_status in ("403", "429") and "retry-after" not in headers:
                minimum = max(minimum, 60)
            if http_status in ("403", "429"):
                explicit = None
                if "retry-after" in headers:
                    explicit = float(headers["retry-after"])
                elif self.primary_remaining == 0 and "x-ratelimit-reset" in headers:
                    explicit = float(headers["x-ratelimit-reset"]) - time.time()
                if explicit is not None:
                    self._page_rate_wait = (explicit if self._page_rate_wait is None
                                            else max(self._page_rate_wait, explicit))
        except ValueError:
            minimum, self.primary_remaining = self.fallback_seconds, 0
        return minimum

    def _error_signature(self):
        if self._last_http_status in ("403", "429"):
            return f"rate limit exceeded (HTTP {self._last_http_status})"
        if self._malformed_rows:
            return "malformed job rows in the listing"
        if self._last_http_status:
            return f"HTTP {self._last_http_status}"
        return "listing failed or malformed"

    def _note_failure(self, kind):
        now = time.monotonic()
        signature = self._error_signature()
        if kind == "job":
            self.job_failures += 1
            if self.job_failure_since is None:
                self.job_failure_since = now
            self.job_last_error = signature
            self.job_rate_wait = self._page_rate_wait
        else:
            self.artifact_failures += 1
            if self.artifact_failure_since is None:
                self.artifact_failure_since = now
            self.artifact_last_error = signature
            self.artifact_rate_wait = self._page_rate_wait

    def _note_success(self, kind):
        if kind == "job":
            self.job_failures, self.job_failure_since = 0, None
            self.job_last_error, self.job_rate_wait = "", None
        else:
            self.artifact_failures, self.artifact_failure_since = 0, None
            self.artifact_last_error, self.artifact_rate_wait = "", None

    def unavailable_text(self, kind):
        if kind == "job":
            failures, since, error = self.job_failures, self.job_failure_since, self.job_last_error
            label = "job listing"
        else:
            failures, since, error = self.artifact_failures, self.artifact_failure_since, self.artifact_last_error
            label = "artifact listing"
        duration = 0 if since is None else max(time.monotonic() - since, 0)
        return (f"{label} has been unavailable for {duration:g} s "
                f"({failures} consecutive failure{'s' if failures != 1 else ''}, "
                f"last error {error or 'listing failed'})")

    def _parse_paginated_listing(self, stdout):
        """Split a --paginate --include --jq listing into per-page responses."""
        pages = []
        lines = stdout.splitlines()
        index = 0
        while index < len(lines):
            if not lines[index].startswith("HTTP/"):
                index += 1
                continue
            parts = lines[index].split()
            http_status = parts[1] if len(parts) >= 2 else ""
            index += 1
            headers = {}
            while index < len(lines) and lines[index].strip():
                name, separator, value = lines[index].partition(":")
                if separator:
                    headers[name.strip().lower()] = value.strip()
                index += 1
            if index < len(lines) and not lines[index].strip():
                index += 1
            body = []
            while index < len(lines) and not lines[index].startswith("HTTP/"):
                body.append(lines[index])
                index += 1
            pages.append((http_status, headers, body))
        return pages

    def read_job_listing(self, remaining):
        self._page_rate_wait = None
        self._last_http_status = ""
        self._malformed_rows = False
        try:
            result = self._read_job_listing(remaining)
        except ListingTimeout:
            raise
        if result is None:
            self._note_failure("job")
        else:
            self._note_success("job")
        return result

    def _read_job_listing(self, remaining):
        started = time.monotonic()
        self.poll_seconds = max(self.server_minimum, self.fallback_seconds)
        self.requests += 1
        if self.paginated:
            status, stdout = request_job_listing(
                ["--include", "--paginate", "--jq", ".", self.endpoint], remaining)
            pages = self._parse_paginated_listing(stdout)
            if not pages:
                return None
            minimum = self.server_minimum
            for http_status, headers, _ in pages:
                minimum = max(minimum, self._backoff_minimum(headers, http_status))
            self.poll_seconds = max(minimum, self.fallback_seconds)
            if status:
                return None
            if any(http_status != "200" for http_status, _, _ in pages):
                return None
            rows = []
            total = None
            try:
                for index, (_, headers, body) in enumerate(pages):
                    payload = json.loads("\n".join(body))
                    count, page = payload["total_count"], payload["jobs"]
                    if isinstance(count, bool) or not isinstance(count, int) or count < 0 or not isinstance(page, list):
                        return None
                    if total is None:
                        total = count
                    if count != total:
                        return None
                    has_next = 'rel="next"' in headers.get("link", "")
                    if has_next != (index + 1 < len(pages)):
                        return None
                    rows.extend(page)
                jobs = usable_jobs(rows)
                if jobs is None:
                    self._malformed_rows = True
                    return None
                if len(rows) != total or len(jobs) != len(rows):
                    return None
                return jobs
            except (ValueError, KeyError, TypeError):
                return None
        arguments = ["--include", self.endpoint]
        if self.etag:
            arguments += ["--header", f"If-None-Match: {self.etag}"]
        status, stdout = request_job_listing(arguments, remaining)
        head, _, body = stdout.partition("\n\n")
        status_line = head.splitlines()[0].split() if head else []
        http_status = status_line[1] if len(status_line) >= 2 else ""
        headers = {name.lower(): value.strip() for line in head.splitlines()[1:]
                   for name, separator, value in [line.partition(":")] if separator}
        minimum = self._backoff_minimum(headers, http_status)
        self.poll_seconds = max(minimum, self.fallback_seconds)
        if status:
            return None
        if http_status == "304" and self.jobs is not None:
            self.not_modified += 1
        elif http_status == "200":
            # A first-page ETag says nothing about later pages. Retain the
            # original fully paginated listing and cadence for larger runs.
            if 'rel="next"' in headers.get("link", ""):
                self.paginated = True
                first_minimum = minimum
                remaining -= time.monotonic() - started
                if remaining <= 0:
                    raise ListingTimeout
                jobs = self._read_job_listing(remaining)
                self.poll_seconds = max(self.poll_seconds, first_minimum, self.fallback_seconds)
                return jobs
            # A truncated, HTML, or non-object body is an unusable listing.
            # Retry until the deadline, as the paginated path does.
            try:
                payload = json.loads(body)
                if not isinstance(payload, dict) or not isinstance(payload.get("jobs"), list):
                    return None
                rows = payload["jobs"]
                if payload.get("total_count") != len(rows):
                    return None
                # Keep the last good listing and its ETag until this one is
                # whole: a later 304 must not answer with rejected rows.
                jobs = usable_jobs(rows)
                if jobs is None:
                    self._malformed_rows = True
                    return None
                if len(jobs) != len(rows):
                    return None
                self.jobs = jobs
                self.etag = headers.get("etag")
            except (ValueError, KeyError, TypeError):
                return None
        else:
            print(f"ci-await: job listing returned unexpected HTTP status {http_status}", file=sys.stderr)
            return None
        if self.etag and self.primary_remaining >= 100:
            self.poll_seconds = max(minimum, min(3, self.fallback_seconds))
        return self.jobs

    def read_artifact_names(self, remaining):
        self._page_rate_wait = None
        self._last_http_status = ""
        try:
            result = self._read_artifact_names(remaining)
        except ListingTimeout:
            raise
        if result is None:
            self._note_failure("artifact")
        else:
            self._note_success("artifact")
        return result

    def _read_artifact_names(self, remaining):
        """Return unexpired, non-empty artifact names, or None when the listing is unusable.

        A non-200 response, a short page, or a total_count that does not match
        the returned artifacts is None so the caller retries. It is not an
        empty set: a failed listing must not look like a missing part that
        will never appear, and it must not look like every part being ready.

        Artifact requests are unconditional GETs that consume primary quota, so
        this method keeps the shared poll interval at the fallback
        (--poll-seconds) plus any server minimum: an unusable listing, a
        paginated listing, fewer than 100 remaining primary requests, or a
        still-missing part all wait out the fallback before the next cycle.
        """
        # The artifact listing has no ETag fast path. Lift the interval the
        # job listing may have dropped to three seconds back to the fallback
        # before the first artifact request, so the sleep after this cycle
        # honors the documented fallback even when the job listing is fresh.
        self.poll_seconds = max(self.poll_seconds, self.fallback_seconds, self.server_minimum)
        names = set()
        returned = 0
        total = None
        page = 0
        while True:
            page += 1
            if remaining <= 0:
                raise ListingTimeout
            started = time.monotonic()
            endpoint = (f"repos/{self.repository}/actions/runs/{self.run_id}/artifacts"
                        f"?per_page=100&page={page}")
            self.requests += 1
            status, stdout = request_job_listing(
                ["--include", endpoint], remaining, kind="artifact listing")
            remaining -= time.monotonic() - started
            head, _, body = stdout.partition("\n\n")
            status_line = head.splitlines()[0].split() if head else []
            http_status = status_line[1] if len(status_line) >= 2 else ""
            headers = {name.lower(): value.strip() for line in head.splitlines()[1:]
                       for name, separator, value in [line.partition(":")] if separator}
            # Fold every page's backoff before judging it: a throttled or
            # failed response still names the wait the next poll must honor.
            # Keep the fallback floor: artifact requests never use the
            # three-second job-listing fast path, even on a clean page.
            self.poll_seconds = max(
                self.poll_seconds, self.fallback_seconds,
                self._backoff_minimum(headers, http_status))
            if status:
                return None
            if http_status != "200":
                print(f"ci-await: artifact listing returned unexpected HTTP status {http_status}",
                      file=sys.stderr)
                return None
            try:
                payload = json.loads(body)
                artifacts = payload["artifacts"]
                page_total = payload["total_count"]
                if isinstance(page_total, bool) or not isinstance(page_total, int):
                    return None
                if total is None:
                    total = page_total
                elif total != page_total:
                    return None
                if not isinstance(artifacts, list):
                    return None
                returned += len(artifacts)
                if returned > total:
                    return None
                for artifact in artifacts:
                    if artifact_is_available(artifact) and isinstance(artifact.get("name"), str):
                        names.add(artifact["name"])
            except (ValueError, KeyError, TypeError):
                return None
            if returned == total:
                return names
            if len(artifacts) < 100:
                return None
        return None


def elapsed(started, completed):
    try:
        start = datetime.fromisoformat(started.replace("Z", "+00:00"))
        end = datetime.fromisoformat(completed.replace("Z", "+00:00"))
    except (AttributeError, ValueError):
        return "unknown"
    return str(int((end - start).total_seconds()))


def dependency_failure_record(jobs, dependency, step=None):
    """Emit evidence only for an identified dependency failure, never authority."""
    try:
        source = jobs[os.environ["ORBIT_DEPENDENCY_JOB_NAME"]]
        if source["status"] != "in_progress" or source["conclusion"] is not None:
            return
        source_step = [item for item in source["steps"]
                       if item["name"] == os.environ["ORBIT_DEPENDENCY_STEP"]]
        if len(source_step) != 1 or source_step[0]["status"] != "in_progress":
            return
        run_id, attempt = int(os.environ["GITHUB_RUN_ID"]), int(os.environ["GITHUB_RUN_ATTEMPT"])
        for item in (source, dependency):
            if (item["run_id"] != run_id or item["run_attempt"] != attempt
                    or not isinstance(item["id"], int) or item["id"] <= 0):
                return
        if source["id"] == dependency["id"] or source["head_sha"] != dependency["head_sha"]:
            return
        if step is None:
            if dependency["status"] != "completed" or dependency["conclusion"] != "failure":
                return
        elif step["status"] != "completed" or step["conclusion"] != "failure":
            return
        record = {"schema_version": 1, "kind": "dependency_failed",
                  "repository": os.environ["GITHUB_REPOSITORY"],
                  "workflow_ref": os.environ["GITHUB_WORKFLOW_REF"],
                  "execution_sha": os.environ["GITHUB_SHA"],
                  "producer_sha": os.environ["ORBIT_DEPENDENCY_PRODUCER_SHA"],
                  "execution_contract": os.environ["ORBIT_DEPENDENCY_EXECUTION"],
                  "head_sha": source["head_sha"], "run_id": run_id, "run_attempt": attempt,
                  "source": {"job_id": source["id"], "job_key": os.environ["GITHUB_JOB"],
                             "job_name": source["name"], "step_name": source_step[0]["name"],
                             "step_number": source_step[0]["number"]},
                  "dependencies": [{"job_id": dependency["id"], "job_name": dependency["name"],
                                    "status": dependency["status"], "conclusion": dependency["conclusion"],
                                    "step": step}]}
        if len(json.dumps(record)) <= 8192:
            print("orbit-dependency-evidence:" + json.dumps(record, sort_keys=True), flush=True)
    except (KeyError, TypeError, ValueError):
        # Legacy/missing identity never changes the wait's ordinary failure.
        return


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--job", action="append", required=True, dest="jobs")
    parser.add_argument("--step")
    parser.add_argument("--artifact", action="append", default=[], dest="artifacts")
    parser.add_argument("--poll-seconds", type=float, default=15)
    parser.add_argument("--timeout-seconds", type=float, default=2400)
    parser.add_argument("--absent-grace-seconds", type=float, default=ABSENT_GRACE_SECONDS)
    args = parser.parse_args()
    for option in ("poll_seconds", "timeout_seconds", "absent_grace_seconds"):
        if not math.isfinite(getattr(args, option)):
            parser.error(f"--{option.replace(chr(95), chr(45))} must be finite")
    if args.poll_seconds <= 0:
        parser.error("--poll-seconds must be positive")
    if args.timeout_seconds < 0:
        parser.error("--timeout-seconds must be non-negative")
    if args.absent_grace_seconds < 0:
        parser.error("--absent-grace-seconds must be non-negative")
    repository = os.environ["GITHUB_REPOSITORY"]
    run_id = os.environ["GITHUB_RUN_ID"]
    poller = JobListingPoller(repository, run_id, args.poll_seconds)
    try:
        return await_workflow_jobs(args, poller)
    finally:
        print(f"ci-await-api: listings={poller.requests} not_modified={poller.not_modified} "
              f"paginated={str(poller.paginated).lower()}")


def await_workflow_jobs(args, poller):
    """Keep the whole gate's original success, failure and absolute-deadline rules."""

    deadline = time.monotonic() + args.timeout_seconds
    # The waiter's own job is listed in progress for as long as it waits.
    own_job = os.environ.get("ORBIT_DEPENDENCY_JOB_NAME")
    reported = set()
    pending = []
    # When the first listing with a named job missing and every other job
    # completed was read; reset once another job is listed unfinished.
    settled_since = None
    while True:
        remaining = deadline - time.monotonic()
        jobs = None
        blocked = False
        listing = "listing unavailable"
        if remaining > 0:
            try:
                jobs = poller.read_job_listing(remaining)
            except ListingTimeout:
                blocked = True
                listing = "job listing still running at the deadline, killed"
        if jobs is None and not blocked:
            remaining_now = deadline - time.monotonic()
            if (poller.job_rate_wait is not None and remaining_now > 0
                    and poller.job_rate_wait > remaining_now):
                print(f"ci-await: rate limit: {poller.unavailable_text('job')}; "
                      f"retry/reset after {poller.job_rate_wait:g} s exceeds "
                      f"remaining {remaining_now:g} s", file=sys.stderr)
                return 1
        if jobs is not None:
            pending = []
            absent = []
            for name in args.jobs:
                job = jobs.get(name)
                if job is None:
                    absent.append(name)
                    continue
                status, conclusion, url = job["status"], job.get("conclusion"), job.get("html_url")
                started, completed = job.get("started_at") or "", job.get("completed_at") or ""
                step = (next((step for step in job.get("steps") or []
                              if step.get("name") == args.step), None)
                        if args.step is not None else None)
                if step is not None and step.get("status") == "completed":
                    if step.get("conclusion") != "success":
                        dependency_failure_record(jobs, job, step)
                        print(f"ci-await: {name} step '{args.step}' concluded "
                              f"{step.get('conclusion') or 'without a conclusion'}: {url}", file=sys.stderr)
                        return 1
                    if name not in reported:
                        reported.add(name)
                        print(f"ci-await: {name} step '{args.step}' succeeded started={started}", flush=True)
                    continue
                if status != "completed":
                    pending.append(f"{name} ({status})")
                    continue
                if conclusion != "success":
                    dependency_failure_record(jobs, job)
                    print(f"ci-await: {name} concluded {conclusion or 'without a conclusion'}: {url}",
                          file=sys.stderr)
                    return 1
                if name not in reported:
                    reported.add(name)
                    print(f"ci-await: {name} succeeded started={started} completed={completed} "
                          f"elapsed_s={elapsed(started, completed)}", flush=True)
            if absent:
                # A job whose `needs` are unfinished is not listed yet. It
                # stays pending while another job could still be one of its
                # needs, then for the grace period GitHub takes to create it.
                unfinished = any(job.get("status") != "completed"
                                 for listed, job in jobs.items() if listed != own_job)
                if unfinished:
                    settled_since = None
                elif settled_since is None:
                    settled_since = time.monotonic()
                if not unfinished and time.monotonic() - settled_since >= args.absent_grace_seconds:
                    listed = ", ".join(absent)
                    verb = "is" if len(absent) == 1 else "are"
                    print(f"ci-await: {listed} {verb} absent from the run", file=sys.stderr)
                    return 1
                pending += [f"{name} (not listed)" for name in absent]
            else:
                settled_since = None
            if not pending and args.artifacts and time.monotonic() < deadline:
                remaining = deadline - time.monotonic()
                available = None
                try:
                    available = poller.read_artifact_names(remaining)
                except ListingTimeout:
                    blocked = True
                    listing = "artifact listing still running at the deadline, killed"
                    poller._note_failure("artifact")
                    poller.artifact_last_error = "request killed at deadline"
                if available is None:
                    remaining_now = deadline - time.monotonic()
                    if (not blocked and poller.artifact_rate_wait is not None
                            and remaining_now > 0
                            and poller.artifact_rate_wait > remaining_now):
                        print(f"ci-await: rate limit: {poller.unavailable_text('artifact')}; "
                              f"retry/reset after {poller.artifact_rate_wait:g} s exceeds "
                              f"remaining {remaining_now:g} s", file=sys.stderr)
                        return 1
                    pending.append(f"archive parts ({poller.unavailable_text('artifact')})")
                else:
                    missing = [name for name in args.artifacts if name not in available]
                    if missing:
                        pending.append("archive parts " + ", ".join(missing))
            if not pending and time.monotonic() < deadline:
                reached = f" or passed step '{args.step}'" if args.step else ""
                parts = ""
                if args.artifacts:
                    parts = " with archive parts " + ", ".join(args.artifacts)
                print(f"ci-await: all {len(args.jobs)} awaited jobs succeeded{reached}{parts}")
                return 0
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            if blocked and jobs is None:
                waiting = f"every job ({listing})"
            elif jobs is None and poller.job_failures:
                waiting = f"every job ({poller.unavailable_text('job')})"
            elif jobs is None and pending:
                waiting = ", ".join(pending)
                if blocked:
                    waiting += f" (latest {listing})"
            elif jobs is None:
                waiting = f"every job ({listing})"
            elif pending:
                waiting = ", ".join(pending)
            else:
                waiting = (f"the final job listing, which reported all {len(args.jobs)} "
                           "awaited jobs successful only after the deadline")
            print(f"ci-await: timed out after {args.timeout_seconds:g} s waiting for {waiting}",
                  file=sys.stderr)
            return 1
        time.sleep(min(poller.poll_seconds, remaining))


if __name__ == "__main__":
    sys.exit(main())

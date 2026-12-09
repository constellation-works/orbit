"""Comparison base shared by the removal guards.

A removal guard compares the delivery diff from the merge-base of HEAD and the CI
base (`CI_TEST_BASE`), so a base that moved on after the branch point adds nothing
to the diff. Without `CI_TEST_BASE` the guard falls back to agent-main, as
`scripts/ci/ci-guardrails.sh` does. Each guard passes its own Git runner, so wrapper
options such as `core.quotepath` stay with the guard that sets them.
"""

import os


def comparison_base(git):
    """Return the commit a removal guard diffs the delivery from.

    `git(*arguments)` runs Git and returns its completed process. Raises ValueError
    with the diagnostic the guard reports when no base resolves.
    """
    explicit = os.environ.get("CI_TEST_BASE")
    if explicit:
        result = git("rev-parse", "--verify", f"{explicit}^{{commit}}")
        if result.returncode != 0:
            raise ValueError(f"cannot resolve CI_TEST_BASE {explicit!r} to a commit")
        # A pull request passes its base branch tip, which may have moved past
        # the head's branch point. Diffing from that tip would read every
        # name the base added since as one this diff removes, so compare
        # from the merge-base. A push passes the previous tip, an ancestor of
        # HEAD, which is its own merge-base, so push runs compare as before.
        tip = result.stdout.strip()
        fork = git("merge-base", tip, "HEAD")
        if fork.returncode == 0 and fork.stdout.strip():
            return fork.stdout.strip()
        # A shallow checkout can hold both tips without their common ancestor.
        # The tip would then count every base addition since the branch point as
        # a removal, so stop before scanning instead of comparing from it.
        raise ValueError(
            f"insufficient history: no common ancestor of CI_TEST_BASE {explicit!r} and HEAD "
            "in this checkout; fetch enough history to reach it (git fetch --unshallow "
            "in a shallow clone)")
    for branch in ("refs/remotes/origin/agent-main", "refs/heads/agent-main"):
        if git("rev-parse", "--verify", "--quiet", branch).returncode == 0:
            result = git("merge-base", "HEAD", branch)
            if result.returncode == 0 and result.stdout.strip():
                return result.stdout.strip()
            raise ValueError(
                f"insufficient history: no common ancestor of {branch} and HEAD "
                "in this checkout; fetch enough history to reach it (git fetch --unshallow "
                "in a shallow clone)")
    raise ValueError("cannot resolve agent-main; set CI_TEST_BASE to the delivery base commit")

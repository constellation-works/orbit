#!/bin/sh
set -eu
forge=$(cat '__SANDBOX__/active-forge')
remote="$forge/remote.git"
url="https://github.com/orbit/test/pull/42"
number_json=42
if [ -f "$forge/pr-number-json" ]; then number_json=$(cat "$forge/pr-number-json"); fi
export GIT_AUTHOR_NAME=Forge GIT_AUTHOR_EMAIL=forge@example.invalid
export GIT_COMMITTER_NAME=Forge GIT_COMMITTER_EMAIL=forge@example.invalid
# GitHub reports the base branch and its tip with the head-bound required-
# checks read. A substitute answer that omits them gains the tip of the base
# it names, so a merge can confirm that base is unchanged.
if [ -z "${FAKE_GH_BASE_TIP:-}" ] && [ "$1 ${2:-}" = "api graphql" ]; then
    case "$*" in *'isRequired(pullRequestNumber'*)
        code=0
        answer=$(FAKE_GH_BASE_TIP=1 "$0" "$@") || code=$?
        [ "$code" = 0 ] || { printf '%s\n' "$answer"; exit "$code"; }
        [ ! -f "$forge/omit-base-tip" ] || { printf '%s\n' "$answer"; exit 0; }
        printf '%s\n' "$answer" | python3 -c '
import json, subprocess, sys
remote, default_base = sys.argv[1], sys.argv[2]
text = sys.stdin.read()
try:
    answer = json.loads(text)
    pull = answer["data"]["repository"]["pullRequest"]
    assert isinstance(pull, dict)
except Exception:
    sys.stdout.write(text)
    sys.exit(0)
base = pull.get("baseRefName") or default_base
pull["baseRefName"] = base
ref = pull.get("baseRef")
if ref is None and "baseRef" not in pull:
    ref = pull["baseRef"] = {}
if isinstance(ref, dict) and "target" not in ref:
    tip = subprocess.run(["git", "--git-dir=" + remote, "rev-parse", "--verify", "--quiet", "refs/heads/" + base], capture_output=True, text=True).stdout.strip()
    if tip:
        ref["target"] = {"oid": tip}
print(json.dumps(answer))
' "$remote" "$(cat "$forge/pr-base" 2>/dev/null || echo agent-main)"
        exit ;;
    esac
fi
# The REST edits log their method: a read of the same path is not an edit.
case "$1 ${2:-} ${4:-}" in
    'api repos/{owner}/{repo}/pulls/42 PATCH')
        echo "PATCH $2" >> "$forge/calls"
        if [ -s "$forge/edit-failure" ]; then cat "$forge/edit-failure" >&2; exit 1; fi
        if [ -f "$forge/edit-failure" ]; then echo 'gh: Forbidden (HTTP 403)' >&2; exit 1; fi
        [ "$3 $5 $6" = '--method --silent --raw-field' ] || exit 2
        printf '%s' "${7#body=}" > "$forge/pr-body"
        exit ;;
    'api repos/{owner}/{repo}/issues/42/labels POST')
        echo "POST $2" >> "$forge/calls"
        if [ -f "$forge/label-failure" ]; then echo 'gh: Forbidden (HTTP 403)' >&2; exit 1; fi
        shift 5
        while [ "$#" -gt 0 ]; do
            [ "$1" = --raw-field ] || exit 2
            printf '%s\n' "${2#labels\[\]=}" >> "$forge/pr-labels"
            shift 2
        done
        exit ;;
esac
printf '%s %s\n' "$1" "${2:-}" >> "$forge/calls"
printf '%s\n' "$*" >> "$forge/arguments"
if [ "$1 ${2:-}" = "label create" ]; then exit; fi
if [ -f "$forge/retry-config.json" ]; then
    if python3 "$forge/retry-gh.py" "$forge" "$@"; then exit 0; else
        code=$?
        if [ "$code" != 77 ]; then exit "$code"; fi
    fi
fi
head_sha() {
    # A deleted branch reads as empty so a test can model its absence.
    git --git-dir="$remote" rev-parse --verify --quiet "refs/heads/$(cat "$forge/pr-head")" || true
}
check() {
    case "$1" in
        mixed_pending|mixed_success|mixed_failure)
            test_state=IN_PROGRESS; conclusion=''
            if [ "$1" = mixed_success ]; then test_state=COMPLETED; conclusion=SUCCESS; fi
            if [ "$1" = mixed_failure ]; then test_state=COMPLETED; conclusion=FAILURE; fi
            printf '{"__typename":"CheckRun","name":"test","status":"%s","conclusion":"%s","isRequired":true},{"__typename":"CheckRun","name":"coverage","status":"COMPLETED","conclusion":"FAILURE","isRequired":false}' "$test_state" "$conclusion" ;;
        optional_pending) printf '{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS","isRequired":true},{"__typename":"CheckRun","name":"optional","status":"IN_PROGRESS","conclusion":"","isRequired":false}' ;;
        pending) printf '{"__typename":"CheckRun","name":"test","status":"IN_PROGRESS","conclusion":""}' ;;
        success) printf '{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS"}' ;;
        # A completed skip (a docs-only head) or neutral result.
        skipped|neutral) printf '{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"%s"}' "$(printf '%s' "$1" | tr a-z A-Z)" ;;
        failure|dirty_failure|clean_failure|unstable_failure) printf '{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"FAILURE"}' ;;
        # Two required failures. `test` then `lint`, or the reverse. Both
        # carry isRequired so the policy read does not tag only the last node.
        paired_pending|paired_failure|paired_failure_reversed)
            test_check='{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"FAILURE","isRequired":true}'
            lint_check='{"__typename":"CheckRun","name":"lint","status":"COMPLETED","conclusion":"FAILURE","isRequired":true}'
            if [ "$1" = paired_pending ]; then
                lint_check='{"__typename":"CheckRun","name":"lint","status":"IN_PROGRESS","conclusion":"","isRequired":true}'
            fi
            if [ "$1" = paired_failure_reversed ]; then
                printf '%s,%s' "$lint_check" "$test_check"
            else
                printf '%s,%s' "$test_check" "$lint_check"
            fi ;;
    esac
}
# Checks and legacy statuses the infrastructure fixture reports after a rerun.
# A single Protected (rust) success keeps the historical rollup text.
infra_recovered_rollup() {
    python3 - "$forge" <<'PY'
import json, sys
forge = sys.argv[1]
parts = []
def load(name):
    try:
        with open(f"{forge}/{name}", encoding="utf-8") as handle:
            return json.load(handle)
    except (OSError, json.JSONDecodeError):
        return {}
for run in load("infra-checks-after").get("check_runs") or []:
    name = run.get("name")
    status = str(run.get("status") or "").upper()
    conclusion = str(run.get("conclusion") or "").upper()
    if isinstance(name, str) and name.strip() and status == "COMPLETED" and conclusion == "SUCCESS":
        parts.append({"__typename": "CheckRun", "name": name, "status": "COMPLETED", "conclusion": "SUCCESS"})
for row in load("infra-statuses-after").get("statuses") or []:
    context = row.get("context")
    state = str(row.get("state") or "").upper()
    if isinstance(context, str) and context.strip() and state == "SUCCESS":
        parts.append({"__typename": "StatusContext", "context": context, "state": "SUCCESS"})
if len(parts) == 1 and parts[0].get("name") == "Protected (rust)":
    sys.stdout.write('{"__typename":"CheckRun","name":"Protected (rust)","workflowName":"Guarded CI","status":"COMPLETED","conclusion":"SUCCESS"}')
else:
    sys.stdout.write(",".join(json.dumps(part, separators=(",", ":")) for part in parts))
PY
}
# The infrastructure fixture's head-bound check read. It reports the checks
# the last status read reported, none of them required, each check run with
# the app `infra-checks-after` names for it.
infra_head_bound_rollup() {
    python3 - "$forge" <<'PY'
import json, sys
forge = sys.argv[1]
def load(name, default):
    try:
        with open(f"{forge}/{name}", encoding="utf-8") as handle:
            return json.load(handle)
    except (OSError, json.JSONDecodeError):
        return default
policy = load("infra-rollup-policy", {})
try:
    with open(f"{forge}/last-status-rollup", encoding="utf-8") as handle:
        status = json.loads("[" + handle.read() + "]")
except (OSError, json.JSONDecodeError):
    status = None
if status is not None:
    apps = {run.get("name"): (run.get("app") or {}).get("id")
            for run in load("infra-checks-after", {}).get("check_runs") or []}
    nodes = []
    for check in status:
        node = {key: value for key, value in check.items() if key != "workflowName"}
        node["isRequired"] = False
        if check.get("__typename") != "StatusContext":
            app = apps.get(check.get("name"))
            node["checkSuite"] = {"app": None if app is None else {"databaseId": app}, "workflowRun": None}
        nodes.append(node)
    commit = policy["data"]["repository"]["pullRequest"]["commits"]["nodes"][0]["commit"]
    commit["statusCheckRollup"] = {"contexts": {"pageInfo": {"hasNextPage": False}, "nodes": nodes}}
print(json.dumps(policy))
PY
}
status() {
    # 1 when this `pr view` asked for isDraft. A draft fixture refuses to
    # answer otherwise, so dropping the field fails the regression.
    draft_field=${1:-0}
    pr_head=$(cat "$forge/pr-head")
    pr_base=$(cat "$forge/pr-base")
    if [ -f "$forge/merge-requests" ] && [ -f "$forge/reconcile-status" ]; then
        printf '%s\n' "$(( $(cat "$forge/reads") + 1 ))" > "$forge/reads"
        if [ -f "$forge/reconcile-error" ]; then cat "$forge/reconcile-error" >&2; exit 1; fi
        cat "$forge/reconcile-status"
        return
    fi
    if [ -f "$forge/merge-in-progress" ]; then
        polls=$(( $(cat "$forge/merge-polls" 2>/dev/null || echo 0) + 1 ))
        printf '%s\n' "$polls" > "$forge/merge-polls"
        if [ -f "$forge/merge-after-polls" ] && [ "$polls" = "$(cat "$forge/merge-after-polls")" ]; then
            land "$(cat "$forge/merge-in-progress")"
        fi
    fi
    if [ -f "$forge/merged" ]; then
        merged_reads=$(( $(cat "$forge/merged-reads" 2>/dev/null || echo 0) + 1 ))
        printf '%s\n' "$merged_reads" > "$forge/merged-reads"
        # GitHub keeps headRefOid after the head branch is deleted. `land`
        # records it; a forge that merged before this substitute did falls
        # back to the live branch.
        merged_head=$(head_sha)
        if [ -f "$forge/merged-head" ]; then
            merged_head=$(cat "$forge/merged-head")
        fi
        # `merged-omit-rollup`: the view carries no check rollup, as when
        # GitHub's executor drops it, so the status read fetches it apart.
        merged_rollup="\"statusCheckRollup\":[$(check success)],"
        if [ -f "$forge/merged-omit-rollup" ]; then merged_rollup=''; fi
        printf '{"number":42,"state":"MERGED","isDraft":false,"mergedAt":"2026-10-03T00:00:00Z","mergeable":"UNKNOWN","mergeStateStatus":"UNKNOWN","reviewDecision":"",%s"headRefName":"%s","headRefOid":"%s","baseRefName":"%s","mergeCommit":{"oid":"%s"},"url":"%s"}\n' \
            "$merged_rollup" "$pr_head" "$merged_head" "$pr_base" "$(cat "$forge/merged")" "$url"
        return
    fi
    # `status-hang` stalls the status read until the caller's deadline kills it.
    if [ -f "$forge/status-hang" ]; then sleep 30; fi
    # `status-faults` status reads fail with `status-fault-stderr` before one
    # is counted or answered.
    if [ -s "$forge/status-faults" ] && [ "$(cat "$forge/status-faults")" -gt 0 ]; then
        printf '%s\n' "$(( $(cat "$forge/status-faults") - 1 ))" > "$forge/status-faults"
        cat "$forge/status-fault-stderr" >&2
        exit 1
    fi
    reads=$(( $(cat "$forge/reads" 2>/dev/null || echo 0) + 1 ))
    printf '%s\n' "$reads" > "$forge/reads"
    observed=$(sed -n "${reads}p" "$forge/checks")
    [ -n "$observed" ] || observed=$(tail -n 1 "$forge/checks")
    if [ "$observed" = source_contract ]; then
        if [ "$(git --git-dir="$remote" show "$(head_sha):src/contract" )" = fixed ]; then
            observed=success
        else
            observed=failure
        fi
    fi
    # [ORB-27076] As `source_contract`, but the forge reports DIRTY while the
    # base tip no longer merges into the head, so a conflict the base lands
    # after the rerun was sent shows as the real Git conflict it is.
    if [ "$observed" = source_contract_dirty ]; then
        if [ "$(git --git-dir="$remote" show "$(head_sha):src/contract" )" = fixed ]; then
            observed=success
        elif git --git-dir="$remote" merge-tree --write-tree "$(head_sha)" "$pr_base" >/dev/null 2>&1; then
            observed=failure
        else
            observed=dirty_failure
        fi
    fi
    # A provider app's required aggregate fails beside its passing analysis
    # job; the mixed form also fails the workflow check `test`.
    case "$observed" in source_aggregate|source_aggregate_mixed)
        if [ "$(git --git-dir="$remote" show "$(head_sha):src/contract" )" = fixed ]; then
            observed=success
        else
            observed="${observed#source_}_failure"
        fi ;;
    esac
    state=OPEN
    reported_head=$(head_sha)
    if [ -f "$forge/heads" ]; then
        head_read=$(( reads - $(cat "$forge/heads-start") ))
        reported_head=$(sed -n "${head_read}p" "$forge/heads")
        [ -n "$reported_head" ] || reported_head=$(tail -n 1 "$forge/heads")
        [ "$reported_head" != current ] || reported_head=$(head_sha)
        if [ -f "$forge/remote-heads" ]; then
            remote_head=$(sed -n "${head_read}p" "$forge/remote-heads")
            [ -n "$remote_head" ] || remote_head=$(tail -n 1 "$forge/remote-heads")
            [ "$remote_head" != current ] || remote_head=$(head_sha)
            if [ "$remote_head" = absent ]; then
                git --git-dir="$remote" update-ref -d refs/pull/42/head
            else
                git --git-dir="$remote" update-ref refs/pull/42/head "$remote_head"
            fi
        fi
    fi
    merged_at=null
    review=""
    case "$observed" in
        mixed_pending|mixed_failure) merge_state=BLOCKED; rollup=$(check "$observed") ;;
        mixed_success) merge_state=CLEAN; rollup=$(check "$observed") ;;
        optional_pending) merge_state=BLOCKED; rollup=$(check optional_pending) ;;
        merge_pending) merge_state=PENDING; rollup=$(check pending) ;;
        pending) merge_state=BLOCKED; rollup=$(check pending) ;;
        success) merge_state=CLEAN; rollup=$(check success) ;;
        # Branch protection accepts a skipped or neutral required check.
        skipped|neutral) merge_state=CLEAN; rollup=$(check "$observed") ;;
        failure) merge_state=BLOCKED; rollup=$(check failure) ;;
        clean_failure) merge_state=CLEAN; rollup=$(check failure) ;;
        unstable_failure) merge_state=UNSTABLE; rollup=$(check failure) ;;
        paired_pending|paired_failure|paired_failure_reversed) merge_state=BLOCKED; rollup=$(check "$observed") ;;
        aggregate_failure|aggregate_mixed_failure)
            merge_state=BLOCKED
            rollup='{"__typename":"CheckRun","name":"CodeQL","workflowName":"","status":"COMPLETED","conclusion":"FAILURE"},{"__typename":"CheckRun","name":"Analyze (rust)","workflowName":"CodeQL","status":"COMPLETED","conclusion":"SUCCESS"}'
            [ "$observed" = aggregate_failure ] || rollup="$rollup,$(check failure)" ;;
        prerequisite)
            merge_state=BLOCKED
            rollup='{"__typename":"CheckRun","name":"Read state","workflowName":"Guarded CI","status":"COMPLETED","conclusion":"FAILURE"}'
            if [ -f "$forge/rerun-applied" ]; then
                case "$(cat "$forge/infrastructure")" in
                    positive|merge|lost|moved|deleted|legacy_success|rules_unpinned)
                        merge_state=CLEAN
                        rollup=$(infra_recovered_rollup)
                        [ -n "$rollup" ] || rollup='{"__typename":"CheckRun","name":"Protected (rust)","workflowName":"Guarded CI","status":"COMPLETED","conclusion":"SUCCESS"}'
                        ;;
                    clean_missing|legacy_substitute) merge_state=CLEAN; rollup=$(check success) ;;
                esac
            fi ;;
        review_required) merge_state=BLOCKED; review=REVIEW_REQUIRED; rollup=$(check success) ;;
        # A freshly pushed head before the provider has queued any check.
        # `unreported_null` is the same head with a null rollup [ORB-30362].
        unreported|unreported_null) merge_state=BLOCKED; rollup='' ;;
        # A rollup that is neither a list nor null (see `rollup_json` below).
        malformed_rollup) merge_state=BLOCKED; rollup='' ;;
        dirty) merge_state=DIRTY; rollup=$(check success) ;;
        dirty_failure) merge_state=DIRTY; rollup=$(check failure) ;;
        closed) state=CLOSED; merge_state=CLEAN; rollup=$(check success) ;;
        contradictory) merged_at='"2026-10-05T12:47:15Z"'; merge_state=CLEAN; rollup=$(check success) ;;
        policy)
            merge_state=$(cat "$forge/policy-merge-state" 2>/dev/null || echo CLEAN)
            phase=$(( $(cat "$forge/policy-phase" 2>/dev/null || echo 0) + 1 ))
            printf '%s\n' "$phase" > "$forge/policy-phase"
            rollup=$(sed -n "${phase}p" "$forge/policy-rollups")
            [ -n "$rollup" ] || rollup=$(tail -n 1 "$forge/policy-rollups")
            case "$rollup" in EMPTY|NULL) rollup='' ;; esac
            ;;
        *) echo "fake gh: unknown check state '$observed'" >&2; exit 2 ;;
    esac
    # The head-bound read of this same observation reports the same checks.
    printf '%s' "$rollup" > "$forge/last-status-rollup"
    if [ -f "$forge/review-decision" ]; then review=$(cat "$forge/review-decision"); fi
    # [ORB-16342] An explicit draft whose merge state is not DRAFT. The file
    # names that merge state. Ready pull requests omit it and report false.
    is_draft=false
    if [ -f "$forge/pr-draft" ]; then is_draft=true; fi
    if [ -f "$forge/draft-merge-state" ]; then
        if [ "$draft_field" != 1 ]; then
            echo "fake gh: isDraft was not requested" >&2
            exit 2
        fi
        is_draft=true
        merge_state=$(cat "$forge/draft-merge-state")
        case "$merge_state" in
            BLOCKED|UNKNOWN) ;;
            *) echo "fake gh: unknown draft merge state '$merge_state'" >&2; exit 2 ;;
        esac
    fi
    # The rollup as GitHub serializes it: a list, `null` for a new head with no
    # check yet [ORB-30362], or an object that is neither a list nor null.
    rollup_json="[$rollup]"
    case "$observed" in
        unreported_null) rollup_json=null ;;
        malformed_rollup) rollup_json='{"unexpected":true}' ;;
    esac
    if [ -f "$forge/omit-rollup" ]; then
        printf '{"number":42,"state":"%s","isDraft":%s,"mergedAt":%s,"mergeable":"MERGEABLE","mergeStateStatus":"%s","reviewDecision":"%s","headRefName":"%s","headRefOid":"%s","baseRefName":"%s","autoMergeRequest":null,"mergeCommit":null,"url":"%s"}\n' \
            "$state" "$is_draft" "$merged_at" "$merge_state" "$review" "$pr_head" "$reported_head" "$pr_base" "$url"
    else
        printf '{"number":42,"state":"%s","isDraft":%s,"mergedAt":%s,"mergeable":"MERGEABLE","mergeStateStatus":"%s","reviewDecision":"%s","statusCheckRollup":%s,"headRefName":"%s","headRefOid":"%s","baseRefName":"%s","autoMergeRequest":null,"mergeCommit":null,"url":"%s"}\n' \
            "$state" "$is_draft" "$merged_at" "$merge_state" "$review" "$rollup_json" "$pr_head" "$reported_head" "$pr_base" "$url"
    fi
}
create() {
    if [ -f "$forge/pr-create-failure" ]; then
        cat "$forge/pr-create-failure" >&2
        exit 1
    fi
    attempt=$(awk '$0 == "pr create" { n++ } END { print n }' "$forge/calls")
    outcome=success
    if [ -f "$forge/create-outcomes" ]; then
        outcome=$(sed -n "${attempt}p" "$forge/create-outcomes")
        [ -n "$outcome" ] || outcome=$(tail -n 1 "$forge/create-outcomes")
    fi
    case "$outcome" in
        gateway) echo 'HTTP 502: 502 Bad Gateway' >&2; exit 1 ;;
        auth) echo 'Resource not accessible by integration (HTTP 403)' >&2; exit 1 ;;
        unknown_head) echo "Head sha can't be blank" >&2; exit 1 ;;
        no_commits) echo 'No commits between agent-main and orbit/landing-candidate' >&2; exit 1 ;;
        body_too_long) echo 'Body is too long (maximum is 65536 characters)' >&2; exit 1 ;;
        rate_limit) echo 'API rate limit exceeded (HTTP 403)' >&2; exit 1 ;;
        success|applied_gateway) ;;
        *) echo "fake gh: unknown create outcome '$outcome'" >&2; exit 2 ;;
    esac
    if [ -f "$forge/pr-head" ]; then
        echo 'a pull request for this branch already exists' >&2
        exit 1
    fi
    shift 2
    while [ $# -gt 0 ]; do
        case "$1" in
            --base) printf '%s\n' "$2" > "$forge/pr-base"; shift 2 ;;
            --head) printf '%s\n' "$2" > "$forge/pr-head"; shift 2 ;;
            --title) printf '%s' "$2" > "$forge/pr-title"; shift 2 ;;
            --body) printf '%s' "$2" > "$forge/pr-body"; shift 2 ;;
            --draft) touch "$forge/pr-draft"; shift ;;
            --label) printf '%s\n' "$2" >> "$forge/pr-labels"; shift 2 ;;
            --reviewer) printf '%s\n' "$2" >> "$forge/pr-reviewers"; shift 2 ;;
            *) shift ;;
        esac
    done
    echo created >> "$forge/created-prs"
    if [ "$outcome" = applied_gateway ]; then
        echo 'HTTP 502: 502 Bad Gateway' >&2
        exit 1
    fi
    printf '%s\n' "$url"
}
# A provider error as `gh api` reports it: the response body on stdout and
# `gh: <message> (HTTP <status>)` on stderr.
refuse() {
    printf '{"message":"%s","documentation_url":"https://docs.github.com/rest/pulls/pulls#merge-a-pull-request","status":"%s"}\n' "$2" "$1"
    printf 'gh: %s (HTTP %s)\n' "$2" "$1" >&2
    exit 1
}
# Apply the adapter's actual gh --jq expression before writing captured stdout.
# Without a projection, emit the raw service response, including large fields.
commit_ci_response() {
    answer=$1
    shift
    previous=""
    for arg in "$@"; do
        if [ "$previous" = --jq ]; then
            jq -c "$arg" "$answer"
            return
        fi
        previous=$arg
    done
    cat "$answer"
}
# One CI read, with the number of status reads made before it.
ci_read() {
    printf '%s %s\n' "$(cat "$forge/reads" 2>/dev/null || echo 0)" "$1" >> "$forge/ci-reads"
}
# The file `$1/$2-from-<n>.json` with the highest <n> reached by the status
# reads, or `$3` before the first.
staged_answer() {
    staged=$3
    reads=$(cat "$forge/reads" 2>/dev/null || echo 0)
    poll=1
    while [ "$poll" -le "$reads" ]; do
        [ -f "$1/$2-from-$poll.json" ] && staged="$1/$2-from-$poll.json"
        poll=$((poll + 1))
    done
    printf '%s\n' "$staged"
}
# Jobs and logs planted per commit under `$forge/commit-ci/<sha>/`.
commit_ci_api() {
    if [ ! -d "$forge/commit-ci" ]; then
        echo "fake gh: unsupported call: $*" >&2
        exit 2
    fi
    path="${4:-}"
    ci_read "$path"
    case "$path" in
        repos/*/actions/runs)
            sha=""
            for arg in "$@"; do
                case "$arg" in
                    head_sha=*) sha=${arg#head_sha=} ;;
                esac
            done
            if [ -z "$sha" ] && [ -f "$forge/base-push-runs.json" ]; then
                commit_ci_response "$forge/base-push-runs.json" "$@"
            elif [ -n "$sha" ] && [ -f "$forge/commit-ci/$sha/runs.json" ]; then
                commit_ci_response "$forge/commit-ci/$sha/runs.json" "$@"
            else
                echo '{"workflow_runs":[]}'
            fi
            ;;
        repos/*/actions/runs/*/jobs)
            run=$(basename "$(dirname "$path")")
            found=""
            for dir in "$forge/commit-ci"/*; do
                [ -f "$dir/run_id" ] || continue
                if [ "$(cat "$dir/run_id")" = "$run" ]; then
                    found=$dir
                    break
                fi
            done
            if [ -z "$found" ]; then
                echo "fake gh: no jobs for run $run" >&2
                exit 2
            fi
            # `jobs-from-<n>.json` replaces the answer from status read <n>
            # on; one holding `unreadable` refuses the listing.
            answer=$(staged_answer "$found" jobs "$found/jobs.json")
            if [ "$(cat "$answer")" = unreadable ]; then
                echo "fake gh: jobs for run $run unavailable" >&2
                exit 2
            fi
            commit_ci_response "$answer" "$@"
            ;;
        *)
            echo "fake gh: unsupported call: $*" >&2
            exit 2
            ;;
    esac
}
commit_ci_log() {
    if [ ! -d "$forge/commit-ci" ]; then
        echo "fake gh: unsupported call: $*" >&2
        exit 2
    fi
    run="${3:-}"
    for dir in "$forge/commit-ci"/*; do
        [ -f "$dir/run_id" ] || continue
        if [ "$(cat "$dir/run_id")" = "$run" ]; then
            job=""
            previous=""
            for arg in "$@"; do
                if [ "$previous" = --job ]; then job="$arg"; fi
                previous="$arg"
            done
            # `log-fault` refuses the read with that stderr until the
            # fixture's logical clock (`$forge/clock`, in ms) reaches
            # `log-fault-until`; without it the refusal never ends.
            if [ -f "$dir/log-fault-after-reads" ]; then
                reads=$(cat "$dir/log-read-count" 2>/dev/null || echo 0)
                reads=$((reads + 1))
                echo "$reads" > "$dir/log-read-count"
            else
                reads=1
            fi
            after=$(cat "$dir/log-fault-after-reads" 2>/dev/null || echo 0)
            if [ -f "$dir/log-fault" ] && [ "$reads" -gt "$after" ]; then
                until=$(cat "$dir/log-fault-until" 2>/dev/null || echo never)
                now=$(cat "$forge/clock" 2>/dev/null || echo 0)
                if [ "$until" = never ] || [ "$now" -lt "$until" ]; then
                    cat "$dir/log-fault" >&2
                    exit 1
                fi
            fi
            # `log-from-<n>` replaces the log from status read <n> on, as a
            # rerun of the same job would.
            log="$dir/log"
            [ -f "$dir/log-$job" ] && log="$dir/log-$job"
            status_reads=$(cat "$forge/reads" 2>/dev/null || echo 0)
            poll=1
            while [ "$poll" -le "$status_reads" ]; do
                [ -f "$dir/log-from-$poll" ] && log="$dir/log-from-$poll"
                poll=$((poll + 1))
            done
            cat "$log"
            return
        fi
    done
    echo "fake gh: no log for run $run" >&2
    exit 2
}
# Advance a remote branch by one commit, as another writer would.
advance() {
    ref="refs/heads/$1"
    parent=$(git --git-dir="$remote" rev-parse "$ref")
    next=$(git --git-dir="$remote" commit-tree "$parent^{tree}" -p "$parent" -m "$2")
    git --git-dir="$remote" update-ref "$ref" "$next" "$parent"
}
# Squash `$1` onto the PR base and mark the PR merged.
land() {
    # Remember the head oid before any later deletion. GitHub still reports
    # it on a merged pull request after the branch is gone.
    if [ ! -f "$forge/merged-head" ]; then
        printf '%s\n' "$(head_sha)" > "$forge/merged-head"
    fi
    base_ref="refs/heads/$(cat "$forge/pr-base")"
    parent=$(git --git-dir="$remote" rev-parse "$base_ref")
    tree=$(git --git-dir="$remote" rev-parse "$1^{tree}")
    landed=$(git --git-dir="$remote" commit-tree "$tree" -p "$parent" -m "Squash pull request #42")
    git --git-dir="$remote" update-ref "$base_ref" "$landed" "$parent"
    printf '%s\n' "$landed" > "$forge/merged"
}
merge() {
    sha=""
    method=""
    title=""
    message=""
    for arg in "$@"; do
        case "$arg" in
            sha=*) sha=${arg#sha=} ;;
            merge_method=*) method=${arg#merge_method=} ;;
            commit_title=*) title=${arg#commit_title=} ;;
            commit_message=*) message=${arg#commit_message=} ;;
        esac
    done
    printf 'sha=%s merge_method=%s\n' "$sha" "$method" >> "$forge/merge-requests"
    # The composed squash message Orbit sent with the request [ORB-25009].
    printf '%s\n' "${title:-}" >> "$forge/merge-titles"
    printf '%s\n' "${message:-}" > "$forge/merge-message"
    # `merge-outcomes` scripts the answer to each merge request in turn; an
    # unscripted request is an ordinary conditional merge.
    attempt=$(( $(wc -l < "$forge/merge-requests") ))
    outcome=$(sed -n "${attempt}p" "$forge/merge-outcomes" 2>/dev/null || true)
    base_modified="Base branch was modified. Review and try the merge again."
    case "$outcome" in
        ""|merge) ;;
        base_modified_422) refuse 422 "$base_modified" ;;
        http_499) refuse 499 "499 (https://api.github.com/graphql)" ;;
        base_modified*)
            # Another PR landed on the base between the provider's
            # mergeability check and this mutation.
            advance "$(cat "$forge/pr-base")" "Concurrent landing"
            case "$outcome" in
                *+head_moved) advance "$(cat "$forge/pr-head")" "Unreviewed push" ;;
                *+retargeted) printf 'other-base\n' > "$forge/pr-base" ;;
                *+merged) land "$sha" ;;
                *+merged_other_head)
                    advance "$(cat "$forge/pr-head")" "Unreviewed push"
                    land "$(head_sha)" ;;
                *+policy_disallowed) touch "$forge/merge-methods-disallowed" ;;
            esac
            refuse 405 "$base_modified" ;;
        throttle_empty) echo 'gh: Too many merges are in progress for this repository. Please try again shortly. (HTTP 429)' >&2; exit 1 ;;
        throttle_numeric) echo '{"message":"Too many merges are in progress for this repository. Please try again shortly.","status":429}'; echo 'gh: Too many merges are in progress for this repository. Please try again shortly. (HTTP 429)' >&2; exit 1 ;;
        throttle) refuse 429 "Too many merges are in progress for this repository. Please try again shortly." ;;
        throttle_error)
            cat "$forge/in-progress-body"
            cat "$forge/in-progress-stderr" >&2
            exit 1 ;;
        in_progress_error)
            cat "$forge/in-progress-body"
            cat "$forge/in-progress-stderr" >&2
            exit 1 ;;
        in_progress|in_progress_empty|in_progress_numeric)
            printf '%s\n' "$sha" > "$forge/merge-in-progress"
            if [ "$outcome" = in_progress_empty ]; then
                echo 'gh: Merge already in progress (HTTP 405)' >&2; exit 1
            fi
            if [ "$outcome" = in_progress_numeric ]; then
                echo '{"message":"Merge already in progress","status":405}'
                echo 'gh: Merge already in progress (HTTP 405)' >&2; exit 1
            fi
            refuse 405 "Merge already in progress" ;;
        policy) refuse 405 "Merge commits are not allowed on this repository." ;;
        # [F2026-11-440] The base advanced into a conflict after the mergeable read.
        merge_conflict) refuse 405 "Pull Request has merge conflicts" ;;
        merge_conflict_empty) echo 'gh: Pull Request has merge conflicts (HTTP 405)' >&2; exit 1 ;;
        merge_conflict_numeric)
            echo '{"message":"Pull Request has merge conflicts","status":405}'
            echo 'gh: Pull Request has merge conflicts (HTTP 405)' >&2; exit 1 ;;
        merge_conflict+head_moved)
            advance "$(cat "$forge/pr-head")" "Unreviewed push"
            refuse 405 "Pull Request has merge conflicts" ;;
        merge_conflict+merged) land "$sha"; refuse 405 "Pull Request has merge conflicts" ;;
        conflict_error)
            cat "$forge/conflict-body"
            cat "$forge/conflict-stderr" >&2
            exit 1 ;;
        queue) refuse 405 "Changes must be made through the merge queue" ;;
        protection) refuse 405 "At least 1 approving review is required by reviewers with write access." ;;
        rate_limit_403) refuse 403 "API rate limit exceeded for user ID 42." ;;
        rate_limit_429) refuse 429 "API rate limit exceeded for user ID 42." ;;
        auth) refuse 403 "Resource not accessible by integration" ;;
        head_modified) refuse 409 "Head branch was modified. Review and try the merge again." ;;
        server_error+merged) land "$sha"; refuse 502 "Server Error" ;;
        internal_error+merged) land "$sha"; refuse 500 "Internal Server Error" ;;
        bad_gateway+merged) land "$sha"; refuse 502 "Bad Gateway" ;;
        unavailable+merged) land "$sha"; refuse 503 "Service Unavailable" ;;
        gateway_timeout+merged) land "$sha"; refuse 504 "Gateway Timeout" ;;
        empty_error_body+merged) land "$sha"; printf 'gh: Server Error (HTTP 502)\n' >&2; exit 1 ;;
        # [F2026-11-509] The response ended before it decoded; the status is unknown.
        decode) echo 'unexpected end of JSON input' >&2; exit 1 ;;
        decode+merged) land "$sha"; echo 'unexpected end of JSON input' >&2; exit 1 ;;
        decode_truncated) printf '{"sha":"%s","merged":' "$sha"; echo 'unexpected end of JSON input' >&2; exit 1 ;;
        decode_truncated+merged) land "$sha"; printf '{"sha":"%s","merged":' "$sha"; echo 'unexpected end of JSON input' >&2; exit 1 ;;
        decode_html) printf '<html>upstream error</html>\n'; echo 'unexpected end of JSON input' >&2; exit 1 ;;
        decode_trailing) echo 'unexpected end of JSON input' >&2; echo 'warning: retried after a proxy reset' >&2; exit 1 ;;
        server_error) refuse 502 "Server Error" ;;
        server_error_mixed_auth) refuse 502 "Bad credentials" ;;
        server_error_malformed)
            printf '<html>upstream error</html>\n'
            printf 'gh: Server Error (HTTP 502)\n' >&2; exit 1 ;;
        server_error_mismatched)
            printf '{"message":"Bad credentials","status":"502"}\n'
            printf 'gh: Server Error (HTTP 502)\n' >&2; exit 1 ;;
        server_error_contradictory)
            printf '{"message":"Server Error","status":"502","merged":true,"sha":"%s"}\n' "$sha"
            printf 'gh: Server Error (HTTP 502)\n' >&2; exit 1 ;;
        server_error_wrong_status)
            printf '{"message":"Server Error","status":"403"}\n'
            printf 'gh: Server Error (HTTP 502)\n' >&2; exit 1 ;;
        server_error_auth_detail)
            printf '{"message":"Server Error","status":"502","errors":["Bad credentials"]}\n'
            printf 'gh: Server Error (HTTP 502)\n' >&2; exit 1 ;;
        server_error_trailing)
            printf 'gh: Server Error (HTTP 502)\ngh: permission denied (HTTP 403)\n' >&2; exit 1 ;;
        invalid_success) printf 'invalid-json\n'; return ;;
        unconfirmed_success) printf '{"merged":false}\n'; return ;;
        mismatched_body)
            printf '{"message":"Pull Request is not mergeable","status":"405"}\n'
            printf 'gh: %s (HTTP 405)\n' "$base_modified" >&2
            exit 1 ;;
        malformed_body)
            printf '<html>upstream error</html>\n'
            printf 'gh: %s (HTTP 405)\n' "$base_modified" >&2
            exit 1 ;;
        trailing_stderr)
            printf '{"message":"%s","status":"405"}\n' "$base_modified"
            printf 'gh: %s (HTTP 405)\nwarning: retried after a proxy reset\n' "$base_modified" >&2
            exit 1 ;;
        transport_timeout)
            echo 'Put "https://api.github.com/repos/orbit/test/pulls/42/merge": net/http: request canceled (Client.Timeout exceeded while awaiting headers)' >&2
            exit 1 ;;
        *) echo "fake gh: unknown merge outcome '$outcome'" >&2; exit 2 ;;
    esac
    if [ "$sha" != "$(head_sha)" ]; then
        echo "gh: Head branch was modified. Review and try the merge again. (HTTP 409)" >&2
        exit 1
    fi
    land "$sha"
    printf '{"sha":"%s","merged":true,"message":"Pull Request successfully merged"}\n' "$(cat "$forge/merged")"
}
if [ "$*" = "api rate_limit" ] && [ -f "$forge/merge-quota-limit" ]; then
    cat "$forge/merge-quota-limit"; exit
fi
if [ -f "$forge/failed-command-log" ]; then
    case "$1 ${2:-}" in
        "run view") cat "$forge/failed-command-log"; exit ;;
        "api --method")
            case "${4:-}" in
                'repos/{owner}/{repo}/actions/runs')
                    sha=""
                    for arg in "$@"; do
                        case "$arg" in
                            head_sha=*) sha=${arg#head_sha=} ;;
                        esac
                    done
                    if [ "$sha" = "$(head_sha)" ]; then
                        echo '{"workflow_runs":[{"id":10,"name":"CI"}]}'
                    else
                        echo '{"workflow_runs":[]}'
                    fi
                    exit ;;
                'repos/{owner}/{repo}/actions/runs/10/jobs') cat "$forge/failed-command-jobs"; exit ;;
            esac ;;
    esac
fi
if [ -f "$forge/infrastructure" ]; then
    phase=before
    [ ! -f "$forge/rerun-applied" ] || phase=after
    if [ -f "$forge/infra-auth403" ] && [ "$1" = api ]; then
        echo 'gh: Resource not accessible by integration (HTTP 403)' >&2; exit 1
    fi
    # [ORB-25864] The account's REST quota: the next N repository reads are
    # rate-limited, and `rate_limit` (which spends no quota) names the reset.
    if [ "$*" = "api rate_limit" ]; then
        if [ -f "$forge/infra-rate-limit-hang" ]; then sleep 30; fi
        cat "$forge/infra-rate-limit"; exit
    fi
    if [ "$*" = "api repos/{owner}/{repo}" ] && [ -s "$forge/infra-rate-limited" ]; then
        left=$(cat "$forge/infra-rate-limited")
        if [ "$left" -gt 0 ]; then
            echo $((left - 1)) > "$forge/infra-rate-limited"
            echo 'gh: API rate limit exceeded for user ID 270255973. If you reach out to GitHub Support for help, please include the request ID DE78:121DB1:92BAD8:9B7940:6AFFAFC1 (HTTP 403)' >&2
            exit 1
        fi
    fi
    # [ORB-25898] The same quota running out after the snapshot: the next N
    # workflow-file reads are rate-limited.
    if [ "$1" = api ] && [ -s "$forge/infra-contents-rate-limited" ]; then
        case "${2:-}" in
            */contents/*)
                left=$(cat "$forge/infra-contents-rate-limited")
                if [ "$left" -gt 0 ]; then
                    echo $((left - 1)) > "$forge/infra-contents-rate-limited"
                    echo 'gh: API rate limit exceeded for user ID 270255973. If you reach out to GitHub Support for help, please include the request ID DE78:121DB1:92BAD8:9B7940:6AFFAFC1 (HTTP 403)' >&2
                    exit 1
                fi ;;
        esac
    fi
    # [ORB-25917] A snapshot read that stays throttled: the next N reads of the
    # pull request are rate-limited, uncached, in every snapshot.
    if [ "$*" = "api repos/{owner}/{repo}/pulls/42" ] && [ -s "$forge/infra-pulls-rate-limited" ]; then
        left=$(cat "$forge/infra-pulls-rate-limited")
        if [ "$left" -gt 0 ]; then
            echo $((left - 1)) > "$forge/infra-pulls-rate-limited"
            echo 'gh: API rate limit exceeded for user ID 270255973. If you reach out to GitHub Support for help, please include the request ID DE78:121DB1:92BAD8:9B7940:6AFFAFC1 (HTTP 403)' >&2
            exit 1
        fi
    fi
    case "$1 ${2:-}" in
        "api graphql")
            case "$*" in
                *statusCheckRollup*) infra_head_bound_rollup; exit ;;
                *requiredStatusChecks*) cat "$forge/infra-policy"; exit ;;
            esac ;;
        "api repos/{owner}/{repo}") cat "$forge/infra-repo"; exit ;;
        "api repos/{owner}/{repo}/pulls/42") cat "$forge/infra-pr"; exit ;;
        "api repos/{owner}/{repo}/rules/branches/agent-main?per_page=100") cat "$forge/infra-rules"; exit ;;
        "api repos/{owner}/{repo}/actions/runs/700") cat "$forge/infra-run-$phase"; exit ;;
        "api repos/{owner}/{repo}/actions/runs/700/attempts/1/jobs?per_page=100") cat "$forge/infra-jobs"; exit ;;
        "api repos/{owner}/{repo}/actions/workflows/600") cat "$forge/infra-workflow"; exit ;;
        "api repos/{owner}/{repo}/check-suites/800") cat "$forge/infra-suite"; exit ;;
        "run view")
            # [ORB-25918] The primary log read may come back empty, and the
            # fallback's run-metadata read (`--json`) may be throttled. Each
            # counter names how many of its reads still answer that way.
            case "$*" in
                *' --json '*)
                    if [ -s "$forge/infra-run-rate-limited" ]; then
                        left=$(cat "$forge/infra-run-rate-limited")
                        if [ "$left" -gt 0 ]; then
                            echo $((left - 1)) > "$forge/infra-run-rate-limited"
                            echo 'gh: API rate limit exceeded for user ID 270255973. If you reach out to GitHub Support for help, please include the request ID DE78:121DB1:92BAD8:9B7940:6AFFAFC1 (HTTP 403)' >&2
                            exit 1
                        fi
                    fi ;;
                *)
                    if [ -s "$forge/infra-log-empty" ]; then
                        left=$(cat "$forge/infra-log-empty")
                        if [ "$left" -gt 0 ]; then
                            echo $((left - 1)) > "$forge/infra-log-empty"
                            exit 0
                        fi
                    fi ;;
            esac
            # A planted marker hangs the job-log read until the supervisor kills it.
            if [ -f "$forge/infra-log-hang" ]; then sleep 30; fi
            # A planted marker makes the diagnosis vanish once the reservation
            # is durable, as an empty or throttled view would.
            if [ -f "$forge/infra-log-vanishes" ] && [ -f "$forge/infra-reserved" ]; then exit; fi
            cat "$forge/infra-log"; exit ;;
        "run rerun")
            [ -f "$forge/infra-reserved" ] || { echo 'rerun without durable reservation' >&2; exit 2; }
            mode=$(cat "$forge/infrastructure")
            if [ "$mode" = auth ]; then echo 'gh: Resource not accessible by integration (HTTP 403)' >&2; exit 1; fi
            if [ "$mode" != no_apply ]; then touch "$forge/rerun-applied"; fi
            # [ORB-25917] Throttle the pull-request read from the rerun on, so the
            # observation of the reserved attempt is the pass that is throttled.
            if [ -s "$forge/infra-pulls-rate-limited-after-rerun" ]; then cp "$forge/infra-pulls-rate-limited-after-rerun" "$forge/infra-pulls-rate-limited"; fi
            if [ "$mode" = moved ]; then advance "$(cat "$forge/pr-head")" foreign; fi
            if [ "$mode" = deleted ]; then git --git-dir="$remote" update-ref -d "refs/heads/$(cat "$forge/pr-head")"; fi
            if [ "$mode" = lost ] || [ "$mode" = no_apply ]; then echo 'HTTP 503: lost mutation reply' >&2; exit 1; fi
            exit ;;
        "api "*)
            case "$2" in
                *'/commits/'*'/status?'*) cat "$forge/infra-statuses-$phase"; exit ;;
                *'/commits/'*'/check-runs?'*) cat "$forge/infra-checks-$phase"; exit ;;
                *'/actions/runs?head_sha='*)
                    # A planted marker hangs this read until the supervisor kills it.
                    if [ -f "$forge/infra-runs-hang" ]; then sleep 30; fi
                    cat "$forge/infra-runs-$phase"; exit ;;
                *'/contents/'*) cat "$forge/infra-contents"; exit ;;
            esac ;;
    esac
fi
# Current branch policy requires `test` [ORB-16339]. The head reports it
# unless the latest status read scripted `unreported`.
if [ -f "$forge/gates" ]; then
    observed=$(sed -n "$(cat "$forge/reads")p" "$forge/checks")
    [ -n "$observed" ] || observed=$(tail -n 1 "$forge/checks")
    head=$(head_sha)
    pr_base=$(cat "$forge/pr-base")
    repo='{"id":500,"full_name":"orbit/test","url":"https://api.github.com/repos/orbit/test"}'
    case "$1 ${2:-}" in
        "api repos/{owner}/{repo}") printf '%s\n' "$repo"; exit ;;
        "api repos/{owner}/{repo}/pulls/42")
            printf '{"number":42,"state":"open","merged":false,"head":{"sha":"%s","ref":"%s","repo":%s},"base":{"sha":"%s","ref":"%s","repo":%s}}\n' \
                "$head" "$(cat "$forge/pr-head")" "$repo" "$(git --git-dir="$remote" rev-parse "refs/heads/$pr_base")" "$pr_base" "$repo"
            exit ;;
        "api graphql")
            case "$*" in
                *statusCheckRollup*) ;;
                *requiredStatusChecks*)
                    printf '{"data":{"repository":{"pullRequest":{"headRefOid":"%s","baseRefName":"%s","reviewDecision":null,"baseRef":{"branchProtectionRule":{"id":"RULE-1","requiredStatusChecks":[{"context":"test","app":null}]}}}}}}\n' "$head" "$pr_base"
                    exit ;;
            esac ;;
        "api "*)
            case "$2" in
                *'/branches/'*'/protection'*) echo 'gh: Branch not protected (HTTP 404)' >&2; exit 1 ;;
                *'/rules/branches/'*) echo '[]'; exit ;;
                *'/check-runs?'*)
                    if [ "$observed" = unreported ] || [ "$observed" = unreported_null ]; then echo '{"total_count":0,"check_runs":[]}'; exit; fi
                    printf '{"total_count":1,"check_runs":[{"id":1,"name":"test","head_sha":"%s","app":{"id":900},"status":"completed","conclusion":"success"}]}\n' "$head"
                    exit ;;
                *'/status?'*) printf '{"sha":"%s","repository":%s,"total_count":0,"statuses":[]}\n' "$head" "$repo"; exit ;;
                *'/actions/runs?'*) echo '{"total_count":0,"workflow_runs":[]}'; exit ;;
            esac ;;
    esac
fi
case "$1 ${2:-}" in
    "pr list")
        if [ -f "$forge/pr-list-failure" ]; then
            cat "$forge/pr-list-failure" >&2
            exit 1
        fi
        # An unfiltered listing (the one that asks for `body`) can be planted
        # so a delivery's earlier pull requests are visible. Head lookups stay
        # on the single pull request this substitute creates.
        case "$*" in
            *body*)
                if [ -f "$forge/open-prs.json" ]; then
                    cat "$forge/open-prs.json"
                    exit
                fi
                ;;
        esac
        if [ -f "$forge/pr-head" ]; then
            pr_list_base=$(cat "$forge/pr-base" 2>/dev/null || echo agent-main)
            printf '[{"number":%s,"title":"Landing","headRefName":"%s","baseRefName":"%s","author":{"login":"orbit"}}]\n' "$number_json" "$(cat "$forge/pr-head")" "$pr_list_base"
        else
            echo '[]'
        fi ;;
    "pr create") create "$@" ;;
    "pr ready")
        if [ -s "$forge/ready-failure" ]; then cat "$forge/ready-failure" >&2; exit 1; fi
        if [ -f "$forge/ready-failure" ]; then echo 'HTTP 403: forbidden' >&2; exit 1; fi
        rm "$forge/pr-draft"
        echo Ready ;;
    "pr close")
        if [ -f "$forge/pr-close-failure" ]; then
            cat "$forge/pr-close-failure" >&2
            exit 1
        fi
        printf 'Closed\n' ;;
    "pr view")
        if [ -f "$forge/retrigger-view" ]; then cat "$forge/retrigger-view"; exit; fi
        if [ -f "$forge/pr-view-outcomes" ]; then
            view_attempt=$(( $(cat "$forge/pr-view-reads") + 1 ))
            printf '%s\n' "$view_attempt" > "$forge/pr-view-reads"
            view_outcome=$(sed -n "${view_attempt}p" "$forge/pr-view-outcomes")
            [ -n "$view_outcome" ] || view_outcome=$(tail -n 1 "$forge/pr-view-outcomes")
            if [ "$view_outcome" = invalid_json ]; then printf '{'; exit 0; fi
            if [ "$view_outcome" != success ]; then
                printf '%s\n' "$view_outcome" >&2
                exit 1
            fi
        fi
        case "$*" in
            *mergeStateStatus*)
                draft_field=0
                case "$*" in *isDraft*) draft_field=1 ;; esac
                status "$draft_field" ;;
            *headRefName,headRefOid,baseRefName,url,autoMergeRequest,mergedAt*)
                state=OPEN
                if [ -f "$forge/identity-closed" ]; then state=CLOSED; fi
                if [ -f "$forge/merged" ]; then state=MERGED; fi
                merged_at=null
                if [ -f "$forge/merged" ]; then merged_at='"2026-10-03T00:00:00Z"'; fi
                if [ -f "$forge/identity-merged-at" ]; then merged_at="\"$(cat "$forge/identity-merged-at")\""; fi
                printf '{"number":42,"state":"%s","headRefName":"%s","headRefOid":"%s","baseRefName":"%s","url":"%s","autoMergeRequest":null,"mergedAt":%s}\n' \
                    "$state" "$(cat "$forge/pr-head")" "$(head_sha)" "$(cat "$forge/pr-base")" "$url" "$merged_at" ;;
            *)
                python3 - "$forge" "$number_json" "$url" <<'PYVIEW'
import json, pathlib, sys
forge = pathlib.Path(sys.argv[1])
view = {"number": json.loads(sys.argv[2]), "title": "Landing",
    "body": (forge / "pr-body").read_text() if (forge / "pr-body").exists() else "",
    "isDraft": (forge / "pr-draft").exists() or (forge / "draft-merge-state").exists(),
    "headRefName": (forge / "pr-head").read_text().strip(), "files": [], "commits": [], "url": sys.argv[3]}
if not (forge / "omit-pr-base").exists():
    view["baseRefName"] = (forge / "pr-base").read_text().strip() if (forge / "pr-base").exists() else "agent-main"
print(json.dumps(view))
PYVIEW
                ;;
        esac ;;
    "repo view") echo '{"nameWithOwner":"orbit/test","url":"https://github.com/orbit/test"}' ;;
    "api graphql")
        case "$*" in
            # `rollup-graphql-fault`: GitHub's executor fails the rollup query,
            # so the status read answers it from the REST check endpoints.
            *prStatusRollup*)
                if [ -f "$forge/rollup-graphql-fault" ]; then
                    echo 'GraphQL: Something went wrong while executing your query. Please include `ABCD:1234` when reporting this issue.' >&2
                    exit 1
                fi
                echo "fake gh: unsupported rollup query" >&2; exit 2 ;;
            *statusCheckRollup*)
                observed=$(sed -n "$(cat "$forge/reads")p" "$forge/checks")
                [ -n "$observed" ] || observed=$(tail -n 1 "$forge/checks")
                if [ -f "$forge/required-checks-outcomes" ]; then
                    rc_reads=$(( $(cat "$forge/required-checks-reads" 2>/dev/null || echo 0) + 1 ))
                    printf '%s\n' "$rc_reads" > "$forge/required-checks-reads"
                    rc_outcome=$(sed -n "${rc_reads}p" "$forge/required-checks-outcomes")
                    [ -n "$rc_outcome" ] || rc_outcome=$(tail -n 1 "$forge/required-checks-outcomes")
                    case "$rc_outcome" in
                        empty) exit 0 ;;
                        truncated) printf '{"data":{"repository":{"pullRequest":{"headR'; exit 0 ;;
                        fail) echo 'unexpected end of JSON input' >&2; exit 1 ;;
                        tls) echo 'Post "https://api.github.com/graphql": net/http: TLS handshake timeout' >&2; exit 1 ;;
                        success) ;;
                        pending) observed=mixed_pending ;;
                        foreign_head) rc_head=0000000000000000000000000000000000000000 ;;
                        stale_rollup) rc_rollup=0000000000000000000000000000000000000000 ;;
                        *) echo "fake gh: unknown required-checks outcome '$rc_outcome'" >&2; exit 2 ;;
                    esac
                fi
                if [ -f "$forge/required-read-error" ]; then cat "$forge/required-read-error" >&2; exit 1; fi
                if [ -f "$forge/required-auth" ]; then echo 'HTTP 401: Bad credentials' >&2; exit 1; fi
                if [ -f "$forge/required-policy" ]; then cat "$forge/required-policy"; exit; fi
                rollup=$(check "$observed")
                case "$observed" in
                    policy)
                        # `policy-required-rollups` lets the head-bound read
                        # report a newer observation than the status read.
                        rollups="$forge/policy-rollups"
                        [ ! -f "$forge/policy-required-rollups" ] || rollups="$forge/policy-required-rollups"
                        phase=$(cat "$forge/policy-phase" 2>/dev/null || echo 1)
                        rollup=$(sed -n "${phase}p" "$rollups")
                        [ -n "$rollup" ] || rollup=$(tail -n 1 "$rollups")
                        # `NULL` is a head GitHub reports no checks for at
                        # all: its rollup is null, not an empty list.
                        [ "$rollup" != NULL ] || rc_null=1
                        case "$rollup" in EMPTY|NULL) rollup='' ;; esac
                        ;;
                    mixed_*|paired_failure|paired_failure_reversed|optional_pending) ;;
                    *) rollup=$(printf '%s' "$rollup" | sed 's/}$/,"isRequired":true}/') ;;
                esac
                # The head's failed-run history: complete and empty unless
                # `policy-history` names another checkSuites answer.
                rc_suites=''
                if [ "$observed" = policy ]; then
                    rc_suites=',"checkSuites":{"pageInfo":{"hasNextPage":false},"nodes":[]}'
                    [ ! -f "$forge/policy-history" ] || rc_suites=",\"checkSuites\":$(cat "$forge/policy-history")"
                fi
                pr_base_name=$(cat "$forge/pr-base" 2>/dev/null || echo agent-main)
                base_ref='{"branchProtectionRule":{"requiredStatusChecks":[{"context":"test","app":null}]}}'
                # `required-base-ref` answers only the read that asks for
                # branch protection; the plain head-bound read keeps the base.
                if [ -f "$forge/required-base-ref" ] && case "$*" in *requiredStatusChecks*) true ;; *) false ;; esac; then
                    base_ref=$(cat "$forge/required-base-ref")
                elif [ -f "$forge/required-classic-checks" ]; then
                    base_ref=$(printf '{"branchProtectionRule":{"requiredStatusChecks":%s}}' "$(cat "$forge/required-classic-checks")")
                fi
                status_rollup=$(printf '{"contexts":{"pageInfo":{"hasNextPage":false},"nodes":[%s]}}' "$rollup")
                [ -z "${rc_null:-}" ] || status_rollup=null
                printf '{"data":{"repository":{"pullRequest":{"headRefOid":"%s","baseRefName":"%s","baseRef":%s,"commits":{"nodes":[{"commit":{"oid":"%s","statusCheckRollup":%s%s}}]}}}}}\n' "${rc_head:-$(head_sha)}" "$pr_base_name" "$base_ref" "${rc_rollup:-${rc_head:-$(head_sha)}}" "$status_rollup" "$rc_suites"
                exit ;;
        esac
        # The base moves while the merge strategy is being resolved, after
        # the landing verdict read it: `retarget` points the pull request at
        # a copy of its base, `advance` adds a commit to its base, `policy`
        # makes classic protection require another check, `advance+policy`
        # does both, `omit_base_tip` drops `baseRef.target` on the reread,
        # `fail_base_reread` refuses the base reread's credential,
        # `deny_policy_reread` and `missing_rules_reread` refuse the policy
        # reread, `lose_*_reread` loses a reread to transport, and
        # `throttle_*_reread` loses it to quota. When
        # `move-base-remaining` holds a positive integer, the move repeats
        # that many times instead of firing once.
        do_move_base=0
        if [ -f "$forge/move-base" ]; then
            if [ -f "$forge/move-base-remaining" ]; then
                rem=$(cat "$forge/move-base-remaining")
                if [ "$rem" -gt 0 ]; then
                    printf '%s\n' "$((rem - 1))" > "$forge/move-base-remaining"
                    do_move_base=1
                fi
            elif [ ! -f "$forge/base-moved" ]; then
                touch "$forge/base-moved"
                do_move_base=1
            fi
        fi
        if [ "$do_move_base" = 1 ]; then
            case "$(cat "$forge/move-base")" in
                retarget)
                    tip=$(git --git-dir="$remote" rev-parse "refs/heads/$(cat "$forge/pr-base")")
                    git --git-dir="$remote" update-ref refs/heads/other-base "$tip"
                    printf 'other-base\n' > "$forge/pr-base" ;;
                advance) advance "$(cat "$forge/pr-base")" "Concurrent landing" ;;
                policy) printf '%s' '{"required_status_checks":{"strict":false,"contexts":["late"],"checks":[{"context":"late","app_id":null}]}}' > "$forge/classic-protection" ;;
                advance+policy)
                    advance "$(cat "$forge/pr-base")" "Concurrent landing"
                    printf '%s' '{"required_status_checks":{"strict":false,"contexts":["late"],"checks":[{"context":"late","app_id":null}]}}' > "$forge/classic-protection" ;;
                omit_base_tip) touch "$forge/omit-base-tip" ;;
                fail_base_reread) touch "$forge/required-auth" ;;
                deny_policy_reread) printf 'gh: Resource not accessible by integration (HTTP 403)\n' > "$forge/classic-protection-error" ;;
                missing_rules_reread) printf 'gh: Not Found (HTTP 404)\n' > "$forge/required-rules-error" ;;
                lose_base_reread) printf 'HTTP 502: Bad Gateway\n' > "$forge/required-read-error" ;;
                lose_policy_reread) printf 'HTTP 500: unavailable\n' > "$forge/classic-protection-error" ;;
                throttle_base_reread) printf 'gh: API rate limit exceeded for user ID 42. (HTTP 403)\n' > "$forge/required-read-error" ;;
                throttle_policy_reread) printf 'gh: API rate limit exceeded for user ID 42. (HTTP 403)\n' > "$forge/classic-protection-error" ;;
            esac
        fi
        # An unreviewed push that lands after the freshness check, while the
        # merge strategy is being resolved and before the merge request.
        if [ -f "$forge/push-before-merge" ] && [ ! -f "$forge/pushed" ]; then
            advance "$(cat "$forge/pr-head")" "Unreviewed push"
            touch "$forge/pushed"
        fi
        if [ -f "$forge/merge-only" ]; then
            printf '{"data":{"repository":{"autoMergeAllowed":false,"mergeCommitAllowed":true,"rebaseMergeAllowed":false,"squashMergeAllowed":false,"pullRequest":{"baseRefName":"%s","baseRef":{"branchProtectionRule":null}}}}}\n' "$(cat "$forge/pr-base")"
            exit
        fi
        allowed=true
        [ ! -f "$forge/merge-methods-disallowed" ] || allowed=false
        printf '{"data":{"repository":{"autoMergeAllowed":true,"mergeCommitAllowed":false,"rebaseMergeAllowed":%s,"squashMergeAllowed":%s,"pullRequest":{"baseRefName":"%s","baseRef":{"branchProtectionRule":{"requiresLinearHistory":true}}}}}}\n' "$allowed" "$allowed" "$(cat "$forge/pr-base")" ;;
    "api repos/{owner}/{repo}/branches/"*"/protection")
        if [ -f "$forge/classic-protection-error" ]; then
            cat "$forge/classic-protection-error" >&2
            exit 1
        fi
        if [ -f "$forge/classic-protection" ]; then
            cat "$forge/classic-protection"
            exit
        fi
        echo 'gh: Branch not protected (HTTP 404)' >&2
        exit 1 ;;
    "api repos/{owner}/{repo}/rules/branches/"*)
        if [ -f "$forge/required-rules-error" ]; then
            cat "$forge/required-rules-error" >&2
            exit 1
        fi
        if [ -f "$forge/required-rules" ]; then
            cat "$forge/required-rules"
        else
            echo '[]'
        fi ;;
    "api repos/{owner}/{repo}/commits/"*"/check-runs"*)
        # A planted commit answers for itself once a test serves base checks:
        # `checks-from-<n>.json`, or its jobs listing.
        sha=${2#*/commits/}
        sha=${sha%%/*}
        if [ -f "$forge/serve-base-checks" ] && [ -f "$forge/commit-ci/$sha/jobs.json" ]; then
            ci_read "${2%%\?*}"
            printf '%s %s\n' "$(cat "$forge/reads" 2>/dev/null || echo 0)" "$2" >> "$forge/check-runs-queries"
            dir="$forge/commit-ci/$sha"
            answer=$(staged_answer "$dir" checks "$(staged_answer "$dir" jobs "$dir/jobs.json")")
            raw=$(python3 - "$sha" "$2" "$answer" <<'PYCHECKS'
import json, sys, urllib.parse
sha, endpoint, path = sys.argv[1], sys.argv[2], sys.argv[3]
with open(path, encoding="utf-8") as handle:
    data = json.load(handle)
query = urllib.parse.parse_qs(urllib.parse.urlsplit(endpoint).query)
check_name = query.get("check_name", [None])[0]
per_page = int(query.get("per_page", ["30"])[0])
page = int(query.get("page", ["1"])[0])
jobs = [
    {
        "id": job.get("id"),
        "name": job.get("name"),
        "status": job.get("status"),
        "conclusion": job.get("conclusion"),
        "head_sha": sha,
    }
    for job in data.get("jobs", [])
]
if check_name is not None:
    jobs = [job for job in jobs if job.get("name") == check_name]
    total = len(jobs)
else:
    total = data.get("total_count", len(jobs))
start = max(page - 1, 0) * per_page
print(json.dumps({"total_count": total, "check_runs": jobs[start:start + per_page]}))
PYCHECKS
)
            jq_expr=""
            previous=""
            for arg in "$@"; do
                if [ "$previous" = --jq ]; then jq_expr="$arg"; break; fi
                previous=$arg
            done
            if [ -n "$jq_expr" ]; then
                printf '%s\n' "$raw" | jq -c "$jq_expr"
            else
                printf '%s\n' "$raw"
            fi
            exit
        fi
        if [ -f "$forge/stale-check-runs-pending" ]; then
            reported_head=$(cat "$forge/stale-check-runs-head")
            printf '{"total_count":1,"check_runs":[{"id":1,"name":"test","head_sha":"%s","status":"in_progress","conclusion":null}]}\n' "$reported_head"
            exit
        fi
        if [ -s "$forge/status-faults" ] && [ "$(cat "$forge/status-faults")" -gt 0 ]; then
            printf '%s\n' "$(( $(cat "$forge/status-faults") - 1 ))" > "$forge/status-faults"
            cat "$forge/status-fault-stderr" >&2
            exit 1
        fi
        next_read=$(( $(cat "$forge/reads" 2>/dev/null || echo 0) + 1 ))
        observed=$(sed -n "${next_read}p" "$forge/checks")
        [ -n "$observed" ] || observed=$(tail -n 1 "$forge/checks")
        reported_head=$(head_sha)
        if [ -f "$forge/stale-check-runs-head" ]; then
            reported_head=$(cat "$forge/stale-check-runs-head")
        fi
        if [ -f "$forge/merged" ]; then
            printf '{"total_count":1,"check_runs":[{"id":1,"name":"test","head_sha":"%s","status":"completed","conclusion":"success"}]}\n' "$reported_head"
            exit
        fi
        case "$observed" in
            pending|merge_pending)
                printf '%s\n' "$next_read" > "$forge/reads"
                printf '{"total_count":1,"check_runs":[{"id":1,"name":"test","head_sha":"%s","status":"in_progress","conclusion":null}]}\n' "$reported_head" ;;
            mixed_pending)
                printf '%s\n' "$next_read" > "$forge/reads"
                printf '{"total_count":2,"check_runs":[{"id":1,"name":"test","head_sha":"%s","status":"in_progress","conclusion":null},{"id":2,"name":"coverage","head_sha":"%s","status":"completed","conclusion":"failure"}]}\n' "$reported_head" "$reported_head" ;;
            mixed_failure)
                printf '{"total_count":2,"check_runs":[{"id":1,"name":"test","head_sha":"%s","status":"completed","conclusion":"failure"},{"id":2,"name":"coverage","head_sha":"%s","status":"completed","conclusion":"failure"}]}\n' "$reported_head" "$reported_head" ;;
            mixed_success)
                printf '{"total_count":2,"check_runs":[{"id":1,"name":"test","head_sha":"%s","status":"completed","conclusion":"success"},{"id":2,"name":"coverage","head_sha":"%s","status":"completed","conclusion":"failure"}]}\n' "$reported_head" "$reported_head" ;;
            paired_pending)
                printf '{"total_count":2,"check_runs":[{"id":1,"name":"test","head_sha":"%s","status":"completed","conclusion":"failure"},{"id":2,"name":"lint","head_sha":"%s","status":"in_progress","conclusion":null}]}\n' "$reported_head" "$reported_head" ;;
            failure|dirty_failure|clean_failure|unstable_failure)
                printf '{"total_count":1,"check_runs":[{"id":1,"name":"test","head_sha":"%s","status":"completed","conclusion":"failure"}]}\n' "$reported_head" ;;
            skipped|neutral)
                printf '{"total_count":1,"check_runs":[{"id":1,"name":"test","head_sha":"%s","status":"completed","conclusion":"%s"}]}\n' "$reported_head" "$observed" ;;
            *)
                printf '{"total_count":1,"check_runs":[{"id":1,"name":"test","head_sha":"%s","status":"completed","conclusion":"success"}]}\n' "$reported_head" ;;
        esac ;;
    "api repos/{owner}/{repo}/commits/"*"/status"*)
        if [ -f "$forge/serve-base-checks" ]; then ci_read "${2%%\?*}"; fi
        printf '{"sha":"%s","total_count":0,"statuses":[]}\n' "$(head_sha)" ;;
    "api repos/{owner}/{repo}/actions/runs"*)
        if [ -f "$forge/serve-base-checks" ]; then ci_read "${2%%\?*}"; fi
        echo '{"total_count":0,"workflow_runs":[]}' ;;
    "api repos/{owner}/{repo}/pulls/42/merge") merge "$@" ;;
    "api --method") commit_ci_api "$@" ;;
    "run view") commit_ci_log "$@" ;;
    *) echo "fake gh: unsupported call: $*" >&2; exit 2 ;;
esac

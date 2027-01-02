#!/bin/sh
# Deterministic authenticated provider for isolated public-boundary regressions.
set -eu
# A loaded host holds the first exec of a newly written provider, queued
# behind every other new image (ORB-15293). Fixtures prime that assessment
# with this sentinel before any timed read. It must not touch forge state.
if [ "${1:-}" = __prime__ ]; then
    exit 0
fi
forge='__FORGE__'
remote=$(cat "$forge/remote")
slug=$(cat "$forge/slug")
branch=$(cat "$forge/pr-head")
base=$(cat "$forge/pr-base")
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
' "$remote" "$base"
        exit ;;
    esac
fi
printf '%s\n' "$*" >> "$forge/calls"
# The quota guard's free probe, answered only when a fixture names capacity.
if [ "$*" = "api rate_limit" ] && [ -f "$forge/merge-quota-limit" ]; then
    cat "$forge/merge-quota-limit"; exit
fi
# One injected provider failure: the fault-nth (default first) command
# naming fault-match. fault-repeat keeps failing subsequent matching calls
# to exercise retry exhaustion before observation recovery.
if [ -f "$forge/fault-match" ] && { [ ! -f "$forge/fault-hit" ] || [ -f "$forge/fault-repeat" ]; }; then
    case "$*" in *"$(cat "$forge/fault-match")"*)
        seen=$(($(cat "$forge/fault-seen" 2>/dev/null || echo 0) + 1))
        echo "$seen" > "$forge/fault-seen"
        if [ "$seen" -ge "$(cat "$forge/fault-nth" 2>/dev/null || echo 1)" ]; then
            touch "$forge/fault-hit"; cat "$forge/fault-stderr" >&2; exit 1
        fi ;;
    esac
fi
head=$(git --git-dir="$remote" rev-parse "refs/heads/$branch")
base_sha=$(git --git-dir="$remote" rev-parse "refs/heads/$base")
repo="{\"id\":500,\"full_name\":\"$slug\",\"url\":\"https://api.github.com/repos/$slug\"}"
rollup='{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS","isRequired":false}'
checks="{\"id\":1,\"name\":\"test\",\"head_sha\":\"$head\",\"app\":{\"id\":900},\"check_suite\":{\"id\":800},\"status\":\"completed\",\"conclusion\":\"success\"}"
state=OPEN
merge_state=BLOCKED
merged_at=null
merge_commit=null
if [ -f "$forge/base-applied" ]; then
    merge_state=CLEAN
    rollup="$rollup,"'{"__typename":"CheckRun","name":"Protected (rust)","status":"COMPLETED","conclusion":"SUCCESS","isRequired":true,"checkSuite":{"app":{"databaseId":900},"workflowRun":null}}'
    checks="$checks,{\"id\":2,\"name\":\"Protected (rust)\",\"head_sha\":\"$head\",\"app\":{\"id\":900},\"check_suite\":{\"id\":800},\"status\":\"completed\",\"conclusion\":\"success\"}"
fi
check_count=$([ -f "$forge/base-applied" ] && echo 2 || echo 1)
if [ -f "$forge/pending-before-emission" ]; then
    rollup="$rollup,"'{"__typename":"CheckRun","name":"Protected (rust)","status":"IN_PROGRESS","conclusion":"","isRequired":true}'
fi
# ci.yml's full-mode run: the change-scope job succeeds and the docs-only job
# reports skipped under its unchanged name.
if [ -f "$forge/scope-checks" ]; then
    checks="$checks,{\"id\":3,\"name\":\"Change scope\",\"head_sha\":\"$head\",\"app\":{\"id\":900},\"check_suite\":{\"id\":800},\"status\":\"completed\",\"conclusion\":\"success\"}"
    checks="$checks,{\"id\":4,\"name\":\"Docs guards\",\"head_sha\":\"$head\",\"app\":{\"id\":900},\"check_suite\":{\"id\":800},\"status\":\"completed\",\"conclusion\":\"skipped\"}"
    check_count=$((check_count + 2))
fi
if [ -f "$forge/gates-pending" ] && [ -f "$forge/base-applied" ]; then
    merge_state=BLOCKED
    rollup=$(printf '%s' "$rollup" | sed 's/"Protected (rust)","status":"COMPLETED","conclusion":"SUCCESS"/"Protected (rust)","status":"IN_PROGRESS","conclusion":""/')
    checks=$(printf '%s' "$checks" | sed 's/"name":"Protected (rust)"/"name":"Not emitted"/')
fi
# Every required check has passed, but the provider merge state still reads
# BLOCKED: its mergeability has not refreshed yet.
if [ -f "$forge/blocked-lag" ] && [ -f "$forge/base-applied" ]; then
    merge_state=BLOCKED
fi
# The policy-required check is running: the PR rollup and the check-runs API
# show it in progress, but the required-checks GraphQL read has not reported
# it as required yet (its nodes below carry only the non-required check).
if [ -f "$forge/required-pending-unreported" ] && [ -f "$forge/base-applied" ]; then
    merge_state=BLOCKED
    rollup=$(printf '%s' "$rollup" | sed 's/"Protected (rust)","status":"COMPLETED","conclusion":"SUCCESS"/"Protected (rust)","status":"IN_PROGRESS","conclusion":""/')
    checks="{\"id\":1,\"name\":\"test\",\"head_sha\":\"$head\",\"app\":{\"id\":900},\"check_suite\":{\"id\":800},\"status\":\"completed\",\"conclusion\":\"success\"},{\"id\":2,\"name\":\"Protected (rust)\",\"head_sha\":\"$head\",\"app\":{\"id\":900},\"check_suite\":{\"id\":800},\"status\":\"in_progress\",\"conclusion\":null}"
    check_count=2
fi
if [ -f "$forge/required-failed-unreported" ] && [ -f "$forge/base-applied" ]; then
    merge_state=BLOCKED
    rollup=$(printf '%s' "$rollup" | sed 's/"Protected (rust)","status":"COMPLETED","conclusion":"SUCCESS"/"Protected (rust)","status":"IN_PROGRESS","conclusion":""/')
    checks="{\"id\":1,\"name\":\"test\",\"head_sha\":\"$head\",\"app\":{\"id\":900},\"check_suite\":{\"id\":800},\"status\":\"completed\",\"conclusion\":\"success\"},{\"id\":2,\"name\":\"Protected (rust)\",\"head_sha\":\"$head\",\"app\":{\"id\":900},\"check_suite\":{\"id\":800},\"status\":\"completed\",\"conclusion\":\"failure\"}"
    check_count=2
fi
if [ -f "$forge/clean-missing" ] && [ -f "$forge/base-applied" ]; then
    checks=$(printf '%s' "$checks" | sed 's/"name":"Protected (rust)"/"name":"Not emitted"/')
fi
# A docs-only head: the required check concluded skipped, which branch
# protection accepts. `failed-history` names the checks that failed on this
# head before; the required-check read reports history only with that file.
if [ -f "$forge/required-skipped" ]; then
    rollup=$(printf '%s' "$rollup" | sed 's/"Protected (rust)","status":"COMPLETED","conclusion":"SUCCESS"/"Protected (rust)","status":"COMPLETED","conclusion":"SKIPPED"/')
    checks=$(printf '%s' "$checks" | sed 's/"name":"Protected (rust)",\(.*\)"conclusion":"success"}/"name":"Protected (rust)",\1"conclusion":"skipped"}/')
fi
history=''
if [ -f "$forge/failed-history" ]; then
    history=$(sed 's/.*/{"name":"&"}/' "$forge/failed-history" | paste -sd, -)
    history=',"checkSuites":{"pageInfo":{"hasNextPage":false},"nodes":[{"app":{"databaseId":900},"workflowRun":null,"checkRuns":{"pageInfo":{"hasNextPage":false},"nodes":['"$history"']}}]}'
fi
if [ -f "$forge/legacy-state" ]; then
    rollup="$rollup,"'{"__typename":"StatusContext","context":"external-ci","state":"SUCCESS","isRequired":true}'
fi
[ ! -f "$forge/closed" ] || state=CLOSED
if [ -f "$forge/merged" ]; then
    state=MERGED; merge_state=UNKNOWN
    merged_at='"2026-10-15T08:00:00Z"'
    merge_commit="{\"oid\":\"$(cat "$forge/merged")\"}"
fi
review=''
[ ! -f "$forge/review-approved" ] || review=APPROVED
[ ! -f "$forge/review" ] || review=REVIEW_REQUIRED
if [ -f "$forge/auth" ] && [ "$1" = api ]; then echo 'HTTP 403 forbidden' >&2; exit 1; fi
[ ! -f "$forge/review-required" ] || review=REVIEW_REQUIRED
review_json="\"$review\""
[ ! -f "$forge/review-raw" ] || review_json=$(cat "$forge/review-raw")
gql_rollup=$rollup
if [ -f "$forge/required-pending-unreported" ] || [ -f "$forge/required-failed-unreported" ]; then
    gql_rollup='{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS","isRequired":false}'
fi
# `omit-rollup` (or `merged-omit-rollup`, once merged): the view carries no
# check rollup, as GitHub's does when its executor drops it, so status reads
# fetch the rollup apart.
rollup_field="\"statusCheckRollup\":[$rollup],"
if [ -f "$forge/omit-rollup" ] || { [ -f "$forge/merged-omit-rollup" ] && [ -f "$forge/merged" ]; }; then
    rollup_field=''
fi
case "$1 ${2:-}" in
    'pr view')
        if [ -f "$forge/review-missing" ]; then
            printf '{"number":42,"author":{"login":"fixture"},"state":"%s","isDraft":false,"mergedAt":%s,"mergeable":"MERGEABLE","mergeStateStatus":"%s",%s"headRefName":"%s","headRefOid":"%s","baseRefName":"%s","mergeCommit":%s,"url":"https://github.com/%s/pull/42"}\n' "$state" "$merged_at" "$merge_state" "$rollup_field" "$branch" "$head" "$base" "$merge_commit" "$slug"
        else
            printf '{"number":42,"author":{"login":"fixture"},"state":"%s","isDraft":false,"mergedAt":%s,"mergeable":"MERGEABLE","mergeStateStatus":"%s","reviewDecision":%s,%s"headRefName":"%s","headRefOid":"%s","baseRefName":"%s","mergeCommit":%s,"url":"https://github.com/%s/pull/42"}\n' "$state" "$merged_at" "$merge_state" "$review_json" "$rollup_field" "$branch" "$head" "$base" "$merge_commit" "$slug"
        fi ;;
    # [ORB-23812] A check re-trigger closes and reopens the pull request;
    # `checks-on-reopen` makes the reopened head report its required check.
    'pr close')
        printf 'close\n' >> "$forge/mutations"
        touch "$forge/closed" ;;
    'pr reopen')
        printf 'reopen\n' >> "$forge/mutations"
        rm -f "$forge/closed"
        [ ! -f "$forge/checks-on-reopen" ] || touch "$forge/base-applied" ;;
    'repo view') printf '{"nameWithOwner":"%s"}\n' "$slug" ;;
    'api graphql')
        case "$*" in
            *requiredStatusChecks*)
                if [ -f "$forge/policy-unreadable" ]; then echo '{"errors":[{"message":"unavailable"}]}'; exit; fi
                if [ -f "$forge/policy-no-rule" ]; then printf '{"data":{"repository":{"pullRequest":{"headRefOid":"%s","baseRefName":"%s","reviewDecision":null,"baseRef":{"branchProtectionRule":null}}}}}\n' "$head" "$base"; exit; fi
                printf '{"data":{"repository":{"pullRequest":{"headRefOid":"%s","baseRefName":"%s","reviewDecision":null,"baseRef":{"branchProtectionRule":{"id":"RULE-1","requiredStatusChecks":[]}}}}}}\n' "$head" "$base" ;;
            *statusCheckRollup*)
                if [ -f "$forge/required-rollup-truncated" ]; then printf '{"data":{"repository":{"pullRequest":{"headRefOid":"%s","commits":{"nodes":[{"commit":{"oid":"%s","statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":true},"nodes":[]}}}}]}}}}}\n' "$head" "$head"; exit; fi
                printf '{"data":{"repository":{"pullRequest":{"headRefOid":"%s","commits":{"nodes":[{"commit":{"oid":"%s","statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":false},"nodes":[%s]}}%s}}]}}}}}\n' "$head" "$head" "$gql_rollup" "$history" ;;
            *merge*|*Merge*) echo '{"data":{"repository":{"nameWithOwner":"'"$slug"'","mergeCommitAllowed":true,"squashMergeAllowed":true,"rebaseMergeAllowed":false,"autoMergeAllowed":false,"pullRequest":{"baseRefName":"'"$base"'","baseRef":{"branchProtectionRule":{"requiresLinearHistory":false}}}}}}' ;;
            *) echo "unknown graphql $*" >&2; exit 2 ;;
        esac ;;
    'api repos/{owner}/{repo}')
        # One controlled read delay, never synthetic host load. The former
        # one-second allowance timed out here before reservation or mutation.
        if [ -f "$forge/delay-read" ] && [ ! -f "$forge/read-delay-entered" ]; then
            touch "$forge/read-delay-entered"
            sleep 2
            touch "$forge/read-delay-finished"
        fi
        printf '%s\n' "$repo" ;;
    'api repos/{owner}/{repo}/pulls/42')
        if [ -f "$forge/changed_head" ]; then head=$(printf '%040d' 1); fi
        printf '{"number":42,"state":"open","merged":false,"head":{"sha":"%s","ref":"%s","repo":%s},"base":{"sha":"%s","ref":"%s","repo":%s}}\n' "$head" "$branch" "$repo" "$base_sha" "$base" "$repo" ;;
    'api repos/{owner}/{repo}/actions/workflows?per_page=100')
        if [ -f "$forge/truncated" ]; then echo '{"total_count":2,"workflows":[]}'; exit; fi
        if [ -f "$forge/website-workflow" ]; then
            echo '{"total_count":2,"workflows":[{"id":600,"path":".github/workflows/ci.yml","state":"active"},{"id":601,"path":".github/workflows/site #?%.yml","state":"active"}]}'; exit
        fi
        if [ -f "$forge/macos-workflow" ]; then
            echo '{"total_count":2,"workflows":[{"id":600,"path":".github/workflows/ci.yml","state":"active"},{"id":601,"path":".github/workflows/ci-macos.yml","state":"active"}]}'; exit
        fi
        echo '{"total_count":1,"workflows":[{"id":600,"path":".github/workflows/ci.yml","state":"active"}]}' ;;
    'api apps/github-actions') echo '{"id":900,"slug":"github-actions"}' ;;
    'api repos/{owner}/{repo}/pulls/42/update-branch')
        if [ ! -f "$forge/base-reserved" ]; then
            # Real owner fixtures require the journal's persisted event, not a
            # test-host marker. This reads state the public operation wrote.
            [ -f "$forge/owner-events" ] && grep -q '"type":"pr_base_update_reserved"' "$(cat "$forge/owner-events")" || { echo 'no durable reservation' >&2; exit 1; }
        fi
        case "$*" in *"expected_head_sha=$head") ;; *) echo 'head lease' >&2; exit 1 ;; esac
        printf 'update\n' >> "$forge/mutations"
        [ ! -f "$forge/no-apply" ] || exit 1
        tree=$(git --git-dir="$remote" merge-tree --write-tree "$head" "$base_sha")
        updated=$(git --git-dir="$remote" commit-tree "$tree" -p "$head" -p "$base_sha" -m 'Provider base update')
        git --git-dir="$remote" update-ref "refs/heads/$branch" "$updated" "$head"
        touch "$forge/base-applied"
        if [ -f "$forge/foreign-after" ]; then
            foreign=$(git --git-dir="$remote" commit-tree "$tree" -p "$updated" -m 'Foreign source head')
            git --git-dir="$remote" update-ref "refs/heads/$branch" "$foreign" "$updated"
        fi
        [ ! -f "$forge/lost-reply" ] || exit 1
        echo '{}' ;;
    'api repos/{owner}/{repo}/pulls/42/merge')
        [ -f "$forge/base-applied" ] && [ ! -f "$forge/gates-pending" ] && [ ! -f "$forge/blocked-lag" ] || { echo 'merge before checks' >&2; exit 1; }
        case "$*" in *"sha=$head"*) ;; *) echo 'merge lease' >&2; exit 1 ;; esac
        printf 'merge\n' >> "$forge/mutations"
        # `accepted-unread`: the provider accepts the merge, yet the pull request
        # keeps reading open and the base does not move.
        if [ -f "$forge/accepted-unread" ]; then printf '{"sha":"%s","merged":true,"message":"merged"}\n' "$head"; exit 0; fi
        tree=$(git --git-dir="$remote" rev-parse "$head^{tree}")
        landed=$(git --git-dir="$remote" commit-tree "$tree" -p "$base_sha" -m 'Squash PR 42')
        git --git-dir="$remote" update-ref "refs/heads/$base" "$landed" "$base_sha"
        printf '%s\n' "$landed" > "$forge/merged"
        printf '{"sha":"%s","merged":true,"message":"merged"}\n' "$landed" ;;
    'api '*)
        case "$2" in
            *'/rules/branches/'*)
                if [ -f "$forge/unreadable-integration" ]; then
                    seen=$(($(cat "$forge/integration-reads" 2>/dev/null || echo 0) + 1))
                    echo "$seen" > "$forge/integration-reads"
                    if [ "$seen" -ge "$(cat "$forge/unreadable-integration")" ] && { [ ! -f "$forge/integration-hit" ] || [ -f "$forge/integration-repeat" ]; }; then
                        touch "$forge/integration-hit"
                        # A garbled body is transient; a rule shape the reader rejects is not [ORB-25870].
                        echo 'unavailable'; exit
                    fi
                fi
                if [ -f "$forge/policy-empty" ] || [ -f "$forge/policy-no-rule" ]; then echo '[]'; exit; fi
                if [ -f "$forge/legacy-extra" ]; then
                    echo '[{"type":"required_status_checks","ruleset_id":55,"ruleset_source":"orbit/test","ruleset_source_type":"Repository","parameters":{"required_status_checks":[{"context":"Protected (rust)","integration_id":900},{"context":"external-ci","integration_id":null}]}}]'; exit
                fi
                if [ -f "$forge/legacy-substitute" ]; then
                    echo '[{"type":"required_status_checks","ruleset_id":55,"ruleset_source":"orbit/test","ruleset_source_type":"Repository","parameters":{"required_status_checks":[{"context":"Protected (rust)","integration_id":null}]}}]'; exit
                fi
                if [ -f "$forge/legacy-state" ]; then
                    integration=null
                    [ ! -f "$forge/legacy-app-bound" ] || integration=900
                    printf '[{"type":"required_status_checks","ruleset_id":55,"ruleset_source":"%s","ruleset_source_type":"Repository","parameters":{"required_status_checks":[{"context":"external-ci","integration_id":%s}]}}]\n' "$slug" "$integration"; exit
                fi
                if [ -f "$forge/policy-after" ] && [ -f "$forge/base-applied" ]; then echo '[{"type":"required_status_checks","ruleset_id":56,"ruleset_source":"orbit/test","ruleset_source_type":"Repository","parameters":{"required_status_checks":[{"context":"Protected (rust)","integration_id":900}]}}]'; exit; fi
                if [ -f "$forge/foreign_app" ]; then echo '[{"type":"required_status_checks","ruleset_id":55,"ruleset_source":"orbit/test","ruleset_source_type":"Repository","parameters":{"required_status_checks":[{"context":"Protected (rust)","integration_id":901}]}}]'; exit; fi
                # Policy changes once the update is durably reserved, however
                # many current-gates reads preceded the emission evidence.
                if [ -f "$forge/changed_policy" ] && [ -f "$forge/base-reserved" ]; then
                    echo '[{"type":"required_status_checks","ruleset_id":56,"ruleset_source":"orbit/test","ruleset_source_type":"Repository","parameters":{"required_status_checks":[{"context":"Protected (rust)","integration_id":900}]}}]'; exit
                fi
                echo '[{"type":"required_status_checks","ruleset_id":55,"ruleset_source":"'"$slug"'","ruleset_source_type":"Repository","parameters":{"required_status_checks":[{"context":"Protected (rust)","integration_id":900}]}}]' ;;
            *'/check-runs?'*)
                if [ -f "$forge/unreadable-after" ] && [ -f "$forge/base-applied" ]; then echo '{"total_count":3,"check_runs":[]}'; exit; fi
                if [ -f "$forge/legacy-shadow-pending" ]; then checks=$(printf '%s' "$checks" | sed 's/"name":"Protected (rust)"/"name":"external-ci"/;s/"status":"completed"/"status":"in_progress"/g'); fi
                if [ -f "$forge/legacy-substitute" ] && [ -f "$forge/base-applied" ]; then checks=$(printf '%s' "$checks" | sed 's/"name":"Protected (rust)"/"name":"Not emitted"/'); fi
                if [ -f "$forge/macos-workflow" ]; then
                    checks="$checks,{\"id\":5,\"name\":\"macOS Clippy (informational)\",\"head_sha\":\"$head\",\"app\":{\"id\":900},\"check_suite\":{\"id\":801},\"status\":\"completed\",\"conclusion\":\"skipped\"},{\"id\":6,\"name\":\"macOS Sandbox\",\"head_sha\":\"$head\",\"app\":{\"id\":900},\"check_suite\":{\"id\":801},\"status\":\"completed\",\"conclusion\":\"skipped\"}"
                    check_count=$((check_count + 2))
                fi
                printf '{"total_count":%s,"check_runs":[%s]}\n' "$check_count" "$checks" ;;
            *'/status?'*)
                status_head=$head; status_repo=$repo; statuses=''; count=0
                if [ -f "$forge/legacy-state" ]; then
                    status_state=$(cat "$forge/legacy-state")
                    row_head=$head; row_slug=$slug; row_host=https://api.github.com
                    [ ! -f "$forge/legacy-wrong-head" ] || status_head=$(printf '%040d' 1)
                    [ ! -f "$forge/legacy-foreign" ] || status_repo='{"id":501,"full_name":"foreign/repo"}'
                    [ ! -f "$forge/legacy-wrong-row" ] || row_head=$(printf '%040d' 1)
                    [ ! -f "$forge/legacy-foreign-row" ] || row_slug=foreign/repo
                    [ ! -f "$forge/legacy-foreign-host" ] || row_host=https://foreign.invalid
                    statuses="{\"id\":10,\"context\":\"external-ci\",\"state\":\"$status_state\",\"url\":\"$row_host/repos/$row_slug/statuses/$row_head\"}"
                    count=1
                fi
                if [ -f "$forge/legacy-substitute" ] && [ -f "$forge/base-applied" ]; then
                    statuses="{\"id\":10,\"context\":\"Protected (rust)\",\"state\":\"success\",\"url\":\"https://api.github.com/repos/$slug/statuses/$head\"}"
                    count=1
                fi
                printf '{"sha":"%s","repository":%s,"total_count":%s,"statuses":[%s]}\n' "$status_head" "$status_repo" "$count" "$statuses" ;;

            *'/actions/runs?'*|*'/actions/runs/700'|*'/actions/runs/701')
                if [ -f "$forge/no-runs" ]; then echo '{"total_count":0,"workflow_runs":[]}'; exit; fi
                old_base=$(cat "$forge/old-base")
                ci_conclusion=success
                [ ! -f "$forge/ci-run-skipped" ] || ci_conclusion=skipped
                run="{\"id\":700,\"run_attempt\":1,\"workflow_id\":600,\"check_suite_id\":800,\"path\":\".github/workflows/ci.yml\",\"head_sha\":\"$head\",\"head_branch\":\"$branch\",\"repository\":$repo,\"head_repository\":$repo,\"event\":\"pull_request\",\"actor\":{\"id\":123,\"login\":\"owner\"},\"status\":\"completed\",\"conclusion\":\"$ci_conclusion\",\"pull_requests\":[{\"number\":42,\"head\":{\"sha\":\"$head\"},\"base\":{\"sha\":\"$old_base\",\"ref\":\"$base\",\"repo\":$repo}}]}"
                if [ -f "$forge/push" ]; then run=$(printf '%s' "$run" | sed 's/"event":"pull_request"/"event":"push"/'); fi
                if [ -f "$forge/workflow-run-status" ]; then
                    run_status=$(tr -d '\n' < "$forge/workflow-run-status")
                    run=$(printf '%s' "$run" | sed "s/\"status\":\"completed\",\"conclusion\":\"$ci_conclusion\"/\"status\":\"${run_status}\",\"conclusion\":null/")
                fi
                mac_run="{\"id\":701,\"run_attempt\":1,\"workflow_id\":601,\"check_suite_id\":801,\"path\":\".github/workflows/ci-macos.yml\",\"head_sha\":\"$head\",\"head_branch\":\"$branch\",\"repository\":$repo,\"head_repository\":$repo,\"event\":\"pull_request\",\"actor\":{\"id\":123,\"login\":\"owner\"},\"status\":\"completed\",\"conclusion\":\"skipped\",\"pull_requests\":[{\"number\":42,\"head\":{\"sha\":\"$head\"},\"base\":{\"sha\":\"$old_base\",\"ref\":\"$base\",\"repo\":$repo}}]}"
                case "$2" in
                    *'/700') printf '%s\n' "$run" ;;
                    *'/701') printf '%s\n' "$mac_run" ;;
                    *)
                        if [ -f "$forge/macos-run-only" ]; then
                            printf '{"total_count":1,"workflow_runs":[%s]}\n' "$mac_run"
                        elif [ -f "$forge/macos-workflow" ]; then
                            printf '{"total_count":2,"workflow_runs":[%s,%s]}\n' "$run" "$mac_run"
                        else
                            printf '{"total_count":1,"workflow_runs":[%s]}\n' "$run"
                        fi ;;
                esac ;;
            *'/actions/workflows/600') echo '{"id":600,"path":".github/workflows/ci.yml"}' ;;
            *'/actions/workflows/601') echo '{"id":601,"path":".github/workflows/ci-macos.yml"}' ;;
            *'/check-suites/800') printf '{"id":800,"head_sha":"%s","repository":%s,"app":{"id":900,"slug":"github-actions"}}\n' "$head" "$repo" ;;
            *'/check-suites/801') printf '{"id":801,"head_sha":"%s","repository":%s,"app":{"id":900,"slug":"github-actions"}}\n' "$head" "$repo" ;;
            *'/rulesets/'*)
                id=${2##*/}
                if [ -f "$forge/revision-after" ] && [ -f "$forge/base-applied" ]; then printf '{"id":%s,"updated_at":"2026-10-15T01:00:00Z","enforcement":"active"}\n' "$id"; exit; fi
                printf '{"id":%s,"updated_at":"2026-10-15T00:00:00Z","enforcement":"active"}\n' "$id" ;;

            *'/contents/'*)
                path=${2#*'/contents/'}; ref=${path#*'?ref='}; path=${path%'?ref='*}
                if [ "$path" = '.github/workflows/site%20%23%3F%25.yml' ]; then path='.github/workflows/site #?%.yml'; fi
                blob=$(git --git-dir="$remote" rev-parse "$ref:$path")
                size=$(git --git-dir="$remote" cat-file -s "$blob")
                [ ! -f "$forge/source-truncated" ] || size=$((size+1))
                printf '{"type":"file","path":"%s","sha":"%s","size":%s}\n' "$path" "$blob" "$size" ;;
            *'/protection'*) echo 'gh: Branch not protected (HTTP 404)' >&2; exit 1 ;;
            *) echo "unknown api $*" >&2; exit 2 ;;
        esac ;;
    *) echo "unknown provider command $*" >&2; exit 2 ;;
esac

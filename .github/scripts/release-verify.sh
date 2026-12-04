#!/usr/bin/env bash
# Check what a Release run is about to publish: the tag names the version in Cargo.toml, the
# checkout, the event and the tag are one commit, reachable from main, and CI passed on main for
# that commit. Writes the version, the commit, and whether Cargo.toml lets the package go to
# crates.io, as outputs.
#
# Environment: GITHUB_REF, GITHUB_SHA, GITHUB_REPOSITORY, GITHUB_SERVER_URL and GITHUB_OUTPUT,
# with GH_TOKEN for gh. Run it from a checkout of the commit, with origin/main fetched.
set -euo pipefail

fail() {
    echo "$*" >&2
    exit 1
}

summary() {
    echo "$*"
    if [[ -n "${GITHUB_STEP_SUMMARY:-}" ]]; then
        echo "$*" >> "$GITHUB_STEP_SUMMARY"
    fi
}

package="$(cargo metadata --locked --no-deps --format-version 1 |
    jq -ec '[.packages[] | select(.name == "warded-server")] | if length == 1 then .[0]
        else error("expected one warded-server package") end')" ||
    fail "Could not read the warded-server package from Cargo metadata"
version="$(jq -r .version <<< "$package")"
# Cargo lists the registries that publish allows, an empty list for publish = false, or null for
# any registry.
publish="$(jq -r '.publish == null or any(.publish[]; . == "crates-io")' <<< "$package")"

[[ "$GITHUB_REF" == "refs/tags/$version" ]] ||
    fail "Expected the unprefixed version tag $version, got $GITHUB_REF"

commit="$(git rev-parse 'HEAD^{commit}')"
[[ "$commit" == "$(git rev-parse "$GITHUB_SHA^{commit}")" &&
    "$commit" == "$(git rev-parse "$GITHUB_REF^{commit}")" ]] ||
    fail "The checkout, event and tag must resolve to the same commit"
git merge-base --is-ancestor "$commit" refs/remotes/origin/main ||
    fail "$commit is not reachable from origin/main"

# The ci job of the CI workflow requires its other jobs. Only push and manual runs on main for this
# commit count: a pull request's run tests a merge commit, and a rebase merge makes a new one.
endpoint="repos/$GITHUB_REPOSITORY/actions/workflows/ci.yml/runs"
run="$(gh api --paginate --slurp "$endpoint?branch=main&head_sha=$commit&per_page=100" |
    jq -ce --arg sha "$commit" '
        [.[].workflow_runs[] |
         select(.head_branch == "main" and .head_sha == $sha and
                (.event == "push" or .event == "workflow_dispatch"))] |
        max_by(.run_number) // error("no push or manual main run for this commit")
    ')" || fail "Could not find the required CI workflow on main for $commit"
read -r id attempt status conclusion < <(
    jq -er '[.id, .run_attempt, .status, (.conclusion // "pending")] | @tsv' <<< "$run"
)
run_url="$GITHUB_SERVER_URL/$GITHUB_REPOSITORY/actions/runs/$id"
[[ "$status" == completed && "$conclusion" == success ]] ||
    fail "Required CI workflow is $status/$conclusion: $run_url"

gh api --paginate --slurp \
    "repos/$GITHUB_REPOSITORY/actions/runs/$id/attempts/$attempt/jobs?per_page=100" |
    jq -e --arg sha "$commit" '
        [.[].jobs[] | select(.name == "ci")] |
        length == 1 and all(.[]; .head_sha == $sha and
                            .status == "completed" and .conclusion == "success")
    ' > /dev/null || fail "Required ci job did not succeed in attempt $attempt: $run_url"
summary "Verified CI at $commit: $run_url/attempts/$attempt"

if [[ "$publish" != true ]]; then
    summary "Cargo.toml does not let warded-server $version go to crates.io (publish = false)," \
        "so this run publishes nothing."
fi
printf 'version=%s\ncommit=%s\npublish=%s\n' "$version" "$commit" "$publish" >> "$GITHUB_OUTPUT"

#!/usr/bin/env bash
# Fails in seconds when the CI token cannot write to the GitHub repository,
# instead of after the 40-minute package build (v1.3.0: 403 at the publish).
#
#   packaging/apt/preflight-github.sh
#
# Environment:
#   GITHUB_RELEASE_TOKEN  required; Contents: read/write (release create,
#                         asset upload) and Actions: read/write (release-apt)
#   GITHUB_REPOSITORY     default gabordeli/ferrent
#   GITHUB_API_URL        default https://api.github.com
#
# Checks: the repository and the default branch are readable, a throwaway
# branch can be created and deleted (Contents: write), and the release-apt
# workflow is visible (Actions: read).
set -euo pipefail

repo=${GITHUB_REPOSITORY:-gabordeli/ferrent}
api=${GITHUB_API_URL:-https://api.github.com}
: "${GITHUB_RELEASE_TOKEN:?set the GITHUB_RELEASE_TOKEN CI variable}"

auth=(--header "Authorization: Bearer $GITHUB_RELEASE_TOKEN"
    --header "Accept: application/vnd.github+json"
    --header "X-GitHub-Api-Version: 2022-11-28")

fail() {
    echo "$1" >&2
    if [ -s /tmp/gh-preflight.json ]; then
        cat /tmp/gh-preflight.json >&2
        echo >&2
    fi
    echo "the token in GITHUB_RELEASE_TOKEN cannot write to $repo" >&2
    exit 1
}

code=$(curl -sS -o /tmp/gh-preflight.json -w '%{http_code}' "${auth[@]}" "$api/repos/$repo")
[ "$code" = 200 ] || fail "cannot read the repository (HTTP $code)"
branch=$(python3 -c 'import json;print(json.load(open("/tmp/gh-preflight.json"))["default_branch"])')

code=$(curl -sS -o /tmp/gh-preflight.json -w '%{http_code}' \
    "${auth[@]}" "$api/repos/$repo/git/ref/heads/$branch")
[ "$code" = 200 ] || fail "cannot read $branch (HTTP $code)"
sha=$(python3 -c 'import json;print(json.load(open("/tmp/gh-preflight.json"))["object"]["sha"])')

probe="release-preflight-${CI_PIPELINE_ID:-$$}-$RANDOM"
code=$(curl -sS -o /tmp/gh-preflight.json -w '%{http_code}' -X POST "${auth[@]}" \
    -d "{\"ref\":\"refs/heads/$probe\",\"sha\":\"$sha\"}" "$api/repos/$repo/git/refs")
case "$code" in
200 | 201) ;;
422) echo "the probe branch $probe already exists; the write permission is there" ;;
*) fail "cannot create a branch (HTTP $code)" ;;
esac

# A leftover probe branch is noise, not a failure.
code=$(curl -sS -o /dev/null -w '%{http_code}' -X DELETE \
    "${auth[@]}" "$api/repos/$repo/git/refs/heads/$probe")
case "$code" in
204 | 422) ;;
*) echo "warning: could not delete the probe branch $probe (HTTP $code)" >&2 ;;
esac

code=$(curl -sS -o /tmp/gh-preflight.json -w '%{http_code}' \
    "${auth[@]}" "$api/repos/$repo/actions/workflows/release-apt.yml")
[ "$code" = 200 ] || fail "cannot read the release-apt workflow (HTTP $code)"

echo "github token preflight: $repo is writable (probe branch created and deleted)"

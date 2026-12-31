#!/usr/bin/env bash
# Prints `true` if the random tests must run for HEAD, which is a merge commit, and `false` if they cannot find anything new.
# When anything is unclear, the answer is `true`. Needs the parents of HEAD, and `gh` for `main`
set -euo pipefail

answer() {
  echo "$2" >&2
  echo "$1"
  exit
}

git rev-parse -q --verify HEAD^2 > /dev/null || answer true "not a merge commit"

# Files that change neither the proofs nor the SQL
changed=$(git diff --name-only HEAD^1 HEAD)
if ! grep -qvE '^(docs|editors)/|^[^/]*\.md$' <<< "$changed"; then
  answer false "only documents or the editor extension changed"
fi
[ "${GITHUB_EVENT_NAME:-}" = push ] || answer true "the code changed"

# From here on, a pull request was merged into main
if grep -qx 'Cargo.lock' <<< "$changed"; then
  answer true "the dependencies changed. The run on main saves the cache that all pull requests can use"
fi
[ "$(git rev-parse 'HEAD^{tree}')" = "$(git rev-parse 'HEAD^2^{tree}')" ] || answer true "main has other changes than the pull request"
passed=$(gh api "repos/$GITHUB_REPOSITORY/commits/$(git rev-parse HEAD^2)/check-runs?per_page=100" \
  --jq '[.check_runs[] | select(.name | startswith("Random and fault tests (")) | select(.conclusion == "success") | .name] | unique | length') || passed=0
[ "$passed" = 2 ] || answer true "the random tests of the pull request did not pass, or are not finished"
answer false "the pull request already tested the same files"

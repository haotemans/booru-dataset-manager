#!/usr/bin/env bash
# Print only the public artifact prefix. A mismatched or ordinary run must fail.
set -euo pipefail
test "${GITHUB_EVENT_NAME:?}" = workflow_dispatch
test "${GITHUB_REPOSITORY:?}" = haotemans/booru-dataset-manager
test "$(git rev-parse --verify HEAD)" = "${GITHUB_SHA:?}"
case "${GITHUB_REF:?}" in
  "refs/heads/validation/bdm-v5-soak/$GITHUB_SHA") echo bdm-v5-soak ;;
  "refs/heads/validation/bdm-v6-soak/$GITHUB_SHA") echo bdm-v6-soak ;;
  "refs/heads/validation/bdm-v6.1-soak/$GITHUB_SHA") echo bdm-v6.1-soak ;;
  *) echo "Expected an exact SHA validation branch" >&2; exit 1 ;;
esac

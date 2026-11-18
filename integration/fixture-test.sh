#!/usr/bin/env bash
# Tests the failure handling of fixture.sh with a fake aws command. It needs no
# credentials and deletes nothing.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# The fake aws answers from files in $MOCK. A missing answer file is a denied call.
cat >"$work/aws" <<'FAKE'
#!/usr/bin/env bash
denied() { echo "An error occurred (AccessDeniedException) when calling $1" >&2; exit 254; }
arg_after() { local flag=$1; shift; while [ $# -gt 0 ]; do [ "$1" = "$flag" ] && { echo "$2"; return; }; shift; done; }
case "$1 $2" in
  "bedrock-agentcore-control list-agent-runtimes") cat "$MOCK/list.json" 2>/dev/null || denied "$2" ;;
  "bedrock-agentcore-control list-tags-for-resource")
    arn=$(arg_after --resource-arn "$@"); cat "$MOCK/tags-${arn##*/}.json" 2>/dev/null || denied "$2" ;;
  "bedrock-agentcore-control delete-agent-runtime") arg_after --agent-runtime-id "$@" >>"$MOCK/deleted" ;;
  "bedrock-agentcore-control get-agent-runtime")
    [ -f "$MOCK/get-denied" ] && denied "$2"
    [ -f "$MOCK/get-exists" ] && { echo '{"status":"DELETING"}'; exit 0; }
    echo "An error occurred (ResourceNotFoundException) when calling GetAgentRuntime" >&2; exit 254 ;;
  "logs delete-log-group")
    [ -f "$MOCK/logs-denied" ] && denied "$2"
    [ -f "$MOCK/logs-missing" ] && { echo "An error occurred (ResourceNotFoundException)" >&2; exit 254; }
    exit 0 ;;
  "ecr batch-delete-image") cat "$MOCK/ecr.json" 2>/dev/null || denied "$2" ;;
  *) echo "unexpected aws call: $*" >&2; exit 99 ;;
esac
FAKE
chmod +x "$work/aws"

failures=0
# run <name> <expected exit code> <expected deleted ids> <command> [setup...]
check() {
  local name=$1 want_code=$2 want_deleted=$3 command=$4 code=0 deleted
  export MOCK="$work/$name" FIXTURE_MANIFEST="$work/$name/manifest.json"
  PATH="$work:$PATH" FIXTURE_REPOSITORY=aws/sdk ECR_REPOSITORY_URI=registry/repo DELETE_DEADLINE_SECONDS=0 \
    "$here/fixture.sh" "$command" >"$MOCK/out" 2>&1 || code=$?
  deleted=$(cat "$MOCK/deleted" 2>/dev/null | tr '\n' ' ' || true)
  if [ "$code" != "$want_code" ] || [ "${deleted% }" != "$want_deleted" ]; then
    echo "FAIL $name: exit $code (want $want_code), deleted '${deleted% }' (want '$want_deleted')"; sed 's/^/    /' "$MOCK/out"
    failures=$((failures + 1))
  else
    echo "ok   $name"
  fi
}
runtime() { echo "{\"agentRuntimeName\":\"$1\",\"agentRuntimeId\":\"$1-id\",\"agentRuntimeArn\":\"arn:aws:bedrock-agentcore:us-west-2:1:runtime/$1-id\"}"; }
tags() { echo "{\"tags\":$2}" >"$MOCK/tags-$1-id.json"; }
past=1 future=$(( $(date +%s) + 3600 ))

mkdir "$work/sweep-ownership" && MOCK="$work/sweep-ownership"
echo "{\"agentRuntimes\":[$(runtime rustsdk_ci_expired),$(runtime rustsdk_ci_live),$(runtime rustsdk_ci_other_repo),$(runtime rustsdk_ci_untagged),$(runtime rustsdk_ci_bad_expiry),$(runtime unrelated)]}" >"$MOCK/list.json"
tags rustsdk_ci_expired "{\"repository\":\"aws/sdk\",\"expires-at\":\"$past\"}"
tags rustsdk_ci_live "{\"repository\":\"aws/sdk\",\"expires-at\":\"$future\"}"
tags rustsdk_ci_other_repo "{\"repository\":\"someone/else\",\"expires-at\":\"$past\"}"
tags rustsdk_ci_untagged "{}"
tags rustsdk_ci_bad_expiry "{\"repository\":\"aws/sdk\",\"expires-at\":\"soon\"}"
check sweep-ownership 0 "rustsdk_ci_expired-id" sweep

mkdir "$work/sweep-list-denied"
check sweep-list-denied 1 "" sweep

mkdir "$work/sweep-tags-denied" && MOCK="$work/sweep-tags-denied"
echo "{\"agentRuntimes\":[$(runtime rustsdk_ci_denied),$(runtime rustsdk_ci_expired)]}" >"$MOCK/list.json"
tags rustsdk_ci_expired "{\"repository\":\"aws/sdk\",\"expires-at\":\"$past\"}"
check sweep-tags-denied 1 "rustsdk_ci_expired-id" sweep

for case in cleanup-image-denied cleanup-image-failure cleanup-ok cleanup-get-denied cleanup-still-exists cleanup-logs-denied; do
  mkdir "$work/$case" && echo '{"runtime_id":"rustsdk_ci_x-id","image_tag":"x"}' >"$work/$case/manifest.json"
  echo '{"imageIds":[],"failures":[]}' >"$work/$case/ecr.json"
done
rm "$work/cleanup-image-denied/ecr.json"
touch "$work/cleanup-get-denied/get-denied" "$work/cleanup-still-exists/get-exists" "$work/cleanup-logs-denied/logs-denied" \
  "$work/cleanup-ok/logs-missing"
echo '{"imageIds":[],"failures":[{"failureCode":"RepositoryNotFound"}]}' >"$work/cleanup-image-failure/ecr.json"
echo '{"imageIds":[],"failures":[{"failureCode":"ImageNotFound"}]}' >"$work/cleanup-ok/ecr.json"
check cleanup-image-denied 1 "rustsdk_ci_x-id" cleanup
check cleanup-image-failure 1 "rustsdk_ci_x-id" cleanup
check cleanup-ok 0 "rustsdk_ci_x-id" cleanup
for case in cleanup-get-denied cleanup-still-exists cleanup-logs-denied; do
  check "$case" 1 "rustsdk_ci_x-id" cleanup
  grep -q "deleted runtime" "$work/$case/out" && { echo "FAIL $case reported a deletion"; failures=$((failures + 1)); }
done
grep -q "deleted image tag" "$work/cleanup-image-denied/out" && { echo "FAIL cleanup-image-denied reported a deletion"; failures=$((failures + 1)); }

exit "$failures"

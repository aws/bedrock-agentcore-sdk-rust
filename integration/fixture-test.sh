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
  "bedrock-agentcore-control delete-agent-runtime")
    arg_after --agent-runtime-id "$@" >>"$MOCK/deleted"
    [ -f "$MOCK/delete-error" ] && { echo "An error occurred ($(cat "$MOCK/delete-error")) when calling DeleteAgentRuntime" >&2; exit 254; }
    exit 0 ;;
  "bedrock-agentcore-control get-agent-runtime")
    [ -f "$MOCK/get-denied" ] && denied "$2"
    [ -f "$MOCK/get-exists" ] && { echo '{"status":"DELETING"}'; exit 0; }
    [ -f "$MOCK/get-updating" ] && { echo '{"status":"UPDATING"}'; exit 0; }
    # Answers DELETING once, then the runtime is gone.
    [ -f "$MOCK/get-deleting-once" ] && { rm "$MOCK/get-deleting-once"; echo '{"status":"DELETING"}'; exit 0; }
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
for case in cleanup-image-denied cleanup-image-failure cleanup-ok cleanup-get-denied cleanup-still-exists cleanup-logs-denied \
  cleanup-conflict-deleting cleanup-conflict-updating cleanup-delete-denied-gone cleanup-delete-denied-ready; do
  mkdir "$work/$case" && echo '{"runtime_id":"rustsdk_ci_x-id","image_tag":"x"}' >"$work/$case/manifest.json"
  echo '{"imageIds":[],"failures":[]}' >"$work/$case/ecr.json"
done
rm "$work/cleanup-image-denied/ecr.json"
touch "$work/cleanup-get-denied/get-denied" "$work/cleanup-still-exists/get-exists" "$work/cleanup-logs-denied/logs-denied" \
  "$work/cleanup-ok/logs-missing" "$work/cleanup-conflict-deleting/get-deleting-once" \
  "$work/cleanup-conflict-updating/get-updating" "$work/cleanup-delete-denied-ready/get-updating"
for case in cleanup-conflict-deleting cleanup-conflict-updating; do echo ConflictException >"$work/$case/delete-error"; done
# The service answers AccessDeniedException when the runtime is already gone.
for case in cleanup-delete-denied-gone cleanup-delete-denied-ready; do echo AccessDeniedException >"$work/$case/delete-error"; done
echo '{"imageIds":[],"failures":[{"failureCode":"RepositoryNotFound"}]}' >"$work/cleanup-image-failure/ecr.json"
echo '{"imageIds":[],"failures":[{"failureCode":"ImageNotFound"}]}' >"$work/cleanup-ok/ecr.json"
# A run cancelled during CreateAgentRuntime recorded the name but no ID.
listed() { echo "{\"agentRuntimeName\":\"$1\",\"agentRuntimeId\":\"$1-id\",\"agentRuntimeArn\":\"arn:aws:bedrock-agentcore:us-west-2:1:runtime/$1-id\"}"; }
by_name="cleanup-by-name cleanup-by-name-absent cleanup-by-name-list-denied cleanup-by-name-other-owner cleanup-by-name-other-repository cleanup-by-name-tags-denied cleanup-by-name-ambiguous"
for case in $by_name; do
  mkdir "$work/$case" && echo '{"owner":"pr1_2_3","runtime_name":"rustsdk_ci_x","image_tag":"x"}' >"$work/$case/manifest.json"
  echo '{"imageIds":[],"failures":[]}' >"$work/$case/ecr.json"
  echo "{\"agentRuntimes\":[$(listed rustsdk_ci_x2),$(listed rustsdk_ci_x)]}" >"$work/$case/list.json"
  echo '{"tags":{"repository":"aws/sdk","owner":"pr1_2_3"}}' >"$work/$case/tags-rustsdk_ci_x-id.json"
done
echo "{\"agentRuntimes\":[$(listed rustsdk_ci_x2)]}" >"$work/cleanup-by-name-absent/list.json"
rm "$work/cleanup-by-name-list-denied/list.json" "$work/cleanup-by-name-tags-denied/tags-rustsdk_ci_x-id.json"
# The same name, created by another run or for another repository.
echo '{"tags":{"repository":"aws/sdk","owner":"pr9_9_9"}}' >"$work/cleanup-by-name-other-owner/tags-rustsdk_ci_x-id.json"
echo '{"tags":{"repository":"someone/else","owner":"pr1_2_3"}}' >"$work/cleanup-by-name-other-repository/tags-rustsdk_ci_x-id.json"
echo "{\"agentRuntimes\":[$(listed rustsdk_ci_x),$(listed rustsdk_ci_x)]}" >"$work/cleanup-by-name-ambiguous/list.json"
check cleanup-by-name 0 "rustsdk_ci_x-id" cleanup
check cleanup-by-name-absent 0 "" cleanup
grep -q "sweeper removes it" "$work/cleanup-by-name-absent/out" || { echo "FAIL cleanup-by-name-absent did not report deferred recovery"; failures=$((failures + 1)); }
for case in cleanup-by-name-list-denied cleanup-by-name-other-owner cleanup-by-name-other-repository cleanup-by-name-tags-denied cleanup-by-name-ambiguous; do
  check "$case" 1 "" cleanup
done

check cleanup-image-denied 1 "rustsdk_ci_x-id" cleanup
check cleanup-image-failure 1 "rustsdk_ci_x-id" cleanup
check cleanup-ok 0 "rustsdk_ci_x-id" cleanup
check cleanup-conflict-deleting 0 "rustsdk_ci_x-id" cleanup
check cleanup-delete-denied-gone 0 "rustsdk_ci_x-id" cleanup
for case in cleanup-get-denied cleanup-still-exists cleanup-logs-denied cleanup-conflict-updating cleanup-delete-denied-ready; do
  check "$case" 1 "rustsdk_ci_x-id" cleanup
  grep -q "deleted runtime" "$work/$case/out" && { echo "FAIL $case reported a deletion"; failures=$((failures + 1)); }
done
grep -q "deleted image tag" "$work/cleanup-image-denied/out" && { echo "FAIL cleanup-image-denied reported a deletion"; failures=$((failures + 1)); }

exit "$failures"

#!/usr/bin/env bash
# Deploys and removes the AgentCore test fixture of one integration test run.
# The sweeper function in bootstrap.yaml removes fixtures of lost runs.
#
#   fixture.sh deploy   push $AGENT_IMAGE and create a runtime for it
#   fixture.sh logs     print the agent logs of the fixture in the manifest
#   fixture.sh evidence write the warmup hook records of the build logs to
#                       $HOOK_EVIDENCE and fail when a hook call did not succeed
#   fixture.sh cleanup  delete everything recorded in the manifests, without waiting
#                       for the runtime to be gone
#
# Every created resource is written to $FIXTURE_MANIFEST at once, so cleanup
# works after a partial deploy. The Identity resources of the run are created by
# the identity-fixture binary, which records them in $IDENTITY_MANIFEST the same
# way. Requires aws, docker and jq.
set -euo pipefail

PREFIX=rustsdk_ci_
# The shortest idle timeout that the service accepts. The live tests wait for it
# to end an idle session and check that a busy session outlasts it.
IDLE_TIMEOUT_SECONDS=60
# The one custom request header that the runtime forwards to the test agent.
CUSTOM_HEADER=X-Amzn-Bedrock-AgentCore-Runtime-Custom-Test
# The build warmup hook that the test agent serves. Hooks need platform version V2,
# and --hooks-configuration needs AWS CLI 2.40.0 or later.
HOOKS_CONFIGURATION='{"build":{"warmup":{"action":{"httpPost":{"path":"/warmup"}}}}}'
MANIFEST=${FIXTURE_MANIFEST:-fixture-manifest.json}
IDENTITY_MANIFEST=${IDENTITY_MANIFEST:-identity-manifest.json}
READY_DEADLINE_SECONDS=${READY_DEADLINE_SECONDS:-600}
FIXTURE_TTL_SECONDS=${FIXTURE_TTL_SECONDS:-10800}
FIXTURE_REPOSITORY=${FIXTURE_REPOSITORY:-${GITHUB_REPOSITORY:-}}

control() { aws bedrock-agentcore-control "$@" --output json; }
record() { jq --arg key "$1" --arg value "$2" '.[$key] = $value' "$MANIFEST" >"$MANIFEST.tmp" && mv "$MANIFEST.tmp" "$MANIFEST"; }
recorded() { [ -f "$MANIFEST" ] && jq -r --arg key "$1" '.[$key] // empty' "$MANIFEST"; }
need() { [ -n "${!1:-}" ] || { echo "error: $1 is not set" >&2; exit 2; }; }

# Requests the deletion and does not wait for it, which takes minutes. The request
# counts as accepted when the runtime is then gone or in status DELETING. The
# sweeper function removes a runtime whose deletion fails later.
#
# The callers run this function in a condition, where errexit is off. Every step
# therefore returns its failure explicitly.
delete_runtime() {
  local id=$1 status
  # The error of a failed delete does not say why: the service answers
  # AccessDeniedException for a runtime that is gone and ConflictException for
  # one that is being deleted. The state of the runtime decides.
  control delete-agent-runtime --agent-runtime-id "$id" >/dev/null 2>"$MANIFEST.err" || true
  status=$(control get-agent-runtime --agent-runtime-id "$id" 2>"$MANIFEST.err.get" | jq -r .status)
  [ "$status" = DELETING ] || grep -q ResourceNotFoundException "$MANIFEST.err.get" \
    || { cat "$MANIFEST.err" "$MANIFEST.err.get" >&2; return 1; }
  aws logs delete-log-group --log-group-name "/aws/bedrock-agentcore/runtimes/$id-DEFAULT" 2>"$MANIFEST.err" \
    || grep -q ResourceNotFoundException "$MANIFEST.err" || { cat "$MANIFEST.err" >&2; return 1; }
}

deploy() {
  need AGENT_IMAGE; need AGENT_REVISION; need ECR_REPOSITORY_URI; need RUNTIME_ROLE_ARN; need FIXTURE_OWNER
  need FIXTURE_REPOSITORY
  local name="$PREFIX$FIXTURE_OWNER" tag="$FIXTURE_OWNER"
  [[ "$name" =~ ^[a-zA-Z][a-zA-Z0-9_]{0,47}$ ]] || { echo "error: invalid runtime name $name" >&2; exit 2; }
  jq -n --arg owner "$FIXTURE_OWNER" --arg revision "$AGENT_REVISION" '{owner: $owner, revision: $revision}' >"$MANIFEST"

  aws ecr get-login-password | docker login --username AWS --password-stdin "${ECR_REPOSITORY_URI%%/*}" >/dev/null
  docker tag "$AGENT_IMAGE" "$ECR_REPOSITORY_URI:$tag"
  record image_tag "$tag"
  docker push --quiet "$ECR_REPOSITORY_URI:$tag" >/dev/null
  local digest
  digest=$(aws ecr describe-images --repository-name "${ECR_REPOSITORY_URI#*/}" --image-ids imageTag="$tag" \
    --query 'imageDetails[0].imageDigest' --output text)
  record image_digest "$digest"
  echo "pushed $ECR_REPOSITORY_URI@$digest"

  # Recorded before the call: a run cancelled during the call has no runtime ID,
  # and cleanup then finds the runtime by this name.
  record runtime_name "$name"
  local created id arn
  created=$(control create-agent-runtime \
    --agent-runtime-name "$name" \
    --agent-runtime-artifact "containerConfiguration={containerUri=$ECR_REPOSITORY_URI@$digest}" \
    --role-arn "$RUNTIME_ROLE_ARN" \
    --network-configuration networkMode=PUBLIC \
    --platform-version V2 \
    --hooks-configuration "$HOOKS_CONFIGURATION" \
    --lifecycle-configuration "idleRuntimeSessionTimeout=$IDLE_TIMEOUT_SECONDS,maxLifetime=3600" \
    --request-header-configuration "requestHeaderAllowlist=[$CUSTOM_HEADER]" \
    --tags "repository=$FIXTURE_REPOSITORY,owner=$FIXTURE_OWNER,revision=$AGENT_REVISION,expires-at=$(( $(date +%s) + FIXTURE_TTL_SECONDS ))")
  id=$(jq -r .agentRuntimeId <<<"$created")
  arn=$(jq -r .agentRuntimeArn <<<"$created")
  record runtime_id "$id"
  record runtime_arn "$arn"
  echo "created runtime $id"

  local deadline=$((SECONDS + READY_DEADLINE_SECONDS)) status
  while :; do
    status=$(control get-agent-runtime --agent-runtime-id "$id" | jq -r '.status')
    [ "$status" = READY ] && break
    case "$status" in
      CREATING | UPDATING) ;;
      *) echo "error: runtime $id entered status $status" >&2
         control get-agent-runtime --agent-runtime-id "$id" | jq '{status, failureReason}' >&2
         exit 1 ;;
    esac
    [ "$SECONDS" -lt "$deadline" ] || { echo "error: runtime $id not READY after ${READY_DEADLINE_SECONDS}s (status $status)" >&2; exit 1; }
    sleep 5
  done
  echo "runtime $id is READY"
}

logs() {
  local id
  id=$(recorded runtime_id) || true
  [ -n "$id" ] || { echo "no runtime recorded"; return 0; }
  aws logs filter-log-events --log-group-name "/aws/bedrock-agentcore/runtimes/$id-DEFAULT" \
    --query 'events[].message' --output text 2>&1 | tail -n 200
}

# AgentCore Runtime writes one record for each hook call to the build log streams of
# the runtime. The records reach CloudWatch Logs some time after the runtime is
# READY, so the search is repeated. Cleanup deletes the log group: run this first.
evidence() {
  local id out=${HOOK_EVIDENCE:-hook-evidence.json} records deadline=$((SECONDS + 180))
  id=$(recorded runtime_id) || true
  [ -n "$id" ] || { echo "error: no runtime recorded" >&2; exit 1; }
  while :; do
    records=$(aws logs filter-log-events --log-group-name "/aws/bedrock-agentcore/runtimes/$id-DEFAULT" \
      --log-stream-name-prefix build-logs- --filter-pattern '"warmup hook"' --query 'events[].message' --output json)
    jq -n --arg commit "$(recorded revision)" --arg digest "$(recorded image_digest)" --arg id "$id" \
      --argjson records "$records" \
      '{commit: $commit, image_digest: $digest, runtime_id: $id, records: $records}' >"$out"
    jq -e '[.records[] | select(test("warmup hook \\((memory|disk)\\) succeeded")) | capture("\\((?<type>memory|disk)\\)").type]
      | unique == ["disk", "memory"]' "$out" >/dev/null && break
    [ "$SECONDS" -lt "$deadline" ] || { echo "error: no success record of both warmup hook calls" >&2; cat "$out" >&2; exit 1; }
    sleep 10
  done
  cat "$out"
}

# Prints the ID of the runtime that an interrupted deploy created, or nothing.
# The create call was made but its reply was not recorded. A runtime with the
# recorded name is deleted only when its tags prove that this run created it:
# the name alone can belong to a runtime that existed before.
find_interrupted_create() {
  local name=$1 owner=$2 runtimes matches arn tags
  need FIXTURE_REPOSITORY
  runtimes=$(control list-agent-runtimes) || { echo "error: could not look up runtime $name" >&2; return 1; }
  matches=$(jq -c --arg name "$name" '[.agentRuntimes[] | select(.agentRuntimeName == $name)]' <<<"$runtimes")
  case $(jq length <<<"$matches") in
    0) echo "no runtime named $name is visible. If the interrupted create completes later, the sweeper removes it after its expiry." >&2
       return 0 ;;
    1) ;;
    *) echo "error: more than one runtime is named $name" >&2; return 1 ;;
  esac
  arn=$(jq -r '.[0].agentRuntimeArn' <<<"$matches")
  tags=$(control list-tags-for-resource --resource-arn "$arn") || { echo "error: could not read the tags of $name" >&2; return 1; }
  jq -e --arg repository "$FIXTURE_REPOSITORY" --arg owner "$owner" \
    '.tags.repository == $repository and .tags.owner == $owner' <<<"$tags" >/dev/null \
    || { echo "error: runtime $name exists but its tags do not name this run. It is not deleted." >&2; return 1; }
  jq -r '.[0].agentRuntimeId' <<<"$matches"
}

# Cleanup also runs after an interrupted create or after the lifecycle tests
# have already removed a resource. Retry conflicts while deletion settles.
delete_identity_resource() {
  local command=$1 name=$2 attempt
  for attempt in 1 2 3 4; do
    if control "$command" --name "$name" >/dev/null 2>"$IDENTITY_MANIFEST.err" \
      || grep -q ResourceNotFoundException "$IDENTITY_MANIFEST.err"; then
      echo "deleted $name"
      return 0
    fi
    if ! grep -Eq 'ConflictException|ThrottlingException|InternalServerException' "$IDENTITY_MANIFEST.err" || [ "$attempt" = 4 ]; then
      cat "$IDENTITY_MANIFEST.err" >&2
      return 1
    fi
    sleep "$attempt"
  done
}

# Accept only names derived from this run's owner and a known fixture suffix.
cleanup_identity() {
  [ -f "$IDENTITY_MANIFEST" ] || { echo "no manifest at $IDENTITY_MANIFEST: no Identity resource was recorded"; return 0; }
  local owner key command suffix name failed=0
  owner=$(jq -er '.owner | select(type == "string" and test("^[a-zA-Z0-9_]+$"))' "$IDENTITY_MANIFEST") || return 1
  if [ -n "${FIXTURE_OWNER:-}" ] && [ "$owner" != "$FIXTURE_OWNER" ]; then
    echo "Identity manifest belongs to another fixture owner" >&2
    return 1
  fi
  while read -r key command suffix; do
    name=$(jq -r --arg key "$key" '.[$key] // empty' "$IDENTITY_MANIFEST") || return 1
    [ -n "$name" ] || continue
    if [ "$name" != "${PREFIX}${owner}_${suffix}" ]; then
      echo "unexpected Identity resource name for $key" >&2
      failed=1
      continue
    fi
    delete_identity_resource "$command" "$name" || failed=1
  done <<'RESOURCES'
api_key_provider delete-api-key-credential-provider key
lifecycle_api_key_provider delete-api-key-credential-provider lifekey
oauth2_provider delete-oauth2-credential-provider m2m
workload_identity delete-workload-identity direct
lifecycle_workload_identity delete-workload-identity life
RESOURCES
  return "$failed"
}

cleanup() {
  local id tag name failed=0
  cleanup_identity || failed=1
  [ -f "$MANIFEST" ] || { echo "no manifest at $MANIFEST: no runtime was created"; return "$failed"; }
  id=$(recorded runtime_id)
  tag=$(recorded image_tag)
  name=$(recorded runtime_name)
  if [ -z "$id" ] && [ -n "$name" ]; then
    id=$(find_interrupted_create "$name" "$(recorded owner)") || failed=1
  fi
  if [ -n "$id" ]; then
    delete_runtime "$id" && echo "runtime $id is being deleted" || failed=1
  fi
  if [ -n "$tag" ]; then
    need ECR_REPOSITORY_URI
    local result
    if result=$(aws ecr batch-delete-image --repository-name "${ECR_REPOSITORY_URI#*/}" --image-ids imageTag="$tag" --output json) \
      && jq -e '[.failures[]? | select(.failureCode != "ImageNotFound")] | length == 0' <<<"$result" >/dev/null; then
      echo "deleted image tag $tag"
    else
      echo "error: could not delete image tag $tag: $result" >&2
      failed=1
    fi
  fi
  return "$failed"
}

case "${1:-}" in
  deploy | logs | evidence | cleanup) "$1" ;;
  *) sed -n '2,15p' "$0" >&2; exit 2 ;;
esac

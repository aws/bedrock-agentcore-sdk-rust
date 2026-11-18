#!/usr/bin/env bash
# Deploys, removes and sweeps the AgentCore test fixtures of the integration tests.
#
#   fixture.sh deploy   push $AGENT_IMAGE and create a runtime for it
#   fixture.sh logs     print the agent logs of the fixture in the manifest
#   fixture.sh cleanup  delete everything recorded in the manifest
#   fixture.sh sweep    delete expired fixtures of $FIXTURE_REPOSITORY (DRY_RUN=1 only lists them)
#
# Every created resource is written to $FIXTURE_MANIFEST at once, so cleanup
# works after a partial deploy. Requires aws, docker and jq.
set -euo pipefail

PREFIX=rustsdk_ci_
MANIFEST=${FIXTURE_MANIFEST:-fixture-manifest.json}
READY_DEADLINE_SECONDS=${READY_DEADLINE_SECONDS:-600}
DELETE_DEADLINE_SECONDS=${DELETE_DEADLINE_SECONDS:-600}
FIXTURE_TTL_SECONDS=${FIXTURE_TTL_SECONDS:-10800}
FIXTURE_REPOSITORY=${FIXTURE_REPOSITORY:-${GITHUB_REPOSITORY:-}}

control() { aws bedrock-agentcore-control "$@" --output json; }
record() { jq --arg key "$1" --arg value "$2" '.[$key] = $value' "$MANIFEST" >"$MANIFEST.tmp" && mv "$MANIFEST.tmp" "$MANIFEST"; }
recorded() { [ -f "$MANIFEST" ] && jq -r --arg key "$1" '.[$key] // empty' "$MANIFEST"; }
need() { [ -n "${!1:-}" ] || { echo "error: $1 is not set" >&2; exit 2; }; }

# Polls a runtime until it is gone. A runtime that is still present at the deadline is an error.
wait_deleted() {
  local id=$1 deadline=$((SECONDS + DELETE_DEADLINE_SECONDS))
  while control get-agent-runtime --agent-runtime-id "$id" >/dev/null 2>"$MANIFEST.err"; do
    [ "$SECONDS" -lt "$deadline" ] || { echo "error: runtime $id still exists after ${DELETE_DEADLINE_SECONDS}s" >&2; return 1; }
    sleep 5
  done
  grep -q ResourceNotFoundException "$MANIFEST.err" || { cat "$MANIFEST.err" >&2; return 1; }
}

# The callers run this function in a condition, where errexit is off. Every step
# therefore returns its failure explicitly.
delete_runtime() {
  local id=$1
  control delete-agent-runtime --agent-runtime-id "$id" >/dev/null 2>"$MANIFEST.err" \
    || grep -q ResourceNotFoundException "$MANIFEST.err" || { cat "$MANIFEST.err" >&2; return 1; }
  wait_deleted "$id" || return 1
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

  local created id arn
  created=$(control create-agent-runtime \
    --agent-runtime-name "$name" \
    --agent-runtime-artifact "containerConfiguration={containerUri=$ECR_REPOSITORY_URI@$digest}" \
    --role-arn "$RUNTIME_ROLE_ARN" \
    --network-configuration networkMode=PUBLIC \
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

cleanup() {
  [ -f "$MANIFEST" ] || { echo "no manifest at $MANIFEST: nothing was created"; return 0; }
  local id tag failed=0
  id=$(recorded runtime_id)
  tag=$(recorded image_tag)
  if [ -n "$id" ]; then
    delete_runtime "$id" && echo "deleted runtime $id" || failed=1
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

# Deletes a runtime only when all of these hold: its name has the fixture prefix,
# its repository tag names this repository, and its expires-at tag is in the past.
sweep() {
  need FIXTURE_REPOSITORY
  local runtimes now failed=0 id arn tags expires
  runtimes=$(control list-agent-runtimes) || { echo "error: could not list runtimes" >&2; return 1; }
  now=$(date +%s)
  while read -r id arn; do
    [ -n "$id" ] || continue
    tags=$(control list-tags-for-resource --resource-arn "$arn") || { echo "error: could not read tags of $id" >&2; failed=1; continue; }
    expires=$(jq -r --arg repository "$FIXTURE_REPOSITORY" \
      '.tags | select(.repository == $repository) | .["expires-at"] // empty | select(test("^[0-9]+$"))' <<<"$tags")
    if [ -z "$expires" ]; then
      echo "skipped $id: not a fixture of $FIXTURE_REPOSITORY with an expiry"
    elif [ "$expires" -ge "$now" ]; then
      echo "skipped $id: expires at $expires"
    elif [ -n "${DRY_RUN:-}" ]; then
      echo "would delete expired runtime $id"
    else
      delete_runtime "$id" && echo "deleted expired runtime $id" || failed=1
    fi
  done < <(jq -r --arg prefix "$PREFIX" \
    '.agentRuntimes[] | select(.agentRuntimeName | startswith($prefix)) | "\(.agentRuntimeId) \(.agentRuntimeArn)"' <<<"$runtimes")
  return "$failed"
}

case "${1:-}" in
  deploy | logs | cleanup | sweep) "$1" ;;
  *) sed -n '2,10p' "$0" >&2; exit 2 ;;
esac

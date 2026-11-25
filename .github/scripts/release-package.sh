#!/usr/bin/env bash
# Run from the merged release commit. Cargo's archive includes the commit SHA.
set -euo pipefail

version=$(python3 .github/scripts/release.py current)
archive="target/package/bedrock-agentcore-$version.crate"
registry_checksum() {
    curl --fail --silent --show-error --retry 3 https://index.crates.io/be/dr/bedrock-agentcore |
        jq -sr --arg version "$version" '.[] | select(.vers == $version) | .cksum'
}
check_tag() {
    if git show-ref --verify --quiet "refs/tags/v$version" &&
        [[ $(git rev-list -1 "refs/tags/v$version") != "$(git rev-parse HEAD)" ]]; then
        echo "v$version already points to a different commit" >&2
        exit 1
    fi
}

check_tag
published=$(registry_checksum)
case "$1" in
    verify)
        if [[ -z $published ]]; then
            cargo publish --dry-run --locked --no-verify --registry crates-io -p bedrock-agentcore
        fi
        # cargo package writes the archive at a stable path and verifies it by compiling it.
        cargo package --locked -p bedrock-agentcore
        checksum=$(shasum -a 256 "$archive" | cut -d' ' -f1)
        if [[ -n $published && $published != "$checksum" ]]; then
            echo "crates.io already contains different bytes for $version" >&2
            exit 1
        fi
        echo "checksum=$checksum" >> "$GITHUB_OUTPUT"
        {
            echo "### bedrock-agentcore $version"
            echo "Commit: $(git rev-parse HEAD)"
            echo "SHA-256: $checksum"
            echo
            python3 .github/scripts/release.py notes "$BRANCH" --before "$BEFORE"
            echo
            echo 'Packaged files'
            echo '```'
            tar -tzf "$archive"
            echo '```'
        } >> "$GITHUB_STEP_SUMMARY"
        ;;
    publish)
        if [[ -z $published ]]; then
            # The read-only job compiled these bytes. Repack and compare before
            # upload, without running dependency build scripts with a registry token.
            cargo package --locked --no-verify -p bedrock-agentcore
            echo "$EXPECTED_CHECKSUM  $archive" | shasum -a 256 --check
            cargo publish --locked --no-verify --registry crates-io -p bedrock-agentcore
            for _ in {1..12}; do
                published=$(registry_checksum)
                [[ -z $published ]] || break
                sleep 5
            done
        fi
        if [[ -z $published ]]; then
            echo "The crates.io index has not listed $version yet. Rerun the failed job after it appears." >&2
            exit 1
        elif [[ $published != "$EXPECTED_CHECKSUM" ]]; then
            echo "Registry checksum for $version does not match the approved archive" >&2
            exit 1
        fi
        ;;
    *) exit 2 ;;
esac

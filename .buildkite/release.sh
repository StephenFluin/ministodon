#!/usr/bin/env bash
# Publishes the tarballs built earlier in this build as a GitHub release for the tag.
# Needs the cluster secret MINISTODON_RELEASE_TOKEN: a GitHub token that can write
# "Contents" on this repository only. Notes come from docs/releases/<tag>.md.
set -euo pipefail
REPO=StephenFluin/ministodon
TAG=$BUILDKITE_TAG
NOTES="docs/releases/$TAG.md"
[[ -f "$NOTES" ]] || { echo "Write $NOTES before tagging a release" >&2; exit 1; }

if ! TOKEN=$(buildkite-agent secret get MINISTODON_RELEASE_TOKEN 2>/dev/null) || [[ -z "$TOKEN" ]]; then
    echo "^^^ +++"
    echo "The cluster secret MINISTODON_RELEASE_TOKEN is not set, so nothing was published." >&2
    echo "The tarballs are this build's artifacts." >&2
    exit 1
fi
api() { curl -fsS -m 300 -H "Authorization: Bearer $TOKEN" -H 'Accept: application/vnd.github+json' "$@"; }

echo "--- :package: Downloading the build"
rm -rf release && mkdir release
buildkite-agent artifact download 'dist/*.tar.gz' release
cd release/dist
[[ $(ls ./*.tar.gz | wc -l) -eq 2 ]] || { echo "Expected the x86-64 and ARM64 tarballs" >&2; ls -l; exit 1; }
sha256sum ./*.tar.gz | sed 's| \./| |' >SHA256SUMS
cat SHA256SUMS

echo "+++ :github: Publishing $TAG"
BODY=$(jq -n --arg tag "$TAG" --arg name "Ministodon ${TAG#v}" --rawfile body "../../$NOTES" \
    '{tag_name: $tag, name: $name, body: $body, draft: true}')
RELEASE=$(api -X POST "https://api.github.com/repos/$REPO/releases" -d "$BODY")
ID=$(jq -r .id <<<"$RELEASE")
UPLOAD=$(jq -r .upload_url <<<"$RELEASE" | sed 's/{.*//')
for file in ./*.tar.gz SHA256SUMS; do
    name=$(basename "$file")
    api -X POST -H 'Content-Type: application/octet-stream' --data-binary "@$file" "$UPLOAD?name=$name" >/dev/null
    echo "uploaded $name"
done
# Published only once every file is attached, so the updater never sees half a release.
api -X PATCH "https://api.github.com/repos/$REPO/releases/$ID" -d '{"draft": false}' | jq -r .html_url

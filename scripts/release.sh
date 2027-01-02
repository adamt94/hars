#!/usr/bin/env bash
# Run after publish.yml has pushed and inspected the multi-platform image.
set -euo pipefail

tag=$GITHUB_REF_NAME
number='(0|[1-9][0-9]*)'
if [[ ! $tag =~ ^v$number\.$number\.$number$ ]]; then
    echo "Skipping release for $tag (expected vX.Y.Z)"
    exit 0
fi

# A workflow rerun must leave published notes and maintainer edits intact.
if gh release view "$tag" --repo "$GITHUB_REPOSITORY" >/dev/null; then
    echo "Release $tag already exists"
    exit 0
fi

image="ghcr.io/$(echo "$GITHUB_REPOSITORY" | tr A-Z a-z):${tag#v}"
guide="https://github.com/$GITHUB_REPOSITORY/blob/$tag/docs/INSTALL.md#install-a-specific-version"
gh release create "$tag" --repo "$GITHUB_REPOSITORY" --verify-tag \
    --title "hars $tag" --generate-notes \
    --notes "HomeKit is included. Before upgrading an existing import, [check the bridge pairing keys](https://github.com/$GITHUB_REPOSITORY/blob/$tag/docs/INTEGRATIONS.md#homekit-bridge). Docker image for Linux x86-64 and ARM64: \`$image\`. [Install this version]($guide)."

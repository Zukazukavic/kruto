#!/usr/bin/env bash
# Builds the release and cuts a GitHub release with the AppImage attached.
#
# This is the one-shot "build + release" script to run on a machine that has the full toolchain
# and network access to the Arch mirrors. It does the whole chain the release ships from:
#
#   ./build.sh   -> compiles the port, vkd3d-proton, the shader tools, stages build/stage
#   ./package.sh -> dist/nativ64-linux-<version>-x86_64.tar.zst (the source/portable tarball)
#   ./appimage.sh-> dist/nativ64-linux-<version>-x86_64.AppImage (launcher + backend + layer)
#
# then tags the commit and creates the GitHub release with both artifacts attached.
#
# Usage:
#   ./release.sh             build, tag v<VERSION>, create the release
#   ./release.sh --no-tag    build and package only (skip tagging and the GitHub release)
#   ./release.sh --tag-only  skip the build; tag and release whatever dist/ already holds
#
# It builds from a clean clone whose folder holds no personal name (package.sh checks that).
# Required tools: the ones build.sh/package.sh/appimage.sh need (rust toolchain, cargo, ninja,
# cmake, gcc, mksquashfs, zstd, file, curl, python3 3.11+) and `gh` authenticated for the
# release. Set JOBS to cap parallelism.
set -euo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd -P)
cd "$ROOT"

VERSION=$(tr -d '[:space:]' <VERSION)
NAME="nativ64-linux-$VERSION-x86_64"
TAG="v$VERSION"
DIST="$ROOT/dist"

DO_TAG=1
DO_BUILD=1
for arg in "$@"; do
    case $arg in
        --no-tag) DO_TAG=0 ;;
        --tag-only) DO_BUILD=0 ;;
        -h|--help) sed -n '2,20p' "$0"; exit 0 ;;
        *) printf 'release.sh: unknown option %s\n' "$arg" >&2; exit 2 ;;
    esac
done

die() { printf 'release.sh: %s\n' "$*" >&2; exit 1; }

# The build chain.
if [[ $DO_BUILD -eq 1 ]]; then
    echo "==> build.sh"
    JOBS=${JOBS:-$(nproc 2>/dev/null || echo 4)} ./build.sh
    echo "==> package.sh"
    ./package.sh
    echo "==> appimage.sh"
    ./appimage.sh
fi

[[ -f $DIST/$NAME.AppImage ]] || die "no AppImage at $DIST/$NAME.AppImage: build it first"

if [[ $DO_TAG -eq 1 ]]; then
    # Tag on the current HEAD and push everything.
    command -v gh >/dev/null || die "gh is needed to create the release"
    repo=$(gh repo view --json nameWithOwner -q .nameWithOwner)
    git fetch origin

    # A clone by tag (or a detached checkout) has no branch to push: make one.
    BRANCH=$(git rev-parse --abbrev-ref HEAD)
    if [[ $BRANCH == "HEAD" ]]; then
        BRANCH="release/$TAG"
        git switch -c "$BRANCH"
    fi
    [[ $BRANCH != "main" ]] || die "do not tag main directly: run this from a release branch"

    git add -A
    git commit -m "release: $VERSION" --allow-empty || true
    git push -u origin "$BRANCH"

    if ! git rev-parse -q --verify "refs/tags/$TAG" >/dev/null; then
        git tag -a "$TAG" -m "nativ64 $VERSION"
        git push origin "$TAG"
    else
        echo "tag $TAG already exists; leaving it"
    fi

    # The GitHub release with both artifacts attached (source archives are added by GitHub too).
    # If the release already exists, upload the assets to it instead of failing to recreate it.
    notes="$ROOT/.release-notes.md"
    cat >"$notes" <<EOF
nativ64 $VERSION: native Linux port of GTA VI with the reworked launcher.

Artifacts:
- $NAME.AppImage — the launcher, backend and compatibility layer bundled (glibc, Python, PySide6, the Vulkan loader and every library).
- $NAME.tar.zst — the portable tree.

Run the AppImage directly, or unpack the tarball and run ./run.sh.
EOF
    if gh release view "$TAG" --repo "$repo" >/dev/null 2>&1; then
        echo "release $TAG exists; uploading artifacts"
        gh release upload "$TAG" --repo "$repo" \
            "$DIST/$NAME.AppImage" "$DIST/$NAME.tar.zst" "$DIST/$NAME.AppImage.sha256"
    else
        gh release create "$TAG" --repo "$repo" \
            --title "nativ64 $VERSION" --notes-file "$notes" \
            "$DIST/$NAME.AppImage" "$DIST/$NAME.tar.zst" "$DIST/$NAME.AppImage.sha256"
    fi
    rm -f "$notes"

    echo "==> released $TAG: $NAME.AppImage"
    gh release view "$TAG" --repo "$repo" --json url,name -q '.url + " (" + .name + ")"'
else
    echo "==> built $NAME.AppImage and $NAME.tar.zst (no tag/release)"
fi

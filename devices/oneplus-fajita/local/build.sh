#!/bin/sh
# Build the OnePlus 6T image on this computer (ARM Mac or ARM Linux) with Podman.
#   devices/oneplus-fajita/local/build.sh [image|pkg] [out-dir]
# The first run takes longest; pmbootstrap's work folder is kept in the volume cheip-pmb.
set -eu
HERE="$(cd "$(dirname "$0")" && pwd)"
REPO="$(cd "$HERE/../../.." && pwd)"
MODE="${1:-image}"
OUT="${2:-$REPO/out/fajita-local}"
mkdir -p "$OUT"
# No registry logins are needed here; a login helper that cannot answer
# (an expired cloud login) would stop podman even for a local image
DOCKER_CONFIG="$(mktemp -d)"; export DOCKER_CONFIG; echo '{}' > "$DOCKER_CONFIG/config.json"
# Build the box once; CHEIP_REBUILD=1 makes it again (after a Containerfile change)
if [ -n "${CHEIP_REBUILD:-}" ] || ! podman image exists localhost/cheip-fajita-build:latest; then
	podman build -t localhost/cheip-fajita-build:latest -f "$HERE/Containerfile" "$HERE"
fi
# full name and no pull: a short name makes podman ask the registries (and their login helpers)
exec podman run --rm --pull=never --privileged -v /dev:/dev -v /lib/modules:/lib/modules:ro -v cheip-pmb:/state \
	-v "$REPO":/src:ro -v "$OUT":/out \
	-e CHEIP_TZ="${CHEIP_TZ:-UTC}" -e CHEIP_PKGS="${CHEIP_PKGS:-}" \
	localhost/cheip-fajita-build:latest bash /src/devices/oneplus-fajita/local/inside.sh "$MODE"

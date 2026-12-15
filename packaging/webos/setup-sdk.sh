#!/usr/bin/env bash
set -euo pipefail

# Downloads and relocates the official LG webOS 3.5 Buildroot SDK
# (openlgtv/buildroot-nc4, release 2026.11-webos).
#
# Usage:
#   ./packaging/webos/setup-sdk.sh [INSTALL_DIR]

WEBOS_SDK_RELEASE="${WEBOS_SDK_RELEASE:-${WEBOS_SYSROOT_VERSION:-2026.11-webos}}"
HOST_ARCH="$(uname -m)"
case "${HOST_ARCH}" in
    x86_64|amd64) ARCH_SUFFIX="x86_64" ;;
    aarch64|arm64) ARCH_SUFFIX="aarch64" ;;
    *) echo "Error: unsupported host architecture: ${HOST_ARCH}" >&2; exit 1 ;;
esac
WEBOS_SDK_ARCHIVE="${WEBOS_SDK_ARCHIVE:-arm-webos-linux-gnueabi_sdk-buildroot-${ARCH_SUFFIX}.tar.gz}"
WEBOS_SDK_URL="${WEBOS_SDK_URL:-https://github.com/openlgtv/buildroot-nc4/releases/download/${WEBOS_SDK_RELEASE}/${WEBOS_SDK_ARCHIVE}}"
INSTALL_DIR="${1:-${WEBOS_SDK_DIR:-${WEBOS_SDK:-${HOME}/.local/share/webos-sdk}}}"

if [[ -x "${INSTALL_DIR}/bin/arm-webos-linux-gnueabi-gcc" ]]; then
    echo "webOS SDK already installed at: ${INSTALL_DIR}"
    if [[ -x "${INSTALL_DIR}/relocate-sdk.sh" ]]; then
        "${INSTALL_DIR}/relocate-sdk.sh"
    fi
    exit 0
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "${TMP_DIR}"' EXIT

ARCHIVE_PATH="${TMP_DIR}/${WEBOS_SDK_ARCHIVE}"
echo "Downloading ${WEBOS_SDK_URL} ..."
if command -v curl >/dev/null 2>&1; then
    curl -fL --retry 3 -o "${ARCHIVE_PATH}" "${WEBOS_SDK_URL}"
elif command -v wget >/dev/null 2>&1; then
    wget -O "${ARCHIVE_PATH}" "${WEBOS_SDK_URL}"
else
    echo "Error: curl or wget is required to download the SDK." >&2
    exit 1
fi

mkdir -p "${INSTALL_DIR}"
echo "Extracting SDK into ${INSTALL_DIR} ..."
tar -xzf "${ARCHIVE_PATH}" -C "${INSTALL_DIR}" --strip-components=1

if [[ -x "${INSTALL_DIR}/relocate-sdk.sh" ]]; then
    echo "Relocating SDK ..."
    "${INSTALL_DIR}/relocate-sdk.sh"
fi

echo "Done. Source environment with:"
echo "  source packaging/webos/webos-env.sh ${INSTALL_DIR}"

#!/usr/bin/env bash
# Exports cross-compilation environment variables for LG webOS 3.5 (armv7-unknown-linux-gnueabi).
#
# Usage:
#   source packaging/webos/webos-env.sh [/path/to/webos-sdk]

_webos_env_script="${BASH_SOURCE[0]:-$0}"
_webos_env_dir="$(cd "$(dirname "${_webos_env_script}")" && pwd)"

if [[ $# -ge 1 && -n "${1}" ]]; then
    WEBOS_SDK="${1}"
elif [[ -n "${WEBOS_SDK:-}" ]]; then
    WEBOS_SDK="${WEBOS_SDK}"
elif [[ -n "${WEBOS_SDK_DIR:-}" ]]; then
    WEBOS_SDK="${WEBOS_SDK_DIR}"
else
    WEBOS_SDK="${HOME}/.local/share/webos-sdk"
fi

if [[ ! -d "${WEBOS_SDK}" ]]; then
    echo "Error: WEBOS_SDK directory does not exist: ${WEBOS_SDK}" >&2
    return 1 2>/dev/null || exit 1
fi

WEBOS_SDK="$(cd "${WEBOS_SDK}" && pwd)"
WEBOS_SYSROOT="${WEBOS_SDK}/arm-webos-linux-gnueabi/sysroot"

if [[ ! -x "${WEBOS_SDK}/bin/arm-webos-linux-gnueabi-gcc" ]]; then
    echo "Error: arm-webos-linux-gnueabi-gcc not found in ${WEBOS_SDK}/bin" >&2
    return 1 2>/dev/null || exit 1
fi

if [[ ! -d "${WEBOS_SYSROOT}" ]]; then
    echo "Error: webOS sysroot not found at ${WEBOS_SYSROOT}" >&2
    return 1 2>/dev/null || exit 1
fi

export WEBOS_SDK
export WEBOS_SYSROOT
case ":${PATH}:" in
    *":${WEBOS_SDK}/bin:"*) ;;
    *) export PATH="${PATH}:${WEBOS_SDK}/bin:${WEBOS_SDK}/sbin" ;;
esac

export CC_armv7_unknown_linux_gnueabi="${WEBOS_SDK}/bin/arm-webos-linux-gnueabi-gcc"
export CXX_armv7_unknown_linux_gnueabi="${WEBOS_SDK}/bin/arm-webos-linux-gnueabi-g++"
export AR_armv7_unknown_linux_gnueabi="${WEBOS_SDK}/bin/arm-webos-linux-gnueabi-ar"

export CFLAGS_armv7_unknown_linux_gnueabi="-O3 -march=armv7-a -mtune=cortex-a9 -mfpu=neon-vfpv3 -mfloat-abi=softfp -ffunction-sections -fdata-sections"
export CXXFLAGS_armv7_unknown_linux_gnueabi="-O3 -march=armv7-a -mtune=cortex-a9 -mfpu=neon-vfpv3 -mfloat-abi=softfp -ffunction-sections -fdata-sections"

export PKG_CONFIG_ALLOW_CROSS=1
export PKG_CONFIG_SYSROOT_DIR="${WEBOS_SYSROOT}"
export PKG_CONFIG_LIBDIR="${WEBOS_SYSROOT}/usr/lib/pkgconfig:${WEBOS_SYSROOT}/usr/share/pkgconfig"

export CMAKE_TOOLCHAIN_FILE="${_webos_env_dir}/webos-toolchain.cmake"
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABI_LINKER="${WEBOS_SDK}/bin/arm-webos-linux-gnueabi-gcc"
export CARGO_TARGET_ARMV7_UNKNOWN_LINUX_GNUEABI_AR="${WEBOS_SDK}/bin/arm-webos-linux-gnueabi-ar"

unset _webos_env_script _webos_env_dir

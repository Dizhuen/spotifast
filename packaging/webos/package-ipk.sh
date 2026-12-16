#!/bin/sh
set -eu

umask 022

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
REPO_ROOT="$(CDPATH= cd -- "$SCRIPT_DIR/../.." && pwd)"

APP_ID="rocks.spotifast.app"
DEFAULT_SYSROOT="${WEBOS_SDK:-${HOME}/.local/share/webos-sdk}/arm-webos-linux-gnueabi/sysroot"

BINARY_PATH=""
SYSROOT_PATH="${WEBOS_SYSROOT:-$DEFAULT_SYSROOT}"
VERSION=""
OUTPUT_DIR="$PWD"
DO_STRIP=1
USE_ARES=1

usage() {
    cat <<EOF
Usage: $(basename "$0") --binary <path> [options]

Options:
  --binary <path>      Path to compiled ARMv7 spotifast ELF binary (required)
  --sysroot <path>     Path to webOS target sysroot (default: \$WEBOS_SYSROOT or SDK sysroot)
  --version <ver>      Package version (default: read from Cargo.toml)
  --output-dir <dir>   Directory for output .ipk (default: current directory)
  --no-strip           Do not strip the spotifast binary
  --no-ares            Force offline ar/tar packager even if ares-package is installed
  -h, --help           Show this help
EOF
}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --binary)
            BINARY_PATH="${2:-}"
            shift 2
            ;;
        --sysroot)
            SYSROOT_PATH="${2:-}"
            shift 2
            ;;
        --version)
            VERSION="${2:-}"
            shift 2
            ;;
        --output-dir|--out-dir)
            OUTPUT_DIR="${2:-}"
            shift 2
            ;;
        --no-strip)
            DO_STRIP=0
            shift
            ;;
        --no-ares)
            USE_ARES=0
            shift
            ;;
        -h|--help)
            usage
            exit 0
            ;;
        *)
            echo "error: unknown argument: $1" >&2
            usage >&2
            exit 1
            ;;
    esac
done

if [ -z "$BINARY_PATH" ] || [ ! -f "$BINARY_PATH" ]; then
    echo "error: --binary must point to an existing spotifast ELF binary" >&2
    exit 1
fi

if [ -z "$VERSION" ]; then
    VERSION="$(python3 - "$SCRIPT_DIR/appinfo.json" "$REPO_ROOT/Cargo.toml" <<'PY'
import json, re, sys
try:
    with open(sys.argv[1], "r", encoding="utf-8") as f:
        ver = str(json.load(f).get("version", "")).strip()
        if ver:
            print(ver)
            sys.exit(0)
except Exception:
    pass
with open(sys.argv[2], "r", encoding="utf-8") as f:
    in_pkg = False
    for line in f:
        s = line.strip()
        if s.startswith("["):
            in_pkg = (s == "[package]")
            continue
        if in_pkg:
            m = re.match(r'^version\s*=\s*"([^"]+)"', s)
            if m:
                print(m.group(1))
                sys.exit(0)
sys.exit(1)
PY
)"
fi

if [ -z "$VERSION" ]; then
    echo "error: could not determine package version" >&2
    exit 1
fi

SDL2_CANDIDATE=""
for cand in \
    "$SYSROOT_PATH/usr/lib/libSDL2-2.0.so.0.3200.10" \
    "$SYSROOT_PATH/usr/lib/libSDL2-2.0.so.0"
do
    if [ -e "$cand" ]; then
        SDL2_CANDIDATE="$cand"
        break
    fi
done

if [ -z "$SDL2_CANDIDATE" ]; then
    echo "error: libSDL2-2.0.so.0 not found in sysroot: $SYSROOT_PATH/usr/lib" >&2
    exit 1
fi

for icon_file in icon80.png icon130.png splashBackground.png; do
    if [ ! -f "$SCRIPT_DIR/assets/$icon_file" ]; then
        echo "error: missing asset $SCRIPT_DIR/assets/$icon_file (run generate-icons.py first)" >&2
        exit 1
    fi
done

mkdir -p "$OUTPUT_DIR"
OUTPUT_DIR="$(CDPATH= cd -- "$OUTPUT_DIR" && pwd)"

WORK_DIR="$(mktemp -d)"
cleanup() {
    rm -rf "$WORK_DIR"
}
trap cleanup EXIT INT TERM

APP_STAGE="$WORK_DIR/stage"
mkdir -p "$APP_STAGE/lib"

# Copy and optionally strip the main native binary
cp "$BINARY_PATH" "$APP_STAGE/spotifast"
chmod 0755 "$APP_STAGE/spotifast"

if [ "$DO_STRIP" -eq 1 ]; then
    STRIP_BIN=""
    if command -v arm-webos-linux-gnueabi-strip >/dev/null 2>&1; then
        STRIP_BIN="$(command -v arm-webos-linux-gnueabi-strip)"
    elif [ -x "$SYSROOT_PATH/../../usr/bin/arm-webos-linux-gnueabi-strip" ]; then
        STRIP_BIN="$SYSROOT_PATH/../../usr/bin/arm-webos-linux-gnueabi-strip"
    fi
    if [ -n "$STRIP_BIN" ]; then
        "$STRIP_BIN" --strip-unneeded "$APP_STAGE/spotifast" 2>/dev/null || true
    fi
fi

# Synced appinfo.json
python3 - "$SCRIPT_DIR/appinfo.json" "$APP_STAGE/appinfo.json" "$VERSION" <<'PY'
import json, sys
src, dst, ver = sys.argv[1], sys.argv[2], sys.argv[3]
with open(src, "r", encoding="utf-8") as f:
    data = json.load(f)
data["version"] = ver
with open(dst, "w", encoding="utf-8") as f:
    json.dump(data, f, indent=2)
    f.write("\n")
PY
chmod 0644 "$APP_STAGE/appinfo.json"

# Icons and splash
for icon_file in icon80.png icon130.png splashBackground.png; do
    cp "$SCRIPT_DIR/assets/$icon_file" "$APP_STAGE/$icon_file"
    chmod 0644 "$APP_STAGE/$icon_file"
done

# Modern CA bundle for TLS on webOS 3.5 (2017 firmware CA store is expired)
for ca_cand in \
    /etc/ssl/certs/ca-certificates.crt \
    /etc/pki/tls/certs/ca-bundle.crt
do
    if [ -f "$ca_cand" ]; then
        cp -L "$ca_cand" "$APP_STAGE/cacert.pem"
        chmod 0644 "$APP_STAGE/cacert.pem"
        break
    fi
done

# Bundled SDL2 (dereferencing symlinks); explicitly forbid libstdc++.so.6
cp -L "$SDL2_CANDIDATE" "$APP_STAGE/lib/libSDL2-2.0.so.0"
chmod 0755 "$APP_STAGE/lib/libSDL2-2.0.so.0"

if find "$APP_STAGE/lib" -name 'libstdc++.so*' | grep -q .; then
    echo "error: libstdc++.so* must NOT be bundled in $APP_STAGE/lib/" >&2
    exit 1
fi

# Runtime static assets (without test/translation source clutter)
if [ -d "$REPO_ROOT/assets/skins" ]; then
    mkdir -p "$APP_STAGE/assets/skins"
    for f in "$REPO_ROOT/assets/skins/"*.wsz "$REPO_ROOT/assets/skins/"*.wmz; do
        if [ -f "$f" ]; then
            cp "$f" "$APP_STAGE/assets/skins/"
            chmod 0644 "$APP_STAGE/assets/skins/$(basename "$f")"
        fi
    done
fi
if [ -d "$REPO_ROOT/assets/cast" ]; then
    mkdir -p "$APP_STAGE/assets/cast"
    for f in "$REPO_ROOT/assets/cast/"*; do
        if [ -f "$f" ]; then
            cp "$f" "$APP_STAGE/assets/cast/"
            chmod 0644 "$APP_STAGE/assets/cast/$(basename "$f")"
        fi
    done
fi
if [ -f "$REPO_ROOT/assets/update-public-key.hex" ]; then
    mkdir -p "$APP_STAGE/assets"
    cp "$REPO_ROOT/assets/update-public-key.hex" "$APP_STAGE/assets/update-public-key.hex"
    chmod 0644 "$APP_STAGE/assets/update-public-key.hex"
fi

# Primary packager: official LG webOS CLI ares-package (matches RustTube & SpotiRust)
if [ "$USE_ARES" -eq 1 ] && command -v ares-package >/dev/null 2>&1; then
    rm -f "$OUTPUT_DIR/${APP_ID}_${VERSION}_arm.ipk" "$OUTPUT_DIR/${APP_ID}_${VERSION}_all.ipk"
    ares-package "$APP_STAGE" -o "$OUTPUT_DIR"
    OUT_IPK="$(ls -1 "$OUTPUT_DIR/${APP_ID}_${VERSION}_"*.ipk 2>/dev/null | head -n 1 || true)"
    if [ -z "$OUT_IPK" ] || [ ! -f "$OUT_IPK" ]; then
        echo "error: ares-package did not produce an .ipk in $OUTPUT_DIR" >&2
        exit 1
    fi
    echo "Built webOS IPK via ares-package: $OUT_IPK"
    exit 0
fi

# Offline fallback packager (matches ares-package layout: Architecture: arm + packageinfo.json)
OUT_IPK="$OUTPUT_DIR/${APP_ID}_${VERSION}_arm.ipk"
CONTROL_DIR="$WORK_DIR/control"
DATA_DIR="$WORK_DIR/data"
APP_DEST="$DATA_DIR/usr/palm/applications/$APP_ID"
PKG_DEST="$DATA_DIR/usr/palm/packages/$APP_ID"

mkdir -p "$CONTROL_DIR" "$APP_DEST" "$PKG_DEST"
cp -R "$APP_STAGE/." "$APP_DEST/"

cat > "$PKG_DEST/packageinfo.json" <<EOF
{
  "id": "$APP_ID",
  "version": "$VERSION",
  "app": "$APP_ID"
}
EOF
chmod 0644 "$PKG_DEST/packageinfo.json"

INSTALLED_SIZE="$(du -sb "$DATA_DIR/usr" | awk '{print $1}')"

cat > "$CONTROL_DIR/control" <<EOF
Package: $APP_ID
Version: $VERSION
Section: misc
Priority: optional
Architecture: arm
Installed-Size: $INSTALLED_SIZE
Maintainer: Spotifast <https://github.com/crmne/spotifast>
Description: Native Spotify client for LG webOS TV
webOS-Package-Format-Version: 2
webOS-Packager-Version: 1.0.0
EOF
chmod 0644 "$CONTROL_DIR/control"

printf '2.0\n' > "$WORK_DIR/debian-binary"

tar --format=gnu --numeric-owner --owner=0 --group=0 -czf "$WORK_DIR/control.tar.gz" -C "$CONTROL_DIR" control
tar --format=gnu --numeric-owner --owner=0 --group=0 -czf "$WORK_DIR/data.tar.gz" -C "$DATA_DIR" usr

rm -f "$OUT_IPK"
(
    cd "$WORK_DIR"
    ar rcs "$OUT_IPK" debian-binary control.tar.gz data.tar.gz
)

echo "Built webOS IPK (fallback): $OUT_IPK"

#!/bin/sh
set -eu

SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
REPO_ROOT="$(CDPATH= cd -- "$SCRIPT_DIR/../.." && pwd)"

APP_ID="rocks.spotifast.app"
DEFAULT_SYSROOT="${WEBOS_SDK:-${HOME}/.local/share/webos-sdk}/arm-webos-linux-gnueabi/sysroot"

BINARY_PATH=""
SYSROOT_PATH="${WEBOS_SYSROOT:-$DEFAULT_SYSROOT}"
VERSION=""
OUTPUT_DIR="$PWD"
DO_STRIP=1

usage() {
    cat <<EOF
Usage: $(basename "$0") --binary <path> [options]

Options:
  --binary <path>      Path to compiled ARMv7 spotifast ELF binary (required)
  --sysroot <path>     Path to webOS target sysroot (default: \$WEBOS_SYSROOT or SDK sysroot)
  --version <ver>      Package version (default: read from Cargo.toml)
  --output-dir <dir>   Directory for output .ipk (default: current directory)
  --no-strip           Do not strip the spotifast binary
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
    VERSION="$(python3 - "$REPO_ROOT/Cargo.toml" <<'PY'
import re, sys
with open(sys.argv[1], "r", encoding="utf-8") as f:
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
OUT_IPK="$OUTPUT_DIR/${APP_ID}_${VERSION}_armv7.ipk"

WORK_DIR="$(mktemp -d)"
cleanup() {
    rm -rf "$WORK_DIR"
}
trap cleanup EXIT INT TERM

CONTROL_DIR="$WORK_DIR/control"
DATA_DIR="$WORK_DIR/data"
APP_STAGE="$DATA_DIR/usr/palm/applications/$APP_ID"

mkdir -p "$CONTROL_DIR" "$APP_STAGE/lib"

# Copy and optionally strip the main binary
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

# Launcher script
cp "$SCRIPT_DIR/spotifast-launch.sh" "$APP_STAGE/spotifast-launch.sh"
chmod 0755 "$APP_STAGE/spotifast-launch.sh"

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

INSTALLED_SIZE="$(du -sk "$DATA_DIR/usr" | awk '{print $1}')"

cat > "$CONTROL_DIR/control" <<EOF
Package: $APP_ID
Version: $VERSION
Section: misc
Priority: optional
Architecture: armv7
Installed-Size: $INSTALLED_SIZE
Maintainer: Spotifast <https://github.com/crmne/spotifast>
Description: Native Spotify client for LG webOS TV
webOS-Package-Format-Version: 2
webOS-Packager-Version: spotifast-webos-packager/1.0
EOF
chmod 0644 "$CONTROL_DIR/control"

printf '2.0\n' > "$WORK_DIR/debian-binary"

tar --format=gnu --numeric-owner --owner=0 --group=0 -czf "$WORK_DIR/control.tar.gz" -C "$CONTROL_DIR" .
tar --format=gnu --numeric-owner --owner=0 --group=0 -czf "$WORK_DIR/data.tar.gz" -C "$DATA_DIR" .

rm -f "$OUT_IPK"
(
    cd "$WORK_DIR"
    ar -rc "$OUT_IPK" debian-binary control.tar.gz data.tar.gz
)

echo "Built webOS IPK: $OUT_IPK"

#!/usr/bin/env python3
"""Verify an LG webOS 3.5 .ipk package produced by ares-package / package-ipk.sh."""

from __future__ import annotations

import json
import struct
import subprocess
import sys
import tarfile
import tempfile
from pathlib import Path


APP_ID = "rocks.spotifast.app"
APP_PREFIX = f"usr/palm/applications/{APP_ID}"
PKG_INFO_PATH = f"usr/palm/packages/{APP_ID}/packageinfo.json"
EXPECTED_AR_MEMBERS = ["debian-binary", "control.tar.gz", "data.tar.gz"]
VALID_ARCHITECTURES = ("arm", "all")
REQUIRED_APPINFO_FIELDS = (
    "id",
    "version",
    "vendor",
    "type",
    "main",
    "title",
    "icon",
    "largeIcon",
    "splashBackground",
    "iconColor",
    "bgColor",
    "resolution",
    "supportGIP",
    "requiredPermissions",
)
EXPECTED_PNG_SIZES = {
    "icon80.png": (80, 80),
    "icon130.png": (130, 130),
    "splashBackground.png": (1920, 1080),
}


def fail(msg: str) -> None:
    print(f"FAIL: {msg}", file=sys.stderr)
    raise SystemExit(1)


def normalize_tar_path(name: str) -> str:
    return name.lstrip("./").rstrip("/")


def check_arm32_elf(data: bytes, label: str) -> None:
    if len(data) < 20 or data[:4] != b"\x7fELF":
        fail(f"{label} is not an ELF binary")
    ei_class = data[4]
    ei_data = data[5]
    if ei_class != 1 or ei_data != 1:
        fail(f"{label} is not 32-bit little-endian ELF (class={ei_class}, data={ei_data})")
    e_machine = struct.unpack("<H", data[18:20])[0]
    if e_machine != 40:  # EM_ARM
        fail(f"{label} is not ARM ELF (e_machine={e_machine}, expected 40)")


def parse_control(text: str) -> dict[str, str]:
    fields: dict[str, str] = {}
    for raw_line in text.splitlines():
        if not raw_line.strip():
            continue
        if ":" not in raw_line:
            fail(f"invalid control line: {raw_line!r}")
        key, val = raw_line.split(":", 1)
        fields[key.strip()] = val.strip()
    return fields


def verify_ipk(ipk_path: Path) -> None:
    ipk_path = ipk_path.resolve()
    if not ipk_path.is_file():
        fail(f"IPK file not found: {ipk_path}")

    ar_list = subprocess.run(
        ["ar", "t", str(ipk_path)],
        check=True,
        capture_output=True,
        text=True,
    )
    members = [line.strip() for line in ar_list.stdout.splitlines() if line.strip()]
    if members != EXPECTED_AR_MEMBERS:
        fail(f"unexpected ar members/order: {members} (expected {EXPECTED_AR_MEMBERS})")

    with tempfile.TemporaryDirectory() as tmpdir:
        tmp = Path(tmpdir)
        subprocess.run(["ar", "x", str(ipk_path)], cwd=tmp, check=True)

        debian_bin = (tmp / "debian-binary").read_bytes()
        if debian_bin != b"2.0\n":
            fail(f"invalid debian-binary content: {debian_bin!r}")

        # Validate control.tar.gz
        with tarfile.open(tmp / "control.tar.gz", "r:gz") as ctar:
            ctrl_member = None
            for m in ctar.getmembers():
                if normalize_tar_path(m.name) == "control" and m.isfile():
                    ctrl_member = m
                    break
            if ctrl_member is None:
                fail(f"control file missing from control.tar.gz: {ctar.getnames()}")
            ctrl_bytes = ctar.extractfile(ctrl_member).read()  # type: ignore[union-attr]
            ctrl = parse_control(ctrl_bytes.decode("utf-8"))

        for req in (
            "Package",
            "Version",
            "Section",
            "Priority",
            "Architecture",
            "Installed-Size",
            "Maintainer",
            "Description",
            "webOS-Package-Format-Version",
        ):
            if not ctrl.get(req):
                fail(f"missing/empty control field: {req}")
        if ctrl["Package"] != APP_ID:
            fail(f"control Package={ctrl['Package']!r}, expected {APP_ID!r}")
        if ctrl["Architecture"] not in VALID_ARCHITECTURES:
            fail(
                f"control Architecture={ctrl['Architecture']!r} is rejected by webOS 3.5 opkg "
                f"(expected one of {VALID_ARCHITECTURES})"
            )
        if ctrl["webOS-Package-Format-Version"] != "2":
            fail(
                f"control webOS-Package-Format-Version={ctrl['webOS-Package-Format-Version']!r}, expected '2'"
            )
        if not ctrl["Installed-Size"].isdigit():
            fail(f"control Installed-Size is not numeric: {ctrl['Installed-Size']!r}")

        # Validate data.tar.gz
        with tarfile.open(tmp / "data.tar.gz", "r:gz") as dtar:
            members_by_path: dict[str, tarfile.TarInfo] = {}
            for m in dtar.getmembers():
                norm = normalize_tar_path(m.name)
                if norm:
                    members_by_path[norm] = m

            for norm in members_by_path:
                if "libstdc++.so.6" in norm or "libstdc++.so" in norm:
                    fail(f"forbidden libstdc++ found in package: {norm}")

            # Verify webOS packageinfo.json (required by appinstalld2 on webOS 3.5)
            if PKG_INFO_PATH not in members_by_path or not members_by_path[PKG_INFO_PATH].isfile():
                fail(f"missing {PKG_INFO_PATH} in data.tar.gz (required by webOS appinstalld2)")
            pkginfo = json.loads(
                dtar.extractfile(members_by_path[PKG_INFO_PATH]).read().decode("utf-8")  # type: ignore[union-attr]
            )
            if pkginfo.get("id") != APP_ID:
                fail(f"packageinfo.json id={pkginfo.get('id')!r}, expected {APP_ID!r}")
            if pkginfo.get("version") != ctrl["Version"]:
                fail(
                    f"packageinfo.json version={pkginfo.get('version')!r} != control Version={ctrl['Version']!r}"
                )

            appinfo_path = f"{APP_PREFIX}/appinfo.json"
            if appinfo_path not in members_by_path:
                fail(f"missing {appinfo_path} in data.tar.gz")

            appinfo_raw = dtar.extractfile(members_by_path[appinfo_path]).read()  # type: ignore[union-attr]
            appinfo = json.loads(appinfo_raw.decode("utf-8"))

            for field in REQUIRED_APPINFO_FIELDS:
                if field not in appinfo:
                    fail(f"missing appinfo.json field: {field}")

            if appinfo["id"] != APP_ID:
                fail(f"appinfo id={appinfo['id']!r}, expected {APP_ID!r}")
            if appinfo["version"] != ctrl["Version"]:
                fail(
                    f"version mismatch: appinfo={appinfo['version']!r} vs control={ctrl['Version']!r}"
                )
            if appinfo["type"] != "native":
                fail(f"appinfo type={appinfo['type']!r}, expected 'native'")
            if appinfo["main"] != "spotifast":
                fail(f"appinfo main={appinfo['main']!r}, expected direct native ELF 'spotifast'")
            if not isinstance(appinfo["requiredPermissions"], list) or not appinfo["requiredPermissions"]:
                fail("appinfo requiredPermissions must be a non-empty list")

            # Check main, icon, largeIcon, splashBackground exist in data.tar.gz
            for ref_key in ("main", "icon", "largeIcon", "splashBackground"):
                rel = appinfo[ref_key]
                full = f"{APP_PREFIX}/{rel}"
                if full not in members_by_path or not members_by_path[full].isfile():
                    fail(f"appinfo {ref_key}={rel!r} missing in data.tar.gz at {full}")

            # Check executable bit on spotifast
            spotifast_path = f"{APP_PREFIX}/spotifast"
            mode = members_by_path[spotifast_path].mode
            if (mode & 0o111) == 0:
                fail(f"{spotifast_path} is not executable (mode={oct(mode)})")

            # Check spotifast ARMv7 ELF
            spotifast_bytes = dtar.extractfile(members_by_path[spotifast_path]).read()  # type: ignore[union-attr]
            check_arm32_elf(spotifast_bytes, "spotifast")

            # Check lib/libSDL2-2.0.so.0
            sdl2_path = f"{APP_PREFIX}/lib/libSDL2-2.0.so.0"
            if sdl2_path not in members_by_path:
                fail(f"missing {sdl2_path}")
            sdl2_bytes = dtar.extractfile(members_by_path[sdl2_path]).read()  # type: ignore[union-attr]
            check_arm32_elf(sdl2_bytes, "lib/libSDL2-2.0.so.0")

            # Check bundled CA bundle
            cacert_path = f"{APP_PREFIX}/cacert.pem"
            if cacert_path not in members_by_path or members_by_path[cacert_path].size == 0:
                fail(f"missing or empty {cacert_path} (required for TLS on webOS 3.5)")

            # Check PNG dimensions
            for png_name, expected_size in EXPECTED_PNG_SIZES.items():
                full = f"{APP_PREFIX}/{png_name}"
                if full not in members_by_path:
                    fail(f"missing PNG asset: {full}")
                png_bytes = dtar.extractfile(members_by_path[full]).read()  # type: ignore[union-attr]
                if len(png_bytes) < 24 or png_bytes[:8] != b"\x89PNG\r\n\x1a\n" or png_bytes[12:16] != b"IHDR":
                    fail(f"{png_name} is not a valid PNG file")
                actual_size = struct.unpack(">II", png_bytes[16:24])
                if actual_size != expected_size:
                    fail(f"{png_name} size={actual_size}, expected {expected_size}")

    print(
        f"OK: {ipk_path.name} verified "
        f"(id={APP_ID}, version={ctrl['Version']}, arch={ctrl['Architecture']}, "
        f"installed-size={ctrl['Installed-Size']})"
    )


def main() -> int:
    if len(sys.argv) != 2:
        print(f"Usage: {Path(sys.argv[0]).name} <path-to-ipk>", file=sys.stderr)
        return 1
    verify_ipk(Path(sys.argv[1]))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

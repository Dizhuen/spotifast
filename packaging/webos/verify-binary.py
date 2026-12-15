#!/usr/bin/env python3
"""
Strict ELF / ABI / GLIBC / Sysroot verification tool for LG webOS 3.5 (ARMv7).
Uses only Python 3 standard library + readelf / objdump.
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
from collections import deque
from pathlib import Path
from typing import Any, Dict, List, Optional, Set, Tuple

FORBIDDEN_DESKTOP_PREFIXES = [
    "libX11",
    "libxcb",
    "libXext",
    "libXcursor",
    "libXi",
    "libXrandr",
    "libdbus-1",
    "libpipewire",
    "libGL.so",
    "libGLX",
    "libasound",
    "libgtk",
    "libgdk",
    "libsecret",
    "libatk",
    "libayatana",
    "libappindicator",
    "libxkbcommon",
]

CXX_RUNTIME_PREFIXES = ("GLIBCXX_", "CXXABI_")

MUST_BUNDLE_LIBS = (
    "libSDL2-2.0.so.0",
    "libSDL2_image-2.0.so.0",
    "libSDL2_mixer-2.0.so.0",
    "libSDL2_ttf-2.0.so.0",
    "libSDL2_net-2.0.so.0",
)


def find_binutils(sysroot: Path) -> Tuple[str, str]:
    """Locate readelf and objdump, preferring the webOS cross-toolchain if present."""
    candidates_readelf = [
        str(sysroot.parent.parent / "bin" / "arm-webos-linux-gnueabi-readelf"),
        shutil.which("arm-webos-linux-gnueabi-readelf") or "",
        shutil.which("readelf") or "",
    ]
    candidates_objdump = [
        str(sysroot.parent.parent / "bin" / "arm-webos-linux-gnueabi-objdump"),
        shutil.which("arm-webos-linux-gnueabi-objdump") or "",
        shutil.which("objdump") or "",
    ]

    readelf_bin = next((c for c in candidates_readelf if c and os.path.isfile(c)), None)
    objdump_bin = next((c for c in candidates_objdump if c and os.path.isfile(c)), None)

    if not readelf_bin:
        raise RuntimeError("Could not find readelf or arm-webos-linux-gnueabi-readelf")
    if not objdump_bin:
        raise RuntimeError("Could not find objdump or arm-webos-linux-gnueabi-objdump")
    return readelf_bin, objdump_bin


def run_tool(cmd: List[str]) -> str:
    env = os.environ.copy()
    env["LC_ALL"] = "C"
    proc = subprocess.run(
        cmd,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"Command {' '.join(cmd)} failed (exit {proc.returncode}): {proc.stderr.strip()}"
        )
    return proc.stdout


def parse_version_tuple(ver_str: str) -> Tuple[int, ...]:
    return tuple(int(part) for part in ver_str.split("."))


def version_exceeds(ver_str: str, max_ver_str: str) -> bool:
    v = parse_version_tuple(ver_str)
    m = parse_version_tuple(max_ver_str)
    # If max_ver_str is "2.12" (2 parts) and ver_str is "2.12.2" (3 parts),
    # compare up to len(m) so 2.12.2 <= 2.12 (per webOS 3.5 / glibc 2.12.2 rule).
    if len(v) > len(m):
        return v[: len(m)] > m
    # Pad shorter v with zeros if max has more components
    v_padded = v + (0,) * (len(m) - len(v))
    return v_padded > m


def parse_elf_header(readelf_out: str) -> Dict[str, str]:
    info: Dict[str, str] = {}
    for line in readelf_out.splitlines():
        if ":" not in line:
            continue
        key, val = line.split(":", 1)
        info[key.strip()] = val.strip()
    return info


def parse_arm_attributes(readelf_a_out: str) -> Dict[str, str]:
    attrs: Dict[str, str] = {}
    for line in readelf_a_out.splitlines():
        line = line.strip()
        if line.startswith("Tag_") and ":" in line:
            k, v = line.split(":", 1)
            attrs[k.strip()] = v.strip()
    return attrs


def parse_dynamic_section(readelf_d_out: str) -> Tuple[List[str], List[str], Optional[str]]:
    needed: List[str] = []
    rpaths: List[str] = []
    soname: Optional[str] = None

    needed_re = re.compile(r"\(NEEDED\)\s+Shared library:\s+\[([^\]]+)\]")
    rpath_re = re.compile(r"\((?:RPATH|RUNPATH)\)\s+Library (?:rpath|runpath):\s+\[([^\]]+)\]")
    soname_re = re.compile(r"\(SONAME\)\s+Library soname:\s+\[([^\]]+)\]")

    for line in readelf_d_out.splitlines():
        m = needed_re.search(line)
        if m:
            needed.append(m.group(1))
            continue
        m = rpath_re.search(line)
        if m:
            for entry in m.group(1).split(":"):
                if entry and entry not in rpaths:
                    rpaths.append(entry)
            continue
        m = soname_re.search(line)
        if m:
            soname = m.group(1)

    return needed, rpaths, soname


def parse_version_needs(readelf_v_out: str) -> Tuple[List[str], List[str]]:
    """
    Parse .gnu.version_r from `readelf -V`.
    Returns (glibc_versions, cxx_versions).
    """
    glibc_versions: List[str] = []
    cxx_versions: List[str] = []

    in_verneed = False
    name_re = re.compile(r"\bName:\s+(\S+)")
    for line in readelf_v_out.splitlines():
        if "Version needs section '.gnu.version_r'" in line:
            in_verneed = True
            continue
        if in_verneed:
            if line.strip() == "" or line.startswith("Version "):
                if line.startswith("Version ") and ".gnu.version_r" not in line:
                    in_verneed = False
                    continue
            m = name_re.search(line)
            if m:
                ver_name = m.group(1)
                if ver_name.startswith("GLIBC_"):
                    v_num = ver_name[len("GLIBC_") :]
                    if re.fullmatch(r"\d+(?:\.\d+)+", v_num):
                        if v_num not in glibc_versions:
                            glibc_versions.append(v_num)
                if ver_name.startswith(CXX_RUNTIME_PREFIXES):
                    if ver_name not in cxx_versions:
                        cxx_versions.append(ver_name)

    return glibc_versions, cxx_versions


def split_sym_version(raw_name: str) -> Tuple[str, Optional[str], bool]:
    """
    Split symbol name like 'printf@GLIBC_2.4 (2)' or 'puts@@GLIBC_2.4'.
    Returns (symbol_name, version_or_none, is_default_version).
    """
    # Strip trailing ' (N)' index from readelf --dyn-syms
    cleaned = re.sub(r"\s+\(\d+\)$", "", raw_name.strip())
    if "@@" in cleaned:
        sym, ver = cleaned.split("@@", 1)
        return sym, ver, True
    if "@" in cleaned:
        sym, ver = cleaned.split("@", 1)
        return sym, ver, False
    return cleaned, None, False


def parse_dynsyms(readelf_dynsyms_out: str) -> Tuple[int, List[Dict[str, Any]], List[Dict[str, Any]]]:
    """
    Parse `readelf --dyn-syms -W` output.
    Returns (total_count, und_syms, exported_syms).
    """
    total_count = 0
    und_syms: List[Dict[str, Any]] = []
    exported_syms: List[Dict[str, Any]] = []

    # Example line:
    #   4: 00000000     0 FUNC    GLOBAL DEFAULT  UND printf@GLIBC_2.4 (2)
    sym_re = re.compile(
        r"^\s*\d+:\s+[0-9a-fA-F]+\s+\d+\s+\S+\s+(\S+)\s+(\S+)\s+(\S+)\s*(.*)$"
    )

    for line in readelf_dynsyms_out.splitlines():
        m = sym_re.match(line)
        if not m:
            continue
        total_count += 1
        bind, vis, ndx, raw_name = m.group(1), m.group(2), m.group(3), m.group(4).strip()
        if not raw_name:
            continue

        sym_name, ver, is_default = split_sym_version(raw_name)
        entry = {
            "name": sym_name,
            "version": ver,
            "is_default": is_default,
            "bind": bind,
            "vis": vis,
            "ndx": ndx,
            "raw": f"{sym_name}@{ver}" if ver else sym_name,
        }

        if ndx == "UND":
            und_syms.append(entry)
        elif vis in ("DEFAULT", "PROTECTED") and bind in ("GLOBAL", "WEAK"):
            exported_syms.append(entry)

    return total_count, und_syms, exported_syms


def parse_objdump_t(objdump_t_out: str) -> Set[str]:
    """
    Parse `objdump -T` output to cross-check dynamic symbol versions and names.
    Returns set of version strings seen (e.g., GLIBC_2.4, GLIBCXX_3.4).
    """
    versions: Set[str] = set()
    # Example: 00000000      DF *UND*	00000000 (GLIBC_2.4)  printf
    ver_re = re.compile(r"\(([A-Za-z0-9_.]+)\)\s+\S+\s*$")
    for line in objdump_t_out.splitlines():
        m = ver_re.search(line)
        if m:
            versions.add(m.group(1))
    return versions


def resolve_sysroot_symlink(path: Path, sysroot: Path) -> Optional[Path]:
    """Resolve symlinks safely within sysroot (handling absolute symlinks inside sysroot)."""
    cur = path
    seen: Set[Path] = set()
    while cur.is_symlink():
        if cur in seen:
            return None
        seen.add(cur)
        target = os.readlink(cur)
        if os.path.isabs(target):
            cur = sysroot / target.lstrip("/")
        else:
            cur = (cur.parent / target).resolve()
            # Ensure resolved relative path stays clean
    if cur.is_file():
        return cur
    return None


def is_must_bundle_lib(lib_name: str) -> bool:
    return any(
        lib_name == prefix or lib_name.startswith(prefix + ".")
        for prefix in MUST_BUNDLE_LIBS
    )


def resolve_library(
    lib_name: str, sysroot: Path, bundled_lib_dir: Optional[Path]
) -> Tuple[Optional[Path], str]:
    """
    Resolve a DT_NEEDED library name to a file path.
    Returns (resolved_path, source_kind) where source_kind is 'bundled', 'sysroot', or 'missing'.
    When bundled_lib_dir is provided, libraries in MUST_BUNDLE_LIBS must be resolved
    exclusively from bundled_lib_dir (never falling back to sysroot).
    """
    if bundled_lib_dir is not None:
        candidate = bundled_lib_dir / lib_name
        if candidate.exists() or candidate.is_symlink():
            resolved = candidate.resolve()
            if resolved.is_file():
                return resolved, "bundled"
        if is_must_bundle_lib(lib_name):
            return None, "missing"

    for subdir in ("lib", "usr/lib"):
        candidate = sysroot / subdir / lib_name
        if candidate.exists() or candidate.is_symlink():
            resolved = resolve_sysroot_symlink(candidate, sysroot)
            if resolved and resolved.is_file():
                return resolved, "sysroot"

    return None, "missing"


def is_forbidden_desktop_lib(lib_name: str) -> bool:
    for prefix in FORBIDDEN_DESKTOP_PREFIXES:
        if prefix == "libGL.so":
            if lib_name == "libGL.so" or lib_name.startswith("libGL.so."):
                return True
        else:
            if lib_name.startswith(prefix):
                return True
    return False


def collect_transitive_exports(
    initial_needed: List[str],
    sysroot: Path,
    bundled_lib_dir: Optional[Path],
    readelf_bin: str,
) -> Tuple[Dict[str, Set[Optional[str]]], List[str]]:
    """
    BFS through DT_NEEDED libraries (including ld-linux.so.3) to collect all exported
    (DEFAULT/PROTECTED, non-UND) symbols and their versions.
    Returns (exports_map: {sym_name: set of versions (None for unversioned)}, scanned_libs).
    """
    exports: Dict[str, Set[Optional[str]]] = {}
    queue: deque[str] = deque(initial_needed)
    if "ld-linux.so.3" not in queue:
        queue.append("ld-linux.so.3")

    visited_paths: Set[Path] = set()
    visited_names: Set[str] = set()
    scanned_libs: List[str] = []

    while queue:
        lib_name = queue.popleft()
        if lib_name in visited_names:
            continue
        visited_names.add(lib_name)

        lib_path, _source = resolve_library(lib_name, sysroot, bundled_lib_dir)
        if not lib_path or lib_path in visited_paths:
            continue
        visited_paths.add(lib_path)
        scanned_libs.append(f"{lib_name} ({lib_path})")

        try:
            d_out = run_tool([readelf_bin, "-d", str(lib_path)])
            sub_needed, _, _ = parse_dynamic_section(d_out)
            for sn in sub_needed:
                if sn not in visited_names:
                    queue.append(sn)

            syms_out = run_tool([readelf_bin, "--dyn-syms", "-W", str(lib_path)])
            _, _, lib_exports = parse_dynsyms(syms_out)
            for sym in lib_exports:
                name = sym["name"]
                ver = sym["version"]
                bucket = exports.setdefault(name, set())
                bucket.add(ver)
                # Versioned exports also satisfy unversioned references if default or only version
                if ver is not None:
                    bucket.add(None)
        except RuntimeError:
            continue

    return exports, scanned_libs


def verify_single_elf(
    binary_path: Path,
    sysroot: Path,
    bundled_lib_dir: Optional[Path],
    max_glibc: str,
    readelf_bin: str,
    objdump_bin: str,
    is_bundled_lib: bool = False,
) -> Dict[str, Any]:
    size_bytes = binary_path.stat().st_size

    h_out = run_tool([readelf_bin, "-h", str(binary_path)])
    a_out = run_tool([readelf_bin, "-A", str(binary_path)])
    d_out = run_tool([readelf_bin, "-d", str(binary_path)])
    v_out = run_tool([readelf_bin, "-V", str(binary_path)])
    dynsyms_out = run_tool([readelf_bin, "--dyn-syms", "-W", str(binary_path)])
    try:
        objdump_out = run_tool([objdump_bin, "-T", str(binary_path)])
    except RuntimeError:
        host_objdump = shutil.which("objdump")
        if host_objdump and host_objdump != objdump_bin:
            try:
                objdump_out = run_tool([host_objdump, "-T", str(binary_path)])
            except RuntimeError:
                objdump_out = ""
        else:
            objdump_out = ""

    hdr = parse_elf_header(h_out)
    arm_attrs = parse_arm_attributes(a_out)
    dt_needed, rpaths, _soname = parse_dynamic_section(d_out)
    verneed_glibc, verneed_cxx = parse_version_needs(v_out)
    total_dyn_syms, und_syms, _exported = parse_dynsyms(dynsyms_out)
    objdump_vers = parse_objdump_t(objdump_out)

    # Gate 1: ELF Header & Architecture
    elf_class = hdr.get("Class", "")
    elf_data = hdr.get("Data", "")
    elf_machine = hdr.get("Machine", "")
    elf_flags = hdr.get("Flags", "")

    g1_reasons: List[str] = []
    if elf_class != "ELF32":
        g1_reasons.append(f"Class is '{elf_class}', expected 'ELF32'")
    if "little endian" not in elf_data.lower():
        g1_reasons.append(f"Data is '{elf_data}', expected little-endian (LSB)")
    if elf_machine != "ARM":
        g1_reasons.append(f"Machine is '{elf_machine}', expected 'ARM'")
    if "Version5 EABI" not in elf_flags:
        g1_reasons.append(f"Flags '{elf_flags}' missing 'Version5 EABI'")
    gate1_passed = len(g1_reasons) == 0

    arch_str = f"{elf_class} / {elf_data} / {elf_machine} / {elf_flags}"

    # Gate 2: ARM EABI / Float ABI
    g2_reasons: List[str] = []
    if "hard-float ABI" in elf_flags:
        g2_reasons.append("Flags indicate 'hard-float ABI'")
        float_abi = "hard-float"
    elif "soft-float ABI" in elf_flags:
        float_abi = "soft-float"
    else:
        g2_reasons.append(f"Flags '{elf_flags}' do not specify 'soft-float ABI'")
        float_abi = "unknown"

    vfp_args = arm_attrs.get("Tag_ABI_VFP_args", "")
    if vfp_args == "VFP registers":
        g2_reasons.append("Tag_ABI_VFP_args is 'VFP registers' (hard-float)")
        float_abi = "hard-float"
    gate2_passed = len(g2_reasons) == 0

    # Gate 3: GLIBC Symbol Version Ceiling
    all_glibc_vers: Set[str] = set(verneed_glibc)
    for sym in und_syms:
        ver = sym["version"]
        if ver and ver.startswith("GLIBC_"):
            v_num = ver[len("GLIBC_") :]
            if re.fullmatch(r"\d+(?:\.\d+)+", v_num):
                all_glibc_vers.add(v_num)
    for ver in objdump_vers:
        if ver.startswith("GLIBC_"):
            v_num = ver[len("GLIBC_") :]
            if re.fullmatch(r"\d+(?:\.\d+)+", v_num):
                all_glibc_vers.add(v_num)

    sorted_glibc = sorted(all_glibc_vers, key=parse_version_tuple)
    max_glibc_found = sorted_glibc[-1] if sorted_glibc else None
    violating_glibc = [v for v in sorted_glibc if version_exceeds(v, max_glibc)]
    gate3_passed = len(violating_glibc) == 0

    # Gate 4: Zero C++ Runtime Dynamic Dependency
    cxx_deps: Set[str] = set(verneed_cxx)
    for sym in und_syms:
        ver = sym["version"]
        if ver and ver.startswith(CXX_RUNTIME_PREFIXES):
            cxx_deps.add(ver)
    for ver in objdump_vers:
        if ver.startswith(CXX_RUNTIME_PREFIXES):
            cxx_deps.add(ver)
    for lib in dt_needed:
        if lib.startswith("libstdc++.so"):
            cxx_deps.add(lib)
    gate4_passed = len(cxx_deps) == 0

    # Gate 5: Zero Forbidden Desktop Libraries
    forbidden_libs = [lib for lib in dt_needed if is_forbidden_desktop_lib(lib)]
    gate5_passed = len(forbidden_libs) == 0

    # Gate 6: DT_NEEDED & RPATH Resolution
    missing_needed_libs: List[str] = []
    uses_bundled_lib = False
    for lib in dt_needed:
        if is_must_bundle_lib(lib):
            uses_bundled_lib = True
        resolved_path, source_kind = resolve_library(lib, sysroot, bundled_lib_dir)
        if source_kind == "missing" or resolved_path is None:
            missing_needed_libs.append(lib)
        elif source_kind == "bundled":
            uses_bundled_lib = True

    rpath_missing_origin = False
    if uses_bundled_lib and not is_bundled_lib:
        if "$ORIGIN/lib" not in rpaths:
            rpath_missing_origin = True

    g6_reasons: List[str] = []
    if missing_needed_libs:
        g6_reasons.append(f"Missing DT_NEEDED libs: {', '.join(missing_needed_libs)}")
    if rpath_missing_origin:
        g6_reasons.append(
            f"Bundled libs used, but '$ORIGIN/lib' not found in DT_RPATH/DT_RUNPATH: {rpaths}"
        )
    gate6_passed = len(g6_reasons) == 0

    # Gate 7: Complete Undefined Symbol Resolution against Real Sysroot
    exports_map, scanned_libs = collect_transitive_exports(
        dt_needed, sysroot, bundled_lib_dir, readelf_bin
    )
    unresolved_global_syms: List[str] = []
    weak_und_syms: List[str] = []

    for sym in und_syms:
        if sym["bind"] == "WEAK":
            weak_und_syms.append(sym["raw"])
            continue
        if sym["bind"] == "GLOBAL":
            name = sym["name"]
            ver = sym["version"]
            available_vers = exports_map.get(name)
            if not available_vers:
                unresolved_global_syms.append(sym["raw"])
            elif ver is not None and ver not in available_vers:
                unresolved_global_syms.append(sym["raw"])

    gate7_passed = len(unresolved_global_syms) == 0

    gates = {
        "gate1_elf_header": {"passed": gate1_passed, "reasons": g1_reasons},
        "gate2_float_abi": {"passed": gate2_passed, "reasons": g2_reasons},
        "gate3_glibc_ceiling": {
            "passed": gate3_passed,
            "max_allowed": max_glibc,
            "max_found": max_glibc_found,
            "versions_found": sorted_glibc,
            "violating_versions": violating_glibc,
        },
        "gate4_zero_cxx_runtime": {
            "passed": gate4_passed,
            "cxx_runtime_deps": sorted(cxx_deps),
        },
        "gate5_zero_forbidden_libs": {
            "passed": gate5_passed,
            "forbidden_libs": forbidden_libs,
        },
        "gate6_dt_needed_rpath": {
            "passed": gate6_passed,
            "missing_libs": missing_needed_libs,
            "uses_bundled_lib": uses_bundled_lib,
            "rpath_missing_origin_lib": rpath_missing_origin,
            "reasons": g6_reasons,
        },
        "gate7_symbol_resolution": {
            "passed": gate7_passed,
            "unresolved_global_syms": unresolved_global_syms,
            "weak_und_syms": weak_und_syms,
            "scanned_libs_count": len(scanned_libs),
        },
    }

    overall_passed = all(g["passed"] for g in gates.values())

    return {
        "binary_path": str(binary_path),
        "size_bytes": size_bytes,
        "arch": arch_str,
        "float_abi": float_abi,
        "max_glibc_version": max_glibc_found,
        "dt_needed": dt_needed,
        "rpath": rpaths,
        "total_dyn_syms": total_dyn_syms,
        "unresolved_global_syms": unresolved_global_syms,
        "weak_und_syms": weak_und_syms,
        "forbidden_libs": forbidden_libs,
        "passed": overall_passed,
        "gates": gates,
    }


def print_report(result: Dict[str, Any], label: str = "TARGET") -> None:
    status = "PASS" if result["passed"] else "FAIL"
    print(f"=== [{label}] {result['binary_path']} -> {status} ===")
    print(f"  Size:               {result['size_bytes']} bytes")
    print(f"  Arch:               {result['arch']}")
    print(f"  Float ABI:          {result['float_abi']}")
    print(f"  Max GLIBC version:  {result['max_glibc_version']}")
    print(f"  DT_NEEDED:          {result['dt_needed']}")
    print(f"  RPATH/RUNPATH:      {result['rpath']}")
    print(f"  Total .dynsym:      {result['total_dyn_syms']}")
    print(f"  WEAK UND syms ({len(result['weak_und_syms'])}): {result['weak_und_syms']}")

    gates = result["gates"]
    print(f"  [Gate 1] ELF Header & Arch:          {'PASS' if gates['gate1_elf_header']['passed'] else 'FAIL'}")
    for r in gates["gate1_elf_header"]["reasons"]:
        print(f"    - {r}")

    print(f"  [Gate 2] ARM Soft-Float ABI:         {'PASS' if gates['gate2_float_abi']['passed'] else 'FAIL'}")
    for r in gates["gate2_float_abi"]["reasons"]:
        print(f"    - {r}")

    g3 = gates["gate3_glibc_ceiling"]
    print(
        f"  [Gate 3] GLIBC <= {g3['max_allowed']}:              {'PASS' if g3['passed'] else 'FAIL'}"
        f" (found: {g3['versions_found']})"
    )
    if g3["violating_versions"]:
        print(f"    - Violating GLIBC versions: {g3['violating_versions']}")

    g4 = gates["gate4_zero_cxx_runtime"]
    print(f"  [Gate 4] Zero C++ Runtime Deps:      {'PASS' if g4['passed'] else 'FAIL'}")
    if g4["cxx_runtime_deps"]:
        print(f"    - Found C++ runtime deps: {g4['cxx_runtime_deps']}")

    g5 = gates["gate5_zero_forbidden_libs"]
    print(f"  [Gate 5] Zero Forbidden Desktop Libs:{'PASS' if g5['passed'] else 'FAIL'}")
    if g5["forbidden_libs"]:
        print(f"    - Found forbidden libs: {g5['forbidden_libs']}")

    g6 = gates["gate6_dt_needed_rpath"]
    print(f"  [Gate 6] DT_NEEDED & RPATH:          {'PASS' if g6['passed'] else 'FAIL'}")
    for r in g6["reasons"]:
        print(f"    - {r}")

    g7 = gates["gate7_symbol_resolution"]
    print(
        f"  [Gate 7] Global UND Sym Resolution:  {'PASS' if g7['passed'] else 'FAIL'}"
        f" (scanned {g7['scanned_libs_count']} libs)"
    )
    if g7["unresolved_global_syms"]:
        print(f"    - Unresolved GLOBAL UND syms: {g7['unresolved_global_syms']}")


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Verify ARMv7 binary ABI, GLIBC versions, and symbols against webOS 3.5 sysroot."
    )
    parser.add_argument("--binary", required=True, help="Path to target ELF binary or .so")
    parser.add_argument("--sysroot", required=True, help="Path to webOS sysroot directory")
    parser.add_argument(
        "--bundled-lib-dir",
        default=None,
        help="Optional directory containing bundled .so libraries (e.g. libSDL2-2.0.so.0)",
    )
    parser.add_argument("--json-out", default=None, help="Optional path to write JSON report")
    parser.add_argument(
        "--max-glibc",
        default="2.12",
        help="Maximum allowed GLIBC symbol version (default: 2.12)",
    )
    args = parser.parse_args()

    binary_path = Path(args.binary)
    sysroot = Path(args.sysroot)
    bundled_lib_dir = Path(args.bundled_lib_dir) if args.bundled_lib_dir else None

    if not binary_path.is_file():
        print(f"ERROR: Binary not found: {binary_path}", file=sys.stderr)
        return 2
    if not sysroot.is_dir():
        print(f"ERROR: Sysroot directory not found: {sysroot}", file=sys.stderr)
        return 2
    if bundled_lib_dir is not None and not bundled_lib_dir.is_dir():
        print(f"ERROR: Bundled lib dir not found: {bundled_lib_dir}", file=sys.stderr)
        return 2

    readelf_bin, objdump_bin = find_binutils(sysroot)

    main_result = verify_single_elf(
        binary_path=binary_path,
        sysroot=sysroot,
        bundled_lib_dir=bundled_lib_dir,
        max_glibc=args.max_glibc,
        readelf_bin=readelf_bin,
        objdump_bin=objdump_bin,
        is_bundled_lib=False,
    )
    print_report(main_result, label="BINARY")

    bundled_results: List[Dict[str, Any]] = []
    if bundled_lib_dir is not None:
        seen_real: Set[Path] = set()
        for entry in sorted(bundled_lib_dir.iterdir()):
            if ".so" not in entry.name:
                continue
            real = entry.resolve()
            if not real.is_file() or real in seen_real:
                continue
            seen_real.add(real)
            b_res = verify_single_elf(
                binary_path=real,
                sysroot=sysroot,
                bundled_lib_dir=bundled_lib_dir,
                max_glibc=args.max_glibc,
                readelf_bin=readelf_bin,
                objdump_bin=objdump_bin,
                is_bundled_lib=True,
            )
            bundled_results.append(b_res)
            print_report(b_res, label="BUNDLED_LIB")

    overall_passed = main_result["passed"] and all(r["passed"] for r in bundled_results)
    report_json = dict(main_result)
    report_json["passed"] = overall_passed
    if bundled_lib_dir is not None:
        report_json["bundled_libs"] = bundled_results

    if args.json_out:
        out_path = Path(args.json_out)
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(json.dumps(report_json, indent=2) + "\n", encoding="utf-8")

    return 0 if overall_passed else 1


if __name__ == "__main__":
    sys.exit(main())

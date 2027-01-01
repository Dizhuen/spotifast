#!/usr/bin/env python3
"""
Automated unittest suite for packaging/webos/verify-binary.py against the real
LG webOS 3.5 SDK & sysroot.
"""

import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
VERIFY_SCRIPT = Path(__file__).resolve().parent / "verify-binary.py"
DEFAULT_SDK = Path(os.environ.get("WEBOS_SDK_DIR", "/opt/webos-sdk"))
WEBOS_SDK = Path(os.environ.get("WEBOS_SDK", str(DEFAULT_SDK)))
WEBOS_SYSROOT = Path(
    os.environ.get(
        "WEBOS_SYSROOT",
        str(WEBOS_SDK / "arm-webos-linux-gnueabi" / "sysroot"),
    )
)
ARM_GCC = WEBOS_SDK / "bin" / "arm-webos-linux-gnueabi-gcc"
ARM_GXX = WEBOS_SDK / "bin" / "arm-webos-linux-gnueabi-g++"


class TestVerifyBinary(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        if not VERIFY_SCRIPT.is_file():
            raise RuntimeError(f"Missing {VERIFY_SCRIPT}")
        if not WEBOS_SYSROOT.is_dir():
            raise RuntimeError(f"Missing webOS sysroot: {WEBOS_SYSROOT}")
        if not ARM_GCC.is_file():
            raise RuntimeError(f"Missing arm-webos-linux-gnueabi-gcc: {ARM_GCC}")
        cls.tmpdir = Path(tempfile.mkdtemp(prefix="webos-verify-test-"))

    @classmethod
    def tearDownClass(cls) -> None:
        shutil.rmtree(cls.tmpdir, ignore_errors=True)

    def run_verify(
        self,
        binary: Path,
        bundled_lib_dir: Path | None = None,
        max_glibc: str = "2.12",
        json_name: str = "report.json",
    ) -> tuple[int, str, dict]:
        json_out = self.tmpdir / json_name
        cmd = [
            sys.executable,
            str(VERIFY_SCRIPT),
            "--binary",
            str(binary),
            "--sysroot",
            str(WEBOS_SYSROOT),
            "--max-glibc",
            max_glibc,
            "--json-out",
            str(json_out),
        ]
        if bundled_lib_dir is not None:
            cmd.extend(["--bundled-lib-dir", str(bundled_lib_dir)])

        proc = subprocess.run(
            cmd,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            check=False,
        )
        data = {}
        if json_out.is_file():
            data = json.loads(json_out.read_text(encoding="utf-8"))
        return proc.returncode, proc.stdout, data

    def test_01_valid_armv7_c_binary_passes(self) -> None:
        src = self.tmpdir / "valid.c"
        bin_path = self.tmpdir / "valid_arm"
        src.write_text(
            "#include <stdio.h>\n"
            "#include <math.h>\n"
            "#include <pthread.h>\n"
            "static void *worker(void *p) { return p; }\n"
            "int main(void) {\n"
            "    pthread_t t;\n"
            "    pthread_create(&t, NULL, worker, NULL);\n"
            "    pthread_join(t, NULL);\n"
            '    printf("ok %f\\n", sqrt(2.0));\n'
            "    return 0;\n"
            "}\n",
            encoding="utf-8",
        )
        subprocess.run(
            [str(ARM_GCC), str(src), "-O2", "-lm", "-lpthread", "-o", str(bin_path)],
            check=True,
        )
        rc, out, data = self.run_verify(bin_path, json_name="valid_arm.json")
        self.assertEqual(rc, 0, msg=f"Expected PASS, got:\n{out}")
        self.assertTrue(data["passed"])
        self.assertEqual(data["float_abi"], "soft-float")
        self.assertEqual(data["unresolved_global_syms"], [])
        self.assertEqual(data["forbidden_libs"], [])
        self.assertGreater(data["size_bytes"], 0)
        self.assertGreater(data["total_dyn_syms"], 0)

    def test_02_real_sysroot_sdl2_passes(self) -> None:
        sdl2_so = WEBOS_SYSROOT / "usr" / "lib" / "libSDL2-2.0.so.0.3200.10"
        self.assertTrue(sdl2_so.is_file(), f"Missing {sdl2_so}")
        rc, out, data = self.run_verify(sdl2_so, json_name="sdl2.json")
        self.assertEqual(rc, 0, msg=f"Expected PASS on SDL2, got:\n{out}")
        self.assertTrue(data["passed"])
        self.assertEqual(data["float_abi"], "soft-float")
        self.assertEqual(data["max_glibc_version"], "2.9")
        self.assertEqual(data["unresolved_global_syms"], [])

    def test_03_bundled_sdl2_rpath_gate6(self) -> None:
        bundled_dir = self.tmpdir / "bundled_sdl"
        bundled_dir.mkdir(exist_ok=True)
        sdl2_real = WEBOS_SYSROOT / "usr" / "lib" / "libSDL2-2.0.so.0.3200.10"
        shutil.copy2(sdl2_real, bundled_dir / "libSDL2-2.0.so.0.3200.10")
        link_so = bundled_dir / "libSDL2-2.0.so.0"
        if not link_so.exists():
            link_so.symlink_to("libSDL2-2.0.so.0.3200.10")

        src = self.tmpdir / "sdl_app.c"
        src.write_text(
            "int SDL_Init(unsigned int flags);\n"
            "void SDL_Quit(void);\n"
            "int main(void) { SDL_Init(0); SDL_Quit(); return 0; }\n",
            encoding="utf-8",
        )

        # With $ORIGIN/lib -> PASS
        bin_ok = self.tmpdir / "sdl_app_ok"
        subprocess.run(
            [
                str(ARM_GCC),
                str(src),
                "-L",
                str(WEBOS_SYSROOT / "usr" / "lib"),
                "-lSDL2",
                "-Wl,-rpath,$ORIGIN/lib",
                "-o",
                str(bin_ok),
            ],
            check=True,
        )
        rc, out, data = self.run_verify(
            bin_ok, bundled_lib_dir=bundled_dir, json_name="sdl_app_ok.json"
        )
        self.assertEqual(rc, 0, msg=f"Expected PASS with $ORIGIN/lib, got:\n{out}")
        self.assertTrue(data["passed"])
        self.assertIn("$ORIGIN/lib", data["rpath"])

        # Without $ORIGIN/lib -> FAIL Gate 6
        bin_no_rpath = self.tmpdir / "sdl_app_no_rpath"
        subprocess.run(
            [
                str(ARM_GCC),
                str(src),
                "-L",
                str(WEBOS_SYSROOT / "usr" / "lib"),
                "-lSDL2",
                "-o",
                str(bin_no_rpath),
            ],
            check=True,
        )
        rc, out, data = self.run_verify(
            bin_no_rpath, bundled_lib_dir=bundled_dir, json_name="sdl_app_no_rpath.json"
        )
        self.assertNotEqual(rc, 0)
        self.assertFalse(data["passed"])
        self.assertFalse(data["gates"]["gate6_dt_needed_rpath"]["passed"])
        self.assertTrue(data["gates"]["gate6_dt_needed_rpath"]["rpath_missing_origin_lib"])

    def test_04_x86_64_elf_fails_gate1(self) -> None:
        host_bin = Path("/bin/ls")
        if not host_bin.is_file():
            self.skipTest("/bin/ls not available")
        rc, out, data = self.run_verify(host_bin, json_name="x86_64.json")
        self.assertNotEqual(rc, 0)
        self.assertFalse(data["passed"])
        self.assertFalse(data["gates"]["gate1_elf_header"]["passed"])

    def test_05_hard_float_elf_fails_gate2(self) -> None:
        src = self.tmpdir / "hardfloat.c"
        so_hf = self.tmpdir / "libhardfloat.so"
        src.write_text("double add_d(double a, double b) { return a + b; }\n", encoding="utf-8")
        subprocess.run(
            [
                str(ARM_GCC),
                str(src),
                "-mfloat-abi=hard",
                "-mfpu=vfpv3",
                "-shared",
                "-nostdlib",
                "-fPIC",
                "-o",
                str(so_hf),
            ],
            check=True,
        )
        rc, out, data = self.run_verify(so_hf, json_name="hardfloat.json")
        self.assertNotEqual(rc, 0)
        self.assertFalse(data["passed"])
        self.assertFalse(data["gates"]["gate2_float_abi"]["passed"])
        self.assertEqual(data["float_abi"], "hard-float")

    def test_06_glibc_ceiling_fails_gate3(self) -> None:
        sdl2_so = WEBOS_SYSROOT / "usr" / "lib" / "libSDL2-2.0.so.0.3200.10"
        # SDL2 requires GLIBC_2.9, so max-glibc 2.8 must fail Gate 3
        rc, out, data = self.run_verify(
            sdl2_so, max_glibc="2.8", json_name="glibc_ceiling.json"
        )
        self.assertNotEqual(rc, 0)
        self.assertFalse(data["passed"])
        self.assertFalse(data["gates"]["gate3_glibc_ceiling"]["passed"])
        self.assertIn("2.9", data["gates"]["gate3_glibc_ceiling"]["violating_versions"])

    def test_07_dynamic_libstdcxx_fails_gate4(self) -> None:
        if not ARM_GXX.is_file():
            self.skipTest("arm-webos-linux-gnueabi-g++ not found")
        src = self.tmpdir / "cpp_dyn.cpp"
        bin_cpp = self.tmpdir / "cpp_dyn"
        src.write_text(
            "#include <iostream>\n"
            "int main() { std::cout << \"hi\" << std::endl; return 0; }\n",
            encoding="utf-8",
        )
        subprocess.run([str(ARM_GXX), str(src), "-o", str(bin_cpp)], check=True)
        rc, out, data = self.run_verify(bin_cpp, json_name="cpp_dyn.json")
        self.assertNotEqual(rc, 0)
        self.assertFalse(data["passed"])
        self.assertFalse(data["gates"]["gate4_zero_cxx_runtime"]["passed"])
        self.assertTrue(len(data["gates"]["gate4_zero_cxx_runtime"]["cxx_runtime_deps"]) > 0)

    def test_08_forbidden_desktop_lib_fails_gate5(self) -> None:
        lib_dir = self.tmpdir / "forbidden_libs"
        lib_dir.mkdir(exist_ok=True)
        x11_src = self.tmpdir / "fake_x11.c"
        x11_so = lib_dir / "libX11.so.6"
        x11_src.write_text("int XOpenDisplay(void *d) { return 0; }\n", encoding="utf-8")
        subprocess.run(
            [
                str(ARM_GCC),
                str(x11_src),
                "-shared",
                "-fPIC",
                "-Wl,-soname,libX11.so.6",
                "-o",
                str(x11_so),
            ],
            check=True,
        )
        app_src = self.tmpdir / "use_x11.c"
        app_bin = self.tmpdir / "use_x11"
        app_src.write_text(
            "int XOpenDisplay(void *d);\n"
            "int main(void) { return XOpenDisplay(0); }\n",
            encoding="utf-8",
        )
        subprocess.run(
            [
                str(ARM_GCC),
                str(app_src),
                str(x11_so),
                "-Wl,-rpath,$ORIGIN/lib",
                "-o",
                str(app_bin),
            ],
            check=True,
        )
        rc, out, data = self.run_verify(
            app_bin, bundled_lib_dir=lib_dir, json_name="forbidden_x11.json"
        )
        self.assertNotEqual(rc, 0)
        self.assertFalse(data["passed"])
        self.assertFalse(data["gates"]["gate5_zero_forbidden_libs"]["passed"])
        self.assertIn("libX11.so.6", data["forbidden_libs"])

    def test_09_missing_lib_and_unresolved_symbol_fail_gate6_and_gate7(self) -> None:
        lib_dir = self.tmpdir / "custom_libs"
        lib_dir.mkdir(exist_ok=True)
        lib_src = self.tmpdir / "libcustom.c"
        lib_so = lib_dir / "libcustom.so.1"
        lib_src.write_text("int custom_magic_sym(void) { return 42; }\n", encoding="utf-8")
        subprocess.run(
            [
                str(ARM_GCC),
                str(lib_src),
                "-shared",
                "-fPIC",
                "-Wl,-soname,libcustom.so.1",
                "-o",
                str(lib_so),
            ],
            check=True,
        )
        app_src = self.tmpdir / "use_custom.c"
        app_bin = self.tmpdir / "use_custom"
        app_src.write_text(
            "int custom_magic_sym(void);\n"
            "int main(void) { return custom_magic_sym(); }\n",
            encoding="utf-8",
        )
        subprocess.run(
            [
                str(ARM_GCC),
                str(app_src),
                str(lib_so),
                "-Wl,-rpath,$ORIGIN/lib",
                "-o",
                str(app_bin),
            ],
            check=True,
        )

        # Case A: Replace libcustom.so.1 with empty library (missing symbol) -> Gate 6 PASS, Gate 7 FAIL
        empty_src = self.tmpdir / "libcustom_empty.c"
        empty_src.write_text("int other_sym(void) { return 1; }\n", encoding="utf-8")
        subprocess.run(
            [
                str(ARM_GCC),
                str(empty_src),
                "-shared",
                "-fPIC",
                "-Wl,-soname,libcustom.so.1",
                "-o",
                str(lib_so),
            ],
            check=True,
        )
        rc, out, data = self.run_verify(
            app_bin, bundled_lib_dir=lib_dir, json_name="unresolved_sym.json"
        )
        self.assertNotEqual(rc, 0)
        self.assertFalse(data["passed"])
        self.assertTrue(data["gates"]["gate6_dt_needed_rpath"]["passed"])
        self.assertFalse(data["gates"]["gate7_symbol_resolution"]["passed"])
        self.assertIn("custom_magic_sym", data["unresolved_global_syms"])

        # Case B: Delete libcustom.so.1 -> Gate 6 FAIL and Gate 7 FAIL
        lib_so.unlink()
        rc, out, data = self.run_verify(
            app_bin, bundled_lib_dir=lib_dir, json_name="missing_lib.json"
        )
        self.assertNotEqual(rc, 0)
        self.assertFalse(data["passed"])
        self.assertFalse(data["gates"]["gate6_dt_needed_rpath"]["passed"])
        self.assertIn("libcustom.so.1", data["gates"]["gate6_dt_needed_rpath"]["missing_libs"])
        self.assertFalse(data["gates"]["gate7_symbol_resolution"]["passed"])
        self.assertIn("custom_magic_sym", data["unresolved_global_syms"])

    def test_10_must_bundle_sdl2_without_rpath_or_missing_in_bundled_dir_fails_gate6(self) -> None:
        src = self.tmpdir / "sdl_must_bundle.c"
        src.write_text(
            "int SDL_Init(unsigned int flags);\n"
            "void SDL_Quit(void);\n"
            "int main(void) { SDL_Init(0); SDL_Quit(); return 0; }\n",
            encoding="utf-8",
        )

        # Binary with DT_NEEDED: libSDL2-2.0.so.0 and empty RPATH/RUNPATH
        bin_no_rpath = self.tmpdir / "sdl_must_bundle_no_rpath"
        subprocess.run(
            [
                str(ARM_GCC),
                str(src),
                "-L",
                str(WEBOS_SYSROOT / "usr" / "lib"),
                "-lSDL2",
                "-o",
                str(bin_no_rpath),
            ],
            check=True,
        )

        # Case A: without --bundled-lib-dir -> MUST STILL FAIL Gate 6 (uses_bundled_lib=True, missing $ORIGIN/lib)
        rc, out, data = self.run_verify(
            bin_no_rpath, bundled_lib_dir=None, json_name="sdl_no_rpath_no_bundled_dir.json"
        )
        self.assertNotEqual(rc, 0, msg=f"Expected FAIL without --bundled-lib-dir, got:\n{out}")
        self.assertFalse(data["passed"])
        self.assertFalse(data["gates"]["gate6_dt_needed_rpath"]["passed"])
        self.assertTrue(data["gates"]["gate6_dt_needed_rpath"]["uses_bundled_lib"])
        self.assertTrue(data["gates"]["gate6_dt_needed_rpath"]["rpath_missing_origin_lib"])

        # Case B: with --bundled-lib-dir containing SDL2 -> MUST FAIL Gate 6 (missing $ORIGIN/lib)
        bundled_dir = self.tmpdir / "bundled_sdl_case_b"
        bundled_dir.mkdir(exist_ok=True)
        sdl2_real = WEBOS_SYSROOT / "usr" / "lib" / "libSDL2-2.0.so.0.3200.10"
        shutil.copy2(sdl2_real, bundled_dir / "libSDL2-2.0.so.0.3200.10")
        link_so = bundled_dir / "libSDL2-2.0.so.0"
        if not link_so.exists():
            link_so.symlink_to("libSDL2-2.0.so.0.3200.10")

        rc, out, data = self.run_verify(
            bin_no_rpath, bundled_lib_dir=bundled_dir, json_name="sdl_no_rpath_with_bundled_dir.json"
        )
        self.assertNotEqual(rc, 0, msg=f"Expected FAIL with --bundled-lib-dir, got:\n{out}")
        self.assertFalse(data["passed"])
        self.assertFalse(data["gates"]["gate6_dt_needed_rpath"]["passed"])
        self.assertTrue(data["gates"]["gate6_dt_needed_rpath"]["rpath_missing_origin_lib"])

        # Case C: binary HAS $ORIGIN/lib RPATH, but --bundled-lib-dir is empty -> MUST NOT fall back to sysroot (FAIL Gate 6)
        bin_with_rpath = self.tmpdir / "sdl_must_bundle_with_rpath"
        subprocess.run(
            [
                str(ARM_GCC),
                str(src),
                "-L",
                str(WEBOS_SYSROOT / "usr" / "lib"),
                "-lSDL2",
                "-Wl,-rpath,$ORIGIN/lib",
                "-o",
                str(bin_with_rpath),
            ],
            check=True,
        )
        empty_bundled_dir = self.tmpdir / "empty_bundled_dir"
        empty_bundled_dir.mkdir(exist_ok=True)
        rc, out, data = self.run_verify(
            bin_with_rpath, bundled_lib_dir=empty_bundled_dir, json_name="sdl_missing_in_bundled_dir.json"
        )
        self.assertNotEqual(rc, 0, msg=f"Expected FAIL when SDL2 missing in bundled_dir, got:\n{out}")
        self.assertFalse(data["passed"])
        self.assertFalse(data["gates"]["gate6_dt_needed_rpath"]["passed"])
        self.assertIn("libSDL2-2.0.so.0", data["gates"]["gate6_dt_needed_rpath"]["missing_libs"])


if __name__ == "__main__":
    unittest.main(verbosity=2)

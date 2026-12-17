//! Compiles translations, embeds Windows resources and links GLEW for libprojectM.

/// Known names for vcpkg's static GLEW library, in preferred order.
/// Names differ across vcpkg versions and triplets, so use the installed one.
#[cfg(windows)]
const GLEW_NAMES: &[&str] = &["glew32s", "libglew32", "glew32"];

/// Returns the vcpkg triplet matching the target architecture and CRT mode.
#[cfg(windows)]
fn vcpkg_triplet() -> Option<String> {
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => "x64",
        Ok("aarch64") => "arm64",
        _ => return None,
    };
    let static_crt = std::env::var("CARGO_CFG_TARGET_FEATURE")
        .unwrap_or_default()
        .split(',')
        .any(|feature| feature == "crt-static");
    let suffix = if static_crt { "static" } else { "static-md" };
    Some(format!("{arch}-windows-{suffix}"))
}

/// Returns the known GLEW library installed in `lib`.
#[cfg(windows)]
fn glew_library(lib: &std::path::Path) -> Option<&'static str> {
    let present: Vec<String> = std::fs::read_dir(lib)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()?.eq_ignore_ascii_case("lib") {
                Some(path.file_stem()?.to_str()?.to_ascii_lowercase())
            } else {
                None
            }
        })
        .collect();
    GLEW_NAMES
        .iter()
        .copied()
        .find(|name| present.iter().any(|found| found == name))
}

fn main() {
    emit_webos_port_version();
    #[cfg(feature = "soloist-native-audio")]
    native_soloist_audio();
    webos_glibc_compat();
    fastframe_i18n::build::compile_catalogs("assets/i18n");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=packaging/windows/spotifast.ico");
        let mut resource = winresource::WindowsResource::new();
        resource
            .set_icon("packaging/windows/spotifast.ico")
            .set("ProductName", "Spotifast")
            // Task Manager and the Windows mixer name the process by its description.
            .set("FileDescription", "Spotifast");
        if let Err(error) = resource.compile() {
            println!("cargo:warning=Windows resources not embedded: {error}");
        }
        // Static libprojectM requires the GLEW library installed by vcpkg.
        if std::env::var_os("CARGO_FEATURE_MILKDROP").is_some() {
            println!("cargo:rerun-if-env-changed=VCPKG_INSTALLATION_ROOT");
            if let (Some(root), Some(triplet)) =
                (std::env::var_os("VCPKG_INSTALLATION_ROOT"), vcpkg_triplet())
            {
                let lib = std::path::Path::new(&root)
                    .join("installed")
                    .join(triplet)
                    .join("lib");
                println!("cargo:rustc-link-search=native={}", lib.display());
                match glew_library(&lib) {
                    Some(name) => println!("cargo:rustc-link-lib=static={name}"),
                    None => {
                        // Include the directory listing in the error for diagnosis.
                        let listing = std::fs::read_dir(&lib)
                            .map(|entries| {
                                entries
                                    .flatten()
                                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .unwrap_or_else(|error| format!("unreadable: {error}"));
                        println!(
                            "cargo:warning=no GLEW library in {}; it holds: {listing}",
                            lib.display()
                        );
                    }
                }
            }
        }
    }
}

#[cfg(feature = "soloist-native-audio")]
fn native_soloist_audio() {
    let target = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let source = match target.as_str() {
        "macos" => "src/soloist/native/macos.mm",
        "windows" => "src/soloist/native/windows.cpp",
        _ => return,
    };
    println!("cargo:rerun-if-changed={source}");
    println!("cargo:rerun-if-changed=src/soloist/native/audio.h");
    let mut build = cc::Build::new();
    build.cpp(true).std("c++17").file(source);
    if target == "macos" {
        build.flag("-fobjc-arc");
        for framework in ["Foundation", "CoreAudio", "AudioToolbox"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    } else {
        build.flag_if_supported("/EHsc");
        println!("cargo:rustc-link-lib=mmdevapi");
        println!("cargo:rustc-link-lib=ole32");
        println!("cargo:rustc-link-lib=uuid");
    }
    build.compile("spotifast_soloist_audio");
}

/// Compiles and links the glibc 2.12.2 compatibility shim after `libstd` when
/// targeting LG webOS 3.5 (`armv7-unknown-linux-gnueabi` with `--features webos`).
fn webos_glibc_compat() {
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let webos = std::env::var_os("CARGO_FEATURE_WEBOS").is_some();
    if arch != "arm" || os != "linux" || !webos {
        return;
    }

    let source = "packaging/webos/glibc_compat.c";
    println!("cargo:rerun-if-changed={source}");
    println!("cargo:rerun-if-env-changed=CC_armv7_unknown_linux_gnueabi");
    println!("cargo:rerun-if-env-changed=CC");

    let cc = std::env::var("CC_armv7_unknown_linux_gnueabi")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| std::env::var("CC").ok().filter(|value| !value.is_empty()))
        .unwrap_or_else(|| "arm-webos-linux-gnueabi-gcc".to_string());

    let out_dir = std::path::PathBuf::from(
        std::env::var_os("OUT_DIR").expect("OUT_DIR must be set by Cargo"),
    );
    let obj = out_dir.join("glibc_compat.o");

    let status = std::process::Command::new(&cc)
        .args([
            "-c",
            "-O2",
            "-fPIC",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-DWEBOS_WRAP_SYSCALL",
            "-march=armv7-a",
            "-mtune=cortex-a9",
            "-mfpu=neon-vfpv3",
            "-mfloat-abi=softfp",
            source,
            "-o",
        ])
        .arg(&obj)
        .status()
        .unwrap_or_else(|error| panic!("failed to invoke webOS C compiler `{cc}`: {error}"));

    assert!(
        status.success(),
        "`{cc}` failed to compile {source} with status {status}"
    );

    // Export `getrandom` in the binary's dynamic symbol table so `getrandom-0.3`
    // (`rand-0.9` / `ThreadRng`) discovers our ChaCha20-backed shim via
    // `dlsym(RTLD_DEFAULT, "getrandom")` on glibc 2.12.2 / Linux 3.10.
    let dynsym_list = out_dir.join("webos_dynsym.list");
    std::fs::write(
        &dynsym_list,
        "{
    getrandom;
};
",
    )
    .unwrap_or_else(|error| panic!("failed to write {}: {error}", dynsym_list.display()));

    // Link as a trailing linker argument so it follows libstd and satisfies
    // symbols such as `getauxval` referenced by Rust std on ARMv7 Linux.
    println!("cargo:rustc-link-arg={}", obj.display());
    println!(
        "cargo:rustc-link-arg=-Wl,--dynamic-list={}",
        dynsym_list.display()
    );
    // Intercept direct `syscall(SYS_getrandom, ...)` calls from `getrandom-0.2`
    // (`ring` / `rustls` / `librespot`) when `/dev/urandom` is missing in the
    // webOS 3.5 app jailer sandbox.
    println!("cargo:rustc-link-arg=-Wl,--wrap=syscall");
}

fn emit_webos_port_version() {
    let appinfo_path = "packaging/webos/appinfo.json";
    println!("cargo:rerun-if-changed={appinfo_path}");
    let version = std::fs::read_to_string(appinfo_path)
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                let trimmed = line.trim();
                let rest = trimmed.strip_prefix(r#""version""#)?;
                let rest = rest.trim_start().strip_prefix(':')?;
                let rest = rest.trim_start().strip_prefix('"')?;
                let end = rest.find('"')?;
                let val = rest[..end].trim();
                (!val.is_empty()).then(|| val.to_string())
            })
        })
        .unwrap_or_else(|| "0.0.1".to_string());
    println!("cargo:rustc-env=SPOTIFAST_WEBOS_VERSION={version}");

    if std::path::Path::new(".git/HEAD").exists() {
        println!("cargo:rerun-if-changed=.git/HEAD");
    }
    let git_sha = std::env::var("GITHUB_SHA")
        .ok()
        .map(|s| s.trim().chars().take(7).collect::<String>())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::process::Command::new("git")
                .args(["rev-parse", "--short=7", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "dev".to_string());
    println!("cargo:rustc-env=SPOTIFAST_WEBOS_GIT_SHA={git_sha}");
}

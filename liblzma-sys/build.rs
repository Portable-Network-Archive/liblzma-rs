use std::env;
use std::fs;
use std::path::PathBuf;

#[path = "build/configure.rs"]
mod configure;

const SKIP_FILENAMES: &[&str] = &["crc32_small", "crc64_small", "crc_clmul_consts_gen"];
const MIN_LIBLZMA: &str = "5.8.0";

fn main() {
    let target = env::var("TARGET").unwrap();

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=LZMA_API_STATIC");
    let want_static = cfg!(feature = "static") || env::var("LZMA_API_STATIC").is_ok();
    let msvc = target.contains("msvc");

    // If a static link is desired, we compile from source.
    // If we're compiling for MSVC, pkg-config runs a risk of picking up MinGW
    // libraries by accident, so disable it.
    //
    // Otherwise, check the system to see if it has a lzma library already
    // installed that we can use.
    let mut config = pkg_config::Config::new();
    // Skip liblzma version check if `uncheck_liblzma_version` feature flag enabled.
    if !cfg!(feature = "uncheck_liblzma_version") {
        config.atleast_version(MIN_LIBLZMA);
    }
    if !want_static && !msvc {
        let pkg = config.probe("liblzma");

        if pkg.is_ok() {
            return;
        }
    }

    let want_parallel = cfg!(feature = "parallel");
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap();
    track_vendored_inputs(&target, &target_os);

    if cfg!(target_os = "macos") && target_os == "macos" {
        // Xcode's compiler driver otherwise lets this override the macOS target.
        env::remove_var("IPHONEOS_DEPLOYMENT_TARGET");
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    println!("cargo:root={}", out_dir.display());
    let include_dir = env::current_dir().unwrap().join("xz/src/liblzma/api");
    println!("cargo:include={}", include_dir.display());

    let mut src_files = [
        "xz/src/liblzma/common",
        "xz/src/liblzma/lzma",
        "xz/src/liblzma/lz",
        "xz/src/liblzma/check",
        "xz/src/liblzma/delta",
        "xz/src/liblzma/rangecoder",
        "xz/src/liblzma/simple",
    ]
    .iter()
    .flat_map(|dir| read_dir_files(dir))
    .chain(vec![
        "xz/src/common/tuklib_cgroup.c".into(),
        "xz/src/common/tuklib_cpucores.c".into(),
        "xz/src/common/tuklib_physmem.c".into(),
    ])
    .collect::<Vec<_>>();

    if !want_parallel {
        src_files = src_files
            .into_iter()
            .filter(|path| !path.file_stem().unwrap().to_str().unwrap().ends_with("mt"))
            .collect::<Vec<_>>();
    }

    // sort to make build reproducible.
    src_files.sort();

    let mut build = cc::Build::new();

    if !cfg!(debug_assertions) {
        build.define("NDEBUG", None);
    }

    build
        .files(src_files)
        .define("HAVE_CONFIG_H", "1")
        .include("xz/src/liblzma/api")
        .include("xz/src/liblzma/lzma")
        .include("xz/src/liblzma/lz")
        .include("xz/src/liblzma/check")
        .include("xz/src/liblzma/simple")
        .include("xz/src/liblzma/delta")
        .include("xz/src/liblzma/common")
        .include("xz/src/liblzma/rangecoder")
        .include("xz/src/common")
        .include(&out_dir);

    if cfg!(feature = "fat-lto") {
        build.flag_if_supported("-flto");
    } else if cfg!(feature = "thin-lto") {
        // find the first flag in `flags` that is supported and add that to.
        let flags = ["-flto=thin", "-flto"];
        let option = flags
            .into_iter()
            .find(|flag| build.is_flag_supported(flag).unwrap_or_default());
        if let Some(flag) = option {
            build.flag(flag);
        }
    }
    let target_endian = env::var("CARGO_CFG_TARGET_ENDIAN").unwrap();
    let target_pointer_width = env::var("CARGO_CFG_TARGET_POINTER_WIDTH")
        .unwrap()
        .parse()
        .unwrap();
    let wasm_shim = target == "wasm32-unknown-unknown" || target.starts_with("wasm32-wasi");
    if wasm_shim {
        for header in ["assert.h", "stdlib.h", "string.h"] {
            println!("cargo:rerun-if-changed=wasm-shim/{header}");
        }
        build.include("wasm-shim");
    }
    let dependencies = configure::configure(
        &mut build,
        &out_dir,
        &target_os,
        &target_endian,
        target_pointer_width,
        want_parallel,
        wasm_shim,
    );

    build.compile("liblzma.a");
    for library in dependencies {
        println!("cargo:rustc-link-lib={library}");
    }
}

fn track_vendored_inputs(target: &str, target_os: &str) {
    for path in [
        "build/configure.rs",
        "config.h",
        "xz/src/common",
        "xz/src/liblzma",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }

    println!("cargo:rerun-if-env-changed=CRATE_CC_NO_DEFAULTS");
    println!("cargo:rerun-if-env-changed=CROSS_COMPILE");
    for name in ["CPATH", "C_INCLUDE_PATH", "LIBRARY_PATH"] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    if target.contains("msvc") {
        for name in ["CL", "_CL_", "INCLUDE", "LIB", "LIBPATH"] {
            println!("cargo:rerun-if-env-changed={name}");
        }
    }
    if target.contains("-apple-") {
        for name in ["SDKROOT", "DEVELOPER_DIR", "TOOLCHAINS"] {
            println!("cargo:rerun-if-env-changed={name}");
        }
        let deployment = match target_os {
            "macos" => Some("MACOSX_DEPLOYMENT_TARGET"),
            "ios" => Some("IPHONEOS_DEPLOYMENT_TARGET"),
            "tvos" => Some("TVOS_DEPLOYMENT_TARGET"),
            "watchos" => Some("WATCHOS_DEPLOYMENT_TARGET"),
            "visionos" => Some("XROS_DEPLOYMENT_TARGET"),
            _ => None,
        };
        if let Some(name) = deployment {
            println!("cargo:rerun-if-env-changed={name}");
        }
    }

    let target_env = target.replace('-', "_");
    let kind = if env::var("HOST").as_deref() == Ok(target) {
        "HOST"
    } else {
        "TARGET"
    };
    for var in ["CC", "CFLAGS", "AR"] {
        for name in [
            var.to_owned(),
            format!("{kind}_{var}"),
            format!("{var}_{target}"),
            format!("{var}_{target_env}"),
        ] {
            println!("cargo:rerun-if-env-changed={name}");
        }
    }
}

fn read_dir_files(dir: &str) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .unwrap_or_else(|_| panic!("failed to read dir {}", dir))
        .filter_map(|ent| {
            let ent = ent.expect("failed to read entry");

            if ent.file_type().unwrap().is_dir() {
                return None;
            }

            let path = ent.path();

            if path.extension().unwrap() != "c" {
                return None;
            }

            {
                let file_stem = path.file_stem().unwrap().to_str().unwrap();
                if SKIP_FILENAMES.contains(&file_stem) {
                    return None;
                }
                if file_stem.ends_with("tablegen") {
                    return None;
                }
            }

            Some(path)
        })
}

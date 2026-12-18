use std::collections::BTreeMap;
use std::env;
use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

const SKIP_FILENAMES: &[&str] = &["crc32_small", "crc64_small", "crc_clmul_consts_gen"];
const MIN_LIBLZMA: &str = "5.8.0";
const CONFIG: &str = include_str!("config.h");
const MAIN: &str = "int main(void) { return 0; }";
const SYSTEM_EXTENSIONS: &[&str] = &[
    "_GNU_SOURCE",
    "_NETBSD_SOURCE",
    "_OPENBSD_SOURCE",
    "__EXTENSIONS__",
    "_POSIX_PTHREAD_SEMANTICS",
    "_DARWIN_C_SOURCE",
    "_TANDEM_SOURCE",
    "_ALL_SOURCE",
];
const X86_CRC_SOURCES: &[&str] = &[
    "xz/src/liblzma/check/crc32_x86.S",
    "xz/src/liblzma/check/crc64_x86.S",
];

type Definitions = BTreeMap<&'static str, &'static str>;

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

    let mut build = cc::Build::new();

    if !cfg!(debug_assertions) {
        build.define("NDEBUG", None);
    }

    build
        .files(bundled_sources(want_parallel))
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
    c_standard(&mut build, &out_dir);
    let compiler = Probe::new(build.get_compiler(), &out_dir);
    // Feature-test macros must precede compiler-preincluded headers.
    if !compiler.tool.is_like_msvc() {
        for name in SYSTEM_EXTENSIONS {
            if !compiler.has_macro_override(name) {
                build.define(name, "1");
            }
        }
    }

    let mut probe = Probe::new(build.get_compiler(), &out_dir);
    let endian = probe.endian(target_pointer_width);
    assert_eq!(
        endian, target_endian,
        "target C compiler and Rust endianness mismatch"
    );
    let mut definitions = Definitions::new();
    if endian == "big" {
        definitions.insert("WORDS_BIGENDIAN", "1");
    }

    let can_link = probe.links(MAIN, &[]);
    let mut libraries = Vec::new();
    if wasm_shim && (target_os == "unknown" || !can_link) {
        build.flag("-std=c99");
        definitions.insert("_POSIX_C_SOURCE", "199506L");
        if want_parallel {
            build.flag("-pthread");
            definitions.insert("MYTHREAD_POSIX", "1");
        }
    } else {
        if !can_link {
            println!("cargo:warning=target C linker is unavailable; using existing bundled XZ defaults for link-dependent options");
        }

        if needs_large_file_define(&probe, can_link) {
            build.define("_FILE_OFFSET_BITS", "64");
            probe = Probe::new(build.get_compiler(), &out_dir);
        }

        let clock = detect_clock(&probe, &target_os, can_link);
        let mut link_args = Vec::new();
        if clock.gettime {
            definitions.insert("HAVE_CLOCK_GETTIME", "1");
        }
        if clock.monotonic {
            definitions.insert("HAVE_CLOCK_MONOTONIC", "1");
        }
        if clock.librt {
            link_args.push("-lrt");
            libraries.push("rt");
        }

        if want_parallel {
            if let Some(backend) = win32_threads(&probe) {
                definitions.insert(backend, "1");
            } else {
                definitions.insert("MYTHREAD_POSIX", "1");
                if can_link {
                    let pthreads = detect_pthreads(&probe, &target_os, &link_args);
                    if let Some(flag) = pthreads.link_flag {
                        if flag == "-pthread" {
                            build.flag(flag);
                        }
                        link_args.push(flag);
                    }
                    libraries.extend(pthreads.library);
                    if clock.monotonic
                        && probe.symbol("pthread.h", "pthread_condattr_setclock", &link_args)
                    {
                        definitions.insert("HAVE_PTHREAD_CONDATTR_SETCLOCK", "1");
                    }
                } else {
                    build.flag("-pthread");
                }
            }
        }

        let probe_link_args = can_link.then(|| link_args.as_slice());
        if let Some(args) = probe_link_args {
            definitions.extend(detect_hardware(&probe, args));
        } else if target_os == "macos" {
            definitions.insert("TUKLIB_CPUCORES_SYSCTL", "1");
            definitions.insert("TUKLIB_PHYSMEM_SYSCONF", "1");
        }

        definitions.extend(detect_integers(&probe, probe_link_args));
        if fast_unaligned_codegen(&probe) {
            definitions.insert("TUKLIB_FAST_UNALIGNED_ACCESS", "1");
        }
        definitions.extend(detect_crc(&probe, probe_link_args));
        if let Some(args) = probe_link_args {
            if supports_i386_crc_asm(&probe, &target_os, args) {
                build.files(X86_CRC_SOURCES);
                definitions.insert("HAVE_CRC_X86_ASM", "1");
            }
        }
    }

    write_config(&out_dir, definitions);
    build.compile("liblzma.a");
    // Additional libraries must follow liblzma on the Rust link line.
    for library in libraries {
        println!("cargo:rustc-link-lib={library}");
    }
}

fn bundled_sources(parallel: bool) -> Vec<PathBuf> {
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

    if !parallel {
        src_files = src_files
            .into_iter()
            .filter(|path| !path.file_stem().unwrap().to_str().unwrap().ends_with("mt"))
            .collect::<Vec<_>>();
    }

    // A stable archive order keeps the build reproducible.
    src_files.sort();
    src_files
}

fn track_vendored_inputs(target: &str, target_os: &str) {
    for path in ["config.h", "xz/src/common", "xz/src/liblzma"] {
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

fn write_config(out: &Path, definitions: Definitions) {
    let mut header = String::new();
    for (name, value) in definitions {
        writeln!(header, "#define {name} {value}").unwrap();
    }
    header.push_str(CONFIG);
    fs::write(out.join("config.h"), header).unwrap();
}

fn needs_large_file_define(probe: &Probe<'_>, can_link: bool) -> bool {
    if probe.tool.is_like_msvc() || probe.has_macro_override("_FILE_OFFSET_BITS") {
        return false;
    }

    let source = format!(
        "#include <sys/types.h>\n\
         typedef char large_off_t[sizeof(off_t) >= 8 ? 1 : -1];\n\
         {MAIN}"
    );
    let args = can_link.then(|| &[][..]);
    !probe.check(&source, args) && probe.test(&source, &["-D_FILE_OFFSET_BITS=64"], args)
}

#[derive(Default)]
struct Clock {
    gettime: bool,
    monotonic: bool,
    librt: bool,
}

fn detect_clock(probe: &Probe<'_>, os: &str, can_link: bool) -> Clock {
    if !can_link {
        return Clock {
            gettime: matches!(os, "freebsd" | "illumos" | "solaris"),
            ..Clock::default()
        };
    }

    let librt = if probe.symbol("time.h", "clock_gettime", &[]) {
        false
    } else if !probe.tool.is_like_msvc() && probe.symbol("time.h", "clock_gettime", &["-lrt"]) {
        true
    } else {
        return Clock::default();
    };
    let args: &[&str] = if librt { &["-lrt"] } else { &[] };
    Clock {
        gettime: true,
        monotonic: probe.symbol("time.h", "CLOCK_MONOTONIC", args),
        librt,
    }
}

fn win32_threads(probe: &Probe<'_>) -> Option<&'static str> {
    if !probe.compiles(&format!(
        "#if !defined(_WIN32) || defined(__CYGWIN__)\n#error not Win32\n#endif\n{MAIN}"
    )) {
        return None;
    }
    if probe.compiles(&format!(
        "typedef char win32_threads[sizeof(void *) == 4 ? 1 : -1];\n{MAIN}"
    )) {
        Some("MYTHREAD_WIN95")
    } else {
        Some("MYTHREAD_VISTA")
    }
}

#[derive(Default)]
struct Pthreads {
    link_flag: Option<&'static str>,
    library: Option<&'static str>,
}

fn detect_pthreads(probe: &Probe<'_>, os: &str, clock_args: &[&str]) -> Pthreads {
    let libc = r#"
#include <pthread.h>
static void *start(void *arg) { return arg; }
int main(void)
{
pthread_t thread;
pthread_create(&thread, 0, start, 0);
pthread_detach(thread);
pthread_cancel(thread);
pthread_join(thread, 0);
pthread_atfork(0, 0, 0);
pthread_exit(0);
return 0;
}
"#;
    if probe.links(libc, clock_args) {
        return Pthreads::default();
    }

    let minimal = r#"
#include <pthread.h>
static void *start(void *arg) { return arg; }
int main(void)
{
pthread_t thread;
pthread_create(&thread, 0, start, 0);
pthread_join(thread, 0);
return 0;
}
"#;
    let with = |flag| [clock_args, &[flag]].concat();
    if probe.links(minimal, &with("-pthread")) {
        // Some drivers (such as Android's) accept -pthread even though
        // liblzma's pthread calls are resolved by libc.
        let library = if probe.links(minimal, clock_args) {
            None
        } else {
            assert!(
                probe.links(minimal, &with("-lpthread")),
                "the target's -pthread mode needs an unsupported link library"
            );
            Some("pthread")
        };
        return Pthreads {
            link_flag: Some("-pthread"),
            library,
        };
    }

    for (library, flag, header, symbol) in [
        ("pthreads", "-lpthreads", "pthread.h", "pthread_create"),
        ("pthread", "-lpthread", "pthread.h", "pthread_create"),
        ("thread", "-lthread", "thread.h", "thr_create"),
    ] {
        if library == "thread" && !matches!(os, "solaris" | "illumos") {
            continue;
        }
        if probe.symbol(header, symbol, &with(flag)) {
            return Pthreads {
                link_flag: Some(flag),
                library: Some(library),
            };
        }
    }
    panic!("the bundled liblzma parallel feature requires a target pthread library");
}

fn detect_hardware(probe: &Probe<'_>, args: &[&str]) -> Definitions {
    let mut definitions = Definitions::new();
    if probe.compiles(&format!(
        "#if !defined(_WIN32) && !defined(__CYGWIN__)\n#error not Windows\n#endif\n{MAIN}"
    )) {
        return definitions;
    }
    detect_cpu_cores(probe, args, &mut definitions);
    detect_physical_memory(probe, args, &mut definitions);
    definitions
}

fn detect_cpu_cores(probe: &Probe<'_>, args: &[&str], definitions: &mut Definitions) {
    if let Some(definition) = probe.first_linking(
        args,
        &[
            (
                "TUKLIB_CPUCORES_SCHED_GETAFFINITY",
                r#"
#include <sched.h>
int main(void)
{
cpu_set_t mask;
if (sched_getaffinity(0, sizeof(mask), &mask) != 0)
    return 1;
return CPU_COUNT(&mask);
}
"#,
            ),
            (
                "TUKLIB_CPUCORES_CPUSET",
                r#"
#include <sys/param.h>
#include <sys/cpuset.h>
int main(void)
{
cpuset_t set;
return cpuset_getaffinity(CPU_LEVEL_WHICH, CPU_WHICH_PID, -1, sizeof(set), &set);
}
"#,
            ),
        ],
    ) {
        definitions.insert(definition, "1");
    } else if sysctl(
        probe,
        args,
        definitions,
        r#"
#ifdef __QNX__
#error use sysconf on QNX
#endif
int main(void)
{
#ifdef HW_NCPUONLINE
int name[] = {CTL_HW, HW_NCPUONLINE};
#else
int name[] = {CTL_HW, HW_NCPU};
#endif
int value;
size_t size = sizeof(value);
return sysctl(name, 2, &value, &size, NULL, 0);
}
"#,
    ) {
        definitions.insert("TUKLIB_CPUCORES_SYSCTL", "1");
    } else if let Some(definition) = probe.first_linking(
        args,
        &[
            (
                "TUKLIB_CPUCORES_SYSCONF",
                r#"
#include <unistd.h>
int main(void)
{
#ifdef _SC_NPROCESSORS_ONLN
return sysconf(_SC_NPROCESSORS_ONLN) < 1;
#else
return sysconf(_SC_NPROC_ONLN) < 1;
#endif
}
"#,
            ),
            (
                "TUKLIB_CPUCORES_PSTAT_GETDYNAMIC",
                r#"
#include <sys/param.h>
#include <sys/pstat.h>
int main(void)
{
struct pst_dynamic pst;
return pstat_getdynamic(&pst, sizeof(pst), 1, 0) < 0 || pst.psd_proc_cnt < 1;
}
"#,
            ),
        ],
    ) {
        definitions.insert(definition, "1");
    }
}

fn detect_physical_memory(probe: &Probe<'_>, args: &[&str], definitions: &mut Definitions) {
    if probe.compiles(&format!(
        "#if !defined(__OS2__) && !defined(__DJGPP__) && !defined(__VMS)               && !defined(AMIGA) && !defined(__AROS__) && !defined(__QNX__)\n             #error not a platform with built-in RAM detection\n#endif\n{MAIN}"
    )) {
        return;
    }
    if let Some(definition) = probe.first_linking(
        args,
        &[
            (
                "TUKLIB_PHYSMEM_AIX",
                r#"
#include <sys/systemcfg.h>
int main(void) { return _system_configuration.physmem < 1; }
"#,
            ),
            (
                "TUKLIB_PHYSMEM_SYSCONF",
                r#"
#include <unistd.h>
int main(void) { return sysconf(_SC_PAGESIZE) < 1 || sysconf(_SC_PHYS_PAGES) < 1; }
"#,
            ),
        ],
    ) {
        definitions.insert(definition, "1");
    } else if sysctl(
        probe,
        args,
        definitions,
        r#"
int main(void)
{
int name[] = {CTL_HW, HW_PHYSMEM};
unsigned long value;
size_t size = sizeof(value);
return sysctl(name, 2, &value, &size, NULL, 0);
}
"#,
    ) {
        definitions.insert("TUKLIB_PHYSMEM_SYSCTL", "1");
    } else if probe.links(
        r#"
#include <sys/param.h>
#include <sys/pstat.h>
int main(void)
{
struct pst_static pst;
return pstat_getstatic(&pst, sizeof(pst), 1, 0) < 0
    || pst.physical_memory < 1 || pst.page_size < 1;
}
"#,
        args,
    ) {
        definitions.insert("TUKLIB_PHYSMEM_PSTAT_GETSTATIC", "1");
    }
}

fn sysctl(probe: &Probe<'_>, args: &[&str], definitions: &mut Definitions, source: &str) -> bool {
    let sys_param = probe.header("sys/param.h", Some(args));
    let param = if sys_param {
        "#include <sys/param.h>\n"
    } else {
        ""
    };
    let found = probe.links(&format!("{param}#include <sys/sysctl.h>\n{source}"), args);
    if found && sys_param {
        definitions.insert("HAVE_SYS_PARAM_H", "1");
    }
    found
}

fn detect_integers(probe: &Probe<'_>, args: Option<&[&str]>) -> Definitions {
    let mut definitions = Definitions::new();
    if probe.check(
        r#"
#include <stdint.h>
int main(void)
{
return (int)(__builtin_bswap16(1) ^ __builtin_bswap32(1) ^ __builtin_bswap64(1));
}
"#,
        args,
    ) {
        definitions.insert("HAVE___BUILTIN_BSWAPXX", "1");
    } else if probe.header("byteswap.h", args) {
        definitions.insert("HAVE_BYTESWAP_H", "1");
        for (symbol, definition) in [
            ("bswap_16", "HAVE_BSWAP_16"),
            ("bswap_32", "HAVE_BSWAP_32"),
            ("bswap_64", "HAVE_BSWAP_64"),
        ] {
            if let Some(args) = args {
                if probe.symbol("byteswap.h", symbol, args) {
                    definitions.insert(definition, "1");
                }
            }
        }
    } else if probe.header("sys/endian.h", args) {
        definitions.insert("HAVE_SYS_ENDIAN_H", "1");
    } else if probe.header("sys/byteorder.h", args) {
        definitions.insert("HAVE_SYS_BYTEORDER_H", "1");
    }
    if probe.check(
        "int main(void) { return __builtin_assume_aligned(\"\", 1) == 0; }",
        args,
    ) {
        definitions.insert("HAVE___BUILTIN_ASSUME_ALIGNED", "1");
    }
    definitions
}

fn fast_unaligned_codegen(probe: &Probe<'_>) -> bool {
    if probe.tool.is_like_msvc() {
        return false;
    }

    // GCC on AArch64 and compilers on LoongArch may not expose strict alignment in their macros.
    let input = probe.dir.join("xz-probe.c");
    fs::write(
        &input,
        r#"
#if defined(TUKLIB_FAST_UNALIGNED_ACCESS) \
    || !(defined(__loongarch__) \
    || ((defined(__aarch64__) || defined(__arm64__)) && defined(__ARM_FEATURE_UNALIGNED) \
        && defined(__GNUC__) && !defined(__clang__) && !defined(_MSC_VER)))
#error no code generation check needed
#endif
#include <string.h>
unsigned int load(const void *p);
unsigned int load(const void *p)
{
    unsigned int value;
    memcpy(&value, p, sizeof(value));
    return value;
}
"#,
    )
    .unwrap();
    let assembly = probe.dir.join("xz-probe.s");
    succeeds(
        probe
            .tool
            .to_command()
            .args(["-O2", "-fno-lto", "-S", "-o"])
            .arg(&assembly)
            .arg(input),
    ) && fs::read_to_string(assembly).map_or(false, |output| {
        !output
            .lines()
            .filter_map(|line| line.split_whitespace().next())
            .any(|opcode| matches!(opcode, "ldrb" | "ld.bu"))
    })
}

fn detect_crc(probe: &Probe<'_>, args: Option<&[&str]>) -> Definitions {
    let mut definitions = Definitions::new();
    let warning_flag = if probe.tool.is_like_msvc() {
        "/WX"
    } else {
        "-Werror"
    };
    if probe.test(
        &format!("__attribute__((__constructor__)) static void init(void) {{}}\n{MAIN}"),
        &[warning_flag],
        args,
    ) {
        definitions.insert("HAVE_FUNC_ATTRIBUTE_CONSTRUCTOR", "1");
    }
    detect_x86_crc(probe, args, &mut definitions);
    detect_arm64_crc(probe, args, &mut definitions);
    if probe.check(
        r#"
#if !defined(__loongarch__) || __loongarch_grlen < 64
#error requires LoongArch64
#endif
#include <larchintrin.h>
int main(void) { return __crc_w_w_w(1, 2); }
"#,
        args,
    ) {
        definitions.insert("HAVE_LOONGARCH_CRC32", "1");
    }
    definitions
}

fn detect_x86_crc(probe: &Probe<'_>, args: Option<&[&str]>, definitions: &mut Definitions) {
    if probe.header("cpuid.h", args) {
        definitions.insert("HAVE_CPUID_H", "1");
    }
    if probe.header("immintrin.h", args) {
        definitions.insert("HAVE_IMMINTRIN_H", "1");
        if probe.check(
            r#"
#include <immintrin.h>
int main(void)
{
__m128i value = _mm_setzero_si128();
return _mm_movemask_epi8(value);
}
"#,
            args,
        ) {
            definitions.insert("HAVE__MM_MOVEMASK_EPI8", "1");
        }
        if probe.check(
            r#"
#include <immintrin.h>
#if defined(__e2k__) && __iset__ < 6
#error CLMUL requires e2k instruction set 6
#endif
#if (defined(__GNUC__) || defined(__clang__)) && !defined(__EDG__)
__attribute__((__target__("ssse3,sse4.1,pclmul")))
#endif
int main(void)
{
__m128i a = _mm_set_epi64x(1, 2);
a = _mm_clmulepi64_si128(a, a, 0);
return _mm_cvtsi128_si32(a);
}
"#,
            args,
        ) {
            definitions.insert("HAVE_USABLE_CLMUL", "1");
        }
    }
}

fn detect_arm64_crc(probe: &Probe<'_>, args: Option<&[&str]>, definitions: &mut Definitions) {
    if probe.check(
        r#"
#include <stdint.h>
#ifndef _MSC_VER
#include <arm_acle.h>
#endif
#if (defined(__GNUC__) || defined(__clang__)) && !defined(__EDG__)
__attribute__((__target__("+crc")))
#endif
int main(void) { return __crc32d(1, 2) != 0; }
"#,
        args,
    ) {
        definitions.insert("HAVE_ARM64_CRC32", "1");
        if let Some(args) = args {
            if probe.symbol("sys/auxv.h", "getauxval", args) {
                definitions.insert("HAVE_GETAUXVAL", "1");
                if probe.symbol("sys/auxv.h", "HWCAP_CRC32", args) {
                    definitions.insert("HAVE_HWCAP_CRC32", "1");
                }
            }
            for (header, symbol, name) in [
                ("sys/auxv.h", "elf_aux_info", "HAVE_ELF_AUX_INFO"),
                ("sys/sysctl.h", "sysctlbyname", "HAVE_SYSCTLBYNAME"),
            ] {
                if probe.symbol(header, symbol, args) {
                    definitions.insert(name, "1");
                }
            }
        }
    }
}

fn supports_i386_crc_asm(probe: &Probe<'_>, os: &str, args: &[&str]) -> bool {
    matches!(
        os,
        "windows" | "cygwin" | "freebsd" | "hurd" | "linux" | "mirbsd" | "netbsd" | "openbsd"
    ) && !probe.tool.is_like_msvc()
        && probe.links(
            &format!("#ifndef __i386__\n#error not i386\n#endif\n{MAIN}"),
            args,
        )
        && X86_CRC_SOURCES.iter().all(|source| probe.assembles(source))
}

struct Probe<'a> {
    tool: cc::Tool,
    dir: &'a Path,
}

impl<'a> Probe<'a> {
    fn new(tool: cc::Tool, dir: &'a Path) -> Self {
        Self { tool, dir }
    }

    fn has_macro_override(&self, name: &str) -> bool {
        let mut args = self.tool.args().iter().map(|arg| arg.to_string_lossy());
        while let Some(arg) = args.next() {
            if let Some(value) = arg.strip_prefix("-D").or_else(|| arg.strip_prefix("-U")) {
                let value = if value.is_empty() {
                    args.next().unwrap_or_default()
                } else {
                    value.into()
                };
                if value.split('=').next() == Some(name) {
                    return true;
                }
            }
        }
        false
    }
    fn test(&self, source: &str, flags: &[&str], link: Option<&[&str]>) -> bool {
        let input = self.dir.join("xz-probe.c");
        fs::write(&input, source).unwrap();
        let mut cmd = self.tool.to_command();
        cmd.args(flags);
        if self.tool.is_like_msvc() {
            if link.is_some() {
                cmd.arg(format!("/Fe{}", self.dir.join("xz-probe.exe").display()));
            } else {
                cmd.arg("/c");
            }
            cmd.arg(format!("/Fo{}", self.dir.join("xz-probe.obj").display()));
            cmd.arg(format!("/Tc{}", input.display()));
        } else if let Some(args) = link {
            cmd.arg(input)
                .arg("-o")
                .arg(self.dir.join("xz-probe"))
                .args(args);
        } else {
            cmd.arg("-c")
                .arg(input)
                .arg("-o")
                .arg(self.dir.join("xz-probe.o"));
        }
        succeeds(&mut cmd)
    }

    fn endian(&self, pointer_width: u8) -> &'static str {
        // Like CMake's TestBigEndian, inspect target data without running it.
        let source = format!(
            r#"
#include <limits.h>
#include <stdint.h>
typedef char rust_pointer_width[sizeof(void *) * CHAR_BIT == {pointer_width} ? 1 : -1];
extern const uint16_t lzma_rs_byte_order[];
const uint16_t lzma_rs_byte_order[] = {{0x4c5a, 0x4d41, 0x2d52, 0x532d, 0x4142, 0x4921}};
"#
        );
        let (object, disable_lto) = if self.tool.is_like_msvc() {
            ("xz-probe.obj", "/GL-")
        } else {
            ("xz-probe.o", "-fno-lto")
        };
        for flags in [&[][..], &[disable_lto][..]] {
            if self.test(&source, flags, None) {
                if let Ok(bytes) = fs::read(self.dir.join(object)) {
                    let contains = |marker: &[u8]| bytes.windows(marker.len()).any(|w| w == marker);
                    match (contains(b"LZMA-RS-ABI!"), contains(b"ZLAMR--SBA!I")) {
                        (true, false) => return "big",
                        (false, true) => return "little",
                        _ => {}
                    }
                }
            }
        }
        panic!("cannot determine target C byte order; check CC and CFLAGS match Rust's {pointer_width}-bit target");
    }

    fn compiles(&self, source: &str) -> bool {
        self.test(source, &[], None)
    }

    fn links(&self, source: &str, args: &[&str]) -> bool {
        self.test(source, &[], Some(args))
    }

    fn check(&self, source: &str, args: Option<&[&str]>) -> bool {
        self.test(source, &[], args)
    }

    fn header(&self, name: &str, args: Option<&[&str]>) -> bool {
        self.check(&format!("#include <{name}>\n{MAIN}"), args)
    }

    fn symbol(&self, header: &str, name: &str, args: &[&str]) -> bool {
        self.links(&format!(
            "#include <{header}>\n             int main(int argc, char **argv) {{\n               (void)argv;\n             #ifdef {name}\n               (void)argc;\n               return 0;\n             #else\n               return ((int *)(&{name}))[argc];\n             #endif\n             }}"
        ), args)
    }

    fn first_linking(&self, args: &[&str], tests: &[(&'static str, &str)]) -> Option<&'static str> {
        tests
            .iter()
            .find(|(_, source)| self.links(source, args))
            .map(|(definition, _)| *definition)
    }

    fn assembles(&self, source: &str) -> bool {
        succeeds(
            self.tool
                .to_command()
                .arg("-c")
                .arg(source)
                .arg("-o")
                .arg(self.dir.join("xz-probe.o")),
        )
    }
}

fn succeeds(command: &mut Command) -> bool {
    command
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_or(false, |status| status.success())
}

// XZ requests C11 and lets CMake decay to C99 on older compilers.
fn c_standard(build: &mut cc::Build, out_dir: &Path) {
    let probe = Probe::new(build.get_compiler(), out_dir);
    let c11 = format!("#if __STDC_VERSION__ != 201112L\n#error not C11\n#endif\n{MAIN}");
    if probe.compiles(&c11) {
        return;
    }

    if probe.tool.is_like_msvc() {
        if probe.test(&c11, &["/std:c11"], None) {
            build.flag("/std:c11");
        }
    } else {
        let strict = probe.compiles(&format!(
            "#ifndef __STRICT_ANSI__\n#error GNU extensions are enabled\n#endif\n{MAIN}"
        ));
        let (c11_flag, c99_flag) = if strict {
            ("-std=c11", "-std=c99")
        } else {
            ("-std=gnu11", "-std=gnu99")
        };
        if probe.test(&c11, &[c11_flag], None) {
            build.flag(c11_flag);
        } else {
            build.flag(c99_flag);
        }
    }
}

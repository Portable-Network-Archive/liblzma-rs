// Match the checks in the bundled XZ CMakeLists.txt and cmake/tuklib_*.cmake.
use std::collections::BTreeMap;
use std::fmt::Write;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

const CONFIG: &str = include_str!("../config.h");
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

pub(super) fn configure(
    build: &mut cc::Build,
    out_dir: &Path,
    os: &str,
    target_endian: &str,
    target_pointer_width: u8,
    parallel: bool,
    wasm_shim: bool,
) -> Vec<&'static str> {
    c_standard(build, out_dir);
    let mut probe = Probe::new(build.get_compiler(), out_dir);
    if !probe.compiler.is_like_msvc() {
        for name in SYSTEM_EXTENSIONS {
            if !probe.has_macro_override(name) {
                probe.compiler_defines.insert(name, "1");
            }
        }
    }
    let endian = probe.endian(target_pointer_width);
    assert_eq!(
        endian, target_endian,
        "target C compiler and Rust endianness mismatch"
    );
    if endian == "big" {
        probe.define("WORDS_BIGENDIAN");
    }
    probe.link = probe.compile(MAIN, &[], true);
    if wasm_shim && (os == "unknown" || !probe.link) {
        build.flag("-std=c99");
        probe.define_value("_POSIX_C_SOURCE", "199506L");
        if parallel {
            build.flag("-pthread");
            probe.define("MYTHREAD_POSIX");
        }
        probe.write_config(build);
        return Vec::new();
    }

    if !probe.link {
        println!("cargo:warning=target C linker is unavailable; using existing bundled XZ defaults for link-dependent options");
    }
    if !probe.compiler.is_like_msvc() && !probe.has_macro_override("_FILE_OFFSET_BITS") {
        let off_t = "#include <sys/types.h>\n\
                     typedef char large_off_t[sizeof(off_t) >= 8 ? 1 : -1];\n";
        let test = format!("{off_t}{MAIN}");
        if !probe.codecheck(&test) {
            probe.compiler_defines.insert("_FILE_OFFSET_BITS", "64");
            if !probe.codecheck(&test) {
                probe.compiler_defines.remove("_FILE_OFFSET_BITS");
            }
        }
    }

    let clock = probe.clock(os);
    let thread_library = if parallel {
        probe.threads(build, os)
    } else {
        None
    };
    if probe.link {
        probe.hardware();
    } else if os == "macos" {
        probe.define("TUKLIB_CPUCORES_SYSCTL");
        probe.define("TUKLIB_PHYSMEM_SYSCONF");
    }
    probe.integer();
    probe.crc();

    if matches!(
        os,
        "windows" | "cygwin" | "freebsd" | "hurd" | "linux" | "mirbsd" | "netbsd" | "openbsd"
    ) && !probe.compiler.is_like_msvc()
        && probe.links(&format!(
            "#ifndef __i386__\n#error not i386\n#endif\n{MAIN}"
        ))
        && X86_CRC_SOURCES.iter().all(|source| probe.assembles(source))
    {
        probe.define("HAVE_CRC_X86_ASM");
        build.files(X86_CRC_SOURCES);
    }

    probe.write_config(build);
    // The library flags follow the archive on the Rust link line, just as
    // they follow liblzma in the upstream package metadata.
    let mut dependencies = Vec::new();
    if let Some(clock) = clock {
        dependencies.push(clock);
    }
    if let Some(library) = thread_library {
        dependencies.push(library);
    }
    dependencies
}

struct Probe<'a> {
    compiler: cc::Tool,
    dir: &'a Path,
    definitions: BTreeMap<&'static str, &'static str>,
    compiler_defines: BTreeMap<&'static str, &'static str>,
    link: bool,
    link_flags: Vec<&'static str>,
}

impl<'a> Probe<'a> {
    fn new(compiler: cc::Tool, dir: &'a Path) -> Self {
        Self {
            compiler,
            dir,
            definitions: BTreeMap::new(),
            compiler_defines: BTreeMap::new(),
            link: false,
            link_flags: Vec::new(),
        }
    }

    fn define_value(&mut self, name: &'static str, value: &'static str) {
        self.definitions.insert(name, value);
    }

    fn define(&mut self, name: &'static str) {
        self.define_value(name, "1");
    }

    fn definitions(&self) -> String {
        let mut source = String::new();
        for (name, value) in &self.definitions {
            writeln!(source, "#define {name} {value}").unwrap();
        }
        source
    }

    fn has_macro_override(&self, name: &str) -> bool {
        let mut args = self.compiler.args().iter().map(|arg| arg.to_string_lossy());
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

    fn command(&self) -> Command {
        let mut cmd = self.compiler.to_command();
        for (name, value) in &self.compiler_defines {
            cmd.arg(format!("-D{name}={value}"));
        }
        cmd
    }

    fn write_config(&self, build: &mut cc::Build) {
        let mut config = self.definitions();
        for (&name, &value) in &self.compiler_defines {
            // Feature-test macros must precede even compiler-preincluded headers.
            build.define(name, value);
            writeln!(config, "// -D{name}={value}").unwrap();
        }
        config.push_str(CONFIG);
        fs::write(self.dir.join("config.h"), config).unwrap();
    }

    fn compile(&self, source: &str, extra: &[&str], link: bool) -> bool {
        let input = self.dir.join("xz-probe.c");
        let mut code = self.definitions();
        code.push_str(source);
        fs::write(&input, code).unwrap();
        let mut cmd = self.command();
        cmd.args(extra);
        if self.compiler.is_like_msvc() {
            if link {
                cmd.arg(format!("/Fe{}", self.dir.join("xz-probe.exe").display()));
            } else {
                cmd.arg("/c");
            }
            cmd.arg(format!("/Fo{}", self.dir.join("xz-probe.obj").display()));
            cmd.arg(format!("/Tc{}", input.display()));
        } else if link {
            cmd.arg(input)
                .arg("-o")
                .arg(self.dir.join("xz-probe"))
                .args(&self.link_flags);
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
        let (object, disable_lto) = if self.compiler.is_like_msvc() {
            ("xz-probe.obj", "/GL-")
        } else {
            ("xz-probe.o", "-fno-lto")
        };
        for flags in [&[][..], &[disable_lto][..]] {
            if self.compile(&source, flags, false) {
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

    fn links(&self, source: &str) -> bool {
        self.link && self.compile(source, &[], true)
    }

    fn codecheck(&self, source: &str) -> bool {
        self.compile(source, &[], self.link)
    }

    fn compiles(&self, source: &str) -> bool {
        self.compile(source, &[], false)
    }

    fn header(&self, name: &str) -> bool {
        self.codecheck(&format!("#include <{name}>\n{MAIN}"))
    }

    fn symbol(&self, header: &str, name: &str) -> bool {
        self.links(&format!(
            "#include <{header}>\n             int main(int argc, char **argv) {{\n               (void)argv;\n             #ifdef {name}\n               (void)argc;\n               return 0;\n             #else\n               return ((int *)(&{name}))[argc];\n             #endif\n             }}"
        ))
    }

    fn define_if_symbol(&mut self, header: &str, symbol: &str, definition: &'static str) {
        if self.symbol(header, symbol) {
            self.define(definition);
        }
    }

    fn clock(&mut self, os: &str) -> Option<&'static str> {
        if !self.link {
            if matches!(os, "freebsd" | "illumos" | "solaris") {
                self.define("HAVE_CLOCK_GETTIME");
            }
            return None;
        }
        let library = if self.symbol("time.h", "clock_gettime") {
            None
        } else if !self.compiler.is_like_msvc() {
            self.link_flags.push("-lrt");
            if self.symbol("time.h", "clock_gettime") {
                Some("rt")
            } else {
                self.link_flags.pop();
                return None;
            }
        } else {
            return None;
        };
        self.define("HAVE_CLOCK_GETTIME");
        self.define_if_symbol("time.h", "CLOCK_MONOTONIC", "HAVE_CLOCK_MONOTONIC");
        library
    }

    fn threads(&mut self, build: &mut cc::Build, os: &str) -> Option<&'static str> {
        if self.compiles(&format!(
            "#if !defined(_WIN32) || defined(__CYGWIN__)\n#error not Win32\n#endif\n{MAIN}"
        )) {
            if self.compiles(&format!(
                "typedef char win32_threads[sizeof(void *) == 4 ? 1 : -1];\n{MAIN}"
            )) {
                self.define("MYTHREAD_WIN95");
            } else {
                self.define("MYTHREAD_VISTA");
            }
            return None;
        }

        self.define("MYTHREAD_POSIX");
        if !self.link {
            build.flag("-pthread");
            return None;
        }
        let library = self.pthreads(build, os);
        if self.definitions.contains_key("HAVE_CLOCK_MONOTONIC") {
            self.define_if_symbol(
                "pthread.h",
                "pthread_condattr_setclock",
                "HAVE_PTHREAD_CONDATTR_SETCLOCK",
            );
        }
        library
    }

    fn pthreads(&mut self, build: &mut cc::Build, os: &str) -> Option<&'static str> {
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
        if self.links(libc) {
            return None;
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
        self.link_flags.push("-pthread");
        if self.links(minimal) {
            build.flag("-pthread");
            self.link_flags.pop();
            // Some drivers (such as Android's) accept -pthread even though
            // liblzma's pthread calls are resolved by libc.
            let library = if self.links(minimal) {
                None
            } else {
                self.link_flags.push("-lpthread");
                let linked = self.links(minimal);
                self.link_flags.pop();
                assert!(
                    linked,
                    "the target's -pthread mode needs an unsupported link library"
                );
                Some("pthread")
            };
            self.link_flags.push("-pthread");
            return library;
        }
        self.link_flags.pop();

        for (flag, header, symbol) in [
            ("-lpthreads", "pthread.h", "pthread_create"),
            ("-lpthread", "pthread.h", "pthread_create"),
            ("-lthread", "thread.h", "thr_create"),
        ] {
            if flag == "-lthread" && !matches!(os, "solaris" | "illumos") {
                continue;
            }
            self.link_flags.push(flag);
            if self.symbol(header, symbol) {
                return flag.strip_prefix("-l");
            }
            self.link_flags.pop();
        }
        panic!("the bundled liblzma parallel feature requires a target pthread library");
    }

    fn hardware(&mut self) {
        if self.compiles(&format!(
            "#if !defined(_WIN32) && !defined(__CYGWIN__)\n#error not Windows\n#endif\n{MAIN}"
        )) {
            return;
        }
        if let Some(definition) = self.first_linking(&[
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
        ]) {
            self.define(definition);
        } else if self.sysctl(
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
            self.define("TUKLIB_CPUCORES_SYSCTL");
        } else if let Some(definition) = self.first_linking(&[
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
        ]) {
            self.define(definition);
        }

        if self.compiles(&format!(
            "#if !defined(__OS2__) && !defined(__DJGPP__) && !defined(__VMS)               && !defined(AMIGA) && !defined(__AROS__) && !defined(__QNX__)\n             #error not a platform with built-in RAM detection\n#endif\n{MAIN}"
        )) {
            return;
        }
        if let Some(definition) = self.first_linking(&[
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
        ]) {
            self.define(definition);
        } else if self.sysctl(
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
            self.define("TUKLIB_PHYSMEM_SYSCTL");
        } else if self.links(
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
        ) {
            self.define("TUKLIB_PHYSMEM_PSTAT_GETSTATIC");
        }
    }

    fn first_linking(&self, tests: &[(&'static str, &str)]) -> Option<&'static str> {
        tests
            .iter()
            .find(|(_, source)| self.links(source))
            .map(|(definition, _)| *definition)
    }

    fn sysctl(&mut self, test: &str) -> bool {
        let sys_param = self.header("sys/param.h");
        let param = if sys_param {
            "#include <sys/param.h>\n"
        } else {
            ""
        };
        let found = self.links(&format!("{param}#include <sys/sysctl.h>\n{test}"));
        if found && sys_param {
            self.define("HAVE_SYS_PARAM_H");
        }
        found
    }

    fn integer(&mut self) {
        if self.codecheck(
            r#"
#include <stdint.h>
int main(void)
{
    return (int)(__builtin_bswap16(1) ^ __builtin_bswap32(1) ^ __builtin_bswap64(1));
}
"#,
        ) {
            self.define("HAVE___BUILTIN_BSWAPXX");
        } else if self.header("byteswap.h") {
            self.define("HAVE_BYTESWAP_H");
            for (symbol, definition) in [
                ("bswap_16", "HAVE_BSWAP_16"),
                ("bswap_32", "HAVE_BSWAP_32"),
                ("bswap_64", "HAVE_BSWAP_64"),
            ] {
                self.define_if_symbol("byteswap.h", symbol, definition);
            }
        } else if self.header("sys/endian.h") {
            self.define("HAVE_SYS_ENDIAN_H");
        } else if self.header("sys/byteorder.h") {
            self.define("HAVE_SYS_BYTEORDER_H");
        }

        if !self.compiler.is_like_msvc() && self.fast_unaligned_codegen() {
            self.define("TUKLIB_FAST_UNALIGNED_ACCESS");
        }
        if self.codecheck("int main(void) { return __builtin_assume_aligned(\"\", 1) == 0; }") {
            self.define("HAVE___BUILTIN_ASSUME_ALIGNED");
        }
    }

    fn fast_unaligned_codegen(&self) -> bool {
        // Some compilers do not advertise strict alignment in their macros.
        let input = self.dir.join("xz-probe.c");
        fs::write(
            &input,
            [
                &self.definitions(),
                "#define LIBLZMA_RS_PROBE_UNALIGNED 1\n",
                CONFIG,
                r#"
#ifndef LIBLZMA_RS_CHECK_UNALIGNED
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
            ]
            .concat(),
        )
        .unwrap();
        let assembly = self.dir.join("xz-probe.s");
        succeeds(
            self.command()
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

    fn crc(&mut self) {
        let warning_flag = if self.compiler.is_like_msvc() {
            "/WX"
        } else {
            "-Werror"
        };
        if self.compile(
            &format!("__attribute__((__constructor__)) static void init(void) {{}}\n{MAIN}"),
            &[warning_flag],
            self.link,
        ) {
            self.define("HAVE_FUNC_ATTRIBUTE_CONSTRUCTOR");
        }
        if self.header("cpuid.h") {
            self.define("HAVE_CPUID_H");
        }
        if self.header("immintrin.h") {
            self.define("HAVE_IMMINTRIN_H");
            if self.codecheck(
                r#"
#include <immintrin.h>
int main(void)
{
    __m128i value = _mm_setzero_si128();
    return _mm_movemask_epi8(value);
}
"#,
            ) {
                self.define("HAVE__MM_MOVEMASK_EPI8");
            }
            if self.codecheck(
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
            ) {
                self.define("HAVE_USABLE_CLMUL");
            }
        }

        if self.codecheck(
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
        ) {
            self.define("HAVE_ARM64_CRC32");
            if self.symbol("sys/auxv.h", "getauxval") {
                self.define("HAVE_GETAUXVAL");
                self.define_if_symbol("sys/auxv.h", "HWCAP_CRC32", "HAVE_HWCAP_CRC32");
            }
            self.define_if_symbol("sys/auxv.h", "elf_aux_info", "HAVE_ELF_AUX_INFO");
            self.define_if_symbol("sys/sysctl.h", "sysctlbyname", "HAVE_SYSCTLBYNAME");
        }

        if self.codecheck(
            r#"
#if !defined(__loongarch__) || __loongarch_grlen < 64
#error requires LoongArch64
#endif
#include <larchintrin.h>
int main(void) { return __crc_w_w_w(1, 2); }
"#,
        ) {
            self.define("HAVE_LOONGARCH_CRC32");
        }
    }

    fn assembles(&self, source: &str) -> bool {
        succeeds(
            self.command()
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

    if probe.compiler.is_like_msvc() {
        if probe.compile(&c11, &["/std:c11"], false) {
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
        if probe.compile(&c11, &[c11_flag], false) {
            build.flag(c11_flag);
        } else {
            build.flag(c99_flag);
        }
    }
}

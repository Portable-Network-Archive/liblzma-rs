use std::env;

fn main() {
    let mut cfg = ctest2::TestGenerator::new();
    for (key, _) in env::vars() {
        if let Some(feature) = key.strip_prefix("CARGO_FEATURE_") {
            cfg.cfg("feature", Some(&feature.to_lowercase().replace('_', "-")));
        }
    }
    if let Ok(out) = env::var("DEP_LZMA_INCLUDE") {
        cfg.include(&out);
    }

    cfg.header("lzma.h");
    cfg.type_name(|n, _s, _| n.to_string());
    cfg.define("LZMA_API_STATIC", None);
    // lzma_index_s is an opaque type in C (only forward-declared), so ctest cannot
    // verify its size, alignment, or perform roundtrip tests.
    // The lzma_index typedef aliases it and must also be skipped.
    cfg.skip_type(|n| n == "__enum_ty" || n == "lzma_index");
    cfg.skip_struct(|n| n == "lzma_index_s");
    cfg.skip_roundtrip(|n| n == "lzma_index_s");
    // ctest2 compiles its generated code with /Wall /WX (warnings as errors).
    // C4746 (off by default, enabled by /Wall) fires for the volatile
    // accesses in the generated code and its text depends on the /volatile
    // setting, so it cannot be avoided on ARM64 MSVC. The generated code
    // only checks byte values, not memory ordering, so disable it.
    if env::var("TARGET").is_ok_and(|t| t.contains("msvc")) {
        cfg.flag("/wd4746");
    }
    cfg.generate("../liblzma-sys/src/lib.rs", "all.rs");
}

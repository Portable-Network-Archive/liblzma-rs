#!/usr/bin/env python3
"""Compare a bundled Cargo build with the same target configured by XZ CMake.

Configure liblzma with the CMake file API codemodel-v2 enabled, then pass
its build directory and the output of cargo check --message-format=json.
Use equivalent C compiler flags and select XZ_THREADS=yes exactly when
Cargo's parallel feature is enabled. See --help for a native example.
"""
import argparse
import json
from pathlib import Path
import re
import shlex
import subprocess


# Only fixed defaults or settings controlled by manual build options are
# excluded. A new upstream detection must be accounted for in the comparison.
NON_AUTOMATIC = set("""
    NDEBUG PACKAGE_BUGREPORT PACKAGE_NAME PACKAGE_URL
    HAVE__BOOL HAVE_INTTYPES_H HAVE_STDBOOL_H HAVE_STDINT_H HAVE_STRING_H
    HAVE_CONFIG_H HAVE_DECODERS HAVE_ENCODERS HAVE_LZIP_DECODER HAVE_VISIBILITY TUKLIB_SYMBOL_PREFIX
""".split())
MANUAL_PREFIXES = ("HAVE_CHECK_", "HAVE_DECODER_", "HAVE_ENCODER_", "HAVE_MF_")


def automatic(name):
    return name not in NON_AUTOMATIC and not name.startswith(MANUAL_PREFIXES)


def options(arguments):
    return {
        "standard": next((x for x in reversed(arguments) if x.startswith("-std=")), "default"),
        "pthread": "-pthread" in arguments,
    }


def apply_macro_options(defines, arguments):
    arguments = iter(arguments)
    for arg in arguments:
        if not arg.startswith(("-D", "-U")):
            continue
        name, _, value = (arg[2:] or next(arguments)).partition("=")
        if automatic(name):
            if arg.startswith("-D"):
                defines[name] = value or "1"
            else:
                defines.pop(name, None)


def feature_test_macros(defines):
    # These XZ settings must be visible before any preincluded system headers.
    return {(name, value) for name, value in defines.items() if name.startswith("_")}


def cmake_target(directory, pthread_in_libc):
    replies = directory / ".cmake/api/v1/reply"
    index = json.loads(max(replies.glob("index-*.json")).read_text())
    model = json.loads((replies / index["reply"]["codemodel-v2"]["jsonFile"]).read_text())
    [spec] = [
        target for build in model["configurations"] for target in build["targets"]
        if target["name"] == "liblzma" and build["name"] in ("Debug", "")
    ]
    target = json.loads((replies / spec["jsonFile"]).read_text())
    if target["type"] != "STATIC_LIBRARY":
        raise ValueError("compare Cargo with a static liblzma CMake target")
    groups = []
    for group in target["compileGroups"]:
        if group["language"] != "C":
            continue
        defines = {}
        for item in group.get("defines", []):
            name, _, value = item["define"].partition("=")
            if automatic(name):
                defines[name] = value or "1"
        arguments = [
            arg for fragment in group.get("compileCommandFragments", [])
            for arg in shlex.split(fragment["fragment"])
        ]
        apply_macro_options(defines, arguments)
        groups.append((defines, options(arguments)))
    sources = {
        Path(source["path"]).stem for source in target["sources"]
        if "compileGroupIndex" in source
    }
    private = next(
        line for line in (directory / "liblzma.pc").read_text().splitlines()
        if line.startswith("Libs.private:")
    )
    libraries = {
        "pthread" if flag == "-pthread" else flag[2:]
        for flag in shlex.split(private.partition(":")[2])
        if (flag == "-pthread" and not pthread_in_libc) or flag.startswith("-l")
    }
    return groups, sources, libraries


def cargo_target(messages, archiver, trace):
    scripts = [
        item for line in messages.read_text().splitlines()
        if line.startswith("{")
        for item in [json.loads(line)]
        if item["reason"] == "build-script-executed" and "liblzma-sys" in item["package_id"]
    ]
    [script] = scripts
    output = Path(script["out_dir"])
    config = (output / "config.h").read_text()
    names = set(re.findall(r"^#[ \t]*define[ \t]+([A-Za-z_]\w*)", config, re.MULTILINE))
    observed = json.loads(trace.read_text())
    arguments = observed["arguments"]
    command_defines = {}
    apply_macro_options(command_defines, arguments)
    names.update(command_defines)
    defines = {
        name: value for name, value in re.findall(
            r"^#define[ \t]+([A-Za-z_]\w*)[ \t]+(.+)$", observed["macros"], re.MULTILINE
        ) if name in names and automatic(name)
    }
    objects = subprocess.check_output(
        [archiver, "t", str(output / "liblzma.a")], text=True
    ).splitlines()
    sources = {
        re.sub(r"^[0-9a-f]{16}-", "", Path(obj).stem)
        for obj in objects if Path(obj).suffix in (".o", ".obj")
    }
    libraries = {lib.split("=")[-1] for lib in script["linked_libs"]} - {"lzma"}
    return (defines, sources, libraries, options(arguments),
            feature_test_macros(command_defines))


def compare(cmake, cargo):
    groups, expected_sources, expected_libraries = cmake
    defines, sources, libraries, command_options, feature_macros = cargo
    thread_modes = {"MYTHREAD_POSIX", "MYTHREAD_VISTA", "MYTHREAD_WIN95"}
    if not any(thread_modes & expected.keys() for expected, _ in groups):
        # The crate keeps its existing public hardware query without parallel.
        expected_sources |= {"hardware_cputhreads", "tuklib_cpucores", "outqueue"}
    expected = {"sources": expected_sources, "link libraries": expected_libraries}
    actual = {"sources": sources, "link libraries": libraries}
    for index, (expected_defines, expected_options) in enumerate(groups):
        expected[f"definitions (C group {index})"] = set(expected_defines.items())
        actual[f"definitions (C group {index})"] = set(defines.items())
        early_defines = f"command-line feature-test definitions (C group {index})"
        expected[early_defines] = feature_test_macros(expected_defines)
        actual[early_defines] = feature_macros
        expected[f"compiler options (C group {index})"] = set(expected_options.items())
        actual[f"compiler options (C group {index})"] = set(command_options.items())
    matches = True
    for name, values in expected.items():
        if values != actual[name]:
            print(f"{name}:")
            print(f"  CMake only: {sorted(values - actual[name])}")
            print(f"  Cargo only: {sorted(actual[name] - values)}")
            matches = False
    if matches:
        print(f"Matched {len(defines)} definitions, {len(sources)} sources, "
              f"and {len(libraries)} link libraries.")
    return matches


def main():
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog="""Native example from the repository root:
  mkdir -p /tmp/xz-compare/.cmake/api/v1/query
  touch /tmp/xz-compare/.cmake/api/v1/query/codemodel-v2
  cmake -S liblzma-sys/xz -B /tmp/xz-compare -DBUILD_SHARED_LIBS=OFF \\
    -DCMAKE_BUILD_TYPE=Debug -DXZ_THREADS=yes -DXZ_NLS=OFF
  CC="$PWD/.github/scripts/trace-xz-compiler.py" XZ_CC_TRACE=/tmp/xz-cc.json \\
    cargo check --features static,parallel --message-format=json > /tmp/xz-cargo.json
  python3 .github/scripts/check-xz-configuration.py /tmp/xz-compare /tmp/xz-cargo.json \\
    --cc-trace /tmp/xz-cc.json
Use CMake 3.22 or later for compiler standard mode comparison.""",
    )
    parser.add_argument("cmake_build", type=Path)
    parser.add_argument("cargo_json", type=Path)
    parser.add_argument("--ar", default="ar", help="archiver to list Cargo's static library")
    parser.add_argument(
        "--pthread-in-libc", action="store_true",
        help="the target driver accepts -pthread but resolves the symbols in libc (e.g. Android)",
    )
    parser.add_argument("--cc-trace", type=Path, required=True,
                        help="compiler options and macros captured by trace-xz-compiler.py")
    args = parser.parse_args()
    if compare(cmake_target(args.cmake_build, args.pthread_in_libc),
               cargo_target(args.cargo_json, args.ar, args.cc_trace)):
        return 0
    return 1


if __name__ == "__main__":
    raise SystemExit(main())

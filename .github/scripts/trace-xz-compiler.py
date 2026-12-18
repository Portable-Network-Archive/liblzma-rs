#!/usr/bin/env python3
"""Record the compiler options and effective macros of one bundled XZ source."""
import json
import os
from pathlib import Path
import subprocess
import sys


args = sys.argv[1:]
compiler = os.environ.get("XZ_REAL_CC", "cc")
if "-c" in args and any(
    arg.replace("\\", "/").endswith("/src/liblzma/common/common.c") for arg in args
):
    preprocess = args.copy()
    output = preprocess.index("-o")
    del preprocess[output:output + 2]
    preprocess.remove("-c")
    macros = subprocess.check_output(
        [compiler, *preprocess, "-dM", "-E"], text=True
    )
    Path(os.environ["XZ_CC_TRACE"]).write_text(
        json.dumps({"arguments": args, "macros": macros})
    )
os.execvp(compiler, [compiler, *args])

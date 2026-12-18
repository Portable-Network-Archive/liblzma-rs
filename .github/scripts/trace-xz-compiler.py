#!/usr/bin/env python3
"""Record the real target C options for one bundled XZ translation unit."""
import json
import os
from pathlib import Path
import sys


args = sys.argv[1:]
if "-c" in args and any(
    arg.replace("\\", "/").endswith("/src/liblzma/common/common.c") for arg in args
):
    Path(os.environ["XZ_CC_TRACE"]).write_text(json.dumps(args))
compiler = os.environ.get("XZ_REAL_CC", "cc")
os.execvp(compiler, [compiler, *args])

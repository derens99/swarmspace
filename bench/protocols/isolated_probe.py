"""macOS-only Boltons probe executor. Read untrusted input after sandboxing."""
import ast
import ctypes
import json
import os
from pathlib import Path
import resource
import sys

import tempfile
import traceback


def execute():
    source = sys.stdin.buffer.read(2049)
    try:
        tree = ast.parse(source)
        if len(source) > 2048 or not any(isinstance(node, ast.Assert) for node in ast.walk(tree)):
            raise ValueError("expected assertions")
        probe = compile(tree, '<probe>', 'exec')
    except Exception:
        traceback.print_exc(limit=2)
        sys.exit(2)
    try:
        exec(probe, {'__name__': '__main__'})
    except (NameError, ImportError, SyntaxError, PermissionError):
        traceback.print_exc(limit=3)
        sys.exit(2)
    except Exception:
        traceback.print_exc(limit=3)
        sys.exit(1)



def main(scratch):
    if sys.platform != "darwin":
        raise SystemExit(2)
    binary = Path(sys.executable).resolve()
    profile = f"""(version 1)
(deny default)
(allow sysctl-read)
(allow file-read* file-write* (subpath {json.dumps(str(scratch))}))
(allow file-read* (subpath "/System") (subpath "/usr/lib") (subpath "/usr/share")
    (literal "/dev/null") (literal "/dev/urandom") (literal "/dev/random")
    (subpath {json.dumps(str(binary.parents[1]))})
    (subpath {json.dumps(str(Path.cwd() / "boltons"))}))
(allow file-read* (literal {json.dumps(str(Path.cwd()))}))
"""
    resource.setrlimit(resource.RLIMIT_CPU, (2, 3))
    resource.setrlimit(resource.RLIMIT_FSIZE, (16384, 16384))
    sys.path.insert(0, str(Path.cwd()))
    tempfile.tempdir = str(scratch)
    os.environ.clear()
    library = ctypes.CDLL("/usr/lib/libsandbox.dylib")
    error = ctypes.c_char_p()
    if library.sandbox_init(profile.encode(), 0, ctypes.byref(error)):
        print("sandbox_init failed", error.value, file=sys.stderr)
        sys.exit(2)
    execute()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(dir="/private/tmp") as scratch:
        main(Path(scratch))

"""Build a WASI command and a read-only library for Work's mobile Python tool.

Run in the pinned Work shell. No package install or guest execution. Only the
build machine needs a compiler. The phone embeds the two outputs at link time.
"""
import hashlib
import importlib._bootstrap_external as bytecode
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile

HERE = Path(__file__).resolve().parent
MANIFEST = HERE / "phone-python.json"
PINS = json.loads(MANIFEST.read_bytes())
ROOT = HERE.parent / "target" / "phone-python"


def digest(file):
    with file.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def fetch(name):
    pin = PINS[name]
    dest = ROOT / pin["sha256"]
    if not dest.exists():
        with tempfile.NamedTemporaryFile(dir=ROOT) as temp:
            subprocess.run(["curl", "--proto", "=https", "--proto-redir", "=https",
                            "--retry", "3", "-fsSL", pin["url"], "-o", temp.name], check=True)
            if digest(Path(temp.name)) == dest.name:
                shutil.copyfile(temp.name, dest)
    if not dest.is_file() or digest(dest) != dest.name:
        raise SystemExit(f"Unexpected digest for {name}")
    return dest


def unpack(name, directory):
    with tarfile.open(fetch(name)) as archive:
        archive.extractall(directory, filter="data")
        return directory / archive.getmembers()[0].name.split("/")[0]


def run(args, directory, env):
    return subprocess.run(args, cwd=directory, env=env, check=True, stdout=sys.stderr)


def interpreter(root, python, zlib):
    arch = {"aarch64": "arm64"}.get(platform.machine(), platform.machine())
    sdk = unpack(arch + ("-macos" if sys.platform == "darwin" else "-linux"), root)
    tools = sdk / "bin"
    # Do not send host SDK paths or Nix linker flags to the cross compiler.
    env = dict(
        PATH=str(tools) + os.pathsep + os.environ["PATH"],
        CC=str(tools / "clang"), CPP=str(tools / "clang-cpp"),
        CXX=str(tools / "clang++"), AR=str(tools / "llvm-ar"), RANLIB=str(tools / "ranlib"),
        CFLAGS=f"-O3 -g0 -ffile-prefix-map={root}=/src",
        PYTHONDONTWRITEBYTECODE="1", PYTHONHASHSEED="0", SOURCE_DATE_EPOCH="1704067200",
        LC_ALL="C", HOSTRUNNER="false", CONFIG_SITE=str(python / "Tools/wasm/wasi/config.site-wasm32-wasi"),
        ZLIB_CFLAGS=f"-I{zlib}", ZLIB_LIBS=str(zlib / "libz.a"),
    )
    sources = "adler32 compress crc32 deflate infback inffast inflate inftrees trees uncompr zutil".split()
    run([env["CC"], "-O3", "-fno-ident", "-c", *(s + ".c" for s in sources)], zlib, env)
    run([env["AR"], "rcs", "libz.a", *sorted(s + ".o" for s in sources)], zlib, env)
    build = python / "cross"
    build.mkdir()
    triple = subprocess.check_output(["../config.guess"], cwd=build, env=env, text=True).strip()
    run(["../configure", "--host=wasm32-wasi", "--build=" + triple,
         "--with-build-python=" + sys.executable, "--disable-test-modules",
         "--without-ensurepip", "--prefix=/usr/local", "--with-pkg-config=no"], build, env)
    makefile = (build / "Makefile").read_text()
    for module in ("ZLIB", "PYEXPAT", "_DECIMAL"):
        if f"MODULE_{module}_STATE=yes" not in makefile:
            raise SystemExit("Missing Python module " + module)
    run(["make", "-j", str(min(14, os.cpu_count() or 1)), "python.wasm"], build, env)
    run([tools / "llvm-strip", "python.wasm"], build, env)
    return build / "python.wasm"


def library(root, python, zlib, output):
    # These modules are pure Python. Never run a package's setup.py or wheel hooks.
    omit = {"test", "tests", "idlelib", "tkinter", "turtledemo", "ensurepip", "venv",
            "site-packages", "multiprocessing", "pydoc_data", "unittest", "wsgiref"}
    with zipfile.ZipFile(output, "w") as archive:
        def write(name, data):
            archive.writestr(zipfile.ZipInfo(name), data, compress_type=zipfile.ZIP_DEFLATED)

        def module(name, data):
            if omit.intersection(name.split("/")):
                return
            code = compile(data, "/lib/python314.zip/" + name, "exec", dont_inherit=True)
            write(name + "c", bytecode._code_to_timestamp_pyc(code, 0, 0))

        def tree(base, folder):
            for file in sorted(folder.rglob("*.py")):
                module(file.relative_to(base).as_posix(), file.read_bytes())

        tree(python / "Lib", python / "Lib")
        for prefix, directory in (("cpython", python), ("zlib", zlib)):
            write(f"licenses/{prefix}.txt", (directory / "LICENSE").read_bytes())
        for name in ("et_xmlfile", "openpyxl"):
            source = unpack(name, root)
            tree(source, source / name)
            for file in sorted(source.glob("LICENCE.*")):
                write(f"licenses/{name}/{file.name}", file.read_bytes())
        for name in ("pypdf", "xlsxwriter"):
            with zipfile.ZipFile(fetch(name)) as whl:
                for path in sorted(whl.namelist()):
                    if path.startswith(name + "/") and path.endswith(".py"):
                        module(path, whl.read(path))
                    if ".dist-info/licenses/" in path:
                        write(f"licenses/{name}/{Path(path).name}", whl.read(path))


def prepare():
    if sys.version_info[:2] != (3, 14):
        raise SystemExit("Use Work's pinned Python 3.14")
    ROOT.mkdir(exist_ok=True, parents=True)
    dest = ROOT / hashlib.sha256(Path(__file__).read_bytes() + MANIFEST.read_bytes()).hexdigest()[:20]
    if not dest.exists():
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            python, zlib = unpack("cpython", root), unpack("zlib", root)
            output = root / "dist"
            output.mkdir()
            library(root, python, zlib, output / "python314.zip")
            shutil.copyfile(interpreter(root, python, zlib), output / "python.wasm")
            output.rename(dest)
    print(dest)


if __name__ == "__main__":
    prepare()

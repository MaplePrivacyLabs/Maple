"""Build a WASI reactor and a read-only library for Work's mobile Python tool.

Run in the pinned Work shell. No package install or guest execution. Only the
build machine needs a compiler. The phone embeds the two outputs at link time.
"""
import hashlib
import importlib._bootstrap_external as bytecode
import json
import os
from pathlib import Path
import platform
import runpy
import shutil
import subprocess
import sys
import tarfile
import tempfile
import zipfile

HERE = Path(__file__).resolve().parent
MANIFEST = HERE / "phone-python.json"
REACTOR = HERE.parent / "crates/maple-work-python/python/reactor.c"
PINS = json.loads(MANIFEST.read_bytes())
ROOT = HERE.parent / "target" / "phone-python"


# Match the desktop runtime's lock, receipt and atomic publication policy.
PREPARE = HERE / "prepare-python.py"
common = runpy.run_path(str(PREPARE))
digest = common["digest"]


def fetch(name):
    pin = PINS[name]
    dest = ROOT / pin["sha256"]
    if dest.is_file() and not dest.is_symlink() and digest(dest) == dest.name:
        return dest
    with tempfile.TemporaryDirectory(dir=ROOT) as directory:
        archive = Path(directory) / "download"
        subprocess.run(["curl", "--proto", "=https", "--proto-redir", "=https",
                        "--retry", "3", "--connect-timeout", "20", "--max-time", "300",
                        "-fsSL", pin["url"], "-o", archive], check=True)
        if digest(archive) != dest.name:
            raise SystemExit(f"Unexpected digest for {name}")
        archive.replace(dest)
    return dest


def unpack(name, directory):
    with tarfile.open(fetch(name)) as archive:
        archive.extractall(directory, filter="data")
        return directory / archive.getmembers()[0].name.split("/")[0]


def run(args, directory, env):
    return subprocess.run(args, cwd=directory, env=env, check=True, stdout=sys.stderr)


def interpreter(root, python, zlib):
    arch = {"aarch64": "arm64"}.get(platform.machine(), platform.machine())
    target = arch + ("-macos" if sys.platform == "darwin" else "-linux")
    if target not in PINS or sys.platform not in ("darwin", "linux"):
        raise SystemExit("Unsupported build host for the phone WASI runtime")
    sdk = unpack(target, root)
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
    # Use the normal CPython target, replacing only its CLI entry point
    # in the temporary source tree. No native Python code ships on the host.
    shutil.copyfile(REACTOR, python / "Programs/python.c")
    run(["make", "-j", str(min(14, os.cpu_count() or 1)),
         "LINKCC=$(CC) -mexec-model=reactor -Wl,--export=__stack_pointer", "python.wasm"], build, env)
    run([tools / "llvm-strip", "python.wasm"], build, env)
    return build / "python.wasm"


def in_memory_worksheets(package):
    """Adapt pinned openpyxl's worksheet spool to the fileless guest."""
    # Even save(BytesIO()) spools each sheet to a named temp file. Its
    # writer already accepts BytesIO and can serialize it with read().
    # Keep normal and write-only sheets inside the Wasm memory budget.
    def replace(path, before, after):
        source = path.read_text(encoding="utf-8")
        if source.count(before) != 1:
            raise SystemExit(f"Review openpyxl memory adapter for {path.name}")
        path.write_text(source.replace(before, after), encoding="utf-8")

    replace(package / "worksheet/_writer.py", "out = create_temporary_file()", "out = BytesIO()")
    excel = package / "writer/excel.py"
    replace(excel, "self._archive.write(writer.out, ws.path[1:])",
            "self._archive.writestr(ws.path[1:], writer.read())")
    replace(excel, "writer.cleanup()", "writer.out.close()")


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
            if name == "openpyxl":
                in_memory_worksheets(source / name)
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
    identity = {
        "sources": digest(MANIFEST),
        "builder": digest(Path(__file__)),
        "reactor": digest(REACTOR),
        "common": digest(PREPARE),
        "bytecode": sys.implementation.cache_tag,
        "host": [sys.platform, platform.machine(), list(sys.version_info[:3])],
    }
    key = hashlib.sha256(json.dumps(identity, sort_keys=True).encode()).hexdigest()[:20]
    dest = ROOT / key
    with common["preparation_lock"](ROOT / ".lock"):
        if dest.is_symlink():
            raise SystemExit("Expected a private Python build directory")
        if common["reusable"](dest, identity):
            print(dest)
            return
        with tempfile.TemporaryDirectory(dir=ROOT) as directory:
            root = Path(directory)
            python, zlib = unpack("cpython", root), unpack("zlib", root)
            output = root / "dist"
            output.mkdir()
            library(root, python, zlib, output / "python314.zip")
            shutil.copyfile(interpreter(root, python, zlib), output / "python.wasm")
            receipt = {"identity": identity, "files": common["inventory"](output)}
            (output / common["RECEIPT"]).write_text(json.dumps(receipt, sort_keys=True))
            common["replace_directory"](output, dest)
    print(dest)


if __name__ == "__main__":
    prepare()

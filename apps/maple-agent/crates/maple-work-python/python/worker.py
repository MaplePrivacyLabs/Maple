import ast
import inspect
import io
import sys
import types

_reader, _writer = sys.stdin.buffer, sys.stdout.buffer


def send(tag, data):
    _writer.write((1 + len(data)).to_bytes(4, "little") + tag + data)
    _writer.flush()


def receive():
    size = int.from_bytes(_reader.read(4), "little")
    if not 0 < size <= 6 * 1024**2 + 1024:
        raise RuntimeError("Invalid response")
    return _reader.read(size)


def call(method, arg="", data=b""):
    send(b"Q", method.encode() + b"\0" + arg.encode() + b"\0" + data)
    response = receive()
    if response[:1] == b"?":
        raise ValueError(response[1:].decode())
    if response[:1] == b"!":
        raise RuntimeError(response[1:].decode())
    if response[:1] != b"+":
        raise PermissionError(response[1:].decode())
    return response[1:]


def cell(source):
    tree = compile(source, "<cell>", "exec",
                   flags=ast.PyCF_ONLY_AST | ast.PyCF_ALLOW_TOP_LEVEL_AWAIT,
                   dont_inherit=True)
    display = bool(tree.body and isinstance(tree.body[-1], ast.Expr))
    if display:
        expr = tree.body[-1]
        assign = ast.Assign(targets=[ast.Name(id="__cell_result__", ctx=ast.Store())], value=expr.value)
        tree.body[-1] = ast.copy_location(assign, expr)
        ast.fix_missing_locations(tree)
    code = compile(tree, "<cell>", "exec", flags=ast.PyCF_ALLOW_TOP_LEVEL_AWAIT, dont_inherit=True)
    task = eval(code, scope, scope)
    if code.co_flags & inspect.CO_COROUTINE:
        # maple calls suspend the whole Wasm instance. No background event loop.
        try:
            task.send(None)
        except StopIteration:
            pass
        else:
            task.close()
            raise RuntimeError("Background work is unavailable")
    if display:
        result = scope.pop("__cell_result__", None)
        if result is not None:
            scope["_"] = result
            print(repr(result))


main = types.ModuleType("__main__")
sys.modules["__main__"] = main
scope = main.__dict__
maple = types.ModuleType("maple")
sys.modules["maple"] = scope["maple"] = maple
maple._request = call
exec(compile(sys.argv.pop(), "<maple>", "exec"), maple.__dict__)


def run_cell():
    source = receive()
    sys.stdout = sys.stderr = output = io.StringIO()
    try:
        cell(source.decode())
        tag, data = b"R", output.getvalue().encode()
    except BaseException as exc:
        message = type(exc).__name__ + ": " + str(exc)[:512]
        # Spreadsheet writers can wrap the original path error. A different
        # working directory won't help. Point the next cell at the chat.
        if any(isinstance(e, OSError) and e.filename is not None for e in (exc, exc.__context__)):
            message += ("\nPhone Python has no writable paths. Read chat files with maple.read(alias). "
                        "Use maple.workbook('report.xlsx', {'Data': rows}) or write to io.BytesIO() "
                        "and pass the buffer to maple.save(name, buffer).")
        tag, data = b"E", message.encode(errors="replace")
    finally:
        sys.stdout, sys.stderr = sys.__stdout__, sys.__stderr__
    if len(data) > 16384:
        tag, data = b"E", b"Too much output. Summarize, or save the full result to a file."
    send(tag, data)


send(b"B", b"1")

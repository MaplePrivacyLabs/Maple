import ast
import inspect
import io
import sys
import types

_reader, _writer = sys.stdin.buffer, sys.stdout.buffer


def exchange(tag, data):
    _writer.write((1 + len(data)).to_bytes(4, "little") + tag + data)
    _writer.flush()
    size = int.from_bytes(_reader.read(4), "little")
    if not 0 < size <= 6 * 1024**2 + 1024:
        raise RuntimeError("Invalid response")
    return _reader.read(size)


def call(method, arg="", data=b""):
    response = exchange(b"Q", method.encode() + b"\0" + arg.encode() + b"\0" + data)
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
variables = types.ModuleType("_variables")
exec(compile(sys.argv.pop(), "<variables>", "exec"), variables.__dict__)
exec(compile(sys.argv.pop(), "<maple>", "exec"), maple.__dict__)

tag, data = b"B", b"1"
while True:
    source = exchange(tag, data)
    sys.stdout = sys.stderr = output = io.StringIO()
    try:
        # 0xff is never the first byte of UTF-8 source. Control replies
        # have a separate tag and never become cell output or tool calls.
        if source == b"\xffS":
            try:
                data = variables.save(scope)
            except BaseException:
                # Recovery is optional. An ordinary error during capture
                # must not discard a working interpreter.
                data = b""
            tag = b"S"
        elif source.startswith(b"\xffL"):
            variables.load(scope, source[2:])
            tag, data = b"L", b""
        else:
            cell(source.decode())
            tag, data = b"R", output.getvalue().encode()
    except BaseException as exc:
        tag, data = b"E", (type(exc).__name__ + ": " + str(exc)[:512]).encode(errors="replace")
    finally:
        sys.stdout, sys.stderr = sys.__stdout__, sys.__stderr__
    if tag != b"S" and len(data) > 16384:
        tag, data = b"E", b"Too much output. Summarize, or save the full result to a file."

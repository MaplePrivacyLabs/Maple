"""Data-only recovery inside the sandbox. No pickle, imports from a
checkpoint or user-defined serializers. The wire format is one JSON line
describing the values, followed by their raw buffers in encounter order.
"""

import io
import json
import math
import time
from itertools import islice

MAX_BYTES = 2 * 1024 * 1024
MAX_NAMES = 128
MAX_ITEMS = 20000


def _name(key):
    return (type(key) is str and 0 < len(key) <= 128 and key.isidentifier()
            and not key.startswith("__") and key not in ("maple", "_"))


def _binary(value):
    kind = type(value)
    return kind is bytes or kind is bytearray or kind is io.BytesIO


class _Codec:
    def __init__(self, source=None):
        self.items = MAX_ITEMS
        self.deadline = time.monotonic() + 0.65
        self.text = MAX_BYTES
        self.source = source
        self.buffers = []
        self.remaining = MAX_BYTES - 3  # [] and newline

    def string(self, value):
        if type(value) is not str or len(value) > self.text:
            raise ValueError
        self.text -= len(value)
        return value

    def convert(self, value, depth=0):
        self.items -= 1
        # Stop walking large containers well before the host cuts off the
        # guest. The live interpreter matters more than a recovery copy.
        if self.source is None and self.items % 128 == 0 and time.monotonic() > self.deadline:
            self.items = 0
            raise ValueError
        if depth > 12 or self.items < 0:
            raise ValueError
        kind = type(value)
        if value is None or kind is bool:
            return value
        if kind is int and value.bit_length() <= 512:
            return value
        if kind is float and math.isfinite(value):
            return value
        if kind is str:
            return self.string(value)

        if self.source is not None:
            if kind is not list or len(value) != 2:
                raise ValueError
            tag, data = value
            if tag in ("list", "tuple") and type(data) is list:
                items = [self.convert(v, depth + 1) for v in data]
                return items if tag == "list" else tuple(items)
            if tag == "dict" and type(data) is dict:
                return {k: self.convert(v, depth + 1) for k, v in data.items()}
            if tag == "buffer":
                position, data = data
                if type(position) is not int or not 0 <= position <= MAX_BYTES:
                    raise ValueError
            if type(data) is not int or not 0 <= data <= len(self.source):
                raise ValueError
            raw, self.source = self.source[:data], self.source[data:]
            if tag == "bytes":
                return bytes(raw)
            if tag == "bytearray":
                return bytearray(raw)
            if tag == "buffer":
                buf = io.BytesIO(raw)
                buf.seek(position)
                return buf
            raise ValueError

        if kind is list or kind is tuple or kind is dict:
            if len(value) > self.items:
                raise ValueError
            if kind is dict:
                return ["dict", {self.string(k): self.convert(v, depth + 1)
                                 for k, v in value.items()}]
            return ["list" if kind is list else "tuple",
                    [self.convert(v, depth + 1) for v in value]]
        if _binary(value):
            raw = io.BytesIO.getvalue(value) if kind is io.BytesIO else value
            if len(raw) > self.remaining:
                raise ValueError
            self.remaining -= len(raw)
            self.buffers.append(raw)
            if kind is io.BytesIO:
                position = io.BytesIO.tell(value)
                if position > MAX_BYTES:
                    raise ValueError
                return ["buffer", [position, len(raw)]]
            return ["bytes" if kind is bytes else "bytearray", len(raw)]
        raise ValueError


def save(scope):
    # Prefer completed buffers, then recent results. Keep each binding whole.
    codec = _Codec()
    pairs = []
    recent = islice(reversed(scope.items()), MAX_NAMES)
    # A workbook stream often coexists with raw input or verification bytes.
    def priority(pair):
        if type(pair[1]) is io.BytesIO:
            return 0
        return 1 if _binary(pair[1]) else 2

    for key, value in sorted(recent, key=priority):
        if codec.items <= 0:
            break
        if not _name(key):
            continue
        before, offset = codec.remaining, len(codec.buffers)
        try:
            pair = json.dumps([key, codec.convert(value)], ensure_ascii=False,
                              allow_nan=False, separators=(",", ":")).encode()
            if len(pair) + 1 > codec.remaining:
                raise ValueError
        except (ValueError, TypeError, OverflowError):
            del codec.buffers[offset:]
            codec.remaining = before
            continue
        pairs.append(pair)
        codec.remaining -= len(pair) + 1
    if not pairs:
        return b""
    header = b"[" + b",".join(pairs) + b"]\n"
    return b"".join([header, *codec.buffers])


def load(scope, data):
    header, sep, source = data.partition(b"\n")
    if not sep:
        raise ValueError
    pairs = json.loads(header.decode())
    if type(pairs) is not list or not 0 < len(pairs) <= MAX_NAMES:
        raise ValueError
    codec = _Codec(memoryview(source))
    restored = {}
    for pair in pairs:
        if type(pair) is not list or len(pair) != 2:
            raise ValueError
        key, value = pair
        if not _name(key) or key in restored:
            raise ValueError
        restored[key] = codec.convert(value)
    if codec.source:
        raise ValueError
    # Keep recency within each priority class stable across restarts.
    scope.update(reversed(restored.items()))

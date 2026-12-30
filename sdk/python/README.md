# Maple Python SDK

Use `maple_sdk` to send inference requests over an attested, encrypted session.
The `abi3` wheels wrap the Maple Rust SDK, ship inline type stubs (`py.typed` and
`_native.pyi`), and have no Python runtime dependencies.

## Supported platforms

PyPI distributes prebuilt `cp311-abi3` wheels only (no source distribution).
They target CPython 3.11–3.14 with the GIL enabled; free-threaded builds
(`3.13t` and `3.14t`) are unsupported.

- macOS 11.0+ (`arm64` and `x86_64`)
- Linux `manylinux_2_28` (`x86_64` and `aarch64`)
- Linux `musllinux_1_2` (`x86_64` and `aarch64`)
- Windows (`win_amd64`)

## List models

Install the wheel with `python -m pip install maple-sdk` and set
`MAPLE_API_KEY` in your environment. Pass the key on each request. Reuse the
client across requests to share the encrypted session.

```python
import json
import os

from maple_sdk import MapleClient

client = MapleClient()
with client.request("GET", "/v1/models", [], None, os.environ["MAPLE_API_KEY"]) as response:
    body = b"".join(response.iter_chunks())
    if response.status != 200:
        raise RuntimeError(f"Maple returned HTTP {response.status}")
    models = json.loads(body)
```

For a POST, pass header pairs and a byte string as the third and fourth
arguments. Both `response` and `response.iter_chunks()` iterate over bytes.
Chunk boundaries can split a JSON value or a server-sent event. Read to
completion to detect a truncated stream. The `with` block closes the response
even if you stop early or an exception interrupts the loop.

## Timeouts and cancellation

The request deadline defaults to 300 seconds and includes the handshake and
response headers. For server-sent events, only the idle timeout (default 360
seconds) applies after headers arrive. Other bodies remain subject to both
timeouts, including while the internal chunk buffer is full because the
consumer has stalled. Set `request_timeout_s` and `stream_idle_timeout_s` on
`request()`.

To cancel blocked requests, pass a `CancelToken` as `cancel_token` and call
`token.cancel()` (or `response.cancel()`) from another thread. All requests
sharing a `CancelToken` cancel together when that token is cancelled.

Closing (`response.close()`, exiting a `with` block) or dropping a
`MapleResponse` stops only that response's background stream task and drains
its buffer; it does not cancel a shared `CancelToken`. A timeout on one
response likewise stops only that response and leaves any shared token usable.

HTTP errors are responses with a `status` and `headers`. A request or iteration
can raise `MapleError` with a `kind` of `Config`, `Attestation`, `Network`,
`Protocol`, `Timeout` or `Cancelled`. After an iteration error, further calls to
`next(response)` raise `StopIteration`.

## Multiprocessing

Use `spawn` or `forkserver` and create a new `MapleClient` in each worker.
The SDK shares an async runtime across clients in a process. If the parent has
used that runtime before `os.fork()`, calling `request()` in the forked child
fails fast with `MapleError(kind="Config")` instead of hanging; start a fresh
interpreter before using Maple.

## Development

`MapleClient()` uses `https://enclave.trymaple.ai` and production attestation.
For local tests only, `allow_insecure_loopback=True` permits HTTP on
`127.0.0.1`, `localhost` or `[::1]`. The test suite uses a local peer and
requires no account or API key.

Run `just lane sdk-python` from the repository root in the pinned Nix shell to
run `cargo fmt`, `cargo clippy`, build a local development wheel (not for
distribution), and run the loopback test suite on the `.#ci` shell's single
Python interpreter. The release publishing workflow (`sdk-publish-pypi.yml`)
builds all seven release wheels and exercises each on both CPython 3.11 and
3.14.

To build a local release wheel from `sdk/python/` for testing (not for
distribution), use `maturin build --release --locked` with maturin 1.17.0.

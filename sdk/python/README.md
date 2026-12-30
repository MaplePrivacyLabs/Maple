# Maple Python SDK

Use `maple_sdk` to send inference requests over an attested, encrypted session.
The `abi3` wheels wrap the Maple Rust SDK and have no Python runtime dependencies.
They target CPython 3.11–3.14 with the GIL enabled. Free-threaded builds
(3.13t and 3.14t) are unsupported.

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

The request deadline defaults to 300 seconds and includes the handshake and
response headers. For server-sent events, only the idle timeout applies after
headers arrive. Other bodies remain subject to both timeouts. Set
`request_timeout_s` and `stream_idle_timeout_s` (default 360 seconds) on
`request()`. To cancel a blocked request, pass a fresh `CancelToken` as
`cancel_token` and call its `cancel()` method from another thread. Requests that
share a token cancel together. Closing or dropping an unfinished response
cancels its token. Closing a fully read response leaves the token usable.

HTTP errors are responses with a `status` and `headers`. A request or iteration
can raise `MapleError` with a `kind` of `Config`, `Attestation`, `Network`,
`Protocol`, `Timeout` or `Cancelled`. After an iteration error, further calls to
`next(response)` raise `StopIteration`.

## Multiprocessing

Use `spawn` or `forkserver` and create a new `MapleClient` in each worker.
The SDK shares an async runtime across clients in a process. If the parent
has used that runtime before `os.fork()`, the child must start a fresh
interpreter before using Maple. Creating another client in the forked
interpreter still reuses the inherited runtime.

## Development

`MapleClient()` uses `https://enclave.trymaple.ai` and production attestation.
For local tests only, `allow_insecure_loopback=True` permits HTTP on
`127.0.0.1`, `localhost` or `[::1]`. The test suite uses a local peer and
requires no account or API key.

Run `just lane sdk-python` from the repository root in the pinned Nix shell.
To build a release wheel from `sdk/python/`, use
`maturin build --release --locked` with maturin 1.17.0.

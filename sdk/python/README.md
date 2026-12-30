# Maple Python SDK

Use `maple_sdk` to send inference requests over an attested, encrypted session.
The CPython 3.11+ wheel wraps the Maple Rust SDK and has no Python runtime
dependencies.

## List models

Install the wheel with `python -m pip install maple-sdk` and set
`MAPLE_API_KEY` in your environment. Pass the key on each request. Reuse the
client across requests to share the encrypted session.

```python
import json
import os
from contextlib import closing

from maple_sdk import MapleClient

client = MapleClient()
with closing(client.request("GET", "/v1/models", [], None, os.environ["MAPLE_API_KEY"])) as response:
    body = b"".join(response.iter_chunks())
    if response.status != 200:
        raise RuntimeError(f"Maple returned HTTP {response.status}")
    models = json.loads(body)
```

For a POST, pass header pairs and a byte string as the third and fourth
arguments. Both `response` and `response.iter_chunks()` iterate over bytes.
Chunk boundaries can split a JSON value or a server-sent event. Read to
completion to detect a truncated stream. Close the response if you stop early.

The request deadline defaults to 300 seconds and includes the handshake and
response headers. For server-sent events, only the idle timeout applies after
headers arrive. Other bodies remain subject to both timeouts. Set
`request_timeout_s` and `stream_idle_timeout_s` (default 360 seconds) on
`request()`. To cancel a blocked request, pass a fresh `CancelToken` as
`cancel_token` and call its `cancel()` method from another thread.

HTTP errors are responses with a `status` and `headers`. A request or iteration
can raise `MapleError` with a `kind` of `Config`, `Attestation`, `Network`,
`Protocol`, `Timeout` or `Cancelled`.

## Development

`MapleClient()` uses `https://enclave.trymaple.ai` and production attestation.
For local tests only, `allow_insecure_loopback=True` permits HTTP on
`127.0.0.1`, `localhost` or `[::1]`. The test suite uses a local peer and
requires no account or API key.

Run `just lane sdk-python` from the repository root in the pinned Nix shell.
To build a release wheel from `sdk/python/`, use
`maturin build --release --locked` with maturin 1.17.0.

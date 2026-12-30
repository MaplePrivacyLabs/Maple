"""Exercise the public Python API against an attested, encrypted loopback peer."""

import base64
import gc
import os
import socket
import subprocess
import sys
import time
import tomllib
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from threading import Event

import maple_sdk
import pytest
from maple_sdk import CancelToken, MapleClient, MapleError, MapleResponse

KEY = "fixture-api-key-canary"
ROOT = b"test-namespace!!" * 2
ENCODED = base64.b64encode(ROOT).decode()
PATH = "/v1/chat/completions"


@pytest.fixture
def client(server):
    return MapleClient(server.url, "development", allow_insecure_loopback=True)


def send(client, **kwargs):
    return client.request("POST", PATH, [], b"{}", KEY, **kwargs)


def test_import_without_site_packages():
    expected_version = tomllib.loads(
        (Path(__file__).resolve().parents[1] / "pyproject.toml").read_text()
    )["project"]["version"]
    # -I -S removes the working directory, PYTHONPATH and site-packages.
    subprocess.run(
        [
            sys.executable,
            "-I",
            "-S",
            "-c",
            """
import importlib.util
import sys
from pathlib import Path
assert importlib.util.find_spec("httpx") is None
sys.path.insert(0, sys.argv[1])
import maple_sdk
assert maple_sdk.__version__ == sys.argv[2]
assert "httpx" not in sys.modules
assert importlib.util.find_spec("maple_sdk.httpx") is None
pkg_dir = Path(maple_sdk.__file__).resolve().parent
assert (pkg_dir / "py.typed").is_file()
assert (pkg_dir / "_native.pyi").is_file()
assert maple_sdk.MapleClient()
""",
            str(Path(maple_sdk.__file__).resolve().parents[1]),
            expected_version,
        ],
        check=True,
        timeout=10,
    )


@pytest.mark.parametrize("host", ["localhost", "LOCALHOST", "127.0.0.1", "[::1]"])
def test_loopback_requires_opt_in(host):
    url = f"http://{host}:8080"
    with pytest.raises(MapleError) as exc:
        MapleClient(url)
    assert exc.value.kind == "Config"
    MapleClient(url, allow_insecure_loopback=True)


@pytest.mark.parametrize(
    "url",
    [
        "http://example.invalid",
        "http://localhost.example.invalid",
        "http://localhost.",
        "http://localhost@127.0.0.1",
        "http://127.0.0.2",
        "http://127.1",
        "http://2130706433",
        "http://0x7f000001",
        "http://[::ffff:127.0.0.1]",
        "http://%6cocalhost",
        "https://enclave.trymaple.ai:\\",
        "ftp://localhost",
        f"https://{KEY}@example.invalid",
        f"https://example.invalid?key={KEY}",
    ],
)
def test_loopback_flag_never_loosens_other_url_rules(url):
    with pytest.raises(MapleError) as exc:
        MapleClient(url, allow_insecure_loopback=True)
    assert exc.value.kind == "Config"
    assert KEY not in repr(exc.value)


def test_environment_must_be_explicitly_supported():
    with pytest.raises(MapleError) as exc:
        MapleClient(pcr0_env="staging")
    assert exc.value.kind == "Config"


@pytest.mark.parametrize(
    "root",
    [ROOT[:-1], ROOT + b"!", ENCODED[:-1], ENCODED + "=", "A" * 42 + "B=", KEY],
)
def test_namespace_rejects_bad_size_encoding_and_nonzero_pad_bits(root):
    with pytest.raises(MapleError) as exc:
        MapleClient(cache_namespace_root=root)
    assert exc.value.kind == "Config"
    assert str(root) not in repr(exc.value)


@pytest.mark.parametrize("root", [ROOT, ENCODED])
def test_request_metadata_and_binary_body(server, root):
    client = MapleClient(
        server.url, cache_namespace_root=root, allow_insecure_loopback=True
    )
    headers = (
        ("X-Option", "first"),
        ("X-Option", "second"),
        ("Authorization", "ignored"),
    )
    path = PATH + "?option=a%20b"
    response = client.request("POST", path, headers, b"\x00\xff", KEY)
    assert isinstance(response, MapleResponse)
    assert list(response.iter_chunks()) == server.chunks
    (request,) = server.requests
    assert request.metadata["credential"] == {"kind": "api_key", "value": KEY}
    assert request.metadata["cache_namespace_root"] == ENCODED
    assert request.metadata["target"] == path
    assert request.metadata["headers"] == [
        {"name": "x-option", "value": "first"},
        {"name": "x-option", "value": "second"},
    ]
    assert request.body == b"\x00\xff"


@pytest.mark.parametrize(
    "method, path, headers",
    [
        ("GET", f"/private/{KEY}", []),
        ("GET", "https://example.invalid/v1/models", []),
        ("INVALID METHOD", PATH, []),
        ("POST", PATH, [("invalid name", KEY)]),
        ("POST", PATH, [("x-test", f"\r\n{KEY}")]),
    ],
)
def test_invalid_request_is_local_and_redacted(
    server, method, path, headers, capfd, caplog
):
    client = MapleClient(
        server.url, cache_namespace_root=ROOT, allow_insecure_loopback=True
    )
    with pytest.raises(MapleError) as exc:
        client.request(method, path, headers, b"body-canary", KEY)
    assert exc.value.kind == "Config"
    assert exc.value.message
    assert not server.handshake.entered.is_set()
    output = capfd.readouterr()
    evidence = repr((client, exc.value, exc.value.message, output, caplog.text))
    for secret in (KEY, ROOT.decode(), ENCODED, "body-canary"):
        assert secret not in evidence


@pytest.mark.parametrize("seconds", [float("nan"), float("inf"), -1.0])
def test_invalid_timeout_is_config(client, seconds):
    with pytest.raises(MapleError) as exc:
        send(client, request_timeout_s=seconds)
    assert exc.value.kind == "Config"


@pytest.mark.parametrize(
    "key",
    ["", " ", "key ", "key\n", "key\t", "key\x7f", "k\u00e9y", "x" * (16 * 1024 + 1)],
)
def test_invalid_api_key_is_config_before_handshake(client, key):
    with pytest.raises(MapleError) as exc:
        client.request("POST", PATH, [], b"{}", key)
    assert exc.value.kind == "Config"
    assert "api_key" in exc.value.message


def test_connection_refused_is_network():
    # Pick an unused ephemeral loopback port, then close it so macOS XNU sends
    # TCP RST (ECONNREFUSED) instead of silently dropping SYNs on a bound socket.
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    url = f"http://127.0.0.1:{port}"
    with pytest.raises(MapleError) as exc:
        send(MapleClient(url, allow_insecure_loopback=True), request_timeout_s=3)
    assert exc.value.kind == "Network"


def test_bad_attestation_stops_before_inference(server, client):
    server.bad_attestation = True
    with pytest.raises(MapleError) as exc:
        send(client)
    assert exc.value.kind == "Attestation"
    assert not server.requests


@pytest.mark.parametrize("status", [400, 401, 429, 500, 503])
def test_backend_errors_are_responses_without_retry(server, client, status):
    server.status = status
    server.headers += [("x-opensecret-detail", "a"), ("x-opensecret-detail", "b")]
    server.chunks = [b'{"error":', b'"test"}']
    response = send(client)
    assert response.status == status
    assert isinstance(response.headers, list)
    assert [v for k, v in response.headers if k == "x-opensecret-detail"] == ["a", "b"]
    assert list(response.iter_chunks()) == server.chunks
    assert len(server.requests) == 1


@pytest.mark.parametrize(
    "fault", ["truncate", "post_terminal", "corrupt", "stream_error"]
)
def test_protocol_failure_is_never_replayed(server, client, fault):
    setattr(server, fault, True)
    with pytest.raises(MapleError) as exc:
        # Coalesced records can fail authentication before Start is returned.
        list(send(client).iter_chunks())
    assert exc.value.kind == "Protocol"
    assert len(server.requests) == 1


def test_three_turns_reuse_session_with_per_request_credentials(server, client):
    for turn in range(3):
        response = client.request("GET", "/v1/models", [], None, f"{KEY}-{turn}")
        assert list(response.iter_chunks()) == server.chunks
        request = server.requests[turn]
        assert request.metadata["credential"]["value"] == f"{KEY}-{turn}"
        assert request.metadata["body_present"] is False
    assert len(server.sessions) == 1
    assert len({r.request_id for r in server.requests}) == 3


@pytest.mark.parametrize("recoveries", [1, 2])
def test_only_one_marked_recovery_resend(server, client, recoveries):
    server.recoveries = recoveries
    if recoveries == 1:
        assert list(send(client).iter_chunks()) == server.chunks
    else:
        with pytest.raises(MapleError) as exc:
            send(client)
        assert exc.value.kind == "Protocol"
    first, second = server.requests
    assert first.session_id != second.session_id
    assert first.request_id != second.request_id
    assert first.metadata == second.metadata
    assert first.body == second.body


def test_pre_cancelled_never_handshakes(server, client):
    token = CancelToken()
    assert not token.is_cancelled
    token.cancel()
    token.cancel()
    assert token.is_cancelled
    with pytest.raises(MapleError) as exc:
        send(client, cancel_token=token)
    assert exc.value.kind == "Cancelled"
    assert not server.handshake.entered.is_set()


@pytest.mark.parametrize("phase", ["handshake", "start"])
def test_cancel_before_headers(server, client, phase):
    gate = getattr(server, phase)
    gate.release.clear()
    token = CancelToken()
    with ThreadPoolExecutor() as pool:
        pending = pool.submit(send, client, cancel_token=token, request_timeout_s=5)
        assert gate.entered.wait(3)
        token.cancel()
        with pytest.raises(MapleError) as exc:
            pending.result(timeout=2)
        assert exc.value.kind == "Cancelled"


@pytest.mark.parametrize("source", ["token", "response"])
def test_cancel_wakes_blocked_iterator(server, client, source):
    server.after_first.release.clear()
    token = CancelToken()
    response = send(client, cancel_token=token, stream_idle_timeout_s=5)
    chunks = response.iter_chunks()
    assert next(chunks) == server.chunks[0]
    reading = Event()

    def read():
        reading.set()
        return next(chunks)

    with ThreadPoolExecutor() as pool:
        pending = pool.submit(read)
        assert reading.wait(2)
        (response if source == "response" else token).cancel()
        assert token.is_cancelled
        with pytest.raises(MapleError) as exc:
            pending.result(timeout=2)
        assert exc.value.kind == "Cancelled"


@pytest.mark.parametrize("close", [True, False])
def test_close_and_drop_unfinished_response_preserves_shared_token(server, client, close):
    server.chunks = [b"x"] * 32
    server.after_first.release.clear()
    token = CancelToken()
    first = send(client, cancel_token=token)
    second = send(client, cancel_token=token)
    assert next(first) == b"x"
    assert next(second) == b"x"

    if close:
        first.close()
        first.close()
        with pytest.raises(MapleError) as exc:
            next(first)
        assert exc.value.kind == "Cancelled"
    else:
        del first
        gc.collect()

    assert not token.is_cancelled
    server.after_first.release.set()
    assert list(second) == [b"x"] * 31
    assert not token.is_cancelled


def test_explicit_token_cancel_stops_all_sharing_requests(server, client):
    server.after_first.release.clear()
    token = CancelToken()
    first = send(client, cancel_token=token, stream_idle_timeout_s=5)
    second = send(client, cancel_token=token, stream_idle_timeout_s=5)
    assert next(first) == server.chunks[0]
    assert next(second) == server.chunks[0]

    with ThreadPoolExecutor(max_workers=2) as pool:
        p1 = pool.submit(next, first)
        p2 = pool.submit(next, second)
        time.sleep(0.05)
        token.cancel()
        assert token.is_cancelled
        for pending in (p1, p2):
            with pytest.raises(MapleError) as exc:
                pending.result(timeout=2)
            assert exc.value.kind == "Cancelled"


def test_slow_non_sse_timeout_does_not_cancel_shared_token(server, client):
    server.headers = [("content-type", "application/json")]
    server.chunks = [b"x"] * 32
    token = CancelToken()
    first = send(client, cancel_token=token, request_timeout_s=0.35, stream_idle_timeout_s=5)
    second = send(client, cancel_token=token, request_timeout_s=5, stream_idle_timeout_s=5)
    time.sleep(0.5)
    with pytest.raises(MapleError) as exc:
        next(first)
    assert exc.value.kind == "Timeout"
    assert not token.is_cancelled
    assert list(second) == [b"x"] * 32


@pytest.mark.parametrize(
    "content_type, total, idle",
    [
        ("text/event-stream", 5.0, 0.3),
        ("application/json", 0.3, 5.0),
    ],
)
def test_backpressure_stall_times_out_without_poisoning_token(
    server, client, content_type, total, idle
):
    server.headers = [("content-type", content_type)]
    server.chunks = [b"x"] * 32
    token = CancelToken()
    response = send(
        client,
        cancel_token=token,
        request_timeout_s=total,
        stream_idle_timeout_s=idle,
    )
    time.sleep(0.5)
    with pytest.raises(MapleError) as exc:
        next(response)
    assert exc.value.kind == "Timeout"
    assert not token.is_cancelled
    with pytest.raises(StopIteration):
        next(response)


def test_concurrent_requests_release_gil_and_share_session(server, client):
    server.start.release.clear()
    with ThreadPoolExecutor(max_workers=2) as pool:
        requests = [pool.submit(send, client, request_timeout_s=5) for _ in range(2)]
        try:
            assert server.wait_for_requests(2)
        finally:
            server.start.release.set()
        for pending in requests:
            assert list(pending.result(timeout=2).iter_chunks()) == server.chunks
    assert len(server.sessions) == 1


def test_request_deadline_includes_authenticated_start(server, client):
    server.start.release.clear()
    with pytest.raises(MapleError) as exc:
        send(client, request_timeout_s=0.5)
    assert server.start.entered.is_set()
    assert exc.value.kind == "Timeout"


def test_sse_outlives_original_request_deadline(server, client):
    server.headers = [("content-type", "Text/Event-Stream; charset=utf-8")]
    server.after_first.release.clear()
    response = send(client, request_timeout_s=0.5, stream_idle_timeout_s=4)
    chunks = response.iter_chunks()
    assert next(chunks) == server.chunks[0]
    time.sleep(0.6)
    server.after_first.release.set()
    assert list(chunks) == server.chunks[1:]


@pytest.mark.parametrize(
    "content_type, total, idle",
    [
        ("application/json", 0.5, 5),
        ("application/json", 5, 0.5),
        ("text/event-stream", 5, 0.5),
    ],
)
def test_body_honors_earliest_applicable_timeout(
    server, client, content_type, total, idle
):
    server.headers = [("content-type", content_type)]
    server.after_first.release.clear()
    response = send(client, request_timeout_s=total, stream_idle_timeout_s=idle)
    chunks = response.iter_chunks()
    assert next(chunks) == server.chunks[0]
    with ThreadPoolExecutor() as pool, pytest.raises(MapleError) as exc:
        pool.submit(next, chunks).result(timeout=2)
    assert exc.value.kind == "Timeout"


def test_timeout_overflow_is_config(client):
    with pytest.raises(MapleError) as exc:
        send(client, request_timeout_s=1e300)
    assert exc.value.kind == "Config"
    with pytest.raises(MapleError) as exc:
        send(client, stream_idle_timeout_s=1e300)
    assert exc.value.kind == "Config"


def test_close_drains_queued_and_cancel_drops_after_read(server, client):
    server.chunks = [b"x"] * 32
    response = send(client)
    response.close()
    chunks = response.iter_chunks()
    with pytest.raises(MapleError) as exc:
        next(chunks)
    assert exc.value.kind == "Cancelled"


def test_non_sse_slow_consumer_hits_absolute_deadline(server, client):
    server.headers = [("content-type", "application/json")]
    response = send(client, request_timeout_s=0.4, stream_idle_timeout_s=5)
    time.sleep(0.55)
    with pytest.raises(MapleError) as exc:
        next(response.iter_chunks())
    assert exc.value.kind == "Timeout"
    with pytest.raises(StopIteration):
        next(response)


@pytest.mark.parametrize("method, path", [("GET", PATH), ("POST", "/v1/models?x=1")])
def test_wrong_method_is_rejected_before_handshake(server, client, method, path):
    with pytest.raises(MapleError) as exc:
        client.request(method, path, [], None, KEY)
    assert exc.value.kind == "Config"
    assert exc.value.message == "endpoint is not allowed"
    assert not server.handshake.entered.is_set()


@pytest.mark.parametrize("close", [True, False])
def test_completed_response_preserves_shared_token(server, client, close):
    token = CancelToken()
    first = send(client, cancel_token=token)
    assert list(first) == server.chunks

    server.after_first.release.clear()
    second = send(client, cancel_token=token)
    assert next(second) == server.chunks[0]
    if close:
        first.close()
    else:
        del first
        gc.collect()
    assert not token.is_cancelled
    token.cancel()
    with pytest.raises(MapleError) as exc:
        next(second)
    assert exc.value.kind == "Cancelled"


def test_stream_error_is_terminal(server, client):
    # Hold the terminal record back so the error reaches the iterator.
    server.stream_error = True
    server.after_first.release.clear()
    response = send(client)
    assert next(response) == server.chunks[0]
    server.after_first.release.set()
    with pytest.raises(MapleError) as exc:
        list(response)
    assert exc.value.kind == "Protocol"
    for _ in range(2):
        with pytest.raises(StopIteration):
            next(response)


def test_response_context_preserves_token_after_full_read(server, client):
    token = CancelToken()
    for _ in range(2):
        with send(client, cancel_token=token) as response:
            assert list(response) == server.chunks
        assert not token.is_cancelled
        with pytest.raises(StopIteration):
            next(response)


def test_response_context_closes_on_exception(server, client):
    token = CancelToken()
    server.after_first.release.clear()
    response = send(client, cancel_token=token)
    with pytest.raises(ValueError, match="stop reading"):
        with response as entered:
            assert entered is response
            assert next(entered) == server.chunks[0]
            raise ValueError("stop reading")
    assert not token.is_cancelled
    with pytest.raises(MapleError) as exc:
        next(response)
    assert exc.value.kind == "Cancelled"


@pytest.mark.skipif(not hasattr(os, "fork"), reason="POSIX fork only")
def test_fork_after_runtime_use_fails_fast(server):
    # Run in a single-threaded subprocess so pytest's threads are never forked.
    subprocess.run(
        [
            sys.executable,
            "-I",
            "-c",
            """
import os, sys
from maple_sdk import MapleClient, MapleError

url = sys.argv[1]
client = MapleClient(url, "development", allow_insecure_loopback=True)
with client.request("POST", "/v1/chat/completions", [], b"{}", "canary") as resp:
    list(resp)

pid = os.fork()
if pid == 0:
    try:
        client.request("POST", "/v1/chat/completions", [], b"{}", "canary")
        os._exit(2)
    except MapleError as exc:
        os._exit(0 if exc.kind == "Config" and "fork" in exc.message else 3)
_, status = os.waitpid(pid, 0)
assert os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0, f"child status={status}"
""",
            server.url,
        ],
        check=True,
        timeout=10,
    )


@pytest.mark.skipif(not hasattr(os, "fork"), reason="POSIX fork only")
def test_fork_with_open_response_fails_fast_and_drops_safely(server):
    # Keep the stream open after the first buffered chunk, so the child inherits it.
    server.after_first.release.clear()
    # Run in a single-threaded subprocess so pytest's threads are never forked.
    subprocess.run(
        [
            sys.executable,
            "-I",
            "-c",
            """
import os, sys
from maple_sdk import MapleClient, MapleError

url = sys.argv[1]
client = MapleClient(url, "development", allow_insecure_loopback=True)
response = client.request("POST", "/v1/chat/completions", [], b"{}", "canary")
assert next(response) == b"one"

pid = os.fork()
if pid == 0:
    try:
        next(response)
        os._exit(2)
    except MapleError as exc:
        ok = exc.kind == "Config" and "fork" in exc.message
    del response
    os._exit(0 if ok else 3)
_, status = os.waitpid(pid, 0)
assert os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0, f"child status={status}"
""",
            server.url,
        ],
        check=True,
        timeout=10,
    )

"""Deliver real SIGINT to a blocked main thread without interrupting pytest."""

import os
import select
import signal
import subprocess
import sys
import time

import pytest


@pytest.mark.skipif(os.name != "posix", reason="POSIX signal delivery only")
@pytest.mark.parametrize("phase", ["start", "after_first"])
def test_sigint_interrupts_only_the_blocked_operation(server, phase):
    gate = server.handshake if phase == "start" else server.after_first
    gate.release.clear()
    server.headers = [("content-type", "text/event-stream")]
    script = """
import signal, sys
from maple_sdk import CancelToken, MapleClient

signal.signal(signal.SIGINT, signal.default_int_handler)
client = MapleClient(sys.argv[1], "development", allow_insecure_loopback=True)
token = CancelToken()

def request():
    return client.request("GET", "/v1/models", [], None, "canary", cancel_token=token)

streaming = sys.argv[2] == "after_first"
if streaming:
    response = request()
    assert next(response) == b"one"
    print("reading", flush=True)

try:
    if streaming:
        next(response)
    else:
        request()
except KeyboardInterrupt:
    assert not token.is_cancelled
    if streaming:
        assert next(response, None) is None
    print("caught", flush=True)
else:
    raise AssertionError("expected KeyboardInterrupt")

assert list(request()) == [b"one", b"two"]
"""
    with subprocess.Popen(
        [sys.executable, "-I", "-c", script, server.url, phase],
        stdout=subprocess.PIPE,
    ) as child:
        try:
            assert gate.entered.wait(5)
            if phase == "after_first":
                # The server writing the first chunk doesn't imply Python read it.
                assert select.select([child.stdout], [], [], 2)[0]
                assert child.stdout.readline() == b"reading\n"
                time.sleep(0.05)  # Let the child enter the second next().
            child.send_signal(signal.SIGINT)
            if phase == "start":
                # The blocked handshake is aborted; wait for the catch, then release it
                # so a fresh request succeeds.
                assert select.select([child.stdout], [], [], 2)[0]
                assert child.stdout.readline() == b"caught\n"
                gate.release.set()
            else:
                # The same token must work again while the original gate stays shut.
                assert server.wait_for_requests(2, timeout=2)
                gate.release.set()
            assert child.wait(timeout=3) == 0
        finally:
            if child.poll() is None:
                child.kill()

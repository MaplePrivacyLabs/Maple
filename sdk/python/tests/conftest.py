"""Loopback peer for the Rust SDK's V3 handshake and Transport V2 records."""

import hashlib
import json
from base64 import b64decode, b64encode
from dataclasses import dataclass
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Condition, Event, Thread

import pytest
from cryptography.hazmat.primitives.asymmetric.mlkem import MLKEM768PublicKey
from cryptography.hazmat.primitives.asymmetric.x25519 import (
    X25519PrivateKey,
    X25519PublicKey,
)
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305
from cryptography.hazmat.primitives.hashes import SHA256
from cryptography.hazmat.primitives.kdf.hkdf import HKDF, HKDFExpand

V3 = b"opensecret/transport-v3/session/v1"
V2 = b"opensecret/transport-v2/"
ROUTING_KEY = "x-opensecret-routing-key"


def _sized(data: bytes) -> bytes:
    return len(data).to_bytes(4, "big") + data


def _attestation(challenge: bytes, transcript: bytes) -> str:
    # Fixed CBOR map: 32-byte nonce, 78-byte user_data and explicit null
    # public_key. The Rust loopback parser accepts an unsigned COSE_Sign1.
    user_data = V3 + b"/transcript\x00" + transcript
    payload = (
        b"\xa3\x65nonce\x58\x20"
        + challenge
        + b"\x69user_data\x58\x4e"
        + user_data
        + b"\x6apublic_key\xf6"
    )
    cose = b"\x84\x40\xa0\x58" + bytes([len(payload)]) + payload + b"\x40"
    return b64encode(cose).decode()


@dataclass(repr=False)
class Request:
    session_id: str
    request_id: bytes
    metadata: dict
    body: bytes


@dataclass(repr=False)
class Session:
    session_id: bytes
    challenge: bytes
    request_key: bytes
    response_key: bytes

    @classmethod
    def handshake(cls, raw: bytes, bad_attestation: bool):
        hello = json.loads(raw)
        assert hello["version"] == 3
        challenge = b64decode(hello["challenge"])
        offer = hello["key_shares"][0]
        assert offer["key_exchange"] == "X25519MLKEM768"
        share = b64decode(offer["key_share"])
        kem = MLKEM768PublicKey.from_public_bytes(share[:-32])
        kem_secret, ciphertext = kem.encapsulate()
        private = X25519PrivateKey.generate()
        secret = kem_secret + private.exchange(
            X25519PublicKey.from_public_bytes(share[-32:])
        )
        server_share = ciphertext + private.public_key().public_bytes_raw()
        reply = json.dumps(
            {
                "key_exchange": offer["key_exchange"],
                "key_share": b64encode(server_share).decode(),
            }
        ).encode()
        transcript = hashlib.sha256(V3 + b"\x00" + _sized(raw) + _sized(reply)).digest()

        def derive(label, size=32):
            info = V2 + label + b"/v1\x00" + transcript
            return HKDF(SHA256(), size, challenge, info).derive(secret)

        session = cls(
            derive(b"session-id", 16),
            challenge,
            derive(b"request-key"),
            derive(b"response-key"),
        )
        document = _attestation(challenge, bytes(32) if bad_attestation else transcript)
        return session, json.dumps(
            {
                "version": 3,
                "server_hello": b64encode(reply).decode(),
                "session_id": session.session_id.hex(),
                "attestation_document": document,
                "expires_in_seconds": 3600,
            }
        ).encode()

    def open_request(self, record: bytes):
        request_id = record[:16]
        context = self.session_id + request_id

        def cipher(direction, key):
            info = V2 + direction + b"-subkey/v1\x00" + context
            return ChaCha20Poly1305(HKDFExpand(SHA256(), 32, info).derive(key))

        aad = V2 + b"request-record/v1\x00" + context
        plaintext = cipher(b"request", self.request_key).decrypt(
            bytes(12), record[16:], aad
        )
        end = 4 + int.from_bytes(plaintext[:4], "big")
        request = Request(
            self.session_id.hex(),
            request_id,
            json.loads(plaintext[4:end]),
            plaintext[end:],
        )
        response = cipher(b"response", self.response_key)

        def frame(sequence: int, data: bytes) -> bytes:
            nonce = sequence.to_bytes(12, "big")
            aad = V2 + b"response-record/v1\x00" + context + nonce[4:]
            return _sized(response.encrypt(nonce, data, aad))

        return request, frame


class Gate:
    def __init__(self):
        self.entered = Event()
        self.release = Event()
        self.release.set()

    def wait(self):
        self.entered.set()
        if not self.release.wait(timeout=10):
            raise TimeoutError("Timed out waiting for test gate")


class Server(ThreadingHTTPServer):
    # server_close joins all handlers once the fixture releases the gates.
    daemon_threads = False

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.url = f"http://127.0.0.1:{self.server_port}"
        self.sessions: dict[str, Session] = {}
        self.requests: list[Request] = []
        self.received = Condition()
        self.handshake = Gate()
        self.start = Gate()
        self.after_first = Gate()
        self.status = 200
        self.headers = [("content-type", "application/json")]
        self.chunks = [b"one", b"two"]
        self.recoveries = 0
        self.bad_attestation = False
        self.truncate = False
        self.corrupt = False
        self.post_terminal = False
        self.stream_error = False
        self.failed = Event()

    def wait_for_requests(self, count, timeout=3):
        with self.received:
            return self.received.wait_for(lambda: len(self.requests) >= count, timeout)

    def handle_error(self, request, client_address):
        self.failed.set()
        super().handle_error(request, client_address)


class Handler(BaseHTTPRequestHandler):
    server: Server

    def log_message(self, *args):
        pass

    def do_POST(self):
        assert "authorization" not in self.headers
        raw = self.rfile.read(int(self.headers["content-length"]))
        try:
            if self.path == "/v3/session":
                self.handshake(raw)
            else:
                assert self.path == "/v2/request"
                self.respond(raw)
        except (BrokenPipeError, ConnectionResetError, ConnectionAbortedError):
            pass  # Expected when a test cancels or times out.

    def handshake(self, raw):
        server = self.server
        server.handshake.wait()
        session, reply = Session.handshake(raw, server.bad_attestation)
        assert b64decode(self.headers[ROUTING_KEY]) == session.challenge
        server.sessions[session.session_id.hex()] = session
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.end_headers()
        self.wfile.write(reply)

    def respond(self, raw):
        server = self.server
        session = server.sessions[self.headers["x-session-id"]]
        assert b64decode(self.headers[ROUTING_KEY]) == session.challenge
        request, frame = session.open_request(raw)
        with server.received:
            server.requests.append(request)
            server.received.notify_all()
            recover = server.recoveries > 0
            if recover:
                server.recoveries -= 1
        if recover:
            self.send_response(400)
            self.send_header("x-opensecret-error-contract", "1")
            self.send_header("x-opensecret-error-code", "session_not_found")
            self.end_headers()
            return

        # HTTP/1.0 EOF closes the carrier independently of encrypted End.
        self.send_response(200)
        self.send_header("content-type", "application/octet-stream")
        self.end_headers()
        server.start.wait()
        headers = [{"name": k, "value": v} for k, v in server.headers]
        start = json.dumps({"status": server.status, "headers": headers}).encode()
        self.wfile.write(frame(0, b"\x01" + start))
        for seq, chunk in enumerate(server.chunks, 1):
            self.wfile.write(frame(seq, b"\x02" + chunk))
            if seq == 1:
                server.after_first.wait()
        if server.truncate:
            return
        terminal = b'\x04{"code":"stream_failed"}' if server.stream_error else b"\x03"
        record = frame(len(server.chunks) + 1, terminal)
        if server.corrupt:
            record = record[:-1] + bytes([record[-1] ^ 1])
        self.wfile.write(record + (b"!" if server.post_terminal else b""))


@pytest.fixture
def server():
    with Server() as peer:
        thread = Thread(target=peer.serve_forever, kwargs={"poll_interval": 0.01})
        thread.start()
        try:
            yield peer
        finally:
            for gate in (peer.handshake, peer.start, peer.after_first):
                gate.release.set()
            peer.shutdown()
            thread.join()
    assert not peer.failed.is_set(), "Loopback handler failed"

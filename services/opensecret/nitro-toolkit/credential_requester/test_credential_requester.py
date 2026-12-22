"""Offline contract tests for the host-side credential requester."""

import json
import socket
import threading
import unittest
from unittest import mock

import urllib3

import credential_requester as requester


def _serve_once(payload):
    srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    srv.settimeout(2.0)
    srv.bind(("127.0.0.1", 0))
    port = srv.getsockname()[1]
    srv.listen(1)

    def serve():
        try:
            conn, _ = srv.accept()
            with conn:
                conn.settimeout(2.0)
                conn.recv(4096)
                conn.sendall(payload)
        except TimeoutError:
            pass
        finally:
            srv.close()

    thread = threading.Thread(target=serve, daemon=True)
    thread.start()
    return port, thread


class FakeConnection:
    def __init__(self, request):
        self.request = json.dumps(request).encode()
        self.sent = []
        self.closed = False

    def recv(self, _size):
        return self.request

    def send(self, data):
        self.sent.append(data)
        return len(data)

    def close(self):
        self.closed = True

    def response(self):
        return json.loads(b"".join(self.sent))


class CredentialRequesterTests(unittest.TestCase):
    def test_imdsv2_token_request(self):
        self.assertFalse(hasattr(requester, "requests"))
        self.assertIs(type(requester.IMDS_HTTP), urllib3.PoolManager)
        retries = requester.IMDS_HTTP.connection_pool_kw.get("retries")
        self.assertIsInstance(retries, urllib3.Retry)
        self.assertIs(retries.total, False)
        self.assertEqual(retries.redirect, 0)
        self.assertGreater(requester.IMDS_TIMEOUT.connect_timeout, 0)
        self.assertGreater(requester.IMDS_TIMEOUT.read_timeout, 0)

        with self.subTest("conflicting numeric Content-Length rejected"):
            # Covers urllib3's numeric mismatch check over loopback; CPython's
            # full RFC 9112 parser fix (CVE-2026-147483) is tracked in #1822.
            ok_payload = (
                b"HTTP/1.1 200 OK\r\n"
                b"Content-Length: 5\r\n"
                b"Connection: close\r\n"
                b"\r\n"
                b"hello"
            )
            ok_port, ok_thread = _serve_once(ok_payload)
            try:
                self.assertEqual(
                    requester._imds_request(
                        "GET",
                        f"http://127.0.0.1:{ok_port}/latest/api/token",
                        headers={},
                    ),
                    "hello",
                )
            finally:
                ok_thread.join(timeout=2.0)
                self.assertFalse(ok_thread.is_alive())

            payload = (
                b"HTTP/1.1 200 OK\r\n"
                b"Content-Length: 5\r\n"
                b"Content-Length: 10\r\n"
                b"Connection: close\r\n"
                b"\r\n"
                b"helloWORLD"
            )
            port, thread = _serve_once(payload)
            try:
                with self.assertRaises(urllib3.exceptions.InvalidHeader):
                    requester._imds_request(
                        "GET",
                        f"http://127.0.0.1:{port}/latest/api/token",
                        headers={},
                    )
            finally:
                thread.join(timeout=2.0)
                self.assertFalse(thread.is_alive())

        with self.subTest("token success"):
            response = mock.Mock(status=200, data=b"synthetic-token")
            with mock.patch.object(requester.IMDS_HTTP, "request", return_value=response) as req:
                self.assertEqual(requester.get_imdsv2_token(), "synthetic-token")

            req.assert_called_once_with(
                "PUT",
                "http://169.254.169.254/latest/api/token",
                headers={"X-aws-ec2-metadata-token-ttl-seconds": "21600"},
                timeout=requester.IMDS_TIMEOUT,
            )

        with self.subTest("token non-2xx"):
            response = mock.Mock(status=401, data=b"unauthorized")
            with mock.patch.object(requester.IMDS_HTTP, "request", return_value=response):
                self.assertIsNone(requester.get_imdsv2_token())

        with self.subTest("token transport error"):
            with mock.patch.object(
                requester.IMDS_HTTP,
                "request",
                side_effect=urllib3.exceptions.TimeoutError("timed out"),
            ):
                self.assertIsNone(requester.get_imdsv2_token())

        with self.subTest("credentials success and errors"):
            creds = {
                "AccessKeyId": "synthetic-access-key",
                "SecretAccessKey": "synthetic-secret-key",
                "Token": "synthetic-session-token",
            }
            response = mock.Mock(status=200, data=json.dumps(creds).encode("utf-8"))
            with mock.patch.object(requester.IMDS_HTTP, "request", return_value=response) as req:
                self.assertEqual(requester.get_credentials("test-role", "synthetic-token"), creds)
            req.assert_called_once_with(
                "GET",
                f"{requester.IMDS_URL}test-role",
                headers={"X-aws-ec2-metadata-token": "synthetic-token"},
                timeout=requester.IMDS_TIMEOUT,
            )
            with mock.patch.object(
                requester.IMDS_HTTP,
                "request",
                return_value=mock.Mock(status=500, data=b"error"),
            ):
                self.assertIsNone(requester.get_credentials("test-role", "synthetic-token"))
            with mock.patch.object(
                requester.IMDS_HTTP,
                "request",
                return_value=mock.Mock(status=200, data=b"not-json"),
            ):
                self.assertIsNone(requester.get_credentials("test-role", "synthetic-token"))

        with self.subTest("region success and errors"):
            response = mock.Mock(status=200, data=b"us-east-2")
            with mock.patch.object(requester.IMDS_HTTP, "request", return_value=response) as req:
                self.assertEqual(requester.get_region("synthetic-token"), "us-east-2")
            req.assert_called_once_with(
                "GET",
                "http://169.254.169.254/latest/meta-data/placement/region",
                headers={"X-aws-ec2-metadata-token": "synthetic-token"},
                timeout=requester.IMDS_TIMEOUT,
            )
            with mock.patch.object(
                requester.IMDS_HTTP,
                "request",
                return_value=mock.Mock(status=404, data=b"not found"),
            ):
                self.assertIsNone(requester.get_region("synthetic-token"))

    def test_credentials_response_preserves_enclave_wire_shape(self):
        conn = FakeConnection({"request_type": "credentials"})
        credentials = {
            "AccessKeyId": "synthetic-access-key",
            "SecretAccessKey": "synthetic-secret-key",
            "Token": "synthetic-session-token",
        }
        with (
            mock.patch.object(requester, "get_imdsv2_token", return_value="synthetic-token"),
            mock.patch.object(
                requester.IMDS_HTTP,
                "request",
                return_value=mock.Mock(status=200, data=b"test-role"),
            ) as req,
            mock.patch.object(requester, "get_credentials", return_value=credentials) as fetch,
            mock.patch.object(requester, "get_region", return_value="us-east-2"),
        ):
            requester.handle_client(conn, (3, 8003))

        req.assert_called_once_with(
            "GET",
            requester.IMDS_URL,
            headers={"X-aws-ec2-metadata-token": "synthetic-token"},
            timeout=requester.IMDS_TIMEOUT,
        )
        fetch.assert_called_once_with("test-role", "synthetic-token")
        self.assertEqual(
            conn.response(),
            {
                "response_type": "credentials",
                "response_value": {**credentials, "Region": "us-east-2"},
            },
        )
        self.assertTrue(conn.closed)

        for label, patch_kwargs in (
            ("role lookup non-2xx", {"return_value": mock.Mock(status=500, data=b"error")}),
            (
                "role lookup transport error",
                {"side_effect": urllib3.exceptions.HTTPError("connection failed")},
            ),
        ):
            with self.subTest(label):
                err_conn = FakeConnection({"request_type": "credentials"})
                with (
                    mock.patch.object(
                        requester, "get_imdsv2_token", return_value="synthetic-token"
                    ),
                    mock.patch.object(requester.IMDS_HTTP, "request", **patch_kwargs),
                ):
                    requester.handle_client(err_conn, (3, 8003))
                self.assertEqual(
                    err_conn.response(),
                    {"response_type": "error", "response_value": "Failed to get IAM role name"},
                )
                self.assertTrue(err_conn.closed)

    def test_secrets_manager_response_uses_requested_name_and_region(self):
        conn = FakeConnection({"request_type": "SecretsManager", "key_name": "test-secret"})
        credentials = {
            "AccessKeyId": "synthetic-access-key",
            "SecretAccessKey": "synthetic-secret-key",
            "Token": "synthetic-session-token",
        }
        with (
            mock.patch.object(requester, "get_imdsv2_token", return_value="synthetic-token"),
            mock.patch.object(
                requester.IMDS_HTTP,
                "request",
                return_value=mock.Mock(status=200, data=b"test-role"),
            ),
            mock.patch.object(requester, "get_credentials", return_value=credentials),
            mock.patch.object(requester, "get_region", return_value="us-east-2"),
            mock.patch.object(requester, "get_secret", return_value="synthetic-value") as get_secret,
        ):
            requester.handle_client(conn, (3, 8003))

        get_secret.assert_called_once_with(
            "test-secret", "us-east-2", "synthetic-access-key",
            "synthetic-secret-key", "synthetic-session-token",
        )
        self.assertEqual(
            conn.response(),
            {"response_type": "secret", "response_value": "synthetic-value"},
        )
        self.assertTrue(conn.closed)

    def test_missing_secret_name_fails_before_metadata_or_aws(self):
        conn = FakeConnection({"request_type": "SecretsManager"})
        with (
            mock.patch.object(requester, "get_imdsv2_token") as token,
            mock.patch.object(requester, "get_secret") as get_secret,
        ):
            requester.handle_client(conn, (3, 8003))

        token.assert_not_called()
        get_secret.assert_not_called()
        self.assertEqual(
            conn.response(),
            {"response_type": "error", "response_value": "Missing key_name for SecretsManager request"},
        )
        self.assertTrue(conn.closed)

    def test_secret_lookup_uses_session_credentials(self):
        client = mock.Mock()
        client.get_secret_value.return_value = {"SecretString": "synthetic-value"}
        session = mock.Mock()
        session.client.return_value = client
        with mock.patch.object(requester.boto3.session, "Session", return_value=session) as make_session:
            value = requester.get_secret(
                "test-secret", "us-east-2", "synthetic-access-key",
                "synthetic-secret-key", "synthetic-session-token",
            )

        self.assertEqual(value, "synthetic-value")
        make_session.assert_called_once_with(
            aws_access_key_id="synthetic-access-key",
            aws_secret_access_key="synthetic-secret-key",
            aws_session_token="synthetic-session-token",
        )
        session.client.assert_called_once_with(service_name="secretsmanager", region_name="us-east-2")
        client.get_secret_value.assert_called_once_with(SecretId="test-secret")


if __name__ == "__main__":
    unittest.main()

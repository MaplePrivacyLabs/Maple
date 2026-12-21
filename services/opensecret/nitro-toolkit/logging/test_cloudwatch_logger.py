"""Offline contract tests for the host-side CloudWatch forwarder."""

import os
import socket
import threading
import unittest
from unittest import mock

import botocore.awsrequest
from botocore.exceptions import ClientError, HTTPClientError
import botocore.httpsession
import urllib3

import cloudwatch_logger as logger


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
    def __init__(self, chunks):
        self.chunks = iter(chunks)
        self.closed = False

    def recv(self, _size):
        return next(self.chunks)

    def close(self):
        self.closed = True


class CloudWatchLoggerTests(unittest.TestCase):
    def test_client_uses_configured_region(self):
        with (
            mock.patch.dict(os.environ, {"AWS_REGION": "us-west-2"}),
            mock.patch.object(logger.boto3, "client") as make_client,
        ):
            self.assertIs(logger.create_cloudwatch_client(), make_client.return_value)

        make_client.assert_called_once_with("logs", region_name="us-west-2")

        with self.subTest("botocore rejects conflicting numeric Content-Length"):
            # Covers urllib3's numeric mismatch check through botocore's
            # URLLib3Session over loopback; CPython's full RFC 9112 parser fix
            # (CVE-2026-147483) is tracked in #1822.
            session = botocore.httpsession.URLLib3Session()
            try:
                ok_payload = (
                    b"HTTP/1.1 200 OK\r\n"
                    b"Content-Length: 5\r\n"
                    b"Connection: close\r\n"
                    b"\r\n"
                    b"hello"
                )
                ok_port, ok_thread = _serve_once(ok_payload)
                ok_req = botocore.awsrequest.AWSPreparedRequest(
                    method="GET",
                    url=f"http://127.0.0.1:{ok_port}/",
                    headers=botocore.awsrequest.HeadersDict(),
                    body=b"",
                    stream_output=False,
                )
                try:
                    ok_resp = session.send(ok_req)
                    self.assertEqual(ok_resp.status_code, 200)
                    self.assertEqual(ok_resp.content, b"hello")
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
                req = botocore.awsrequest.AWSPreparedRequest(
                    method="GET",
                    url=f"http://127.0.0.1:{port}/",
                    headers=botocore.awsrequest.HeadersDict(),
                    body=b"",
                    stream_output=False,
                )
                try:
                    with self.assertRaises(HTTPClientError) as ctx:
                        session.send(req)
                    self.assertIsInstance(
                        ctx.exception.kwargs.get("error"),
                        urllib3.exceptions.InvalidHeader,
                    )
                finally:
                    thread.join(timeout=2.0)
                    self.assertFalse(thread.is_alive())
            finally:
                session.close()

    def test_existing_group_and_stream_are_accepted(self):
        cloudwatch = mock.Mock()
        cloudwatch.create_log_group.side_effect = ClientError(
            {"Error": {"Code": "ResourceAlreadyExistsException", "Message": "exists"}},
            "CreateLogGroup",
        )
        cloudwatch.create_log_stream.side_effect = ClientError(
            {"Error": {"Code": "ResourceAlreadyExistsException", "Message": "exists"}},
            "CreateLogStream",
        )
        with mock.patch.dict(
            os.environ, {"LOG_GROUP": "/test/enclave", "LOG_STREAM": "test-stream"}
        ):
            names = logger.setup_log_group_and_stream(cloudwatch)

        self.assertEqual(names, ("/test/enclave", "test-stream"))
        cloudwatch.create_log_group.assert_called_once_with(logGroupName="/test/enclave")
        cloudwatch.create_log_stream.assert_called_once_with(
            logGroupName="/test/enclave", logStreamName="test-stream"
        )

    def test_split_utf8_is_forwarded_without_corruption(self):
        conn = FakeConnection([b"before \xf0\x9f", b"\x98\x80 after", b""])
        cloudwatch = mock.Mock()
        with mock.patch.object(logger.time, "time", return_value=1234.5):
            logger.handle_client(conn, (3, 8011), cloudwatch, "/test/enclave", "test-stream")

        events = [call.kwargs["logEvents"][0] for call in cloudwatch.put_log_events.call_args_list]
        self.assertEqual("".join(event["message"] for event in events), "before 😀 after")
        self.assertTrue(all(event["timestamp"] == 1234500 for event in events))
        self.assertTrue(
            all(call.kwargs["logGroupName"] == "/test/enclave" for call in cloudwatch.put_log_events.call_args_list)
        )
        self.assertTrue(conn.closed)


if __name__ == "__main__":
    unittest.main()

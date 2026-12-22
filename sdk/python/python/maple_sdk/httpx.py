"""Optional HTTPX transports for a dedicated Maple inference client.

Only the path and query of the HTTPX URL are used. The MapleClient fixes the
backend and applies its SDK deadlines. Pass the API key to the transport.
Importing the core package does not load HTTPX.
"""

import asyncio
from collections.abc import AsyncIterator, Iterator

import httpx

from . import CancelToken, MapleClient, MapleResponse

__all__ = ["AsyncMapleTransport", "MapleTransport"]


# Keep ambient credentials and connection metadata out of logical requests.
# The Rust SDK also applies its own transport-specific header policy.
_EXCLUDED = {
    "api-key",
    "authorization",
    "connection",
    "content-length",
    "cookie",
    "host",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "set-cookie",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "x-api-key",
}


class _Transport:
    def __init__(self, client: MapleClient, api_key: str) -> None:
        self._client = client
        self._api_key = api_key

    def _send(
        self, request: httpx.Request, body: bytes, token: CancelToken | None = None
    ) -> MapleResponse:
        excluded = _EXCLUDED.union(
            name.lower()
            for name in request.headers.get_list("connection", split_commas=True)
        )
        headers = [
            (name, value)
            for name, value in request.headers.multi_items()
            if name not in excluded
        ]
        return self._client.request(
            request.method,
            request.url.raw_path.decode("ascii"),
            headers,
            body,
            self._api_key,
            cancel_token=token,
        )


class _Stream(httpx.SyncByteStream):
    def __init__(self, response: MapleResponse) -> None:
        self._response = response

    def __iter__(self) -> Iterator[bytes]:
        try:
            yield from self._response.iter_chunks()
        finally:
            self.close()

    def close(self) -> None:
        self._response.close()


class _AsyncStream(httpx.AsyncByteStream):
    def __init__(self, response: MapleResponse) -> None:
        self._response = response

    async def __aiter__(self) -> AsyncIterator[bytes]:
        try:
            chunks = self._response.iter_chunks()
            # StopIteration cannot cross an asyncio Future.
            while (chunk := await asyncio.to_thread(next, chunks, None)) is not None:
                yield chunk
        finally:
            await self.aclose()

    async def aclose(self) -> None:
        self._response.close()


def _response(
    response: MapleResponse, stream: _Stream | _AsyncStream
) -> httpx.Response:
    # Avoid installing backend cookies for the HTTPX request's logical host.
    headers = [(k, v) for k, v in response.headers if k.lower() != "set-cookie"]
    return httpx.Response(response.status, headers=headers, stream=stream)


class MapleTransport(_Transport, httpx.BaseTransport):
    """Stream inference responses through a shared MapleClient."""

    def handle_request(self, request: httpx.Request) -> httpx.Response:
        response = self._send(request, request.read())
        return _response(response, _Stream(response))


class AsyncMapleTransport(_Transport, httpx.AsyncBaseTransport):
    """Stream inference responses from asyncio without blocking the event loop."""

    async def handle_async_request(self, request: httpx.Request) -> httpx.Response:
        body = await request.aread()
        token = CancelToken()
        try:
            response = await asyncio.to_thread(self._send, request, body, token)
        except asyncio.CancelledError:
            # Cancelling the await alone leaves the worker blocked before Start.
            token.cancel()
            raise
        return _response(response, _AsyncStream(response))

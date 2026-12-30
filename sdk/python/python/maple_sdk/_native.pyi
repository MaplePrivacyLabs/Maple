from collections.abc import Iterator, Sequence
from types import TracebackType
from typing import Literal, Self

__version__: str

ErrorKind = Literal["Config", "Attestation", "Network", "Protocol", "Timeout", "Cancelled"]
Pcr0Environment = Literal["production", "development"]

class MapleError(Exception):
    kind: ErrorKind
    message: str

class CancelToken:
    def __init__(self) -> None: ...
    def cancel(self) -> None: ...
    @property
    def is_cancelled(self) -> bool: ...

class MapleResponse:
    @property
    def status(self) -> int: ...
    @property
    def headers(self) -> list[tuple[str, str]]: ...
    def __enter__(self) -> Self: ...
    def __exit__(
        self,
        exc_type: type[BaseException] | None,
        exc_value: BaseException | None,
        traceback: TracebackType | None,
    ) -> None: ...
    def iter_chunks(self) -> Iterator[bytes]: ...
    def __iter__(self) -> Self: ...
    def __next__(self) -> bytes: ...
    def cancel(self) -> None: ...
    def close(self) -> None: ...

class MapleClient:
    def __init__(
        self,
        base_url: str = "https://enclave.trymaple.ai",
        pcr0_env: Pcr0Environment = "production",
        *,
        cache_namespace_root: bytes | str | None = None,
        allow_insecure_loopback: bool = False,
    ) -> None: ...
    def request(
        self,
        method: str,
        path: str,
        headers: Sequence[tuple[str, str]],
        body: bytes | None,
        api_key: str,
        *,
        request_timeout_s: float = 300.0,
        stream_idle_timeout_s: float = 360.0,
        cancel_token: CancelToken | None = None,
    ) -> MapleResponse: ...

from __future__ import annotations

import json
import queue
import threading
from dataclasses import dataclass
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from typing import Any

Json = dict[str, Any]


@dataclass(frozen=True)
class CapturedResponsesRequest:
    path: str
    body: bytes

    def input(self) -> list[Json]:
        value = json.loads(self.body.decode("utf-8")).get("input")
        if not isinstance(value, list):
            raise AssertionError(f"expected input list, got {value!r}")
        return value


class MockResponsesServer:
    """Local Responses API mock that records requests and serves queued SSE."""

    def __init__(self) -> None:
        self._responses: queue.Queue[str] = queue.Queue()
        self._requests: list[CapturedResponsesRequest] = []
        self._requests_lock = threading.Lock()
        self._server = _ResponsesHttpServer(("127.0.0.1", 0), _ResponsesHandler, self)
        self._thread = threading.Thread(
            target=self._server.serve_forever,
            name="mock-responses-api",
            daemon=True,
        )

    def __enter__(self) -> MockResponsesServer:
        self._thread.start()
        return self

    def __exit__(self, _exc_type: object, _exc: object, _tb: object) -> None:
        self._server.shutdown()
        self._server.server_close()
        self._thread.join(timeout=2)

    @property
    def url(self) -> str:
        host, port = self._server.server_address
        return f"http://{host}:{port}"

    def enqueue_sse(self, body: str) -> None:
        self._responses.put(body)

    def enqueue_assistant_message(
        self, text: str, *, response_id: str = "resp-1"
    ) -> None:
        self.enqueue_sse(
            sse(
                [
                    ev_response_created(response_id),
                    ev_assistant_message(f"msg-{response_id}", text),
                    ev_completed(response_id),
                ]
            )
        )

    def requests(self) -> list[CapturedResponsesRequest]:
        with self._requests_lock:
            return list(self._requests)

    def _record_request(self, handler: BaseHTTPRequestHandler, body: bytes) -> None:
        with self._requests_lock:
            self._requests.append(
                CapturedResponsesRequest(path=handler.path, body=body)
            )

    def _next_response(self) -> str:
        return self._responses.get_nowait()


class _ResponsesHttpServer(ThreadingHTTPServer):
    def __init__(
        self,
        server_address: tuple[str, int],
        handler_class: type[BaseHTTPRequestHandler],
        mock: MockResponsesServer,
    ) -> None:
        super().__init__(server_address, handler_class)
        self.mock = mock


class _ResponsesHandler(BaseHTTPRequestHandler):
    server: _ResponsesHttpServer

    def log_message(self, _format: str, *_args: object) -> None:
        return None

    def do_GET(self) -> None:
        if self.path.endswith("/v1/models") or self.path.endswith("/models"):
            self._send_json(
                {
                    "object": "list",
                    "data": [
                        {
                            "id": "mock-model",
                            "object": "model",
                            "created": 0,
                            "owned_by": "openai",
                        }
                    ],
                }
            )
            return
        self.send_error(404, f"unexpected GET {self.path}")

    def do_POST(self) -> None:
        length = int(self.headers.get("content-length", "0"))
        body = self.rfile.read(length)
        if self.path.endswith("/analytics/codex/turn-costs"):
            self.send_error(404, "turn costs are unavailable for the mock provider")
            return
        self.server.mock._record_request(self, body)

        if not (
            self.path.endswith("/v1/responses") or self.path.endswith("/responses")
        ):
            self.send_error(404, f"unexpected POST {self.path}")
            return
        try:
            response = self.server.mock._next_response()
        except queue.Empty:
            self.send_error(500, "no queued SSE response")
            return

        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        for part in response.split("\n\n"):
            if part:
                self.wfile.write(f"{part}\n\n".encode("utf-8"))
                self.wfile.flush()

    def _send_json(self, payload: Json) -> None:
        body = json.dumps(payload).encode("utf-8")
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


def sse(events: list[Json]) -> str:
    chunks = []
    for event in events:
        chunks.append(f"event: {event['type']}\ndata: {json.dumps(event)}\n")
    return "\n".join(chunks) + "\n"


def ev_response_created(response_id: str) -> Json:
    return {"type": "response.created", "response": {"id": response_id}}


def ev_completed(response_id: str) -> Json:
    return {
        "type": "response.completed",
        "response": {
            "id": response_id,
            "usage": {
                "input_tokens": 1,
                "input_tokens_details": None,
                "output_tokens": 1,
                "output_tokens_details": None,
                "total_tokens": 2,
            },
        },
    }


def ev_assistant_message(item_id: str, text: str) -> Json:
    return {
        "type": "response.output_item.done",
        "item": {
            "type": "message",
            "role": "assistant",
            "id": item_id,
            "content": [{"type": "output_text", "text": text}],
        },
    }

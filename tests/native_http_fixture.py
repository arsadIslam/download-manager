"""Local acceptance fixture for the C and Swift consumers. No external requests."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
import subprocess
import sys
import threading


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def do_GET(self):
        route = self.path.rsplit("/", 1)[-1]
        requested_range = self.headers.get("Range")
        validator = self.headers.get("If-Range")
        encoding = self.headers.get("Accept-Encoding")
        with self.server.observed_lock:
            self.server.observed.append((self.path, requested_range, validator, encoding))

        if route == "resume" and requested_range == "bytes=4-" and validator == '"fixture-v1"':
            self.send_response(206)
            self.send_header("Content-Range", "bytes 4-7/8")
            body = b"teen"
        elif route in ("resume", "cancel") and requested_range is None and validator is None:
            self.send_response(200)
            body = b"four"
        else:
            self.send_error(400)
            return

        self.send_header("Connection", "close")
        self.send_header("Content-Length", "8" if requested_range is None else str(len(body)))
        self.send_header("ETag", '"fixture-v1"')
        self.end_headers()
        self.wfile.write(body)
        self.wfile.flush()
        self.close_connection = True
        if requested_range is None:
            # Keep the response incomplete until the client has exercised pause or cancel.
            self.server.release.wait()


def run(root, consumers):
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.release = threading.Event()
        server.observed_lock = threading.Lock()
        server.observed = []
        worker = threading.Thread(target=server.serve_forever)
        worker.start()
        expected = []
        try:
            for n, consumer in enumerate(consumers):
                prefix = f"/consumer-{n}"
                host = f"http://127.0.0.1:{server.server_port}{prefix}"
                subprocess.run(
                    [consumer, root / f"network-store-{n}", root / f"network-output-{n}",
                     host + "/resume", host + "/cancel"],
                    check=True, timeout=30,
                )
                expected.extend([
                    (prefix + "/resume", None, None, "identity"),
                    (prefix + "/resume", "bytes=4-", '"fixture-v1"', "identity"),
                    (prefix + "/cancel", None, None, "identity"),
                ])
            with server.observed_lock:
                if server.observed != expected:
                    raise RuntimeError("native consumers did not send the expected request sequence")
        finally:
            server.release.set()
            server.shutdown()
            worker.join()


if __name__ == "__main__":
    run(Path(sys.argv[1]), sys.argv[2:])

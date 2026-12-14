"""Product-local HTTP fixtures for the app model checks and manual GUI acceptance."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from concurrent.futures import ThreadPoolExecutor
import subprocess
import sys
import threading


PAYLOAD = b"fourteen"
ETAG = '"relay-fixture-v1"'
STALLS = {"resume", "cancel", "graceful", "interrupted"}


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def do_GET(self):
        path = self.path.split("?", 1)[0]
        route = path.rsplit("/", 1)[-1]
        byte_range = self.headers.get("Range")
        if_range = self.headers.get("If-Range")
        with self.server.lock:
            self.server.requests.append((path, byte_range, if_range))
            count = self.server.counts.get(path, 0)
            self.server.counts[path] = count + 1

        if self.headers.get("Accept-Encoding") != "identity":
            self.send_error(400)
            return
        if byte_range is not None or if_range is not None:
            if route not in STALLS or byte_range != "bytes=4-" or if_range != ETAG:
                self.send_error(400)
                return
            self.reply(206, PAYLOAD[4:], {"Content-Range": "bytes 4-7/8"})
        elif route in STALLS:
            self.reply(200, PAYLOAD[:4], stalled=True)
        elif route == "retry" and count == 0:
            self.reply(503, b"", {"Retry-After": "1"})
        elif route in {"retry", "existing", "digest", "complete"}:
            self.reply(200, PAYLOAD)
        else:
            self.send_error(404)

    def reply(self, status, body, headers=None, stalled=False):
        self.send_response(status)
        self.send_header("Connection", "close")
        self.send_header("ETag", ETAG)
        self.send_header("Content-Length", str(len(PAYLOAD) if stalled else len(body)))
        for name, value in (headers or {}).items():
            self.send_header(name, value)
        self.end_headers()
        self.wfile.write(body)
        self.wfile.flush()
        self.close_connection = True
        if stalled:
            self.server.release.wait()


def serve():
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    server.release = threading.Event()
    server.lock = threading.Lock()
    server.requests = []
    server.counts = {}
    return server, f"http://127.0.0.1:{server.server_port}"


def interrupt(binary, root, base):
    with subprocess.Popen(
        [binary, "--interrupt", root, base], stdout=subprocess.PIPE, text=True
    ) as process:
        try:
            with ThreadPoolExecutor(max_workers=1) as executor:
                marker = executor.submit(process.stdout.readline)
                try:
                    if marker.result(timeout=20).strip() != "interruption-checkpoint":
                        raise RuntimeError("app did not confirm a durable checkpoint")
                finally:
                    if process.poll() is None:
                        process.kill()
                    process.wait(timeout=5)
            if process.returncode >= 0:
                raise RuntimeError("interruption fixture exited before termination")
        finally:
            if process.poll() is None:
                process.kill()
    subprocess.run([binary, "--restore", root], check=True, timeout=25)


def check(binary, root):
    server, base = serve()
    with server:
        worker = threading.Thread(target=server.serve_forever)
        worker.start()
        try:
            normal = root / "network"
            crashed = root / "interrupted"
            normal.mkdir()
            crashed.mkdir()
            subprocess.run([binary, "--network", normal, base], check=True, timeout=90)
            interrupt(binary, crashed, base)
            expected = [
                ("/resume", None, None),
                ("/resume", "bytes=4-", ETAG),
                ("/cancel", None, None),
                ("/retry", None, None),
                ("/retry", None, None),
                ("/digest", None, None),
                ("/existing", None, None),
                ("/graceful", None, None),
                ("/interrupted", None, None),
            ]
            with server.lock:
                if server.requests != expected:
                    raise RuntimeError("unexpected request sequence or automatic restart")
        finally:
            server.release.set()
            server.shutdown()
            worker.join()


def manual():
    server, base = serve()
    with server:
        print(f"Fixture base URL {base}", flush=True)
        for route in ("complete", "resume", "cancel", "retry", "graceful", "existing"):
            print(f"{base}/{route}", flush=True)
        try:
            server.serve_forever()
        except KeyboardInterrupt:
            pass
        finally:
            server.release.set()


if __name__ == "__main__":
    if sys.argv[1] == "--serve":
        manual()
    else:
        check(Path(sys.argv[1]), Path(sys.argv[2]))

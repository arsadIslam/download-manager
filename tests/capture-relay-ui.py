#!/usr/bin/env python3
"""Capture the real SwiftUI content from a disposable app using the product engine."""

from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import BytesIO
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
from threading import Event, Thread
from time import sleep
from zipfile import ZipFile, ZipInfo


ROOT = Path(__file__).resolve().parent.parent


def archive(filename, contents):
    output = BytesIO()
    with ZipFile(output, "w") as zipped:
        zipped.writestr(ZipInfo(filename), contents)
    return output.getvalue()


FILES = {
    "/release-notes.txt": b"Relay Downloads\nLocal presentation fixture.\n",
    "/project-reference.zip": archive("reference.txt", b"Relay project reference\n" * 2000),
    "/relay-design-assets.zip": archive("asset-notes.txt", b"Relay local sample assets.\n" * 300000),
}


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *_):
        pass

    def do_GET(self):
        data = FILES.get(self.path)
        if data is None:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Connection", "close")
        self.end_headers()
        self.close_connection = True
        try:
            if self.path != "/relay-design-assets.zip":
                self.wfile.write(data)
                return
            chunk = 128 * 1024
            for index, offset in enumerate(range(0, len(data), chunk)):
                self.wfile.write(data[offset : offset + chunk])
                self.wfile.flush()
                if offset >= 3 * 1024 * 1024 and self.server.release.wait(12):
                    return
                sleep((0.14, 0.29, 0.19)[index % 3])
        except (BrokenPipeError, ConnectionResetError):
            pass


def main():
    # Bind before building so a restricted harness reports the network blocker immediately.
    try:
        server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    except PermissionError as error:
        print(f"Relay capture requires a local listener: {error}", file=sys.stderr)
        return 1

    with server:
        server.release = Event()
        worker = Thread(target=server.serve_forever, daemon=True)
        worker.start()
        scratch = Path(tempfile.mkdtemp(prefix="check.", dir="/private/tmp"))
        try:
            (scratch / "capture-url").write_text(f"http://127.0.0.1:{server.server_port}", encoding="utf-8")
            subprocess.run(["sh", "apps/macos/build.sh", "--gui-check", scratch], cwd=ROOT, check=True)
            subprocess.run([scratch / "launch-check", scratch], cwd=ROOT, check=True, timeout=42)

            names = {f"{state}-{theme}.png" for state in ("empty", "add-download", "completed", "active", "inspector")
                     for theme in ("light", "dark")}
            captures = scratch / "captures"
            if {file.name for file in captures.glob("*.png")} != names:
                raise RuntimeError("capture set is incomplete")
            target = ROOT / "target/macos"
            target.mkdir(parents=True, exist_ok=True)
            output = Path(tempfile.mkdtemp(prefix="screenshots.", dir=target))
            for name in sorted(names):
                shutil.copyfile(captures / name, output / name)
            print(output)
        except (OSError, subprocess.SubprocessError, RuntimeError) as error:
            print(f"Relay capture failed: {error}\nDiagnostics: {scratch}", file=sys.stderr)
            return 1
        else:
            shutil.rmtree(scratch)
            return 0
        finally:
            server.release.set()
            server.shutdown()
            worker.join()


if __name__ == "__main__":
    sys.exit(main())

#!/usr/bin/env python3
"""Automatic preview-player harness.

Generates local media, serves it over HTTP with range support (plus a
flaky endpoint that cuts connections), then runs the debug BigTube
binary under Xvfb with BIGTUBE_PLAYER_TEST_DIR set. The in-app harness
(debug builds only) drives the real player and writes results.txt.

Usage: python3 scripts/player_harness.py [path-to-bigtube-binary]
"""
import http.server
import os
import re
import subprocess
import sys
import tempfile
import threading
import time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BIN = sys.argv[1] if len(sys.argv) > 1 else os.path.join(
    ROOT, "rust", "target", "debug", "bigtube"
)


def make_media(directory):
    def ffmpeg(args):
        subprocess.run(["ffmpeg", "-y", "-v", "error"] + args, check=True)

    for name, color, freq in [("local", "red", 440), ("a", "green", 550),
                              ("b", "blue", 660), ("c", "yellow", 770)]:
        ffmpeg(["-f", "lavfi", "-i", f"color={color}:size=640x360:rate=25",
                "-f", "lavfi", "-i", f"sine=frequency={freq}",
                "-t", "30", "-c:v", "libx264", "-pix_fmt", "yuv420p",
                "-c:a", "aac", "-shortest",
                os.path.join(directory, f"{name}.mp4")])
    # Separate video/audio pair, like the visionos adaptive streams.
    ffmpeg(["-f", "lavfi", "-i", "testsrc=size=640x360:rate=25", "-t", "30",
            "-c:v", "libx264", "-pix_fmt", "yuv420p", "-an",
            os.path.join(directory, "video.mp4")])
    ffmpeg(["-f", "lavfi", "-i", "sine=frequency=880", "-t", "30",
            "-c:a", "aac", os.path.join(directory, "audio.m4a")])
    make_orient(directory)


def make_orient(directory):
    # Asymmetric frame: red top half, blue bottom half. A solid color
    # cannot prove orientation (2026-12-28: miniature upside down).
    subprocess.run(
        ["ffmpeg", "-y", "-v", "error", "-f", "lavfi",
         "-i", "color=red:size=640x360:rate=25",
         "-f", "lavfi", "-i", "sine=frequency=440", "-t", "30",
         "-vf", "drawbox=x=0:y=ih/2:w=iw:h=ih/2:color=blue:t=fill",
         "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac",
         "-shortest", os.path.join(directory, "orient.mp4")],
        check=True)


class Handler(http.server.BaseHTTPRequestHandler):
    directory = ""
    flaky_hits = 0

    def log_message(self, *args):
        pass

    def do_GET(self):
        name = self.path.lstrip("/").split("?")[0]
        if name == "flaky.mp4":
            name = "local.mp4"
            Handler.flaky_hits += 1
            flaky = Handler.flaky_hits % 3 == 0
        else:
            flaky = False
        path = os.path.join(self.directory, name)
        if not os.path.isfile(path):
            self.send_response(404)
            self.end_headers()
            return
        size = os.path.getsize(path)
        start, end = 0, size - 1
        range_header = self.headers.get("Range")
        if range_header:
            m = re.match(r"bytes=(\d+)-(\d*)", range_header)
            if m:
                start = int(m.group(1))
                if m.group(2):
                    end = min(int(m.group(2)), size - 1)
        length = end - start + 1
        self.send_response(206 if range_header else 200)
        self.send_header("Content-Type", "video/mp4")
        self.send_header("Accept-Ranges", "bytes")
        if range_header:
            self.send_header("Content-Range", f"bytes {start}-{end}/{size}")
        self.send_header("Content-Length", str(length))
        self.end_headers()
        with open(path, "rb") as f:
            f.seek(start)
            remaining = length
            sent = 0
            while remaining > 0:
                chunk = f.read(min(65536, remaining))
                if not chunk:
                    break
                try:
                    self.wfile.write(chunk)
                except (BrokenPipeError, ConnectionResetError):
                    return
                remaining -= len(chunk)
                sent += len(chunk)
                if flaky and sent > 200_000:
                    # Cut the connection mid-body: oscillating network.
                    self.connection.close()
                    return
                if name == "local.mp4":
                    time.sleep(0.001)


def main():
    work = tempfile.mkdtemp(prefix="bigtube-player-test-")
    print(f"work dir: {work}")
    reuse = os.environ.get("BIGTUBE_HARNESS_MEDIA")
    if reuse and os.path.isfile(os.path.join(reuse, "local.mp4")):
        import shutil
        for name in os.listdir(reuse):
            if name.endswith((".mp4", ".m4a")):
                shutil.copy(os.path.join(reuse, name), work)
        if not os.path.isfile(os.path.join(work, "orient.mp4")):
            make_orient(work)
    else:
        make_media(work)
    Handler.directory = work
    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()

    env = dict(os.environ)
    env["BIGTUBE_PLAYER_TEST_DIR"] = work
    env["BIGTUBE_PLAYER_TEST_HTTP"] = f"http://127.0.0.1:{port}"
    env.setdefault("GSK_RENDERER", "cairo")
    # Isolated config/data so the harness never touches the real profile.
    env["XDG_CONFIG_HOME"] = os.path.join(work, "config")
    env["XDG_DATA_HOME"] = os.path.join(work, "data")
    env["XDG_CACHE_HOME"] = os.path.join(work, "cache")
    env.pop("http_proxy", None)
    env.pop("https_proxy", None)
    env.pop("HTTP_PROXY", None)
    env.pop("HTTPS_PROXY", None)

    cmd = ["xvfb-run", "-a", "-s", "-screen 0 1280x800x24", BIN]
    print("running:", " ".join(cmd))
    try:
        proc = subprocess.run(cmd, env=env, timeout=240,
                              capture_output=True, text=True)
        with open(os.path.join(work, "app.log"), "w") as f:
            f.write(proc.stdout + "\n--- stderr ---\n" + proc.stderr)
        print(proc.stdout[:2000])
        print(proc.stderr[:4000], file=sys.stderr)
        code = proc.returncode
    except subprocess.TimeoutExpired:
        print("FAIL harness timed out")
        code = 1
    results = os.path.join(work, "results.txt")
    if os.path.isfile(results):
        print(open(results).read())
    else:
        print("FAIL no results.txt produced")
        code = 1
    server.shutdown()
    sys.exit(code)


if __name__ == "__main__":
    main()

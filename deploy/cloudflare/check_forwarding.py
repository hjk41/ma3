#!/usr/bin/env python3
"""Verify Caddy client-IP sanitization with an isolated loopback proxy."""
import http.client
import http.server
import json
import pathlib
import socket
import subprocess
import tempfile
import threading
import time


class Echo(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = json.dumps({"xff": self.headers.get("X-Forwarded-For")}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *args):
        pass


def main():
    echo = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Echo)
    thread = threading.Thread(target=echo.serve_forever, daemon=True)
    thread.start()
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        proxy_port = sock.getsockname()[1]
    config = """{
    admin off
    auto_https off
    servers {
        trusted_proxies static 127.0.0.1/32
        trusted_proxies_strict
        client_ip_headers CF-Connecting-IP
    }
}
http://127.0.0.1:PROXY_PORT {
    request_header X-Forwarded-For {client_ip}
    reverse_proxy 127.0.0.1:ECHO_PORT
}
""".replace("PROXY_PORT", str(proxy_port)).replace("ECHO_PORT", str(echo.server_port))
    with tempfile.TemporaryDirectory(prefix="ma3-cf-forwarding-") as temp:
        path = pathlib.Path(temp) / "Caddyfile"
        path.write_text(config)
        checked = subprocess.run(["caddy", "validate", "--config", str(path), "--adapter", "caddyfile"], capture_output=True)
        if checked.returncode:
            raise SystemExit("Caddy candidate validation failed")
        process = subprocess.Popen(["caddy", "run", "--config", str(path), "--adapter", "caddyfile"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            for _ in range(100):
                try:
                    with socket.create_connection(("127.0.0.1", proxy_port), timeout=0.1):
                        break
                except OSError:
                    if process.poll() is not None:
                        raise RuntimeError("Isolated Caddy exited")
                    time.sleep(0.05)
            else:
                raise RuntimeError("Isolated Caddy did not start")
            cases = [
                ("trusted proxy ignores forged XFF", "127.0.0.1", {"CF-Connecting-IP": "198.51.100.41", "X-Forwarded-For": "203.0.113.99, 203.0.113.98"}, "198.51.100.41"),
                ("direct caller cannot forge proxy headers", "127.0.0.2", {"CF-Connecting-IP": "198.51.100.41", "X-Forwarded-For": "203.0.113.99"}, "127.0.0.2"),
                ("trusted caller without client header falls back to socket", "127.0.0.1", {"X-Forwarded-For": "203.0.113.99"}, "127.0.0.1"),
            ]
            for name, source, headers, expected in cases:
                conn = http.client.HTTPConnection("127.0.0.1", proxy_port, timeout=3, source_address=(source, 0))
                conn.request("GET", "/", headers=headers)
                response = conn.getresponse()
                result = json.loads(response.read())
                conn.close()
                actual = result["xff"].split(",")[0].strip()
                if response.status != 200 or actual != expected:
                    raise RuntimeError(name + ": unexpected forwarded IP " + actual)
                print("PASS " + name)
        finally:
            process.terminate()
            process.wait(timeout=5)
            echo.shutdown()
            echo.server_close()


if __name__ == "__main__":
    main()

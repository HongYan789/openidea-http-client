#!/usr/bin/env python3
"""
OpenIDEA HttpClient - Zero-dependency Python 3 Multi-Protocol Mock Server.
Supports MOCK_SERVER (HTTP + staticFolder), MOCK_DUBBO (Dubbo telnet), MOCK_FTP / MOCK_SFTP.
Usage: python3 mock-server.py <base64-json-config>
"""
import base64
import datetime
import http.server
import json
import os
import random
import re
import socketserver
import sys
import urllib.parse
import uuid


cfg = json.loads(base64.b64decode(sys.argv[1]).decode("utf-8")) if len(sys.argv) > 1 else {}


def render_template(tpl: str) -> str:
    if not tpl:
        return ""

    def repl(m):
        k = m.group(1).strip()
        if k in ("$uuid", "$random.uuid"):
            return str(uuid.uuid4())
        if k == "$timestamp":
            return str(int(datetime.datetime.now(datetime.timezone.utc).timestamp()))
        if k in ("$datetime", "$isoTimestamp", "$localDatetime"):
            return datetime.datetime.now(datetime.timezone.utc).isoformat()
        if k == "$randomInt":
            return str(random.randint(0, 999))
        if k == "$random.university":
            return random.choice(["Tsinghua University", "MIT", "Stanford University", "Peking University"])
        if k == "$random.book.title":
            return random.choice(["Clean Architecture", "Designing Data-Intensive Applications", "Programming Rust"])
        alnum = re.match(r"^\$random\.alphanumeric\((\d+)\)$", k)
        if alnum:
            n = int(alnum.group(1))
            chars = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"
            return "".join(random.choice(chars) for _ in range(n))
        return m.group(0)

    return re.sub(r"\{\{\s*([^}]+)\s*\}\}", repl, tpl)


def log(msg: str):
    now = datetime.datetime.now(datetime.timezone.utc).isoformat()
    sys.stdout.write(f"[{now}] {msg}\n")
    sys.stdout.flush()


def parse_host_port(url_str: str, default_port: int):
    try:
        u = urllib.parse.urlparse(url_str)
        return (u.hostname or "127.0.0.1"), (u.port or default_port)
    except Exception:
        return "127.0.0.1", default_port


def resolve_static_path(static_folder: str, raw_url: str):
    """Resolve raw_url within static_folder safely. Returns (status_code, resolved_path, rel_path)."""
    try:
        base = os.path.realpath(static_folder)
    except OSError:
        return 404, None, ""
    if not os.path.isdir(base):
        return 404, None, ""
    raw_path = raw_url.split("?", 1)[0]
    decoded = urllib.parse.unquote(raw_path)
    if "\x00" in decoded:
        return 403, None, ""
    rel = decoded.replace("\\", "/").lstrip("/")
    candidate = os.path.normpath(os.path.join(base, rel))
    try:
        if os.path.commonpath([base, candidate]) != base:
            return 403, None, ""
        full = os.path.realpath(candidate)
        if os.path.commonpath([base, full]) != base:
            return 403, None, ""
    except ValueError:
        return 403, None, ""
    return 200, full, rel


kind = cfg.get("kind", "MOCK_SERVER")

if kind == "MOCK_SERVER":
    host, port = parse_host_port(cfg.get("url", ""), 8080)
    status = int(cfg.get("responseStatus") or 200)
    static_folder = cfg.get("staticFolder")

    class Handler(http.server.BaseHTTPRequestHandler):
        def _handle(self):
            log(f"HTTP {self.command} {self.path}")
            if static_folder:
                code, full, req_path = resolve_static_path(static_folder, self.path)
                if code == 403:
                    self.send_response(403)
                    self.end_headers()
                    self.wfile.write(b"Forbidden")
                    return
                if full and os.path.isfile(full):
                    self.send_response(200)
                    self.end_headers()
                    with open(full, "rb") as f:
                        self.wfile.write(f.read())
                    return
                if full and os.path.isdir(full):
                    body = json.dumps({"directory": req_path, "entries": os.listdir(full)}, indent=2).encode("utf-8")
                    self.send_response(200)
                    self.send_header("Content-Type", "application/json; charset=utf-8")
                    self.end_headers()
                    self.wfile.write(body)
                    return
                self.send_response(404)
                self.end_headers()
                self.wfile.write(b"Not Found")
                return

            body = render_template(cfg.get("body") or "{}").encode("utf-8")
            self.send_response(status)
            has_ct = False
            for k, v in cfg.get("headers") or []:
                if k.lower() == "content-type":
                    has_ct = True
                self.send_header(k, render_template(v))
            if not has_ct:
                self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        do_GET = do_POST = do_PUT = do_DELETE = do_PATCH = do_HEAD = do_OPTIONS = _handle

        def log_message(self, fmt, *args):
            pass

    socketserver.TCPServer.allow_reuse_address = True
    with socketserver.TCPServer((host, port), Handler) as httpd:
        log(f"MOCK_SERVER listening on http://{host}:{port}")
        httpd.serve_forever()

elif kind == "MOCK_DUBBO":
    host, port = parse_host_port(cfg.get("url", ""), 20888)

    class DubboHandler(socketserver.BaseRequestHandler):
        def handle(self):
            data = self.request.recv(65536).decode("utf-8", errors="replace").strip()
            log(f"DUBBO invoke: {data}")
            resp = render_template(cfg.get("body") or "{}")
            self.request.sendall(f"{resp}\r\nelapsed: 1 ms.\r\ndubbo>".encode("utf-8"))

    socketserver.TCPServer.allow_reuse_address = True
    with socketserver.TCPServer((host, port), DubboHandler) as srv:
        log(f"MOCK_DUBBO listening on dubbo://{host}:{port}")
        srv.serve_forever()

elif kind in ("MOCK_FTP", "MOCK_SFTP"):
    default_port = 2121 if kind == "MOCK_FTP" else 2126
    host, port = parse_host_port(cfg.get("url", ""), default_port)

    class FtpHandler(socketserver.BaseRequestHandler):
        def handle(self):
            log(f"{kind} client connected")
            self.request.sendall(f"220 OpenIDEA {kind} Mock Server Ready\r\n".encode("utf-8"))
            while True:
                data = self.request.recv(4096)
                if not data:
                    break
                line = data.decode("utf-8", errors="replace").strip().upper()
                if line.startswith("USER"):
                    self.request.sendall(b"331 Password required\r\n")
                elif line.startswith("PASS"):
                    self.request.sendall(b"230 User logged in\r\n")
                elif line.startswith("PWD"):
                    self.request.sendall(b'257 "/"\r\n')
                elif line.startswith("QUIT"):
                    self.request.sendall(b"221 Goodbye\r\n")
                    break
                else:
                    self.request.sendall(b"200 OK\r\n")

    socketserver.TCPServer.allow_reuse_address = True
    with socketserver.TCPServer((host, port), FtpHandler) as srv:
        log(f"{kind} listening on {host}:{port}")
        srv.serve_forever()

else:
    log(f"Unsupported mock kind for python3 runner: {kind}")
    sys.exit(1)

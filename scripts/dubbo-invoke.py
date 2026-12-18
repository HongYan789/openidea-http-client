#!/usr/bin/env python3
"""
OpenIDEA HttpClient - Zero-dependency Python 3 Dubbo RPC Invoker.
Reads JSON payload from stdin:
  { url, interfaceName, method, version, group, registry, argTypes, body, timeoutMs }
Uses /usr/bin/python3 (always on macOS/Linux system PATH) to invoke Dubbo over TCP telnet
`invoke` protocol, with optional Nacos HTTP registry lookup.
"""
import json
import re
import socket
import sys
import time
import urllib.parse
import urllib.request


def parse_dubbo_url(url: str):
    cleaned = re.sub(r"^dubbo://", "", (url or "").strip(), flags=re.IGNORECASE)
    host_port = cleaned.split("/", 1)[0]
    if ":" in host_port:
        host, port_s = host_port.rsplit(":", 1)
        try:
            port = int(port_s)
        except ValueError:
            port = 20880
    else:
        host, port = host_port, 20880
    return (host or "127.0.0.1"), port


def resolve_from_registry(registry: str, interface_name: str, version: str, group: str):
    if not registry:
        return None
    if registry.startswith("nacos://") or registry.startswith("http://"):
        base = re.sub(r"^nacos://", "http://", registry, flags=re.IGNORECASE).rstrip("/")
        service_name = f"providers:{interface_name}:{version or ''}:{group or ''}"
        url = f"{base}/nacos/v1/ns/instance/list?serviceName={urllib.parse.quote(service_name)}"
        try:
            with urllib.request.urlopen(url, timeout=5) as resp:
                data = json.loads(resp.read().decode("utf-8", errors="replace"))
                hosts = data.get("hosts") or []
                healthy = next((h for h in hosts if h.get("healthy", True)), hosts[0] if hosts else None)
                if healthy and healthy.get("ip") and healthy.get("port"):
                    return healthy["ip"], int(healthy["port"])
        except Exception:
            return None
    return None


def format_invoke_args(body_str: str, arg_types):
    if not body_str or not body_str.strip():
        return ""
    try:
        parsed = json.loads(body_str)
    except Exception:
        return body_str.strip()

    if isinstance(parsed, list):
        return ", ".join(json.dumps(v, ensure_ascii=False) for v in parsed)

    if isinstance(parsed, dict):
        keys = list(parsed.keys())
        if keys and all(re.match(r"^Arg\d+-Type$", k, flags=re.IGNORECASE) for k in keys):
            sorted_keys = sorted(keys, key=lambda k: int(re.findall(r"\d+", k)[0]))
            args_out = []
            for idx, k in enumerate(sorted_keys):
                val = parsed[k]
                if isinstance(val, dict) and arg_types and idx < len(arg_types) and arg_types[idx]:
                    merged = {"class": arg_types[idx]}
                    merged.update(val)
                    args_out.append(json.dumps(merged, ensure_ascii=False))
                else:
                    args_out.append(json.dumps(val, ensure_ascii=False))
            return ", ".join(args_out)
        if len(keys) == 1 and isinstance(parsed[keys[0]], dict):
            return json.dumps(parsed[keys[0]], ensure_ascii=False)
        return json.dumps(parsed, ensure_ascii=False)

    return json.dumps(parsed, ensure_ascii=False)


def invoke_dubbo_telnet(host: str, port: int, interface_name: str, method: str, args_str: str, timeout_ms: int):
    timeout_s = max(1.0, (timeout_ms or 10000) / 1000.0)
    start = time.time()
    with socket.create_connection((host, port), timeout=timeout_s) as sock:
        sock.settimeout(timeout_s)
        cmd = f"invoke {interface_name}.{method}({args_str})\r\n"
        sock.sendall(cmd.encode("utf-8"))
        chunks = []
        while True:
            try:
                data = sock.recv(8192)
            except socket.timeout:
                if chunks:
                    break
                raise TimeoutError(f"Dubbo read timeout after {timeout_ms}ms ({host}:{port})")
            if not data:
                break
            chunks.append(data)
            text = b"".join(chunks).decode("utf-8", errors="replace")
            if "dubbo>" in text:
                break
    elapsed_ms = int((time.time() - start) * 1000)
    raw = b"".join(chunks).decode("utf-8", errors="replace")
    cleaned = re.sub(r"dubbo>", "", raw)
    cleaned = re.sub(r"elapsed:\s*\d+\s*ms\.?", "", cleaned, flags=re.IGNORECASE).strip()
    return cleaned, elapsed_ms


def main():
    try:
        raw = sys.stdin.read()
        req = json.loads(raw)
        url = req.get("url") or ""
        if "{{" in url and "}}" in url:
            raise ValueError(
                f"Unresolved variable in Dubbo URL: {url}. "
                "Please select an active Environment (HTTP Client: Switch Environment) or define the variable."
            )
        host, port = parse_dubbo_url(url or "dubbo://127.0.0.1:20880")
        if req.get("registry"):
            resolved = resolve_from_registry(
                req.get("registry"),
                req.get("interfaceName", ""),
                req.get("version", ""),
                req.get("group", ""),
            )
            if resolved:
                host, port = resolved
        args_str = format_invoke_args(req.get("body") or "", req.get("argTypes") or [])
        body, elapsed_ms = invoke_dubbo_telnet(
            host,
            port,
            req.get("interfaceName", ""),
            req.get("method", ""),
            args_str,
            int(req.get("timeoutMs") or 10000),
        )
        sys.stdout.write(json.dumps({
            "ok": True,
            "status": 200,
            "host": host,
            "port": port,
            "body": body,
            "elapsedMs": elapsed_ms,
        }, ensure_ascii=False))
    except Exception as exc:
        sys.stdout.write(json.dumps({
            "ok": False,
            "status": 500,
            "error": str(exc),
        }, ensure_ascii=False))


if __name__ == "__main__":
    main()

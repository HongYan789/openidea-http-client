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
import struct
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


def _recv_exact(sock: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = sock.recv(n - len(buf))
        if not chunk:
            raise EOFError("ZooKeeper closed connection unexpectedly")
        buf.extend(chunk)
    return bytes(buf)


def _zk_get_children(host: str, port: int, paths, timeout_s: float = 5.0):
    """Query ZooKeeper GetChildren (opCode=8) using pure-Python Jute binary framing."""
    with socket.create_connection((host, port), timeout=timeout_s) as sock:
        sock.settimeout(timeout_s)
        # 1. ConnectRequest: protocolVersion(i32)=0, lastZxidSeen(i64)=0, timeOut(i32)=5000,
        #    sessionId(i64)=0, passwdLen(i32)=16, passwd(16 zero bytes)
        connect_body = struct.pack(">iqiqi16s", 0, 0, int(timeout_s * 1000), 0, 16, b"\x00" * 16)
        sock.sendall(struct.pack(">i", len(connect_body)) + connect_body)
        resp_len = struct.unpack(">i", _recv_exact(sock, 4))[0]
        _recv_exact(sock, resp_len)

        xid = 1
        found = []
        for path in paths:
            path_bytes = path.encode("utf-8")
            # RequestHeader: xid(i32), type(i32)=8 (GetChildren)
            # GetChildrenRequest: path(string), watch(bool=0)
            req_body = struct.pack(">iii", xid, 8, len(path_bytes)) + path_bytes + b"\x00"
            sock.sendall(struct.pack(">i", len(req_body)) + req_body)
            xid += 1

            # Read reply frames until matching xid (skip any async watch/ping xid <= 0)
            while True:
                rlen = struct.unpack(">i", _recv_exact(sock, 4))[0]
                rdata = _recv_exact(sock, rlen)
                rxid, _rzxid, err = struct.unpack(">iqi", rdata[:16])
                if rxid != xid - 1:
                    continue
                if err == 0 and len(rdata) >= 20:
                    count = struct.unpack(">i", rdata[16:20])[0]
                    off = 20
                    children = []
                    for _ in range(max(0, count)):
                        if off + 4 > len(rdata):
                            break
                        slen = struct.unpack(">i", rdata[off : off + 4])[0]
                        off += 4
                        if slen < 0 or off + slen > len(rdata):
                            break
                        children.append(rdata[off : off + slen].decode("utf-8", errors="replace"))
                        off += slen
                    if children:
                        found = children
                break
            if found:
                break

        # CloseSession (opCode=-11) politely
        try:
            close_body = struct.pack(">ii", xid, -11)
            sock.sendall(struct.pack(">i", len(close_body)) + close_body)
        except Exception:
            pass
        return found


def _pick_dubbo_provider(provider_urls, method: str, version: str, group: str):
    candidates = []
    for raw in provider_urls:
        decoded = urllib.parse.unquote(raw)
        if not decoded.lower().startswith("dubbo://"):
            continue
        parsed = urllib.parse.urlparse(decoded)
        if not parsed.hostname:
            continue
        qs = urllib.parse.parse_qs(parsed.query)
        p_ver = (qs.get("version") or qs.get("default.version") or [""])[0]
        p_grp = (qs.get("group") or qs.get("default.group") or [""])[0]
        p_methods = [m.strip() for m in (qs.get("methods") or [""])[0].split(",") if m.strip()]
        p_disabled = (qs.get("disabled") or ["false"])[0].lower() == "true"
        if p_disabled:
            continue
        if version and p_ver != version:
            continue
        if group and p_grp != group:
            continue
        score = 0
        if method and p_methods and method in p_methods:
            score += 10
        if not version and not p_ver:
            score += 2
        if not group and not p_grp:
            score += 2
        candidates.append((score, parsed.hostname, parsed.port or 20880))

    if not candidates:
        return None
    candidates.sort(key=lambda x: x[0], reverse=True)
    return candidates[0][1], candidates[0][2]


def resolve_from_zookeeper(registry: str, interface_name: str, method: str, version: str, group: str):
    rest = re.sub(r"^zookeeper://", "", registry.strip(), flags=re.IGNORECASE)
    if "?" in rest:
        addr_part, query_part = rest.split("?", 1)
    else:
        addr_part, query_part = rest, ""
    addr_part = addr_part.split("/", 1)[0]
    qs = urllib.parse.parse_qs(query_part)
    zk_group = (qs.get("group") or qs.get("root") or [""])[0].strip("/")

    roots = []
    if zk_group:
        roots.append(f"/{zk_group}/{interface_name}/providers")
    if zk_group != "dubbo":
        roots.append(f"/dubbo/{interface_name}/providers")

    last_err = None
    for entry in addr_part.split(","):
        entry = entry.strip()
        if not entry:
            continue
        if ":" in entry:
            zk_host, zk_port_s = entry.rsplit(":", 1)
            try:
                zk_port = int(zk_port_s)
            except ValueError:
                zk_port = 2181
        else:
            zk_host, zk_port = entry, 2181
        try:
            children = _zk_get_children(zk_host, zk_port, roots, timeout_s=5.0)
            if children:
                picked = _pick_dubbo_provider(children, method, version, group)
                if picked:
                    return picked
                raise RuntimeError(
                    f"ZooKeeper ({zk_host}:{zk_port}) found {len(children)} provider(s) for {interface_name}, "
                    f"but none matched version={version or '*'} group={group or '*'}"
                )
        except Exception as exc:
            last_err = exc

    if last_err:
        raise RuntimeError(f"ZooKeeper registry lookup failed ({registry}): {last_err}")
    raise RuntimeError(
        f"No Dubbo providers found in ZooKeeper ({registry}) under {', '.join(roots)}"
    )


def resolve_from_registry(registry: str, interface_name: str, method: str, version: str, group: str):
    if not registry:
        return None
    low = registry.strip().lower()
    if low.startswith("zookeeper://"):
        return resolve_from_zookeeper(registry, interface_name, method, version, group)
    if low.startswith("nacos://") or low.startswith("http://") or low.startswith("https://"):
        base = re.sub(r"^nacos://", "http://", registry.strip(), flags=re.IGNORECASE).rstrip("/")
        service_name = f"providers:{interface_name}:{version or ''}:{group or ''}"
        url = f"{base}/nacos/v1/ns/instance/list?serviceName={urllib.parse.quote(service_name)}"
        try:
            with urllib.request.urlopen(url, timeout=5) as resp:
                data = json.loads(resp.read().decode("utf-8", errors="replace"))
                hosts = data.get("hosts") or []
                healthy = next((h for h in hosts if h.get("healthy", True)), hosts[0] if hosts else None)
                if healthy and healthy.get("ip") and healthy.get("port"):
                    return healthy["ip"], int(healthy["port"])
        except Exception as exc:
            raise RuntimeError(f"Nacos registry lookup failed ({registry}): {exc}")
    return None


NON_POJO_PREFIXES = (
    "java.lang.",
    "java.util.",
    "java.math.",
    "java.time.",
    "java.sql.",
    "com.alibaba.fastjson.",
    "com.fasterxml.jackson.",
)
PRIMITIVE_TYPES = {
    "boolean", "byte", "short", "int", "long", "float", "double", "char", "void",
}


def is_pojo_type(type_name: str) -> bool:
    t = (type_name or "").strip()
    if not t or t.endswith("[]") or t in PRIMITIVE_TYPES:
        return False
    return not any(t.startswith(p) for p in NON_POJO_PREFIXES)


MAX_RESPONSE_BYTES = 4 * 1024 * 1024  # 4 MiB hard cap to avoid OOM/IPC stalls


def _send_telnet_cmd(sock: socket.socket, cmd: str, timeout_ms: int, host: str, port: int) -> bytes:
    sock.sendall((cmd + "\r\n").encode("utf-8"))
    chunks = []
    total_bytes = 0
    tail = b""
    deadline = time.monotonic() + max(1.0, (timeout_ms or 10000) / 1000.0)
    while True:
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            if chunks:
                break
            raise TimeoutError(f"Dubbo read timeout after {timeout_ms}ms ({host}:{port})")
        sock.settimeout(remaining)
        try:
            data = sock.recv(16384)
        except socket.timeout:
            if chunks:
                break
            raise TimeoutError(f"Dubbo read timeout after {timeout_ms}ms ({host}:{port})")
        if not data:
            break
        chunks.append(data)
        total_bytes += len(data)
        tail = (tail + data)[-32:]
        if b"dubbo>" in tail:
            break
        if total_bytes >= MAX_RESPONSE_BYTES:
            chunks.append(b"\n... [truncated at 4 MiB]")
            break
    return b"".join(chunks)


def _decode_dubbo_bytes(raw_bytes: bytes) -> str:
    try:
        return raw_bytes.decode("utf-8")
    except UnicodeDecodeError:
        return raw_bytes.decode("gb18030", errors="replace")


def parse_ls_signatures(ls_output: str, method: str):
    """Parse `ls -l <interface>` lines and return list of parameter-type lists for `method`."""
    sigs = []
    pattern = re.compile(r"\b" + re.escape(method) + r"\s*\(([^)]*)\)")
    for line in ls_output.splitlines():
        m = pattern.search(line)
        if m:
            params_raw = m.group(1).strip()
            if not params_raw:
                sigs.append([])
            else:
                sigs.append([p.strip() for p in params_raw.split(",") if p.strip()])
    return sigs


def _pick_signature(sigs, parsed_body):
    if not sigs:
        return []
    if len(sigs) == 1:
        return sigs[0]
    if parsed_body is None:
        for s in sigs:
            if len(s) == 0:
                return s
    elif isinstance(parsed_body, list):
        for s in sigs:
            if len(s) == len(parsed_body):
                return s
    elif isinstance(parsed_body, dict):
        keys = list(parsed_body.keys())
        if keys and all(re.match(r"^Arg\d+-Type$", k, flags=re.IGNORECASE) for k in keys):
            for s in sigs:
                if len(s) == len(keys):
                    return s
        for s in sigs:
            if len(s) == len(keys):
                return s
        for s in sigs:
            if len(s) == 1:
                return s
    return sigs[0]


def _maybe_inject_class(val, type_name: str):
    if isinstance(val, dict) and is_pojo_type(type_name) and "class" not in val:
        merged = {"class": type_name}
        merged.update(val)
        return merged
    return val


def format_invoke_args(body_str: str, arg_types, param_names=None):
    if not body_str or not body_str.strip():
        return ""
    try:
        parsed = json.loads(body_str)
    except Exception:
        return body_str.strip()

    arg_types = [t.strip() for t in (arg_types or []) if t and t.strip()]
    param_names = [n.strip() for n in (param_names or []) if n and n.strip()]

    if isinstance(parsed, list):
        out = []
        for idx, v in enumerate(parsed):
            t = arg_types[idx] if idx < len(arg_types) else ""
            out.append(json.dumps(_maybe_inject_class(v, t), ensure_ascii=True))
        return ", ".join(out)

    if isinstance(parsed, dict):
        # 0. Empty JSON object `{}` means 0 arguments (matches jufeng98/HttpClient)
        if len(parsed) == 0:
            return ""

        keys = list(parsed.keys())

        # 1. Explicit param_names from Java/Kotlin interface or Interface-Name header mapping
        if param_names and all(n in parsed for n in param_names):
            args_out = []
            for idx, n in enumerate(param_names):
                t = arg_types[idx] if idx < len(arg_types) else ""
                args_out.append(json.dumps(_maybe_inject_class(parsed[n], t), ensure_ascii=True))
            return ", ".join(args_out)

        # 2. Explicit jufeng98/HttpClient ArgN-Type wrapper: { "Arg0-Type": ..., "Arg1-Type": ... }
        if keys and all(re.match(r"^Arg\d+-Type$", k, flags=re.IGNORECASE) for k in keys):
            sorted_keys = sorted(keys, key=lambda k: int(re.findall(r"\d+", k)[0]))
            args_out = []
            for idx, k in enumerate(sorted_keys):
                t = arg_types[idx] if idx < len(arg_types) else ""
                args_out.append(json.dumps(_maybe_inject_class(parsed[k], t), ensure_ascii=True))
            return ", ".join(args_out)

        # 3. Multi-argument named parameter map when arg_types length matches key count (> 1)
        if len(arg_types) > 1 and len(keys) == len(arg_types):
            args_out = []
            for idx, k in enumerate(keys):
                args_out.append(json.dumps(_maybe_inject_class(parsed[k], arg_types[idx]), ensure_ascii=True))
            return ", ".join(args_out)

        # 4. Single-key wrapper like {"request": {...}}, {"pdfUrl": "..."}, {"companyIds": [...]}
        if len(keys) == 1:
            only_val = parsed[keys[0]]
            t0 = arg_types[0] if arg_types else ""
            if isinstance(only_val, dict):
                return json.dumps(_maybe_inject_class(only_val, t0), ensure_ascii=True)
            if t0 and not is_pojo_type(t0):
                # Method expects a primitive / String / Long / List, unwrap single-key wrapper
                return json.dumps(only_val, ensure_ascii=True)

        # 5. Flat DTO object (no wrapper): inject "class" if single POJO arg type is known
        t0 = arg_types[0] if arg_types else ""
        return json.dumps(_maybe_inject_class(parsed, t0), ensure_ascii=True)

    return json.dumps(parsed, ensure_ascii=True)


def invoke_dubbo_telnet(
    host: str,
    port: int,
    interface_name: str,
    method: str,
    body_str: str,
    arg_types,
    timeout_ms: int,
    param_names=None,
):
    timeout_s = max(1.0, (timeout_ms or 10000) / 1000.0)
    start = time.time()
    effective_types = [t.strip() if t else "" for t in (arg_types or [])]
    needs_discovery = (not effective_types) or any(not t for t in effective_types)

    try:
        parsed_body = json.loads(body_str) if body_str and body_str.strip() else None
    except Exception:
        parsed_body = None

    has_non_empty_body = not (
        parsed_body is None or (isinstance(parsed_body, dict) and len(parsed_body) == 0)
    )

    with socket.create_connection((host, port), timeout=timeout_s) as sock:
        sock.settimeout(timeout_s)
        # If no explicit ArgN-Type headers / Java params were resolved (or wildcard imports left
        # an empty slot) and body is non-empty, auto-discover exact JVM parameter types via `ls -l`.
        if needs_discovery and has_non_empty_body:
            try:
                ls_raw = _decode_dubbo_bytes(_send_telnet_cmd(sock, f"ls -l {interface_name}", timeout_ms, host, port))
                sigs = parse_ls_signatures(ls_raw, method)
                discovered = _pick_signature(sigs, parsed_body)
                if discovered:
                    effective_types = discovered
            except Exception:
                pass

        args_str = format_invoke_args(body_str, effective_types, param_names)
        raw_bytes = _send_telnet_cmd(sock, f"invoke {interface_name}.{method}({args_str})", timeout_ms, host, port)
        raw = _decode_dubbo_bytes(raw_bytes)

        # Fallback retry if caller provided wrong/guessed argTypes and Dubbo reported No such method
        # or Not found class (e.g. wildcard import guessed wrong package).
        if (
            ("No such method" in raw or "Not found class" in raw or "ClassNotFoundException" in raw)
            and arg_types
            and has_non_empty_body
        ):
            try:
                ls_raw = _decode_dubbo_bytes(_send_telnet_cmd(sock, f"ls -l {interface_name}", timeout_ms, host, port))
                sigs = parse_ls_signatures(ls_raw, method)
                discovered = _pick_signature(sigs, parsed_body)
                if discovered and discovered != effective_types:
                    args_str2 = format_invoke_args(body_str, discovered, param_names)
                    raw = _decode_dubbo_bytes(
                        _send_telnet_cmd(sock, f"invoke {interface_name}.{method}({args_str2})", timeout_ms, host, port)
                    )
            except Exception:
                pass

    elapsed_ms = int((time.time() - start) * 1000)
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
                req.get("method", ""),
                req.get("version", ""),
                req.get("group", ""),
            )
            if resolved:
                host, port = resolved
        body, elapsed_ms = invoke_dubbo_telnet(
            host,
            port,
            req.get("interfaceName", ""),
            req.get("method", ""),
            req.get("body") or "",
            req.get("argTypes") or [],
            int(req.get("timeoutMs") or 10000),
            req.get("paramNames") or [],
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

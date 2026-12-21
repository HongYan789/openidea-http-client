#!/usr/bin/env node
/**
 * OpenIDEA HttpClient - Zero-dependency Dubbo RPC Invoker
 * Reads JSON payload from stdin:
 *   { url, interfaceName, method, version, group, registry, argTypes, body, timeoutMs }
 * Connects via Dubbo Telnet `invoke` protocol (compatible with Dubbo 2.x/3.x & Mock Dubbo),
 * with optional Nacos HTTP registry lookup when `registry` starts with `nacos://` or `http://`.
 */
import net from 'node:net';
import http from 'node:http';

async function readStdin() {
  const chunks = [];
  for await (const chunk of process.stdin) chunks.push(chunk);
  return Buffer.concat(chunks).toString('utf8');
}

function parseDubboUrl(url) {
  const cleaned = url.replace(/^dubbo:\/\//i, '');
  const hostPort = cleaned.split('/')[0];
  const [host, portStr] = hostPort.split(':');
  return { host: host || '127.0.0.1', port: Number(portStr) || 20880 };
}

function zkGetChildren(host, port, paths, timeoutMs = 5000) {
  return new Promise((resolve, reject) => {
    const sock = net.createConnection({ host, port });
    let buf = Buffer.alloc(0);
    let stage = 'connect';
    let pathIdx = 0;
    let xid = 1;
    let settled = false;

    const finish = (err, val) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      try { sock.end(); } catch {}
      if (err) reject(err);
      else resolve(val);
    };

    const timer = setTimeout(() => {
      sock.destroy();
      finish(new Error(`ZooKeeper timeout (${host}:${port})`));
    }, timeoutMs);

    const sendGetChildren = () => {
      if (pathIdx >= paths.length) {
        finish(null, []);
        return;
      }
      const pBuf = Buffer.from(paths[pathIdx], 'utf8');
      const body = Buffer.alloc(12 + pBuf.length + 1);
      body.writeInt32BE(xid, 0);
      body.writeInt32BE(8, 4); // OpCode.getChildren
      body.writeInt32BE(pBuf.length, 8);
      pBuf.copy(body, 12);
      body[12 + pBuf.length] = 0;
      const frame = Buffer.alloc(4 + body.length);
      frame.writeInt32BE(body.length, 0);
      body.copy(frame, 4);
      sock.write(frame);
      stage = 'children';
    };

    sock.on('connect', () => {
      const body = Buffer.alloc(44);
      body.writeInt32BE(0, 0); // protocolVersion
      body.writeBigInt64BE(0n, 4); // lastZxidSeen
      body.writeInt32BE(timeoutMs, 12); // timeOut
      body.writeBigInt64BE(0n, 16); // sessionId
      body.writeInt32BE(16, 24); // passwd len
      const frame = Buffer.alloc(4 + body.length);
      frame.writeInt32BE(body.length, 0);
      body.copy(frame, 4);
      sock.write(frame);
    });

    sock.on('data', (chunk) => {
      buf = Buffer.concat([buf, chunk]);
      while (buf.length >= 4) {
        const len = buf.readInt32BE(0);
        if (buf.length < 4 + len) break;
        const payload = buf.subarray(4, 4 + len);
        buf = buf.subarray(4 + len);
        if (stage === 'connect') {
          sendGetChildren();
        } else if (stage === 'children') {
          if (payload.length < 16) continue;
          const rxid = payload.readInt32BE(0);
          if (rxid !== xid) continue;
          const err = payload.readInt32BE(12);
          xid++;
          if (err === 0 && payload.length >= 20) {
            const count = payload.readInt32BE(16);
            let off = 20;
            const children = [];
            for (let i = 0; i < count && off + 4 <= payload.length; i++) {
              const slen = payload.readInt32BE(off);
              off += 4;
              if (slen < 0 || off + slen > payload.length) break;
              children.push(payload.subarray(off, off + slen).toString('utf8'));
              off += slen;
            }
            if (children.length > 0) {
              finish(null, children);
              return;
            }
          }
          pathIdx++;
          sendGetChildren();
        }
      }
    });

    sock.on('error', (err) => finish(err));
    sock.on('close', () => finish(null, []));
  });
}

function pickDubboProvider(providerUrls, method, version, group) {
  const candidates = [];
  for (const raw of providerUrls) {
    let decoded;
    try { decoded = decodeURIComponent(raw); } catch { continue; }
    if (!/^dubbo:\/\//i.test(decoded)) continue;
    let u;
    try { u = new URL(decoded); } catch { continue; }
    const pVer = u.searchParams.get('version') || u.searchParams.get('default.version') || '';
    const pGrp = u.searchParams.get('group') || u.searchParams.get('default.group') || '';
    const pMethods = (u.searchParams.get('methods') || '').split(',').map((s) => s.trim()).filter(Boolean);
    if ((u.searchParams.get('disabled') || '').toLowerCase() === 'true') continue;
    if (version && pVer !== version) continue;
    if (group && pGrp !== group) continue;
    let score = 0;
    if (method && pMethods.includes(method)) score += 10;
    if (!version && !pVer) score += 2;
    if (!group && !pGrp) score += 2;
    candidates.push({ score, host: u.hostname, port: Number(u.port) || 20880 });
  }
  if (!candidates.length) return null;
  candidates.sort((a, b) => b.score - a.score);
  return { host: candidates[0].host, port: candidates[0].port };
}

async function resolveFromZookeeper(registry, interfaceName, method, version, group) {
  const rest = registry.trim().replace(/^zookeeper:\/\//i, '');
  const [addrRaw, queryRaw = ''] = rest.split('?');
  const addrPart = addrRaw.split('/')[0];
  const qs = new URLSearchParams(queryRaw);
  const zkGroup = (qs.get('group') || qs.get('root') || '').replace(/^\/+|\/+$/g, '');
  const roots = [];
  if (zkGroup) roots.push(`/${zkGroup}/${interfaceName}/providers`);
  if (zkGroup !== 'dubbo') roots.push(`/dubbo/${interfaceName}/providers`);

  let lastErr = null;
  for (const entry of addrPart.split(',').map((s) => s.trim()).filter(Boolean)) {
    const [zkHost, zkPortStr] = entry.split(':');
    const zkPort = Number(zkPortStr) || 2181;
    try {
      const children = await zkGetChildren(zkHost, zkPort, roots, 5000);
      if (children.length > 0) {
        const picked = pickDubboProvider(children, method, version, group);
        if (picked) return picked;
        throw new Error(`ZooKeeper (${zkHost}:${zkPort}) found ${children.length} provider(s) for ${interfaceName}, none matched version=${version || '*'} group=${group || '*'}`);
      }
    } catch (e) {
      lastErr = e;
    }
  }
  if (lastErr) throw new Error(`ZooKeeper registry lookup failed (${registry}): ${lastErr.message || lastErr}`);
  throw new Error(`No Dubbo providers found in ZooKeeper (${registry}) under ${roots.join(', ')}`);
}

async function resolveFromRegistry(registry, interfaceName, method, version, group) {
  if (!registry) return null;
  const trimmed = registry.trim();
  if (/^zookeeper:\/\//i.test(trimmed)) {
    return resolveFromZookeeper(trimmed, interfaceName, method, version, group);
  }
  if (/^(nacos|http|https):\/\//i.test(trimmed)) {
    const base = trimmed.replace(/^nacos:\/\//i, 'http://').replace(/\/$/, '');
    const serviceName = `providers:${interfaceName}:${version || ''}:${group || ''}`;
    const url = `${base}/nacos/v1/ns/instance/list?serviceName=${encodeURIComponent(serviceName)}`;
    return new Promise((resolve) => {
      const req = http.get(url, { timeout: 5000 }, (res) => {
        let data = '';
        res.on('data', (c) => (data += c));
        res.on('end', () => {
          try {
            const json = JSON.parse(data);
            const hosts = json.hosts || [];
            const healthy = hosts.find((h) => h.healthy !== false) || hosts[0];
            if (healthy && healthy.ip && healthy.port) {
              resolve({ host: healthy.ip, port: Number(healthy.port) });
              return;
            }
          } catch {}
          resolve(null);
        });
      });
      req.on('error', () => resolve(null));
      req.on('timeout', () => { req.destroy(); resolve(null); });
    });
  }
  return null;
}

const NON_POJO_PREFIXES = [
  'java.lang.', 'java.util.', 'java.math.', 'java.time.', 'java.sql.',
  'com.alibaba.fastjson.', 'com.fasterxml.jackson.',
];
const PRIMITIVE_TYPES = new Set(['boolean', 'byte', 'short', 'int', 'long', 'float', 'double', 'char', 'void']);

function isPojoType(typeName) {
  const t = (typeName || '').trim();
  if (!t || t.endsWith('[]') || PRIMITIVE_TYPES.has(t)) return false;
  return !NON_POJO_PREFIXES.some((p) => t.startsWith(p));
}

function maybeInjectClass(val, typeName) {
  if (val && typeof val === 'object' && !Array.isArray(val) && isPojoType(typeName) && !('class' in val)) {
    return { class: typeName, ...val };
  }
  return val;
}

function parseLsSignatures(lsOutput, method) {
  const sigs = [];
  const escaped = method.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const re = new RegExp(`\\b${escaped}\\s*\\(([^)]*)\\)`);
  for (const line of lsOutput.split(/\r?\n/)) {
    const m = line.match(re);
    if (m) {
      const raw = m[1].trim();
      sigs.push(raw ? raw.split(',').map((s) => s.trim()).filter(Boolean) : []);
    }
  }
  return sigs;
}

function pickSignature(sigs, parsedBody) {
  if (!sigs.length) return [];
  if (sigs.length === 1) return sigs[0];
  if (parsedBody == null) return sigs.find((s) => s.length === 0) || sigs[0];
  if (Array.isArray(parsedBody)) return sigs.find((s) => s.length === parsedBody.length) || sigs[0];
  if (typeof parsedBody === 'object') {
    const keys = Object.keys(parsedBody);
    return sigs.find((s) => s.length === keys.length) || sigs.find((s) => s.length === 1) || sigs[0];
  }
  return sigs[0];
}

function jsonStringifyAscii(val) {
  return JSON.stringify(val).replace(/[\u0080-\uffff]/g, (c) =>
    '\\u' + c.charCodeAt(0).toString(16).padStart(4, '0')
  );
}

function formatInvokeArgs(bodyStr, argTypes, paramNames) {
  if (!bodyStr || !bodyStr.trim()) return '';
  let parsed;
  try {
    parsed = JSON.parse(bodyStr);
  } catch {
    return bodyStr.trim();
  }
  const types = (argTypes || []).map((t) => (t || '').trim()).filter(Boolean);
  const names = (paramNames || []).map((n) => (n || '').trim()).filter(Boolean);
  if (Array.isArray(parsed)) {
    return parsed.map((v, idx) => jsonStringifyAscii(maybeInjectClass(v, types[idx] || ''))).join(', ');
  }
  if (parsed && typeof parsed === 'object') {
    const keys = Object.keys(parsed);
    if (keys.length === 0) return '';
    if (names.length > 0 && names.every((n) => Object.prototype.hasOwnProperty.call(parsed, n))) {
      return names.map((n, idx) => jsonStringifyAscii(maybeInjectClass(parsed[n], types[idx] || ''))).join(', ');
    }
    if (keys.length > 0 && keys.every((k) => /^Arg\d+-Type$/i.test(k))) {
      const sorted = [...keys].sort((a, b) => Number(a.match(/\d+/)[0]) - Number(b.match(/\d+/)[0]));
      return sorted.map((k, idx) => jsonStringifyAscii(maybeInjectClass(parsed[k], types[idx] || ''))).join(', ');
    }
    if (types.length > 1 && keys.length === types.length) {
      return keys.map((k, idx) => jsonStringifyAscii(maybeInjectClass(parsed[k], types[idx]))).join(', ');
    }
    if (keys.length === 1) {
      const onlyVal = parsed[keys[0]];
      const t0 = types[0] || '';
      if (onlyVal && typeof onlyVal === 'object' && !Array.isArray(onlyVal)) {
        return jsonStringifyAscii(maybeInjectClass(onlyVal, t0));
      }
      if (t0 && !isPojoType(t0)) {
        return jsonStringifyAscii(onlyVal);
      }
    }
    return jsonStringifyAscii(maybeInjectClass(parsed, types[0] || ''));
  }
  return jsonStringifyAscii(parsed);
}

const MAX_RESPONSE_BYTES = 4 * 1024 * 1024;

function sendTelnetCommand(socket, cmd, timeoutMs, host, port) {
  return new Promise((resolve, reject) => {
    const chunks = [];
    let totalBytes = 0;
    let tail = '';
    let settled = false;
    const onData = (chunk) => {
      chunks.push(chunk);
      totalBytes += chunk.length;
      tail = (tail + chunk.toString('latin1')).slice(-32);
      if (tail.includes('dubbo>')) {
        finish(null, Buffer.concat(chunks).toString('utf8'));
      } else if (totalBytes >= MAX_RESPONSE_BYTES) {
        finish(null, Buffer.concat(chunks).toString('utf8') + '\n... [truncated at 4 MiB]');
      }
    };
    const onEnd = () => finish(null, Buffer.concat(chunks).toString('utf8'));
    const onErr = (err) => finish(err);
    const finish = (err, val) => {
      if (settled) return;
      settled = true;
      clearTimeout(timer);
      socket.off('data', onData);
      socket.off('end', onEnd);
      socket.off('error', onErr);
      if (err) reject(err);
      else resolve(val);
    };
    const timer = setTimeout(() => {
      if (chunks.length) finish(null, Buffer.concat(chunks).toString('utf8'));
      else finish(new Error(`Dubbo connection/read timeout after ${timeoutMs}ms (${host}:${port})`));
    }, timeoutMs || 10000);
    socket.on('data', onData);
    socket.on('end', onEnd);
    socket.on('error', onErr);
    socket.write(`${cmd}\r\n`, 'utf8');
  });
}

async function invokeDubboTelnet({ host, port, interfaceName, method, bodyStr, argTypes, paramNames, timeoutMs }) {
  const start = Date.now();
  let effectiveTypes = (argTypes || []).map((t) => (t || '').trim());
  const needsDiscovery = effectiveTypes.length === 0 || effectiveTypes.some((t) => !t);
  let parsedBody = null;
  try {
    if (bodyStr && bodyStr.trim()) parsedBody = JSON.parse(bodyStr);
  } catch {}
  const hasNonEmptyBody = !(parsedBody == null || (typeof parsedBody === 'object' && !Array.isArray(parsedBody) && Object.keys(parsedBody).length === 0));

  const socket = await new Promise((resolve, reject) => {
    const s = net.createConnection({ host, port });
    const timer = setTimeout(() => { s.destroy(); reject(new Error(`Dubbo connect timeout (${host}:${port})`)); }, timeoutMs || 10000);
    s.once('connect', () => { clearTimeout(timer); resolve(s); });
    s.once('error', (err) => { clearTimeout(timer); reject(err); });
  });

  try {
    if (needsDiscovery && hasNonEmptyBody) {
      try {
        const lsRaw = await sendTelnetCommand(socket, `ls -l ${interfaceName}`, timeoutMs, host, port);
        const discovered = pickSignature(parseLsSignatures(lsRaw, method), parsedBody);
        if (discovered.length) effectiveTypes = discovered;
      } catch {}
    }
    const argsStr = formatInvokeArgs(bodyStr, effectiveTypes, paramNames);
    let raw = await sendTelnetCommand(socket, `invoke ${interfaceName}.${method}(${argsStr})`, timeoutMs, host, port);
    if (
      (raw.includes('No such method') || raw.includes('Not found class') || raw.includes('ClassNotFoundException'))
      && argTypes && argTypes.length && hasNonEmptyBody
    ) {
      try {
        const lsRaw = await sendTelnetCommand(socket, `ls -l ${interfaceName}`, timeoutMs, host, port);
        const discovered = pickSignature(parseLsSignatures(lsRaw, method), parsedBody);
        if (discovered.length) {
          const argsStr2 = formatInvokeArgs(bodyStr, discovered, paramNames);
          raw = await sendTelnetCommand(socket, `invoke ${interfaceName}.${method}(${argsStr2})`, timeoutMs, host, port);
        }
      } catch {}
    }
    const cleaned = raw.replace(/dubbo>/g, '').replace(/elapsed:\s*\d+\s*ms\.?/gi, '').trim();
    return { body: cleaned, elapsedMs: Date.now() - start };
  } finally {
    try { socket.end(); } catch {}
  }
}

async function main() {
  try {
    const raw = await readStdin();
    const req = JSON.parse(raw);
    let target = parseDubboUrl(req.url || 'dubbo://127.0.0.1:20880');
    if (req.registry) {
      const resolved = await resolveFromRegistry(req.registry, req.interfaceName, req.method, req.version, req.group);
      if (resolved) target = resolved;
    }
    const res = await invokeDubboTelnet({
      host: target.host,
      port: target.port,
      interfaceName: req.interfaceName,
      method: req.method,
      bodyStr: req.body || '',
      argTypes: req.argTypes || [],
      paramNames: req.paramNames || [],
      timeoutMs: req.timeoutMs || 10000,
    });
    process.stdout.write(JSON.stringify({ ok: true, status: 200, host: target.host, port: target.port, ...res }));
  } catch (err) {
    process.stdout.write(JSON.stringify({ ok: false, status: 500, error: String(err && err.message ? err.message : err) }));
  }
}

main();

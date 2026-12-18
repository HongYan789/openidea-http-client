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

async function resolveFromRegistry(registry, interfaceName, version, group) {
  if (!registry) return null;
  if (registry.startsWith('nacos://') || registry.startsWith('http://')) {
    const base = registry.replace(/^nacos:\/\//i, 'http://').replace(/\/$/, '');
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

function formatInvokeArgs(bodyStr, argTypes) {
  if (!bodyStr || !bodyStr.trim()) return '';
  try {
    const parsed = JSON.parse(bodyStr);
    if (Array.isArray(parsed)) {
      return parsed.map((v) => JSON.stringify(v)).join(', ');
    }
    if (parsed && typeof parsed === 'object') {
      // Handle jufeng98/HttpClient style: { "Arg0-Type": { ... }, "Arg1-Type": ... }
      const keys = Object.keys(parsed);
      if (keys.length > 0 && keys.every((k) => /^Arg\d+-Type$/i.test(k))) {
        return keys
          .sort()
          .map((k, idx) => {
            const val = parsed[k];
            if (val && typeof val === 'object' && !Array.isArray(val) && argTypes && argTypes[idx]) {
              return JSON.stringify({ class: argTypes[idx], ...val });
            }
            return JSON.stringify(val);
          })
          .join(', ');
      }
      // Single DTO wrapper or parameter map
      if (keys.length === 1 && typeof parsed[keys[0]] === 'object') {
        return JSON.stringify(parsed[keys[0]]);
      }
      return JSON.stringify(parsed);
    }
    return JSON.stringify(parsed);
  } catch {
    return bodyStr.trim();
  }
}

function invokeDubboTelnet({ host, port, interfaceName, method, argsStr, timeoutMs }) {
  return new Promise((resolve, reject) => {
    const socket = net.createConnection({ host, port });
    const start = Date.now();
    let buffer = '';
    let settled = false;

    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        socket.destroy();
        reject(new Error(`Dubbo connection/read timeout after ${timeoutMs}ms (${host}:${port})`));
      }
    }, timeoutMs || 10000);

    socket.on('connect', () => {
      const cmd = `invoke ${interfaceName}.${method}(${argsStr})\r\n`;
      socket.write(cmd, 'utf8');
    });

    socket.on('data', (chunk) => {
      buffer += chunk.toString('utf8');
      if (buffer.includes('dubbo>') || buffer.includes('\r\n\r\n')) {
        if (!settled) {
          settled = true;
          clearTimeout(timer);
          socket.end();
          const cleaned = buffer
            .replace(/dubbo>/g, '')
            .replace(/elapsed:\s*\d+\s*ms\.?/gi, '')
            .trim();
          resolve({ body: cleaned, elapsedMs: Date.now() - start });
        }
      }
    });

    socket.on('end', () => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        const cleaned = buffer
          .replace(/dubbo>/g, '')
          .replace(/elapsed:\s*\d+\s*ms\.?/gi, '')
          .trim();
        resolve({ body: cleaned, elapsedMs: Date.now() - start });
      }
    });

    socket.on('error', (err) => {
      if (!settled) {
        settled = true;
        clearTimeout(timer);
        reject(err);
      }
    });
  });
}

async function main() {
  try {
    const raw = await readStdin();
    const req = JSON.parse(raw);
    let target = parseDubboUrl(req.url || 'dubbo://127.0.0.1:20880');
    if (req.registry) {
      const resolved = await resolveFromRegistry(req.registry, req.interfaceName, req.version, req.group);
      if (resolved) target = resolved;
    }
    const argsStr = formatInvokeArgs(req.body || '', req.argTypes || []);
    const res = await invokeDubboTelnet({
      host: target.host,
      port: target.port,
      interfaceName: req.interfaceName,
      method: req.method,
      argsStr,
      timeoutMs: req.timeoutMs || 10000,
    });
    process.stdout.write(JSON.stringify({ ok: true, status: 200, host: target.host, port: target.port, ...res }));
  } catch (err) {
    process.stdout.write(JSON.stringify({ ok: false, status: 500, error: String(err && err.message ? err.message : err) }));
  }
}

main();

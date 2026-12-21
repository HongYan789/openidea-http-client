#!/usr/bin/env node
/**
 * OpenIDEA HttpClient - Zero-dependency Multi-Protocol Mock Server
 * Supports MOCK_SERVER (HTTP + staticFolder), MOCK_WS (RFC 6455 WebSocket),
 * MOCK_DUBBO (Dubbo telnet/JSON provider), MOCK_FTP (basic FTP), MOCK_SFTP (TCP banner/echo).
 *
 * Usage: node mock-server.mjs <base64-json-config>
 */
import http from 'node:http';
import net from 'node:net';
import fs from 'node:fs';
import path from 'node:path';
import crypto from 'node:crypto';

const configJson = Buffer.from(process.argv[2] || '', 'base64').toString('utf8');
const cfg = JSON.parse(configJson || '{}');

function renderTemplate(tpl) {
  if (!tpl) return '';
  return tpl.replace(/\{\{\s*([^}]+)\s*\}\}/g, (_, expr) => {
    const k = expr.trim();
    if (k === '$uuid' || k === '$random.uuid') return crypto.randomUUID();
    if (k === '$timestamp') return String(Math.floor(Date.now() / 1000));
    if (k === '$datetime' || k === '$isoTimestamp' || k === '$localDatetime') return new Date().toISOString();
    if (k === '$randomInt') return String(Math.floor(Math.random() * 1000));
    if (k === '$random.university') return ['Tsinghua University', 'MIT', 'Stanford University', 'Peking University'][Math.floor(Math.random() * 4)];
    if (k === '$random.book.title') return ['Clean Architecture', 'Designing Data-Intensive Applications', 'Programming Rust', 'Effective Java'][Math.floor(Math.random() * 4)];
    const alnum = k.match(/^\$random\.alphanumeric\((\d+)\)$/);
    if (alnum) return crypto.randomBytes(Number(alnum[1])).toString('hex').slice(0, Number(alnum[1]));
    return `{{${k}}}`;
  });
}

function log(msg) {
  process.stdout.write(`[${new Date().toISOString()}] ${msg}\n`);
}

function parseHostPort(urlStr, defaultPort) {
  try {
    const u = new URL(urlStr);
    return {
      host: u.hostname || '127.0.0.1',
      port: Number(u.port) || defaultPort,
      pathname: u.pathname || '/',
    };
  } catch {
    return { host: '127.0.0.1', port: defaultPort, pathname: '/' };
  }
}

function isWithinRoot(root, target) {
  const rel = path.relative(root, target);
  return rel === '' || (!rel.startsWith('..') && !path.isAbsolute(rel));
}

function resolveStaticPath(staticFolder, rawUrl) {
  let base;
  try {
    base = fs.realpathSync(staticFolder);
  } catch {
    return { status: 404, fullPath: null, relPath: '' };
  }
  let decoded;
  try {
    decoded = decodeURIComponent((rawUrl || '/').split('?')[0]);
  } catch {
    return { status: 403, fullPath: null, relPath: '' };
  }
  if (decoded.includes('\0')) {
    return { status: 403, fullPath: null, relPath: '' };
  }
  const relPath = decoded.replace(/\\/g, '/').replace(/^\/+/, '');
  const candidate = path.resolve(base, relPath);
  if (!isWithinRoot(base, candidate)) {
    return { status: 403, fullPath: null, relPath: '' };
  }
  if (!fs.existsSync(candidate)) {
    return { status: 404, fullPath: null, relPath };
  }
  let fullPath;
  try {
    fullPath = fs.realpathSync(candidate);
  } catch {
    return { status: 404, fullPath: null, relPath };
  }
  if (!isWithinRoot(base, fullPath)) {
    return { status: 403, fullPath: null, relPath: '' };
  }
  return { status: 200, fullPath, relPath };
}

if (cfg.kind === 'MOCK_SERVER') {
  const { host, port } = parseHostPort(cfg.url, 8080);
  const status = Number(cfg.responseStatus) || 200;
  const server = http.createServer((req, res) => {
    log(`HTTP ${req.method} ${req.url}`);
    if (cfg.staticFolder) {
      const resolved = resolveStaticPath(cfg.staticFolder, req.url || '/');
      if (resolved.status === 403) {
        res.writeHead(403, { 'Content-Type': 'text/plain' });
        res.end('Forbidden');
        return;
      }
      if (resolved.fullPath && fs.statSync(resolved.fullPath).isFile()) {
        res.writeHead(200);
        fs.createReadStream(resolved.fullPath).pipe(res);
        return;
      }
      if (resolved.fullPath && fs.statSync(resolved.fullPath).isDirectory()) {
        const items = fs.readdirSync(resolved.fullPath);
        res.writeHead(200, { 'Content-Type': 'application/json; charset=utf-8' });
        res.end(JSON.stringify({ directory: resolved.relPath, entries: items }, null, 2));
        return;
      }
      res.writeHead(404, { 'Content-Type': 'text/plain' });
      res.end('Not Found');
      return;
    }
    const headers = {};
    for (const [k, v] of cfg.headers || []) {
      headers[k] = renderTemplate(v);
    }
    if (!Object.keys(headers).some((k) => k.toLowerCase() === 'content-type')) {
      headers['Content-Type'] = 'application/json; charset=utf-8';
    }
    res.writeHead(status, headers);
    res.end(renderTemplate(cfg.body || '{}'));
  });
  server.listen(port, host, () => log(`MOCK_SERVER listening on http://${host}:${port}`));
} else if (cfg.kind === 'MOCK_WS') {
  const { host, port, pathname } = parseHostPort(cfg.url, 8999);
  const server = http.createServer((_, res) => {
    res.writeHead(200);
    res.end('Mock WebSocket Server');
  });
  function encodeFrame(text) {
    const payload = Buffer.from(text, 'utf8');
    const len = payload.length;
    if (len < 126) {
      return Buffer.concat([Buffer.from([0x81, len]), payload]);
    }
    const header = Buffer.alloc(4);
    header[0] = 0x81;
    header[1] = 126;
    header.writeUInt16BE(len, 2);
    return Buffer.concat([header, payload]);
  }
  server.on('upgrade', (req, socket) => {
    const key = req.headers['sec-websocket-key'];
    const accept = crypto.createHash('sha1').update(key + '258EAFA5-E914-47DA-95CA-C5AB0DC85B11').digest('base64');
    socket.write(
      'HTTP/1.1 101 Switching Protocols\r\n' +
      'Upgrade: websocket\r\n' +
      'Connection: Upgrade\r\n' +
      `Sec-WebSocket-Accept: ${accept}\r\n\r\n`
    );
    log(`WS connected: ${req.url}`);
    socket.write(encodeFrame(renderTemplate(cfg.body || '{"hello":"mock-ws"}')));
    const intervalMs = Math.max(200, Number(cfg.timeout) || 0);
    let timer = null;
    if (cfg.timeout) {
      timer = setInterval(() => {
        if (!socket.destroyed) socket.write(encodeFrame(renderTemplate(cfg.body || '{}')));
      }, intervalMs);
    }
    socket.on('data', () => {
      if (!socket.destroyed) socket.write(encodeFrame(renderTemplate(cfg.body || '{}')));
    });
    socket.on('close', () => {
      if (timer) clearInterval(timer);
      log(`WS closed: ${req.url}`);
    });
  });
  server.listen(port, host, () => log(`MOCK_WS listening on ws://${host}:${port}${pathname}`));
} else if (cfg.kind === 'MOCK_DUBBO') {
  const { host, port } = parseHostPort(cfg.url, 20888);
  const server = net.createServer((socket) => {
    socket.on('data', (chunk) => {
      const cmd = chunk.toString('utf8').trim();
      log(`DUBBO invoke: ${cmd}`);
      const resp = renderTemplate(cfg.body || '{}');
      socket.write(`${resp}\r\nelapsed: 1 ms.\r\ndubbo>`);
    });
  });
  server.listen(port, host, () => log(`MOCK_DUBBO listening on dubbo://${host}:${port}`));
} else if (cfg.kind === 'MOCK_FTP' || cfg.kind === 'MOCK_SFTP') {
  const defaultPort = cfg.kind === 'MOCK_FTP' ? 2121 : 2126;
  const { host, port } = parseHostPort(cfg.url, defaultPort);
  const server = net.createServer((socket) => {
    log(`${cfg.kind} client connected`);
    socket.write(`220 OpenIDEA ${cfg.kind} Mock Server Ready\r\n`);
    socket.on('data', (chunk) => {
      const line = chunk.toString('utf8').trim();
      const upper = line.toUpperCase();
      if (upper.startsWith('USER')) socket.write('331 Password required\r\n');
      else if (upper.startsWith('PASS')) socket.write('230 User logged in\r\n');
      else if (upper.startsWith('PWD')) socket.write('257 "/"\r\n');
      else if (upper.startsWith('QUIT')) { socket.write('221 Goodbye\r\n'); socket.end(); }
      else socket.write('200 OK\r\n');
    });
  });
  server.listen(port, host, () => log(`${cfg.kind} listening on ${host}:${port}`));
} else {
  log(`Unknown mock kind: ${cfg.kind}`);
  process.exit(1);
}

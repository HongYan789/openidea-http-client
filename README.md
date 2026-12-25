# HTTP Client Pro (`hongyan.http-client`)

English | [简体中文](README.zh-CN.md)

A full-featured HTTP / WebSocket / Dubbo / Mock Server client plugin for [OpenIDEA](https://github.com/l0ng-ai/openidea), inspired by IntelliJ IDEA's [jufeng98/HttpClient](https://github.com/jufeng98/HttpClient) (built on the OpenIDEA WebAssembly Component Model, API 1.25+ / OpenIDEA 0.1.62+).

## Features

- **Multi-Protocol Execution**:
  - **HTTP/HTTPS**: `GET` / `POST` / `PUT` / `DELETE` / `PATCH` / `HEAD` / `OPTIONS` / `TRACE`, multi-line query parameters, Basic Auth encoding, `application/x-www-form-urlencoded`, `multipart/form-data` file upload, `< ./file` request bodies, `>>` / `>>!` save response to file, `import` & `run #Name` / `run file.http` chained requests.
  - **WebSocket**: `WEBSOCKET ws://` / `wss://` connections with interactive message send/receive.
  - **Dubbo**: Direct `DUBBO dubbo://` and `Registry: zookeeper://` (zero-dependency built-in ZooKeeper Jute binary protocol discovery), supporting both `Interface-Name` (`ArgN-Type` / custom headers) and `Interface` (automatic Java interface overload & parameter-order resolution + `ls -l` JVM class auto-discovery & POJO `"class"` injection), non-blocking execution with instant **Stop**, powered by bundled `scripts/dubbo-invoke.py` (with `scripts/dubbo-invoke.mjs` fallback).
  - **Mock Server**: `MOCK_SERVER` (`@responseStatus`, `@staticFolder`, dynamic template variables), `MOCK_WS`, `MOCK_DUBBO`, `MOCK_FTP`, `MOCK_SFTP`, with live logs and start/stop controls.
- **Cookie Jar**: Automatic `Set-Cookie` parsing, persistence, domain/path matching (`# @no-cookie-jar` opt-out), and visual drawer management.
- **Environments & Built-in Variables**:
  - Auto-discovers `http-client.env.json` & `http-client.private.env.json` (with `$shared`), bidirectional sync with OpenIDEA's native environment switcher (`v0.1.62+`).
  - `@var = value` file variables, go-to-definition (`⌘B`), hover preview, rename, and unresolved variable diagnostics.
  - Dynamic variables: `{{$uuid}}`, `{{$random.uuid}}`, `{{$timestamp}}`, `{{$datetime}}`, `{{$randomInt}}`, `{{$random.alphabetic(n)}}`, `{{$random.alphanumeric(n)}}`, `{{$random.numeric(n)}}`, `{{$random.email}}`, `{{$fileToBase64('path')}}`, `{{$projectRoot}}`, `{{$historyFolder}}`, `{{$env.VAR}}`, etc.
- **JavaScript Pre/Post/Global Scripts**: Built-in pure Rust JS engine for global `<! {% ... %}`, pre-request `< {% ... %}`, and post-response `> {% ... %}` scripts (`client.global`, `client.test`, `client.assert`, `client.log`, `console.log`, `request.*`, `response.*`, `crypto` MD5/SHA1/SHA256/SHA512/HMAC, `jsonPath`, `xpath`, `URLSearchParams`).
- **SpringMVC Integration**: URL & DTO field completion, hover signatures/Javadoc, go-to-definition (`⌘B`), Search Everywhere (`SpringMVC APIs`), and Java/Kotlin gutter icons to generate `.http` requests.
- **3-Column Tool Window & Rich Previews**: Resizable 3-column history/request/response layout, bounded streaming JSON pretty-printer for 1MB+ responses, hidden-by-default `⌘F`/`Ctrl+F` search bars across all 3 panes (with full-body search), non-copyable line numbers, inline Image/HTML/PDF previews, and cURL import/export with environment variable substitution.
- **Internationalization (i18n)**: Defaults to English (including for unconfigured locales) and automatically switches to Simplified Chinese (`locales/zh-CN.json`) when OpenIDEA's UI language is Chinese.

## Permissions & Capabilities

Every capability declared in `plugin.toml` is used strictly for the following purposes:

| Capability | Kind | Why it is needed |
| --- | --- | --- |
| `project.read` | Required | Read `.http`/`.rest` files, `http-client.env.json` / `http-client.private.env.json`, `< ./file` request bodies, and scan Java/Kotlin SpringMVC & Dubbo interfaces. |
| `editor.read` | Required | Inspect the active `.http` editor buffer, cursor position, and selections to run or convert the request at caret. |
| `storage` | Required | Persist Cookie Jar, `client.global` variables, selected environment, and bounded request history. |
| `events` | Required | Subscribe to file open/save, environment change, and WebSocket events. |
| `project.write` | Optional | Save responses to disk (`>>` / `>>!` syntax) and generate `.http` files from SpringMVC endpoints. |
| `editor.write` | Optional | Insert imported cURL requests or generated SpringMVC requests into the active editor. |
| `net:ask` | Optional | Send user-initiated HTTP/HTTPS/WebSocket requests to hosts defined in `.http` files (prompts once per new HTTPS host; choose **Always Allow** to remember permanently). |
| `net.http:localhost`, `net.http:127.0.0.1` | Optional | Send requests to local development servers and local Mock Servers. |
| `clipboard`, `clipboard.read` | Optional | Copy requests as cURL commands and import cURL commands from the clipboard. |
| `process:python3`, `process:node` | Optional | **Only needed for Dubbo / Mock Server (enable just one, e.g. `python3`; not needed for HTTP/WebSocket).** Runs the bundled zero-dependency scripts (`scripts/dubbo-invoke.py` / `.mjs` and `scripts/mock-server.py` / `.mjs`) since WASI plugins cannot open raw TCP sockets/listeners directly. |
| `fs.read:~/Downloads`, `~/Desktop`, `~/Documents` & `scratches` | Optional | Read user-referenced upload files (`< /path/to/file`) and scratch `http-client.env.json` files across macOS, Windows (`~` expands to `%USERPROFILE%`), and Linux. |

## Build & Install

```bash
# Run unit & integration tests (using OpenIDEA SDK MockHost)
cargo test

# Build WebAssembly component for OpenIDEA
cargo build --release --target wasm32-wasip2
mkdir -p dist
cp target/wasm32-wasip2/release/openidea_http_client.wasm dist/plugin.wasm
```

Install in **OpenIDEA**:
- From Marketplace: **Settings › Plugins › Available** → search **HTTP Client Pro** (`hongyan.http-client`).
- From Disk: **Settings › Plugins › Gear icon › Install Plugin from Disk…** and select the `.oiplugin` package.

## Changelog

### v1.2.2
- **Fixed `multipart/form-data` Binary File Upload**:
  - Added full external-file reading support (`project.read` → `.http` sibling path → `host::fs::read_bytes`) so `< /path/to/file` uploads work for both project-relative files and files outside the project (e.g. `~/Downloads/*.xlsx`), returning a clear actionable error instead of silently uploading the literal `< path` string when unreadable.
  - Fixed RFC 7578 multipart framing to strip extra blank lines immediately before `< /path/to/file`, ensuring binary streams (such as `.xlsx` ZIP headers `PK\x03\x04`) start at byte 0 without stray leading `\r\n` bytes.
  - Replaced raw binary garbage in the Request preview pane with clean file-size summaries (e.g. `< /path/to/file.xlsx (9830 bytes)`).
- **Cross-Platform `fs.read` Optional Scopes**: Added optional `fs.read:~/Downloads`, `~/Desktop`, `~/Documents` plus Windows (`~/AppData/Roaming/ai.l0ng.openidea/scratches`) and Linux (`~/.local/share/ai.l0ng.openidea/scratches`) scratches paths.

### v1.2.1
- **Native `.http` Text Editor by Default**: Removed legacy `[[contributes.customEditors]]` override so `.http` / `.rest` files always open directly in OpenIDEA's native text editor with protocol-specific gutter icons (blue HTTP / purple Dubbo `D`) and working `net:ask` host authorization dialogs.
- **Full Internationalization (English Default / Simplified Chinese)**: Added `locales/zh-CN.json` and runtime `host::locale()` support for editor context menus, commands, views, templates, notifications, and the 3-column WebView tool window. Defaults to English for English and any unconfigured locale; switches to Chinese when OpenIDEA is in Chinese.
- **cURL Export Variable Substitution**: Fixed editor context menu **"Convert to cURL and Copy"** (`copy-as-curl`) to resolve active environment variables (`http-client.env.json`, `http-client.private.env.json`, `$shared`), `@file` variables, and global variables before copying.
- **Actionable `net:ask` Permission Hints**: Added clear localized guidance when a host is denied or within OpenIDEA's 30-second cooldown after dismissing/denying a prompt.

### v1.2.0
- **Full Dubbo Protocol Support**: Direct `DUBBO` + zero-dependency ZooKeeper Jute registry discovery (`Registry: zookeeper://...`), `Interface-Name` & `Interface` dual modes (Java overload/parameter-order resolution, wildcard import compatibility, `ls -l` JVM class auto-discovery & POJO `"class"` injection), empty `{}` 0-arg support, pure-ASCII `\uXXXX` argument escaping + UTF-8/GB18030 response decoding, and trailing `//` comment stripping before `###`.
- **Non-blocking Dubbo Execution & Instant Stop**: Dubbo calls run as non-blocking child processes so clicking **Stop** terminates long-running calls immediately.
- **Large Response Protection & Bounded Pretty JSON**: Streaming bounded JSON formatter renders 1MB+ / 100k+ element responses as indented, syntax-highlighted JSON (first 800 lines in `<10ms`, expandable on demand) with lightweight history IPC summaries.
- **3-Pane Hotkey Search & UX Polish**: Hidden-by-default search bars in all 3 panes (`⌘F`/`Ctrl+F` to open, `✕`/`Esc` to close, full-body search), non-copyable CSS `::before` line numbers, and visible error reporting for unresolved variables.

### v1.1.0
- Security hardening for `mock-server.py` / `mock-server.mjs` static file serving (`realpath` root containment checks) and OpenIDEA `v0.1.62+` native bidirectional environment sync.

### v1.0.0
- Initial release of HTTP Client Pro (`hongyan.http-client`).

## License

Apache-2.0 — see [LICENSE](LICENSE).

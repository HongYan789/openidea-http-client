# HTTP Client Pro (`hongyan.http-client`)

A full-featured HTTP / WebSocket / Dubbo / Mock Server client plugin for [OpenIDEA](https://github.com/l0ng-ai/openidea), inspired by IntelliJ IDEA's [jufeng98/HttpClient](https://github.com/jufeng98/HttpClient) (built on the OpenIDEA WebAssembly Component Model, API 1.23+ / OpenIDEA 0.1.60+).

借鉴 IntelliJ IDEA 经典 HTTP 插件 [jufeng98/HttpClient](https://github.com/jufeng98/HttpClient)，为 **OpenIDEA** 实现的全功能 HTTP / WebSocket / Dubbo / Mock Server 客户端插件。

## Features / 功能清单

- **Multi-Protocol Execution / 全协议请求执行**：
  - **HTTP/HTTPS**：`GET` / `POST` / `PUT` / `DELETE` / `PATCH` / `HEAD` / `OPTIONS` / `TRACE`, multi-line query parameters, Basic Auth encoding, `application/x-www-form-urlencoded`, `multipart/form-data` file upload, `< ./file` request bodies, `>>` / `>>!` save response to file, `import` & `run #Name` / `run file.http` chained requests.
  - **WebSocket**：`WEBSOCKET ws://` / `wss://` connections with interactive message send/receive.
  - **Dubbo**：`DUBBO dubbo://` RPC invocation (`Interface` / `Interface-Name` / `Method` / `Version` / `Group` / `Registry` / `Arg0-Type`), powered by zero-dependency bundled `scripts/dubbo-invoke.py` (with `scripts/dubbo-invoke.mjs` fallback).
  - **Mock Server**：`MOCK_SERVER` (`@responseStatus`, `@staticFolder`, dynamic template variables), `MOCK_WS`, `MOCK_DUBBO`, `MOCK_FTP`, `MOCK_SFTP`, with live logs and start/stop controls.
- **Cookie Jar / Cookie 管理**：Automatic `Set-Cookie` parsing, persistence, domain/path matching (`# @no-cookie-jar` opt-out), and visual drawer management.
- **Environments & Built-in Variables / 环境变量与内置变量**：
  - Auto-discovers `http-client.env.json` & `http-client.private.env.json` (with `$shared`), quick switching from status bar and tool window.
  - `@var = value` file variables, go-to-definition (`⌘B`), hover preview, rename, and unresolved variable diagnostics.
  - Dynamic variables: `{{$uuid}}`, `{{$random.uuid}}`, `{{$timestamp}}`, `{{$datetime}}`, `{{$randomInt}}`, `{{$random.alphabetic(n)}}`, `{{$random.alphanumeric(n)}}`, `{{$random.numeric(n)}}`, `{{$random.email}}`, `{{$fileToBase64('path')}}`, `{{$projectRoot}}`, `{{$historyFolder}}`, `{{$env.VAR}}`, etc.
- **JavaScript Pre/Post/Global Scripts / JS 处理器**：Built-in pure Rust JS engine for global `<! {% ... %}`, pre-request `< {% ... %}`, and post-response `> {% ... %}` scripts (`client.global`, `client.test`, `client.assert`, `client.log`, `console.log`, `request.*`, `response.*`, `crypto` MD5/SHA1/SHA256/SHA512/HMAC, `jsonPath`, `xpath`, `URLSearchParams`).
- **SpringMVC Integration / SpringMVC 深度集成**：URL & DTO field completion, hover signatures/Javadoc, go-to-definition (`⌘B`), Search Everywhere (`SpringMVC APIs`), and Java/Kotlin gutter icons to generate `.http` requests.
- **3-Column Tool Window & Rich Previews / 三栏工具窗口与富预览**：Resizable 3-column history/request/response layout, JSON/XML pretty-print, collapsible headers, inline Image/HTML/PDF previews, and cURL import/export.

## Permissions & Capabilities / 权限说明

Every capability declared in `plugin.toml` is used strictly for the following purposes:

| Capability | Kind | Why it is needed |
| --- | --- | --- |
| `project.read` | Required | Read `.http`/`.rest` files, `http-client.env.json` / `http-client.private.env.json`, `< ./file` request bodies, and scan Java/Kotlin SpringMVC controllers for navigation/completion. |
| `editor.read` | Required | Inspect the active `.http` editor buffer, cursor position, and selections to run the request at caret. |
| `storage` | Required | Persist Cookie Jar, `client.global` variables, selected environment, and request history. |
| `events` | Required | Subscribe to file open/save and WebSocket events to keep environment variables and SpringMVC endpoints fresh. |
| `project.write` | Optional | Save responses to disk (`>>` / `>>!` syntax) and generate `.http` files from SpringMVC endpoints. |
| `editor.write` | Optional | Insert imported cURL requests or generated SpringMVC requests into the active editor. |
| `net:ask` | Optional | Send user-initiated HTTP/HTTPS/WebSocket requests to hosts defined in `.http` files (prompting the user per host). |
| `net.http:localhost`, `net.http:127.0.0.1` | Optional | Send requests to local development servers and local Mock Servers. |
| `clipboard`, `clipboard.read` | Optional | Copy requests as cURL commands and import cURL commands from the clipboard. |
| `process:python3`, `process:node` | Optional | Run the bundled open-source helper scripts (`scripts/dubbo-invoke.py` / `.mjs` and `scripts/mock-server.py` / `.mjs`) for raw-TCP Dubbo RPC invocation and local Mock Servers, since WASI sandboxed plugins cannot open raw TCP sockets/listeners directly. |
| `fs.read:~/Library/Application Support/ai.l0ng.openidea/scratches` | Optional | Read `http-client.env.json` / `http-client.private.env.json` placed alongside scratch `.http` files in OpenIDEA's macOS scratches directory. |

## Build & Install / 构建与安装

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
- From Disk: **Settings › Plugins › Gear icon › Install Plugin from Disk…** and select the `.oiplugin` package or repository folder.

## License

Apache-2.0 — see [LICENSE](LICENSE).

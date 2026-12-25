# HTTP Client Pro (`hongyan.http-client`)

[English](README.md) | 简体中文

借鉴 IntelliJ IDEA 经典 HTTP 插件 [jufeng98/HttpClient](https://github.com/jufeng98/HttpClient)，为 [OpenIDEA](https://github.com/l0ng-ai/openidea) 实现的全功能 HTTP / WebSocket / Dubbo / Mock Server 客户端插件（基于 OpenIDEA WebAssembly Component Model，支持 API 1.25+ / OpenIDEA 0.1.62+）。

## 核心功能

- **全协议请求执行**：
  - **HTTP/HTTPS**：支持 `GET` / `POST` / `PUT` / `DELETE` / `PATCH` / `HEAD` / `OPTIONS` / `TRACE`、多行 Query 参数、Basic Auth 自动编码、`application/x-www-form-urlencoded`、`multipart/form-data` 文件上传、`< ./file` 请求体、`>>` / `>>!` 响应落盘、`import` 与 `run #Name` / `run file.http` 链式执行。
  - **WebSocket**：支持 `WEBSOCKET ws://` / `wss://` 实时交互收发消息。
  - **Dubbo**：支持直连 `DUBBO dubbo://` 与 `Registry: zookeeper://`（内置零依赖 ZooKeeper Jute 二进制协议发现 provider）；完整兼容 `Interface-Name`（`ArgN-Type` / 自定义头映射）与 `Interface`（自动解析项目 Java 接口方法重载与参数顺序 + `ls -l` 自动探测 JVM 类名并注入 POJO `"class"`）；支持非阻塞执行与一键 **「■ 停止」**，由内置脚本 `scripts/dubbo-invoke.py`（`scripts/dubbo-invoke.mjs` 兜底）驱动。
  - **Mock Server**：支持 `MOCK_SERVER`（`@responseStatus`、`@staticFolder`、动态模板变量）、`MOCK_WS`、`MOCK_DUBBO`、`MOCK_FTP`、`MOCK_SFTP`，提供实时日志与一键启停。
- **Cookie 管理**：自动解析与持久化 `Set-Cookie`、按域名/路径自动携带（支持 `# @no-cookie-jar` 禁用）与可视化抽屉管理。
- **多环境变量与内置动态变量**：
  - 自动发现 `http-client.env.json` 与 `http-client.private.env.json`（含 `$shared`），并与 OpenIDEA 原生运行环境选择器双向联动（`v0.1.62+`）。
  - 支持 `@var = value` 文件变量、跳转到定义（`⌘B`）、悬浮预览、重命名与未定义变量诊断。
  - 支持 `{{$uuid}}`、`{{$timestamp}}`、`{{$datetime}}`、`{{$randomInt}}`、`{{$random.email}}`、`{{$fileToBase64('path')}}`、`{{$projectRoot}}`、`{{$env.VAR}}` 等丰富动态变量。
- **JS 前置 / 后置 / 全局脚本引擎**：内置纯 Rust JS 运行时，支持全局 `<! {% ... %}`、前置 `< {% ... %}`、后置 `> {% ... %}` 脚本（`client.global`、`client.test`、`client.assert`、`client.log`、`request.*`、`response.*`、`crypto` MD5/SHA/HMAC、`jsonPath`、`xpath`、`URLSearchParams`）。
- **SpringMVC 深度集成**：URL 与 DTO 字段补全、方法签名与 Javadoc 悬浮提示、跳转定义（`⌘B`）、全局搜索（`SpringMVC 接口`）以及 Java/Kotlin 左侧快捷图标一键生成 `.http` 请求。
- **三栏工具窗口与富媒体预览**：可拖拽三栏历史/请求/响应布局、大响应流式有界 JSON 格式化高亮（1MB+ 响应 `<10ms` 渲染不卡顿）、三栏独立 `⌘F`/`Ctrl+F` 快捷键搜索与全文检索、划选复制不带行号、图片/HTML/PDF 预览以及自动替换环境变量的 cURL 导入导出。
- **国际化（i18n）**：默认英文（未配置语言自动回退英文），OpenIDEA 切换为中文时自动切换为中文（涵盖右键快捷菜单、命令面板、工具窗口及提示信息）。

## 权限说明

`plugin.toml` 中声明的每项权限仅用于以下明确用途：

| 权限 | 类型 | 用途说明 |
| --- | --- | --- |
| `project.read` | 必需 | 读取 `.http`/`.rest` 文件、`http-client.env.json` / `http-client.private.env.json`、`< ./file` 请求体，以及扫描项目 Java/Kotlin SpringMVC 与 Dubbo 接口。 |
| `editor.read` | 必需 | 读取当前打开的 `.http` 编辑器内容与光标位置，用于执行光标处请求或转换为 cURL。 |
| `storage` | 必需 | 持久化 Cookie Jar、`client.global` 全局变量、当前运行环境与轻量历史记录。 |
| `events` | 必需 | 监听文件打开/保存、运行环境切换与 WebSocket 事件。 |
| `project.write` | 可选 | 将响应内容写入文件（`>>` / `>>!` 语法）以及从 SpringMVC 接口生成 `.http` 文件。 |
| `editor.write` | 可选 | 将导入的 cURL 或生成的 SpringMVC 请求插入当前编辑器。 |
| `net:ask` | 可选 | 向 `.http` 中用户主动发起的 HTTPS 域名发送请求（每个新域名首次访问时弹窗询问，选择「始终允许」后永久记住，切换环境无需重复授权）。 |
| `net.http:localhost`、`net.http:127.0.0.1` | 可选 | 访问本地开发服务与本地 Mock Server。 |
| `clipboard`、`clipboard.read` | 可选 | 复制请求为 cURL 命令以及从剪贴板导入 cURL。 |
| `process:python3`、`process:node` | 可选 | **仅 Dubbo / Mock Server 需要（二选一即可，macOS 推荐只开 `python3`；纯 HTTP/WebSocket 用户可全部关闭）。** 因 WASI 插件无法直接发起原始 TCP 连接或监听本地端口，用于运行随插件自带的零依赖开源脚本。 |
| `fs.read:~/Downloads`、`~/Desktop`、`~/Documents` 及各平台 `scratches` | 可选 | 跨平台读取用户主动指定的上传文件（`< /path/to/file`）与临时目录环境配置（macOS / Linux 展开 `$HOME`，Windows 展开 `%USERPROFILE%`）。 |

## 构建与安装

```bash
# 运行单元测试与集成测试（基于 OpenIDEA SDK MockHost）
cargo test

# 编译 OpenIDEA WebAssembly 组件
cargo build --release --target wasm32-wasip2
mkdir -p dist
cp target/wasm32-wasip2/release/openidea_http_client.wasm dist/plugin.wasm
```

在 **OpenIDEA** 中安装：
- 插件中心安装：**设置 › 插件 › 插件市场** → 搜索 **HTTP Client Pro**（`hongyan.http-client`）。
- 本地安装：**设置 › 插件 › 右上角齿轮 › 从磁盘安装插件…**，选择 `.oiplugin` 安装包即可。

## 更新日志

### v1.2.2
- **修复 `multipart/form-data` 二进制文件上传（如 Excel `.xlsx` 导入）**：
  - 完善 `< /path/to/file` 文件读取链路（依次支持项目内相对路径、`.http` 同级路径以及 `host::fs::read_bytes` 项目外路径），读取失败或未授权时明确报错提示，不再静默发送 `< 路径` 纯文本。
  - 修复 RFC 7578 multipart 边界分隔逻辑，自动忽略 `< /path` 前多余空行，避免向 `.xlsx` 等二进制流开头误拼 `\r\n` 导致文件头（`PK\x03\x04`）损坏无法解析。
  - 请求预览栏不再展示二进制乱码，改为清晰的 `< 文件路径 (N bytes)` 摘要。
- **跨平台 `fs.read` 目录补齐**：新增可选权限 `fs.read:~/Downloads`、`~/Desktop`、`~/Documents`，并补齐 Windows（`~/AppData/Roaming/ai.l0ng.openidea/scratches`）与 Linux（`~/.local/share/ai.l0ng.openidea/scratches`）临时目录支持。

### v1.2.1
- **默认使用原生 `.http` 文本编辑器打开**：移除历史遗留的 `[[contributes.customEditors]]` 默认接管配置，重装后打开 `.http`/`.rest` 文件直接进入原生文本编辑器，正常显示蓝色 HTTP / 紫色 `D` Dubbo 自定义图标并正常触发 `net:ask` 域名授权弹窗。
- **全面接入 OpenIDEA 国际化（默认英文 / 自动切换中文）**：新增 `locales/zh-CN.json` 并接入运行时 `host::locale()`，覆盖鼠标右键菜单、命令面板、工具窗口、模板与三栏界面；默认英文（未配置语言自动回退英文），OpenIDEA 切换为中文时自动展示中文。
- **右键「转换为 cURL 并复制」支持环境变量替换**：修复 `copy-as-curl` 未替换环境变量的问题，现自动按当前激活环境替换公共/私有环境文件、`$shared`、文件 `@var` 变量及全局变量后再复制。
- **优化 `net:ask` 未授权提示**：遇到域名未授权错误时自动附带中/英文恢复指引（误点拒绝后等待 30 秒从 `.http` 编辑器重新触发即可再次弹窗授权）。

### v1.2.0
- **完整对齐 Dubbo 调用能力**：支持直连 `DUBBO` 与零依赖 ZooKeeper 注册中心发现、`Interface-Name` 与 `Interface` 双模式（自动解析项目 Java 重载与参数顺序、兼容通配符 import、`ls -l` 自动探测 JVM 类名并注入 POJO `"class"`）；修复空入参 `{}`、中文参数编码（纯 ASCII `\uXXXX` 转义 + UTF-8/GB18030 解码）及尾部 `//` 注释误并入请求体问题。
- **非阻塞 Dubbo 执行与即时停止**：Dubbo 改为非阻塞子进程，运行中点击工具栏 **「■ 停止」** 可立刻中止。
- **大响应防假死与流式格式化 JSON**：支持 1MB+ / 10 万+ 元素超大响应以缩进高亮 JSON 秒开（默认前 800 行，支持按需展开）与历史列表轻量 IPC 传输。
- **三栏独立快捷键搜索与体验优化**：三栏默认隐藏搜索框，任意位置按 **`⌘F` / `Ctrl+F`** 呼出、**`✕` / `Esc`** 关闭并支持大响应全文检索；划选复制不再带入行号；修复混合 `.http` 文件中 HTTP 未解析变量静默失败问题。

### v1.1.0
- 修复 `mock-server.py` / `mock-server.mjs` 静态目录路径穿越安全问题，并接入 OpenIDEA `v0.1.62+` 原生环境双向联动。

### v1.0.0
- HTTP Client Pro（`hongyan.http-client`）首个正式版本发布。

## 开源协议

Apache-2.0 — 详见 [LICENSE](LICENSE)。

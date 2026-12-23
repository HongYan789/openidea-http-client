pub mod cookies;
pub mod curl;
pub mod env;
pub mod executor;
pub mod headers_doc;
pub mod js_engine;
pub mod model;
pub mod parser;
pub mod providers;
pub mod spring_scanner;
pub mod variables;

use crate::cookies::CookieJar;
use crate::curl::{curl_to_http, request_to_curl};
use crate::env::LoadedEnvironments;
use crate::executor::{
    ActiveDubbo, ExecutionOutcome, cancelled_dubbo_record, connect_websocket,
    execute_request_nonblocking, finish_dubbo_output, load_environments, resolve_run_targets,
    start_mock_server,
};
use crate::model::*;
use crate::parser::{parse_http_document, request_at_line};
use crate::providers::refresh_env_cache;
use crate::spring_scanner::{generate_http_for_endpoint, scan_source_file};
use crate::variables::current_millis;
use openidea_plugin::host::{self, Project, WebSocket};
use openidea_plugin::views::{Body, View, ViewEvent, Viewport, Views};
use openidea_plugin::{
    Context, Error, Event, EventKind, Invocation, NotificationLevel, PickItem, Plugin, Range,
    StatusItem, StatusMenuEntry, TextEdit, TextQuery, register_plugin,
};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

const STORAGE_COOKIES: &str = "cookies_v1";
const STORAGE_GLOBALS: &str = "global_vars_v1";
const STORAGE_ACTIVE_ENV: &str = "active_env_v1";
const STORAGE_HISTORY: &str = "history_v1";
const VIEW_ID: &str = "http-client";
const EDITOR_VIEW_ID: &str = "http-editor";
const MAX_MEMORY_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_STORAGE_BODY_BYTES: usize = 64 * 1024;

fn is_zh_locale() -> bool {
    host::locale().to_ascii_lowercase().starts_with("zh")
}

fn enrich_error_message(raw: &str) -> String {
    if raw.contains("is not granted") && raw.contains("net:") {
        let host_name = raw
            .split("net:")
            .nth(1)
            .and_then(|s| s.split_whitespace().next())
            .unwrap_or("target host");
        if is_zh_locale() {
            return format!(
                "{raw}\n\n提示：域名 {host_name} 尚未授权。\n\
                 1) 若此前点击了「拒绝」或关闭了弹窗，OpenIDEA 会有 30 秒冷却期，请等待 30 秒后在 .http 编辑器中点击请求左侧运行图标（或按 ⌘⌥R），在弹出的权限框中选择「Always Allow / 始终允许」即可永久放行。\n\
                 2) 注意：底部面板的「重新运行」按钮受宿主限制无法弹出授权框，首次访问新域名请从 .http 编辑器触发。"
            );
        } else {
            return format!(
                "{raw}\n\nTip: Host {host_name} has not been granted access yet.\n\
                 1) If you previously clicked Deny or dismissed the prompt, OpenIDEA enforces a 30-second cooldown. Wait 30 seconds, then trigger the request from the .http editor gutter icon (or ⌘⌥R) and choose \"Always Allow\".\n\
                 2) Note: The bottom panel \"Rerun\" button cannot trigger the net:ask prompt — approve new hosts from the .http editor first."
            );
        }
    }
    raw.to_string()
}

fn truncate_utf8_in_place(s: &mut String, max_bytes: usize, suffix: &str) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
    s.push_str(suffix);
}

fn truncate_record_body(rec: &mut HttpResponseRecord, max_bytes: usize) {
    if let Some(body) = rec.body_text.as_mut() {
        truncate_utf8_in_place(
            body,
            max_bytes,
            "\n... [truncated]",
        );
    }
    if let Some(b64) = rec.body_base64.as_ref() {
        if b64.len() > max_bytes {
            rec.body_base64 = None;
        }
    }
}

const DUBBO_SCRIPT_JS: &str = include_str!("../scripts/dubbo-invoke.mjs");
const MOCK_SCRIPT_JS: &str = include_str!("../scripts/mock-server.mjs");
const DUBBO_SCRIPT_PY: &str = include_str!("../scripts/dubbo-invoke.py");
const MOCK_SCRIPT_PY: &str = include_str!("../scripts/mock-server.py");

pub struct ActiveMock {
    pub info: MockServerInfo,
    pub child: host::Child,
}

#[derive(Default)]
pub struct HttpClientPlugin {
    pub project_root: String,
    pub active_env: Option<String>,
    pub global_vars: HashMap<String, String>,
    pub cookie_jar: CookieJar,
    pub history: Vec<HttpResponseRecord>,
    pub latest_response: Option<HttpResponseRecord>,
    pub cached_envs: LoadedEnvironments,
    pub cached_env_vars: HashMap<String, String>,
    pub api_index: ProjectApiIndex,
    pub api_index_loaded: bool,
    pub ws_conn: Option<WebSocket>,
    pub ws_url: Option<String>,
    pub ws_messages: Vec<WsMessage>,
    pub mock_servers: Vec<ActiveMock>,
    pub active_dubbo: Option<ActiveDubbo>,
    pub last_http_file_path: Option<String>,
    pub last_executed: Option<(HttpDocument, HttpRequestBlock, String)>,
    pub executed_specs: HashMap<String, (HttpDocument, HttpRequestBlock, String)>,
    doc_cache: Option<(String, u64, Rc<HttpDocument>)>,
}

impl HttpClientPlugin {
    fn load_persisted_state(&mut self) {
        if let Ok(Some(raw)) = host::storage::get(STORAGE_COOKIES) {
            self.cookie_jar = CookieJar::from_json(&raw);
        }
        if let Ok(Some(raw)) = host::storage::get(STORAGE_GLOBALS) {
            self.global_vars = serde_json::from_str(&raw).unwrap_or_default();
        }
        if let Ok(Some(env)) = host::storage::get(STORAGE_ACTIVE_ENV) {
            if !env.is_empty() {
                self.active_env = Some(env);
            }
        }
        if let Ok(Some(raw)) = host::storage::get(STORAGE_HISTORY) {
            let mut loaded: Vec<HttpResponseRecord> =
                serde_json::from_str(&raw).unwrap_or_default();
            for rec in &mut loaded {
                truncate_record_body(rec, MAX_STORAGE_BODY_BYTES);
            }
            loaded.truncate(30);
            self.history = loaded;
            self.latest_response = self.history.first().cloned();
        }
    }

    fn save_persisted_state(&self) {
        let _ = host::storage::set(STORAGE_COOKIES, &self.cookie_jar.to_json());
        if let Ok(g) = serde_json::to_string(&self.global_vars) {
            let _ = host::storage::set(STORAGE_GLOBALS, &g);
        }
        let _ = host::storage::set(
            STORAGE_ACTIVE_ENV,
            self.active_env.as_deref().unwrap_or(""),
        );
        // Keep last 30 history entries with bounded bodies so storage never bloats or stalls IPC
        let trimmed: Vec<HttpResponseRecord> = self
            .history
            .iter()
            .take(30)
            .map(|r| {
                let mut copy = r.clone();
                truncate_record_body(&mut copy, MAX_STORAGE_BODY_BYTES);
                copy
            })
            .collect();
        if let Ok(h) = serde_json::to_string(&trimmed) {
            let _ = host::storage::set(STORAGE_HISTORY, &h);
        }
    }

    fn stage_helper_scripts(&self) {
        if let Ok(dir) = host::fs::plugin_dir() {
            let base = dir.trim_end_matches('/');
            let _ = host::fs::write_file(&format!("{base}/dubbo-invoke.mjs"), DUBBO_SCRIPT_JS);
            let _ = host::fs::write_file(&format!("{base}/mock-server.mjs"), MOCK_SCRIPT_JS);
            let _ = host::fs::write_file(&format!("{base}/dubbo-invoke.py"), DUBBO_SCRIPT_PY);
            let _ = host::fs::write_file(&format!("{base}/mock-server.py"), MOCK_SCRIPT_PY);
        }
    }

    pub fn parse_cached(&mut self, path: &str, version: u64, text: &str) -> Rc<HttpDocument> {
        if let Some((cached_path, cached_ver, doc)) = &self.doc_cache {
            if cached_path == path && *cached_ver == version {
                return Rc::clone(doc);
            }
        }
        let parsed = Rc::new(parse_http_document(text));
        self.doc_cache = Some((path.to_string(), version, Rc::clone(&parsed)));
        parsed
    }

    pub fn update_status_bar(&self) {
        let label = match &self.active_env {
            Some(e) => format!("HTTP Env: {e}"),
            None => "HTTP Env: none".to_string(),
        };
        let item = StatusItem {
            text: label,
            tooltip: Some("点击切换 OpenIDEA HTTP Client 运行环境 (⌘⌥E)".to_string()),
            command: Some("switch-env".to_string()),
        };
        if !self.cached_envs.env_names.is_empty() {
            let mut menu = vec![StatusMenuEntry::Header("切换 HTTP Client 运行环境".to_string())];
            for name in &self.cached_envs.env_names {
                let is_cur = self.active_env.as_deref() == Some(name.as_str());
                let lbl = if is_cur { format!("✓ {name}") } else { name.clone() };
                menu.push(
                    StatusMenuEntry::action(lbl, "switch-env").with_argument(name.clone()),
                );
            }
            menu.push(StatusMenuEntry::Separator);
            menu.push(
                StatusMenuEntry::action("无环境 (仅文件变量)", "switch-env").with_argument(""),
            );
            if host::set_status_item_menu("http-env", &item, &menu).is_ok() {
                return;
            }
        }
        host::set_status_item("http-env", &item);
    }

    pub fn refresh_project_index(&mut self, proj: &Project) {
        if let Ok(root) = proj.root() {
            self.project_root = root;
        }
        let mut idx = ProjectApiIndex::default();
        const MAX_FILE_BYTES: usize = 128 * 1024;

        // 1. Use host-side native search (zero WASM fuel) to find SpringMVC controllers only.
        let mut candidate_files: BTreeSet<String> = BTreeSet::new();
        let mapping_query = TextQuery {
            pattern: "Mapping(".to_string(),
            regex: false,
            case_sensitive: true,
            whole_word: false,
            include: vec!["**/*.java".into(), "**/*.kt".into()],
            exclude: vec!["**/target/**".into(), "**/build/**".into(), "**/node_modules/**".into()],
        };
        if let Ok(res) = proj.search_text(&mapping_query, 300) {
            for m in res.matches {
                candidate_files.insert(m.location.path);
                if candidate_files.len() >= 80 {
                    break;
                }
            }
        }

        // 2. Also find Dubbo interfaces via native host-side search (capped at 40 files).
        let dubbo_query = TextQuery {
            pattern: "Dubbo".to_string(),
            regex: false,
            case_sensitive: true,
            whole_word: false,
            include: vec!["**/*.java".into(), "**/*.kt".into()],
            exclude: vec!["**/target/**".into(), "**/build/**".into()],
        };
        if let Ok(res) = proj.search_text(&dubbo_query, 150) {
            for m in res.matches {
                candidate_files.insert(m.location.path);
                if candidate_files.len() >= 120 {
                    break;
                }
            }
        }

        // Scan discovered controller & dubbo files (fast OnceLock regexes, bounded total size).
        for f in &candidate_files {
            if let Ok(content) = proj.read_file(f) {
                if content.len() <= MAX_FILE_BYTES {
                    scan_source_file(f, &content, &mut idx);
                }
            }
        }

        // 3. Only scan DTO/Bean classes actually referenced by discovered SpringMVC endpoints.
        let mut dto_names: BTreeSet<String> = BTreeSet::new();
        for ep in &idx.endpoints {
            if let Some(t) = &ep.request_body_type {
                if !idx.beans.contains_key(t) {
                    dto_names.insert(t.clone());
                }
            }
            if let Some(t) = &ep.return_type {
                if !idx.beans.contains_key(t) {
                    dto_names.insert(t.clone());
                }
            }
        }
        for dto in dto_names.into_iter().take(60) {
            if dto.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                if let Ok(files) = proj.find_files(&format!("**/{dto}.java"), 2) {
                    for f in files {
                        if let Ok(content) = proj.read_file(&f) {
                            if content.len() <= MAX_FILE_BYTES {
                                scan_source_file(&f, &content, &mut idx);
                            }
                        }
                    }
                }
            }
        }

        self.api_index = idx;
        self.api_index_loaded = true;
    }

    pub fn ensure_active_env(&mut self, envs: &LoadedEnvironments) {
        let valid = self
            .active_env
            .as_deref()
            .is_some_and(|cur| envs.env_names.iter().any(|n| n == cur));
        if !valid && !envs.env_names.is_empty() {
            let preferred = ["dev", "local", "test"]
                .iter()
                .find_map(|p| envs.env_names.iter().find(|n| n.eq_ignore_ascii_case(p)).cloned())
                .unwrap_or_else(|| envs.env_names[0].clone());
            self.active_env = Some(preferred);
            self.update_status_bar();
        }
    }

    fn resolve_active_http_path(&self) -> String {
        if let Ok(eds) = host::open_editors() {
            if let Some(active) = eds.into_iter().find(|e| e.active) {
                if !active.path.is_empty() {
                    return active.path;
                }
            }
        }
        self.last_http_file_path
            .clone()
            .unwrap_or_else(|| "request.http".to_string())
    }

    fn push_state_to_webview(&self) {
        // Only send lightweight metadata for the sidebar history list; full body is sent solely
        // in `latestResponse` (the active/selected record) to prevent multi-MB IPC stalls.
        let history_summaries: Vec<serde_json::Value> = self
            .history
            .iter()
            .take(30)
            .map(|h| {
                serde_json::json!({
                    "id": h.id,
                    "timestamp_ms": h.timestamp_ms,
                    "request_title": h.request_title,
                    "protocol": h.protocol,
                    "method": h.method,
                    "url": h.url,
                    "status": h.status,
                    "status_text": h.status_text,
                    "elapsed_ms": h.elapsed_ms,
                    "size_bytes": h.size_bytes,
                    "preview_kind": h.preview_kind,
                    "error": h.error,
                })
            })
            .collect();
        let running_info = self.active_dubbo.as_ref().map(|a| {
            serde_json::json!({
                "title": a.req.display_title(),
                "url": a.resolved_url,
                "method": format!("{}#{}", a.interface_name, a.method),
                "headers": a.resolved_headers,
                "body": a.body_display,
                "startMs": a.start_ms,
                "elapsedMs": current_millis().saturating_sub(a.start_ms),
            })
        });
        let payload = serde_json::json!({
            "type": "state",
            "locale": host::locale(),
            "activeEnv": self.active_env,
            "envNames": self.cached_envs.env_names,
            "envVars": self.cached_env_vars,
            "globalVars": self.global_vars,
            "running": self.active_dubbo.is_some(),
            "runningInfo": running_info,
            "latestResponse": self.latest_response,
            "history": history_summaries,
            "cookies": self.cookie_jar.entries,
            "ws": {
                "connected": self.ws_conn.is_some(),
                "url": self.ws_url,
                "messages": self.ws_messages,
            },
            "mocks": self.mock_servers.iter().map(|m| &m.info).collect::<Vec<_>>(),
            "endpointsCount": self.api_index.endpoints.len(),
        });
        let _ = host::post_view_message(VIEW_ID, &payload.to_string());
    }

    fn run_single_block(
        &mut self,
        doc: &HttpDocument,
        req: &HttpRequestBlock,
        file_path: &str,
        project: Option<&Project>,
    ) -> Result<(), Error> {
        match &req.kind {
            RequestKind::WebSocket => {
                let proj = project.ok_or_else(|| {
                    Error::Failed("WebSocket requires an open project".to_string())
                })?;
                let headers: Vec<(String, String)> = req
                    .headers
                    .iter()
                    .map(|h| (h.name.clone(), h.value.clone()))
                    .collect();
                let ws = connect_websocket(proj, &req.url, headers)?;
                self.ws_conn = Some(ws);
                self.ws_url = Some(req.url.clone());
                self.ws_messages.push(WsMessage {
                    direction: "sys".to_string(),
                    text: format!("Connected to {}", req.url),
                    timestamp_ms: current_millis(),
                });
                let _ = host::reveal_view(VIEW_ID);
                self.push_state_to_webview();
                Ok(())
            }
            RequestKind::MockServer
            | RequestKind::MockWs
            | RequestKind::MockDubbo
            | RequestKind::MockFtp
            | RequestKind::MockSftp => {
                self.stage_helper_scripts();
                let child = start_mock_server(req, project)?;
                let id = format!("mock-{}", current_millis());
                self.mock_servers.push(ActiveMock {
                    info: MockServerInfo {
                        id,
                        kind: req.method.clone(),
                        url: req.url.clone(),
                        status: "Running".to_string(),
                        logs: vec![format!("Started {} at {}", req.method, req.url)],
                    },
                    child,
                });
                host::notify(
                    NotificationLevel::Info,
                    "Mock Server Started",
                    &format!("{} listening at {}", req.method, req.url),
                );
                let _ = host::reveal_view(VIEW_ID);
                self.push_state_to_webview();
                Ok(())
            }
            RequestKind::RunRequest(_) | RequestKind::RunFile(_) => {
                let targets = resolve_run_targets(doc, req, file_path, project);
                if targets.is_empty() {
                    return Err(Error::NotFound(format!("Target not found: {}", req.url)));
                }
                for (t_doc, t_req, t_path) in targets {
                    self.run_single_block(&t_doc, &t_req, &t_path, project)?;
                }
                Ok(())
            }
            RequestKind::Http | RequestKind::Dubbo => {
                if req.kind == RequestKind::Dubbo {
                    self.stage_helper_scripts();
                    if let Some(prev) = self.active_dubbo.take() {
                        let _ = prev.child.kill();
                    }
                }
                self.last_executed = Some((doc.clone(), req.clone(), file_path.to_string()));
                let _task = host::begin_task(&format!("Running {}", req.display_title()), true);
                match execute_request_nonblocking(
                    doc,
                    req,
                    file_path,
                    project,
                    self.active_env.as_deref(),
                    &mut self.global_vars,
                    &mut self.cookie_jar,
                ) {
                    Ok(ExecutionOutcome::RunningDubbo(active)) => {
                        self.active_dubbo = Some(active);
                        let _ = host::reveal_view(VIEW_ID);
                        self.push_state_to_webview();
                        Ok(())
                    }
                    Ok(ExecutionOutcome::Completed(rec)) => {
                        self.record_completed_response(
                            rec,
                            doc.clone(),
                            req.clone(),
                            file_path.to_string(),
                        );
                        Ok(())
                    }
                    Err(e) => {
                        let err_msg = enrich_error_message(&e.to_string());
                        let now = current_millis();
                        let rec = HttpResponseRecord {
                            id: format!("req-{now}"),
                            timestamp_ms: now,
                            request_title: req.display_title(),
                            protocol: if req.kind == RequestKind::Dubbo {
                                "DUBBO".to_string()
                            } else {
                                "HTTP".to_string()
                            },
                            method: req.method.clone(),
                            url: req.url.clone(),
                            request_headers: req
                                .headers
                                .iter()
                                .map(|h| (h.name.clone(), h.value.clone()))
                                .collect(),
                            request_body: req.body.clone(),
                            raw_url: Some(req.url.clone()),
                            raw_headers: req
                                .headers
                                .iter()
                                .map(|h| (h.name.clone(), h.value.clone()))
                                .collect(),
                            raw_body: req.body.clone(),
                            source_file: Some(file_path.to_string()),
                            status: 0,
                            status_text: "Error".to_string(),
                            elapsed_ms: 0,
                            size_bytes: err_msg.len(),
                            headers: Vec::new(),
                            body_text: Some(err_msg.clone()),
                            body_base64: None,
                            content_type: "text/plain".to_string(),
                            preview_kind: "text".to_string(),
                            tests: Vec::new(),
                            logs: vec![err_msg.clone()],
                            saved_file: None,
                            error: Some(err_msg),
                        };
                        self.record_completed_response(
                            rec,
                            doc.clone(),
                            req.clone(),
                            file_path.to_string(),
                        );
                        Ok(())
                    }
                }
            }
        }
    }

    fn record_completed_response(
        &mut self,
        mut rec: HttpResponseRecord,
        doc: HttpDocument,
        req: HttpRequestBlock,
        file_path: String,
    ) {
        if let Some(err) = rec.error.take() {
            let enriched = enrich_error_message(&err);
            if rec.body_text.as_deref() == Some(err.as_str()) {
                rec.body_text = Some(enriched.clone());
            }
            rec.error = Some(enriched);
        }
        truncate_record_body(&mut rec, MAX_MEMORY_BODY_BYTES);
        self.executed_specs.insert(rec.id.clone(), (doc, req, file_path));
        self.latest_response = Some(rec.clone());
        self.history.insert(0, rec.clone());
        if self.history.len() > 50 {
            self.history.truncate(50);
        }
        self.save_persisted_state();
        let _ = host::reveal_view(VIEW_ID);
        self.push_state_to_webview();
        if let Some(err) = &rec.error {
            host::notify(NotificationLevel::Error, &rec.request_title, err);
        }
    }

    fn poll_active_dubbo(&mut self) {
        let Some(active) = self.active_dubbo.as_mut() else {
            return;
        };
        match active.child.poll(262_144) {
            Ok(chunk) => {
                if !chunk.stdout.is_empty() {
                    active.stdout_buf.push_str(&chunk.stdout);
                }
                if !chunk.stderr.is_empty() {
                    active.stderr_buf.push_str(&chunk.stderr);
                }
                if chunk.status.is_some() {
                    let active = self.active_dubbo.take().unwrap();
                    let rec = finish_dubbo_output(&active);
                    self.record_completed_response(rec, active.doc, active.req, active.file_path);
                } else if current_millis().saturating_sub(active.start_ms)
                    > (active.timeout_ms as u64 + 5_000)
                {
                    let active = self.active_dubbo.take().unwrap();
                    let _ = active.child.kill();
                    let rec = cancelled_dubbo_record(
                        &active,
                        &format!("Dubbo 请求超时（>{}ms）", active.timeout_ms),
                    );
                    self.record_completed_response(rec, active.doc, active.req, active.file_path);
                }
            }
            Err(err) => {
                let active = self.active_dubbo.take().unwrap();
                let _ = active.child.kill();
                let rec = cancelled_dubbo_record(&active, &format!("Dubbo 进程读取异常: {err}"));
                self.record_completed_response(rec, active.doc, active.req, active.file_path);
            }
        }
    }

    fn poll_mock_logs(&mut self) {
        for m in &mut self.mock_servers {
            if let Ok(chunk) = m.child.poll(4096) {
                if !chunk.stdout.is_empty() {
                    for line in chunk.stdout.lines() {
                        m.info.logs.push(line.to_string());
                    }
                }
                if !chunk.stderr.is_empty() {
                    for line in chunk.stderr.lines() {
                        m.info.logs.push(format!("[err] {line}"));
                    }
                }
                if chunk.status.is_some() {
                    m.info.status = "Stopped".to_string();
                }
                if m.info.logs.len() > 200 {
                    let drain_n = m.info.logs.len() - 200;
                    m.info.logs.drain(0..drain_n);
                }
            }
        }
    }
}

impl Plugin for HttpClientPlugin {
    fn activate(&mut self, _ctx: &Context) -> Result<(), Error> {
        self.load_persisted_state();
        #[cfg(feature = "native-env-sync")]
        if let Some(native_env) = host::http_environment(None) {
            if !native_env.is_empty() {
                self.active_env = Some(native_env);
            }
        }
        self.stage_helper_scripts();
        self.update_status_bar();
        let _ = host::subscribe(EventKind::FileOpened);
        let _ = host::subscribe(EventKind::FileSaved);
        let _ = host::subscribe(EventKind::WebsocketReady);
        #[cfg(feature = "native-env-sync")]
        let _ = host::subscribe(EventKind::HttpEnvironmentChanged);
        Ok(())
    }

    fn run_command(
        &mut self,
        id: &str,
        ctx: &Invocation,
        arg: Option<&str>,
    ) -> Result<Option<String>, Error> {
        let project = ctx.project();
        if let Some(p) = &project {
            if let Ok(root) = p.root() {
                self.project_root = root;
            }
        }

        match id {
            "run-request" => {
                let editor = ctx
                    .editor()
                    .ok_or_else(|| Error::Failed("No active editor".to_string()))?;
                let doc = editor.document()?;
                let parsed = parse_http_document(&doc.text);
                let file_path = self.resolve_active_http_path();
                #[cfg(feature = "native-env-sync")]
                if let Some(native_env) = host::http_environment(Some(&file_path)) {
                    if !native_env.is_empty() {
                        self.active_env = Some(native_env);
                    }
                }
                refresh_env_cache(self, project.as_ref(), &file_path);

                let target_req = if let Some(idx_str) = arg {
                    idx_str
                        .parse::<usize>()
                        .ok()
                        .and_then(|i| parsed.requests.get(i))
                } else {
                    let line = editor
                        .selections()?
                        .first()
                        .map(|r| r.start.line)
                        .unwrap_or(0);
                    request_at_line(&parsed, line).or_else(|| parsed.requests.first())
                }
                .cloned()
                .ok_or_else(|| Error::NotFound("No HTTP request found at cursor".to_string()))?;

                self.run_single_block(&parsed, &target_req, &file_path, project.as_ref())?;
                Ok(None)
            }

            "run-all" => {
                let editor = ctx
                    .editor()
                    .ok_or_else(|| Error::Failed("No active editor".to_string()))?;
                let doc = editor.document()?;
                let parsed = parse_http_document(&doc.text);
                let file_path = self.resolve_active_http_path();
                #[cfg(feature = "native-env-sync")]
                if let Some(native_env) = host::http_environment(Some(&file_path)) {
                    if !native_env.is_empty() {
                        self.active_env = Some(native_env);
                    }
                }
                refresh_env_cache(self, project.as_ref(), &file_path);

                for req in &parsed.requests {
                    self.run_single_block(&parsed, req, &file_path, project.as_ref())?;
                }
                Ok(None)
            }

            "switch-env" => {
                let file_path = self.resolve_active_http_path();
                let envs = load_environments(project.as_ref(), &file_path);

                // Direct switch when invoked from status-bar menu with an argument
                if let Some(direct) = arg {
                    self.active_env = if direct.is_empty() {
                        None
                    } else {
                        Some(direct.to_string())
                    };
                    #[cfg(feature = "native-env-sync")]
                    let _ = host::set_http_environment(Some(&file_path), self.active_env.as_deref());
                    refresh_env_cache(self, project.as_ref(), &file_path);
                    self.save_persisted_state();
                    self.update_status_bar();
                    self.push_state_to_webview();
                    host::notify(
                        NotificationLevel::Info,
                        "运行环境已切换",
                        &format!("当前环境: {}", self.active_env.as_deref().unwrap_or("无环境")),
                    );
                    return Ok(None);
                }

                let mut items = Vec::new();
                for name in &envs.env_names {
                    let count = envs.public_envs.get(name).map(|m| m.len()).unwrap_or(0)
                        + envs.private_envs.get(name).map(|m| m.len()).unwrap_or(0);
                    let is_cur = self.active_env.as_deref() == Some(name.as_str());
                    let label = if is_cur { format!("✓ {name}") } else { name.clone() };
                    items.push(
                        PickItem::new(name, &label).description(&format!("{count} 个变量")),
                    );
                }
                items.push(
                    PickItem::new("", "无环境").description("仅使用文件变量与 $shared"),
                );

                let picked = host::pick_at("切换 HTTP Client 运行环境", &file_path, 0, &items)
                    .or_else(|_| host::pick("切换 HTTP Client 运行环境", &items))?;
                if let Some(chosen) = picked {
                    self.active_env = if chosen.is_empty() {
                        None
                    } else {
                        Some(chosen)
                    };
                    #[cfg(feature = "native-env-sync")]
                    let _ = host::set_http_environment(Some(&file_path), self.active_env.as_deref());
                    refresh_env_cache(self, project.as_ref(), &file_path);
                    self.save_persisted_state();
                    self.update_status_bar();
                    self.push_state_to_webview();
                    host::notify(
                        NotificationLevel::Info,
                        "运行环境已切换",
                        &format!("当前环境: {}", self.active_env.as_deref().unwrap_or("无环境")),
                    );
                }
                Ok(None)
            }

            "copy-as-curl" => {
                let editor = ctx
                    .editor()
                    .ok_or_else(|| Error::Failed("No active editor".to_string()))?;
                let doc = editor.document()?;
                let file_path = editor.path();
                refresh_env_cache(self, project.as_ref(), &file_path);
                let parsed = parse_http_document(&doc.text);
                let line = editor
                    .selections()?
                    .first()
                    .map(|r| r.start.line)
                    .unwrap_or(0);
                let req = request_at_line(&parsed, line)
                    .or_else(|| parsed.requests.first())
                    .ok_or_else(|| Error::NotFound("No HTTP request at cursor".to_string()))?;

                let effective_env = req
                    .directive_value("env")
                    .or(self.active_env.as_deref());
                let (shared, pub_e, priv_e) = self.cached_envs.vars_for_env(effective_env);
                let mut vctx = crate::variables::VariableContext::new(
                    self.project_root.clone(),
                    String::new(),
                );
                vctx.shared_env = shared;
                vctx.public_env = pub_e;
                vctx.private_env = priv_e;
                vctx.global_vars = self.global_vars.clone();
                let no_files = |_: &str| None;
                for fv in &parsed.variables {
                    let val = vctx.substitute(&fv.value, &no_files);
                    vctx.file_vars.insert(fv.name.clone(), val);
                }

                let resolved_url = vctx.substitute(&req.url, &no_files);
                let resolved_headers: Vec<(String, String)> = req
                    .headers
                    .iter()
                    .map(|h| (h.name.clone(), vctx.substitute(&h.value, &no_files)))
                    .collect();
                let resolved_body = req
                    .body
                    .as_deref()
                    .map(|b| vctx.substitute(b, &no_files));
                let curl_cmd = request_to_curl(
                    req,
                    &resolved_url,
                    &resolved_headers,
                    resolved_body.as_deref(),
                );
                host::copy_to_clipboard(&curl_cmd)?;
                if is_zh_locale() {
                    host::notify(
                        NotificationLevel::Info,
                        "已复制为 cURL",
                        "已替换当前环境变量并复制 cURL 命令到剪贴板。",
                    );
                } else {
                    host::notify(
                        NotificationLevel::Info,
                        "Copied as cURL",
                        "Request copied to clipboard as a cURL command (with environment variables resolved).",
                    );
                }
                Ok(Some(curl_cmd))
            }

            "import-curl" => {
                let clip = host::read_clipboard()?;
                let text = match clip.text {
                    Some(t) if !t.trim().is_empty() => t,
                    _ => host::input_multiline("Paste cURL command", None)?
                        .ok_or(Error::Cancelled)?,
                };
                let http_snippet = curl_to_http(&text)
                    .ok_or_else(|| Error::Invalid("Could not parse cURL command".to_string()))?;
                if let Some(editor) = ctx.editor() {
                    let doc = editor.document()?;
                    let pos = editor
                        .selections()?
                        .first()
                        .map(|r| r.start)
                        .unwrap_or_default();
                    editor.apply_edits(
                        doc.version,
                        &[TextEdit {
                            range: Range::new(pos, pos),
                            text: format!("\n{http_snippet}\n"),
                        }],
                    )?;
                }
                Ok(Some(http_snippet))
            }

            "generate-from-endpoint" => {
                let proj = project.ok_or_else(|| Error::Failed("No open project".to_string()))?;
                if self.api_index.endpoints.is_empty() {
                    self.refresh_project_index(&proj);
                }
                let ep = if let Some(json_arg) = arg {
                    let v: serde_json::Value = serde_json::from_str(json_arg).unwrap_or_default();
                    let m = v.get("method").and_then(|x| x.as_str()).unwrap_or("");
                    let p = v.get("path").and_then(|x| x.as_str()).unwrap_or("");
                    self.api_index
                        .endpoints
                        .iter()
                        .find(|e| e.http_method == m && e.path == p)
                        .cloned()
                } else {
                    None
                };
                let Some(ep) = ep else {
                    return Err(Error::NotFound("Endpoint not found".to_string()));
                };
                let snippet = generate_http_for_endpoint(&ep, &self.api_index);
                let target = ".idea/httpRequests/generated-requests.http";
                let existing = proj.read_file(target).unwrap_or_default();
                let combined = if existing.trim().is_empty() {
                    snippet
                } else {
                    format!("{}\n\n{}", existing.trim_end(), snippet)
                };
                proj.write_file(target, &combined)?;
                let full_path = format!("{}/{}", self.project_root.trim_end_matches('/'), target);
                let _ = host::open_location(&full_path, 0, 0);
                Ok(None)
            }

            "clear-cookies" => {
                self.cookie_jar.clear();
                self.save_persisted_state();
                self.push_state_to_webview();
                host::notify(NotificationLevel::Info, "Cookies Cleared", "All stored cookies removed.");
                Ok(None)
            }

            "stop-all-mocks" => {
                for m in &mut self.mock_servers {
                    let _ = m.child.kill();
                }
                self.mock_servers.clear();
                self.push_state_to_webview();
                host::notify(NotificationLevel::Info, "Mock Servers Stopped", "All mock servers stopped.");
                Ok(None)
            }

            "scan-endpoints" => {
                if let Some(proj) = project {
                    let _task = host::begin_task("Scanning SpringMVC & Dubbo APIs", true);
                    self.refresh_project_index(&proj);
                    host::notify(
                        NotificationLevel::Info,
                        "SpringMVC & Dubbo Index Updated",
                        &format!(
                            "Found {} SpringMVC endpoint(s), {} Bean(s), {} Dubbo interface(s).",
                            self.api_index.endpoints.len(),
                            self.api_index.beans.len(),
                            self.api_index.dubbo_interfaces.len()
                        ),
                    );
                    self.push_state_to_webview();
                }
                Ok(None)
            }

            "open-panel" => {
                host::reveal_view(VIEW_ID)?;
                self.push_state_to_webview();
                Ok(None)
            }

            _ => Err(Error::NotFound(format!("Unknown command: {id}"))),
        }
    }

    fn handle_events(&mut self, events: &[Event], ctx: &Invocation) {
        let project = ctx.project();
        for ev in events {
            match ev {
                Event::FileOpened(path) | Event::FileSaved(path) => {
                    if path.ends_with(".http")
                        || path.ends_with(".rest")
                        || path.ends_with("http-client.env.json")
                        || path.ends_with("http-client.private.env.json")
                    {
                        if path.ends_with(".http") || path.ends_with(".rest") {
                            self.last_http_file_path = Some(path.clone());
                        }
                        refresh_env_cache(self, project.as_ref(), path);
                        self.push_state_to_webview();
                    }
                    if path.ends_with(".java") || path.ends_with(".kt") {
                        if let Some(proj) = &project {
                            if let Ok(content) = proj.read_file(path) {
                                if content.len() <= 128 * 1024
                                    && (content.contains("Mapping") || content.contains("interface "))
                                {
                                    scan_source_file(path, &content, &mut self.api_index);
                                }
                            }
                        }
                    }
                }
                Event::WebSocketReady(_) => {
                    if let Some(ws) = &self.ws_conn {
                        if let Ok(batch) = ws.drain(64) {
                            for msg in batch.messages {
                                self.ws_messages.push(WsMessage {
                                    direction: "in".to_string(),
                                    text: String::from_utf8_lossy(&msg).to_string(),
                                    timestamp_ms: current_millis(),
                                });
                            }
                            if batch.closed {
                                self.ws_messages.push(WsMessage {
                                    direction: "sys".to_string(),
                                    text: "Connection closed by remote peer".to_string(),
                                    timestamp_ms: current_millis(),
                                });
                                self.ws_conn = None;
                            }
                            self.push_state_to_webview();
                        }
                    }
                }
                Event::Other { kind, data } if kind == "http-environment-changed" => {
                    if let Ok(v) = serde_json::from_str::<serde_json::Value>(data) {
                        let path = v
                            .get("path")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .to_string();
                        let environment = v
                            .get("environment")
                            .and_then(|x| x.as_str())
                            .filter(|s| !s.is_empty())
                            .map(str::to_string);
                        if !path.is_empty() {
                            self.last_http_file_path = Some(path.clone());
                        }
                        self.active_env = environment;
                        let fp = if path.is_empty() {
                            self.resolve_active_http_path()
                        } else {
                            path
                        };
                        refresh_env_cache(self, project.as_ref(), &fp);
                        self.save_persisted_state();
                        self.update_status_bar();
                        self.push_state_to_webview();
                    }
                }
                _ => {}
            }
        }
    }
}

impl Views for HttpClientPlugin {
    fn render(
        &mut self,
        _view: &str,
        _viewport: Option<Viewport>,
        _ctx: &Invocation,
    ) -> Result<View, Error> {
        Ok(View::new(Body::Message("OpenIDEA HttpClient".to_string())))
    }

    fn handle(&mut self, _view: &str, event: ViewEvent, ctx: &Invocation) -> Result<(), Error> {
        let project = ctx.project();
        if let Some(p) = &project {
            if let Ok(root) = p.root() {
                self.project_root = root;
            }
        }
        if let ViewEvent::Message(msg) = event {
            let Ok(v) = serde_json::from_str::<serde_json::Value>(&msg) else {
                return Ok(());
            };
            let op = v.get("op").and_then(|x| x.as_str()).unwrap_or("");
            match op {
                "ready" | "refresh" | "editor-ready" => {
                    let file_path = self.resolve_active_http_path();
                    refresh_env_cache(self, project.as_ref(), &file_path);
                    self.poll_mock_logs();
                    self.push_state_to_webview();
                }
                "refresh-env" => {
                    let file_path = self.resolve_active_http_path();
                    refresh_env_cache(self, project.as_ref(), &file_path);
                    self.update_status_bar();
                    self.push_state_to_webview();
                    host::notify(
                        NotificationLevel::Info,
                        "运行环境已刷新",
                        &format!(
                            "当前环境: {}（可用: {}）",
                            self.active_env.as_deref().unwrap_or("无"),
                            self.cached_envs.env_names.join(", ")
                        ),
                    );
                }
                "create-env-file" => {
                    let items = vec![
                        PickItem::new("public", "http-client.env.json")
                            .description("公共环境配置文件"),
                        PickItem::new("private", "http-client.private.env.json")
                            .description("私有环境配置文件（敏感 Token / 密码）"),
                    ];
                    if let Some(chosen) = host::pick("新建 / 打开环境文件", &items)? {
                        if let Some(proj) = &project {
                            let (filename, tpl) = if chosen == "private" {
                                (
                                    "http-client.private.env.json",
                                    "{\n  \"dev\": {\n    \"token\": \"\"\n  }\n}\n",
                                )
                            } else {
                                (
                                    "http-client.env.json",
                                    "{\n  \"dev\": {\n    \"host\": \"http://localhost:8080\"\n  }\n}\n",
                                )
                            };
                            if !proj.exists(filename).unwrap_or(false) {
                                let _ = proj.write_file(filename, tpl);
                            }
                            let full = format!("{}/{}", self.project_root.trim_end_matches('/'), filename);
                            let _ = host::open_location(&full, 0, 0);
                            refresh_env_cache(self, Some(proj), &full);
                            self.push_state_to_webview();
                        }
                    }
                }
                "editor-run-request" => {
                    let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                    let text = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
                    let file_path = self.resolve_active_http_path();
                    refresh_env_cache(self, project.as_ref(), &file_path);
                    let parsed = parse_http_document(text);
                    if let Some(req) = parsed.requests.get(idx).cloned() {
                        if let Err(err) = self.run_single_block(&parsed, &req, &file_path, project.as_ref()) {
                            host::notify(NotificationLevel::Error, &req.display_title(), &err.to_string());
                        }
                    }
                }
                "editor-run-all" => {
                    let text = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
                    let file_path = self.resolve_active_http_path();
                    refresh_env_cache(self, project.as_ref(), &file_path);
                    let parsed = parse_http_document(text);
                    for req in &parsed.requests {
                        if let Err(err) = self.run_single_block(&parsed, req, &file_path, project.as_ref()) {
                            host::notify(NotificationLevel::Error, &req.display_title(), &err.to_string());
                        }
                    }
                }
                "poll-active" => {
                    self.poll_active_dubbo();
                    self.poll_mock_logs();
                }
                "editor-stop" => {
                    if let Some(active) = self.active_dubbo.take() {
                        let _ = active.child.kill();
                        let title = active.req.display_title();
                        let msg = if is_zh_locale() {
                            "已手动停止 Dubbo 请求"
                        } else {
                            "Dubbo request stopped by user"
                        };
                        let rec = cancelled_dubbo_record(&active, msg);
                        self.record_completed_response(rec, active.doc, active.req, active.file_path);
                        host::notify(
                            NotificationLevel::Info,
                            &title,
                            if is_zh_locale() { "已手动停止请求" } else { "Request stopped" },
                        );
                    }
                    if let Some(ws) = self.ws_conn.take() {
                        let _ = ws.close();
                        self.ws_messages.push(WsMessage {
                            direction: "sys".to_string(),
                            text: "已手动断开 WebSocket 连接".to_string(),
                            timestamp_ms: current_millis(),
                        });
                    }
                    for m in &mut self.mock_servers {
                        let _ = m.child.kill();
                    }
                    self.mock_servers.clear();
                    self.push_state_to_webview();
                }
                "editor-copy-curl" => {
                    let idx = v.get("index").and_then(|x| x.as_u64()).unwrap_or(0) as usize;
                    let text = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
                    let file_path = self.resolve_active_http_path();
                    refresh_env_cache(self, project.as_ref(), &file_path);
                    let parsed = parse_http_document(text);
                    if let Some(req) = parsed.requests.get(idx) {
                        let mut vctx = crate::variables::VariableContext::new(
                            self.project_root.clone(),
                            String::new(),
                        );
                        for fv in &parsed.variables {
                            vctx.file_vars.insert(fv.name.clone(), fv.value.clone());
                        }
                        vctx.global_vars = self.global_vars.clone();
                        let (shared, pub_e, priv_e) =
                            self.cached_envs.vars_for_env(self.active_env.as_deref());
                        vctx.shared_env = shared;
                        vctx.public_env = pub_e;
                        vctx.private_env = priv_e;
                        let no_files = |_: &str| None;
                        let resolved_url = vctx.substitute(&req.url, &no_files);
                        let resolved_headers: Vec<(String, String)> = req
                            .headers
                            .iter()
                            .map(|h| (h.name.clone(), vctx.substitute(&h.value, &no_files)))
                            .collect();
                        let resolved_body = req
                            .body
                            .as_deref()
                            .map(|b| vctx.substitute(b, &no_files));
                        let curl_cmd = request_to_curl(
                            req,
                            &resolved_url,
                            &resolved_headers,
                            resolved_body.as_deref(),
                        );
                        let _ = host::copy_to_clipboard(&curl_cmd);
                        host::notify(
                            NotificationLevel::Info,
                            "已复制为 cURL",
                            "当前请求（已替换环境变量）已复制到剪贴板。",
                        );
                    }
                }
                "editor-import-curl" => {
                    let clip = host::read_clipboard().ok().and_then(|c| c.text);
                    let raw_curl = match clip {
                        Some(t) if !t.trim().is_empty() => Some(t),
                        _ => host::input_multiline("粘贴 cURL 命令", None).ok().flatten(),
                    };
                    if let Some(c) = raw_curl {
                        if let Some(http_snippet) = curl_to_http(&c) {
                            let msg = serde_json::json!({
                                "type": "insert-text",
                                "text": http_snippet,
                            })
                            .to_string();
                            let _ = host::post_view_message(EDITOR_VIEW_ID, &msg);
                        } else {
                            host::notify(NotificationLevel::Warning, "导入失败", "未能识别有效的 cURL 命令");
                        }
                    }
                }
                "rerun-latest" => {
                    let req_id = v.get("id").and_then(|x| x.as_str()).filter(|s| !s.is_empty());
                    let target = req_id
                        .and_then(|id| self.executed_specs.get(id).cloned())
                        .or_else(|| {
                            // Reconstruct from persisted history entry using RAW template (`{{VAR}}`)
                            // so switching environments re-evaluates variables cleanly!
                            let id = req_id?;
                            let rec = self.history.iter().find(|h| h.id == id)?;
                            let tpl_url = rec.raw_url.as_deref().unwrap_or(&rec.url);
                            let tpl_headers = if !rec.raw_headers.is_empty() {
                                &rec.raw_headers
                            } else {
                                &rec.request_headers
                            };
                            let tpl_body = rec.raw_body.as_deref().or(rec.request_body.as_deref());
                            let mut raw = format!(
                                "### {}\n{} {}\n",
                                rec.request_title,
                                if rec.protocol == "DUBBO" { "DUBBO" } else { &rec.method },
                                tpl_url
                            );
                            for (k, val) in tpl_headers {
                                raw.push_str(&format!("{k}: {val}\n"));
                            }
                            if let Some(body) = tpl_body {
                                raw.push('\n');
                                raw.push_str(body);
                                raw.push('\n');
                            }
                            let parsed = parse_http_document(&raw);
                            let req = parsed.requests.first()?.clone();
                            let fp = rec
                                .source_file
                                .clone()
                                .unwrap_or_else(|| self.resolve_active_http_path());
                            Some((parsed, req, fp))
                        })
                        .or_else(|| self.last_executed.clone());

                    if let Some((doc, req, file_path)) = target {
                        refresh_env_cache(self, project.as_ref(), &file_path);
                        if let Err(err) = self.run_single_block(&doc, &req, &file_path, project.as_ref()) {
                            host::notify(NotificationLevel::Error, &req.display_title(), &err.to_string());
                        }
                    }
                }
                "select-history" => {
                    if let Some(id) = v.get("id").and_then(|x| x.as_str()) {
                        if let Some(found) = self.history.iter().find(|h| h.id == id).cloned() {
                            self.latest_response = Some(found);
                            self.push_state_to_webview();
                        }
                    }
                }
                "delete-cookie" => {
                    let domain = v.get("domain").and_then(|x| x.as_str()).unwrap_or("");
                    let name = v.get("name").and_then(|x| x.as_str()).unwrap_or("");
                    self.cookie_jar.delete(domain, name);
                    self.save_persisted_state();
                    self.push_state_to_webview();
                }
                "clear-cookies" => {
                    self.cookie_jar.clear();
                    self.save_persisted_state();
                    self.push_state_to_webview();
                }
                "switch-env" => {
                    let env_name = v.get("env").and_then(|x| x.as_str()).unwrap_or("");
                    self.active_env = if env_name.is_empty() {
                        None
                    } else {
                        Some(env_name.to_string())
                    };
                    let file_path = self.resolve_active_http_path();
                    #[cfg(feature = "native-env-sync")]
                    let _ = host::set_http_environment(Some(&file_path), self.active_env.as_deref());
                    refresh_env_cache(self, project.as_ref(), &file_path);
                    self.save_persisted_state();
                    self.update_status_bar();
                    self.push_state_to_webview();
                    host::notify(
                        NotificationLevel::Info,
                        "运行环境已切换",
                        &format!("当前环境: {}", self.active_env.as_deref().unwrap_or("无环境")),
                    );
                }
                "ws-send" => {
                    let text = v.get("text").and_then(|x| x.as_str()).unwrap_or("");
                    if let Some(ws) = &self.ws_conn {
                        if ws.send(text.as_bytes()).is_ok() {
                            self.ws_messages.push(WsMessage {
                                direction: "out".to_string(),
                                text: text.to_string(),
                                timestamp_ms: current_millis(),
                            });
                            self.push_state_to_webview();
                        }
                    }
                }
                "ws-disconnect" => {
                    if let Some(ws) = self.ws_conn.take() {
                        let _ = ws.close();
                    }
                    self.ws_messages.push(WsMessage {
                        direction: "sys".to_string(),
                        text: "Disconnected".to_string(),
                        timestamp_ms: current_millis(),
                    });
                    self.push_state_to_webview();
                }
                "stop-mock" => {
                    let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("");
                    if let Some(pos) = self.mock_servers.iter().position(|m| m.info.id == id) {
                        let m = self.mock_servers.remove(pos);
                        let _ = m.child.kill();
                    }
                    self.push_state_to_webview();
                }
                "clear-history" => {
                    self.history.clear();
                    self.latest_response = None;
                    self.save_persisted_state();
                    self.push_state_to_webview();
                }
                _ => {}
            }
        }
        Ok(())
    }
}

register_plugin!(
    HttpClientPlugin,
    providers,
    hover,
    language_features,
    semantic_tokens,
    diagnostics,
    injections,
    rename,
    endpoints,
    search,
    views
);

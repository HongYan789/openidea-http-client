use crate::cookies::CookieJar;
use crate::env::{ENV_FILE_PRIVATE, ENV_FILE_PUBLIC, LoadedEnvironments, candidate_env_paths};
use crate::js_engine::{JsRuntimeContext, execute_js};
use crate::model::*;
use crate::parser::parse_http_document;
use crate::variables::{VariableContext, current_millis};
use base64::Engine;
use openidea_plugin::host::{self, Command, Project, WebSocket, WebSocketRequest};
use openidea_plugin::{Error, HttpRequest};
use std::collections::HashMap;

/// Handle for a running non-blocking Dubbo invocation so the user can cancel it at any time.
pub struct ActiveDubbo {
    pub child: host::Child,
    pub stdout_buf: String,
    pub stderr_buf: String,
    pub logs: Vec<String>,
    pub start_ms: u64,
    pub timeout_ms: u32,
    pub doc: HttpDocument,
    pub req: HttpRequestBlock,
    pub file_path: String,
    pub resolved_url: String,
    pub resolved_headers: Vec<(String, String)>,
    pub body_display: Option<String>,
    pub interface_name: String,
    pub method: String,
}

pub enum ExecutionOutcome {
    Completed(HttpResponseRecord),
    RunningDubbo(ActiveDubbo),
}

/// Execute a single HTTP request synchronously, or start a Dubbo request non-blockingly so it can
/// be stopped immediately via `ActiveDubbo::child.kill()`.
#[allow(clippy::too_many_arguments)]
pub fn execute_request_nonblocking(
    doc: &HttpDocument,
    req: &HttpRequestBlock,
    file_path: &str,
    project: Option<&Project>,
    active_env: Option<&str>,
    global_vars: &mut HashMap<String, String>,
    cookie_jar: &mut CookieJar,
) -> Result<ExecutionOutcome, Error> {
    if req.kind == RequestKind::Dubbo {
        let envs = load_environments(project, file_path);
        let active = start_dubbo_async(
            doc,
            req,
            file_path,
            project,
            &envs,
            active_env,
            global_vars,
        )?;
        return Ok(ExecutionOutcome::RunningDubbo(active));
    }
    let rec = execute_http_request(
        doc,
        req,
        file_path,
        project,
        active_env,
        global_vars,
        cookie_jar,
    )?;
    Ok(ExecutionOutcome::Completed(rec))
}

#[allow(clippy::too_many_arguments)]
fn start_dubbo_async(
    doc: &HttpDocument,
    req: &HttpRequestBlock,
    file_path: &str,
    project: Option<&Project>,
    envs: &LoadedEnvironments,
    active_env: Option<&str>,
    global_vars: &mut HashMap<String, String>,
) -> Result<ActiveDubbo, Error> {
    let root = project
        .and_then(|p| p.root().ok())
        .unwrap_or_else(|| ".".to_string());
    let history_folder = format!("{}/.idea/httpRequests", root.trim_end_matches('/'));
    let effective_env = req.directive_value("env").or(active_env);
    let (shared_env, public_env, private_env) = envs.vars_for_env(effective_env);

    let mut var_ctx = VariableContext::new(root.clone(), history_folder);
    var_ctx.shared_env = shared_env.clone();
    var_ctx.public_env = public_env.clone();
    var_ctx.private_env = private_env.clone();
    var_ctx.global_vars = global_vars.clone();

    let read_bytes = |p: &str| -> Option<Vec<u8>> {
        read_upload_bytes(project, &root, file_path, p).ok()
    };

    for fv in &doc.variables {
        let val = var_ctx.substitute(&fv.value, &read_bytes);
        var_ctx.file_vars.insert(fv.name.clone(), val);
    }

    let mut env_merged = shared_env;
    env_merged.extend(public_env);
    env_merged.extend(private_env);

    let mut initial_headers: Vec<(String, String)> = req
        .headers
        .iter()
        .map(|h| (h.name.clone(), h.value.clone()))
        .collect();
    let initial_body = req.body.clone().unwrap_or_default();

    let mut js_ctx = JsRuntimeContext {
        global_vars: global_vars.clone(),
        request_vars: HashMap::new(),
        env_vars: env_merged,
        request_headers: initial_headers.clone(),
        request_body: var_ctx.substitute(&initial_body, &read_bytes),
        ..Default::default()
    };

    for script in &doc.global_scripts {
        execute_js(&script.code, &mut js_ctx);
    }
    for script in &req.pre_scripts {
        let code = if let Some(path) = &script.file_path {
            project
                .and_then(|p| p.read_file(&resolve_relative_to_file(&root, file_path, path)).ok())
                .unwrap_or_default()
        } else {
            script.code.clone()
        };
        execute_js(&code, &mut js_ctx);
    }

    *global_vars = js_ctx.global_vars.clone();
    var_ctx.global_vars = global_vars.clone();
    var_ctx.request_vars = js_ctx.request_vars.clone();
    initial_headers = js_ctx.request_headers.clone();

    let resolved_url = var_ctx.substitute(&req.url, &read_bytes);
    if resolved_url.contains("{{") && resolved_url.contains("}}") {
        let env_info = match &envs.public_path {
            Some(p) => format!(
                "已加载环境文件: {p}（当前环境: {}，可选环境: {:?}）",
                effective_env.unwrap_or("none"),
                envs.env_names
            ),
            None => format!("未读取到 http-client.env.json（当前文件路径: {file_path}）。"),
        };
        return Err(Error::Invalid(format!(
            "URL 中存在未解析的变量: {resolved_url}\n{env_info}"
        )));
    }

    let resolved_headers: Vec<(String, String)> = initial_headers
        .into_iter()
        .map(|(k, v)| (k, var_ctx.substitute(&v, &read_bytes)))
        .collect();

    let (_body_bytes, body_display) = build_request_body(
        req,
        &resolved_headers,
        &mut var_ctx,
        &|p| read_upload_bytes(project, &root, file_path, p),
    )?;

    let timeout_ms = req
        .directive_value("readTimeout")
        .or_else(|| req.directive_value("timeout"))
        .and_then(|s| s.parse::<u32>().ok())
        .map(|secs| if secs < 1000 { secs * 1000 } else { secs })
        .unwrap_or(30_000);

    let start_ms = current_millis();

    let find_h = |name: &str| -> Option<String> {
        resolved_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    let interface_cls = find_h("Interface");
    let interface_name_hdr = find_h("Interface-Name");
    let (interface_mode, interface_name) = if let Some(cls) = interface_cls {
        ("interface", cls)
    } else {
        ("interface-name", interface_name_hdr.unwrap_or_default())
    };
    let method = find_h("Method").unwrap_or_default();
    let version = find_h("Version").unwrap_or_default();
    let group = find_h("Group").unwrap_or_default();
    let registry = find_h("Registry");

    let body_str = body_display.as_deref().unwrap_or("{}");
    let json_keys: Vec<String> = serde_json::from_str::<serde_json::Value>(body_str)
        .ok()
        .and_then(|v| v.as_object().map(|m| m.keys().cloned().collect()))
        .unwrap_or_default();

    let mut param_names: Vec<String> = Vec::new();
    let mut arg_types: Vec<String> = Vec::new();
    if interface_mode == "interface" {
        if let Some(proj) = project {
            if let Some((names, types)) =
                resolve_java_dubbo_method_params(proj, &interface_name, &method, &json_keys)
            {
                param_names = names;
                arg_types = types;
            }
        }
    } else {
        for key in &json_keys {
            if let Some(ty) = find_h(key) {
                param_names.push(key.clone());
                arg_types.push(ty);
            }
        }
        if arg_types.is_empty() {
            for i in 0..8 {
                let k = format!("Arg{i}-Type");
                if let Some(t) = find_h(&k) {
                    param_names.push(k);
                    arg_types.push(t);
                }
            }
        }
    }

    let payload = serde_json::json!({
        "url": resolved_url,
        "interfaceMode": interface_mode,
        "interfaceName": interface_name,
        "method": method,
        "version": version,
        "group": group,
        "registry": registry,
        "paramNames": param_names,
        "argTypes": arg_types,
        "body": body_str,
        "timeoutMs": timeout_ms,
    })
    .to_string();

    let proj = project
        .ok_or_else(|| Error::Failed("Dubbo requests require an open trusted project".into()))?;
    let py_path = stage_flat_script("dubbo-invoke.py", include_str!("../scripts/dubbo-invoke.py"))?;
    let js_path = stage_flat_script("dubbo-invoke.mjs", include_str!("../scripts/dubbo-invoke.mjs"))?;
    let py_cmd = Command::new("python3").args([py_path]);
    let node_cmd = Command::new("node").args([js_path]);

    let child = match host::start(&py_cmd, Some(proj)) {
        Ok(c) => c,
        Err(py_err) => match host::start(&node_cmd, Some(proj)) {
            Ok(c) => c,
            Err(node_err) => {
                return Err(Error::Failed(format!(
                    "无法启动 Dubbo 调用进程（python3 与 node 均不可用）。\n\
                     - python3 错误: {py_err}\n\
                     - node 错误: {node_err}\n\
                     请在 OpenIDEA 的 Settings › Plugins › OpenIDEA HTTP Client › Permissions 中允许 process:python3 或 process:node。"
                )));
            }
        },
    };
    child.write(&payload)?;
    child.close_stdin()?;

    Ok(ActiveDubbo {
        child,
        stdout_buf: String::new(),
        stderr_buf: String::new(),
        logs: js_ctx.logs,
        start_ms,
        timeout_ms,
        doc: doc.clone(),
        req: req.clone(),
        file_path: file_path.to_string(),
        resolved_url,
        resolved_headers,
        body_display,
        interface_name,
        method,
    })
}

pub fn finish_dubbo_output(active: &ActiveDubbo) -> HttpResponseRecord {
    let elapsed_ms = current_millis().saturating_sub(active.start_ms);
    let mut logs = active.logs.clone();
    if !active.stderr_buf.trim().is_empty() {
        logs.push(active.stderr_buf.trim().to_string());
    }
    let parsed: serde_json::Value = serde_json::from_str(active.stdout_buf.trim())
        .unwrap_or_else(|_| serde_json::json!({ "ok": false, "error": active.stdout_buf.trim() }));
    let ok = parsed.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    if ok {
        let body = parsed
            .get("body")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let size_bytes = body.len();
        HttpResponseRecord {
            id: format!("dubbo-{}", active.start_ms),
            timestamp_ms: active.start_ms,
            request_title: active.req.display_title(),
            protocol: "DUBBO".to_string(),
            method: format!("{}#{}", active.interface_name, active.method),
            url: active.resolved_url.clone(),
            request_headers: active.resolved_headers.clone(),
            request_body: active.body_display.clone(),
            raw_url: Some(active.req.url.clone()),
            raw_headers: active
                .req
                .headers
                .iter()
                .map(|h| (h.name.clone(), h.value.clone()))
                .collect(),
            raw_body: active.req.body.clone(),
            source_file: Some(active.file_path.clone()),
            status: 200,
            status_text: "OK".to_string(),
            elapsed_ms,
            size_bytes,
            headers: vec![("X-Protocol".into(), "Dubbo".into())],
            content_type: "application/json".to_string(),
            body_text: Some(body),
            body_base64: None,
            preview_kind: "json".to_string(),
            saved_file: None,
            tests: Vec::new(),
            logs,
            error: None,
        }
    } else {
        let err_msg = parsed
            .get("error")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Dubbo invocation failed")
            .to_string();
        HttpResponseRecord {
            id: format!("dubbo-{}", active.start_ms),
            timestamp_ms: active.start_ms,
            request_title: active.req.display_title(),
            protocol: "DUBBO".to_string(),
            method: format!("{}#{}", active.interface_name, active.method),
            url: active.resolved_url.clone(),
            request_headers: active.resolved_headers.clone(),
            request_body: active.body_display.clone(),
            raw_url: Some(active.req.url.clone()),
            raw_headers: active
                .req
                .headers
                .iter()
                .map(|h| (h.name.clone(), h.value.clone()))
                .collect(),
            raw_body: active.req.body.clone(),
            source_file: Some(active.file_path.clone()),
            status: 500,
            status_text: "Dubbo Error".to_string(),
            elapsed_ms,
            size_bytes: 0,
            headers: Vec::new(),
            content_type: "text/plain".to_string(),
            body_text: None,
            body_base64: None,
            preview_kind: "text".to_string(),
            saved_file: None,
            tests: Vec::new(),
            logs,
            error: Some(err_msg),
        }
    }
}

pub fn cancelled_dubbo_record(active: &ActiveDubbo, reason: &str) -> HttpResponseRecord {
    let elapsed_ms = current_millis().saturating_sub(active.start_ms);
    let mut logs = active.logs.clone();
    logs.push(reason.to_string());
    HttpResponseRecord {
        id: format!("dubbo-{}", active.start_ms),
        timestamp_ms: active.start_ms,
        request_title: active.req.display_title(),
        protocol: "DUBBO".to_string(),
        method: format!("{}#{}", active.interface_name, active.method),
        url: active.resolved_url.clone(),
        request_headers: active.resolved_headers.clone(),
        request_body: active.body_display.clone(),
        raw_url: Some(active.req.url.clone()),
        raw_headers: active
            .req
            .headers
            .iter()
            .map(|h| (h.name.clone(), h.value.clone()))
            .collect(),
        raw_body: active.req.body.clone(),
        source_file: Some(active.file_path.clone()),
        status: 0,
        status_text: "Stopped".to_string(),
        elapsed_ms,
        size_bytes: reason.len(),
        headers: vec![("X-Protocol".into(), "Dubbo".into())],
        content_type: "text/plain".to_string(),
        body_text: Some(reason.to_string()),
        body_base64: None,
        preview_kind: "text".to_string(),
        saved_file: None,
        tests: Vec::new(),
        logs,
        error: Some(reason.to_string()),
    }
}

/// Write a helper script flat inside `host::fs::plugin_dir()` (no subdirectories needed,
/// guaranteed to exist with 0700 permissions, and keeps process argv well under OpenIDEA's 4096-byte limit).
fn stage_flat_script(filename: &str, content: &str) -> Result<String, Error> {
    let dir = host::fs::plugin_dir()?;
    let path = format!("{}/{filename}", dir.trim_end_matches('/'));
    host::fs::write_file(&path, content)?;
    Ok(path)
}

/// Load `http-client.env.json` and `http-client.private.env.json` searching upward from `file_path`
/// (supports both project files and external scratch directories when `fs.read` is granted).
pub fn load_environments(project: Option<&Project>, file_path: &str) -> LoadedEnvironments {
    let mut public_path = None;
    let mut public_raw = None;
    let mut private_path = None;
    let mut private_raw = None;

    // 1. Check sibling env files next to `file_path` via host::fs (covers scratches/ outside project root)
    let norm_fp = file_path.replace('\\', "/");
    if let Some((dir, _)) = norm_fp.rsplit_once('/') {
        if !dir.is_empty() {
            let sib_pub = format!("{dir}/{ENV_FILE_PUBLIC}");
            if let Ok(text) = host::fs::read_file(&sib_pub) {
                public_path = Some(sib_pub);
                public_raw = Some(text);
            }
            let sib_priv = format!("{dir}/{ENV_FILE_PRIVATE}");
            if let Ok(text) = host::fs::read_file(&sib_priv) {
                private_path = Some(sib_priv);
                private_raw = Some(text);
            }
        }
    }

    // 2. Search upward inside the open project
    if let Some(proj) = project {
        let root = proj.root().unwrap_or_default();
        let rel = to_project_relative(&root, file_path);

        if public_raw.is_none() {
            for cand in candidate_env_paths(&rel, ENV_FILE_PUBLIC) {
                if let Ok(text) = proj.read_file(&cand) {
                    public_path = Some(join_root(&root, &cand));
                    public_raw = Some(text);
                    break;
                }
            }
        }

        if private_raw.is_none() {
            for cand in candidate_env_paths(&rel, ENV_FILE_PRIVATE) {
                if let Ok(text) = proj.read_file(&cand) {
                    private_path = Some(join_root(&root, &cand));
                    private_raw = Some(text);
                    break;
                }
            }
        }
    }

    // 3. Fallback: OpenIDEA scratches directory (when active editor is not a scratch file or tool window has focus)
    let scratches_dir = "~/Library/Application Support/ai.l0ng.openidea/scratches";
    if public_raw.is_none() {
        let p = format!("{scratches_dir}/{ENV_FILE_PUBLIC}");
        if let Ok(text) = host::fs::read_file(&p) {
            public_path = Some(p);
            public_raw = Some(text);
        }
    }
    if private_raw.is_none() {
        let p = format!("{scratches_dir}/{ENV_FILE_PRIVATE}");
        if let Ok(text) = host::fs::read_file(&p) {
            private_path = Some(p);
            private_raw = Some(text);
        }
    }

    LoadedEnvironments::parse(public_path, public_raw, private_path, private_raw)
}

pub fn to_project_relative(root: &str, path: &str) -> String {
    let norm_root = root.replace('\\', "/").trim_end_matches('/').to_string();
    let norm_path = path.replace('\\', "/");
    if let Some(stripped) = norm_path.strip_prefix(&format!("{norm_root}/")) {
        stripped.to_string()
    } else {
        norm_path.trim_start_matches('/').to_string()
    }
}

pub fn join_root(root: &str, rel: &str) -> String {
    if rel.starts_with('/') || rel.contains(":\\") {
        return rel.to_string();
    }
    let norm_root = root.trim_end_matches('/');
    if norm_root.is_empty() {
        rel.to_string()
    } else {
        format!("{norm_root}/{}", rel.trim_start_matches('/'))
    }
}

pub fn resolve_relative_to_file(root: &str, current_file: &str, target: &str) -> String {
    if target.starts_with('/') || target.contains(":\\") {
        return target.to_string();
    }
    let rel_cur = to_project_relative(root, current_file);
    let base_dir = match rel_cur.rsplit_once('/') {
        Some((dir, _)) => dir,
        None => "",
    };
    let cleaned = target.trim_start_matches("./");
    if base_dir.is_empty() {
        cleaned.to_string()
    } else {
        format!("{base_dir}/{cleaned}")
    }
}

/// Execute a single HTTP request block (including global/pre/post JS handlers, cookies, file body, multipart, response save).
#[allow(clippy::too_many_arguments)]
pub fn execute_http_request(
    doc: &HttpDocument,
    req: &HttpRequestBlock,
    file_path: &str,
    project: Option<&Project>,
    active_env: Option<&str>,
    global_vars: &mut HashMap<String, String>,
    cookie_jar: &mut CookieJar,
) -> Result<HttpResponseRecord, Error> {
    let root = project.and_then(|p| p.root().ok()).unwrap_or_default();
    let history_folder = if root.is_empty() {
        ".idea/httpRequests".to_string()
    } else {
        format!("{}/.idea/httpRequests", root.trim_end_matches('/'))
    };

    let envs = load_environments(project, file_path);
    // Priority: per-request `# @env <name>` directive > active_env > auto-fallback (dev/local/test/first)
    let effective_env: Option<&str> = req
        .directive_value("env")
        .or(active_env)
        .or_else(|| {
            ["dev", "local", "test"]
                .iter()
                .find_map(|p| envs.env_names.iter().find(|n| n.eq_ignore_ascii_case(p)).map(String::as_str))
                .or_else(|| envs.env_names.first().map(String::as_str))
        });
    let (shared_env, public_env, private_env) = envs.vars_for_env(effective_env);

    let mut var_ctx = VariableContext::new(root.clone(), history_folder);
    var_ctx.shared_env = shared_env.clone();
    var_ctx.public_env = public_env.clone();
    var_ctx.private_env = private_env.clone();
    var_ctx.global_vars = global_vars.clone();

    let read_bytes = |p: &str| -> Option<Vec<u8>> {
        read_upload_bytes(project, &root, file_path, p).ok()
    };

    // Evaluate file variables `@k = v`
    for fv in &doc.variables {
        let val = var_ctx.substitute(&fv.value, &read_bytes);
        var_ctx.file_vars.insert(fv.name.clone(), val);
    }

    // Build initial JS runtime context for global + pre-request scripts
    let mut env_merged = shared_env;
    env_merged.extend(public_env);
    env_merged.extend(private_env);

    let mut initial_headers: Vec<(String, String)> = req
        .headers
        .iter()
        .map(|h| (h.name.clone(), h.value.clone()))
        .collect();

    let initial_body = req.body.clone().unwrap_or_default();

    let mut js_ctx = JsRuntimeContext {
        global_vars: global_vars.clone(),
        request_vars: HashMap::new(),
        env_vars: env_merged,
        request_headers: initial_headers.clone(),
        request_body: var_ctx.substitute(&initial_body, &read_bytes),
        ..Default::default()
    };

    // 1. Run global pre-request scripts (`<! {% ... %}`)
    for script in &doc.global_scripts {
        execute_js(&script.code, &mut js_ctx);
    }
    // 2. Run per-request pre-request scripts (`< {% ... %}`)
    for script in &req.pre_scripts {
        let code = if let Some(path) = &script.file_path {
            project
                .and_then(|p| p.read_file(&resolve_relative_to_file(&root, file_path, path)).ok())
                .unwrap_or_default()
        } else {
            script.code.clone()
        };
        execute_js(&code, &mut js_ctx);
    }

    // Sync variables modified by pre-scripts
    *global_vars = js_ctx.global_vars.clone();
    var_ctx.global_vars = global_vars.clone();
    var_ctx.request_vars = js_ctx.request_vars.clone();
    initial_headers = js_ctx.request_headers.clone();

    // Substitute URL & Headers
    let mut resolved_url = var_ctx.substitute(&req.url, &read_bytes);

    // Check for unresolved variables in URL and provide an actionable error message
    if resolved_url.contains("{{") && resolved_url.contains("}}") {
        let env_info = match &envs.public_path {
            Some(p) => format!(
                "已加载环境文件: {p}（当前环境: {}，可选环境: {:?}）",
                effective_env.unwrap_or("none"),
                envs.env_names
            ),
            None => format!(
                "未读取到 http-client.env.json（当前文件路径: {file_path}）。\
                 如果文件位于 scratches 目录，请在 Settings › Plugins › OpenIDEA HTTP Client › Permissions 中允许 fs.read 权限，或将 http-client.env.json 放到项目根目录。"
            ),
        };
        return Err(Error::Invalid(format!(
            "URL 中存在未解析的变量: {resolved_url}\n{env_info}"
        )));
    }

    // Ensure HTTP URLs have a scheme so host::fetch never fails with "relative URL without a base"
    if req.kind == RequestKind::Http
        && !resolved_url.starts_with("http://")
        && !resolved_url.starts_with("https://")
    {
        resolved_url = format!("http://{resolved_url}");
    }
    let mut resolved_headers: Vec<(String, String)> = initial_headers
        .into_iter()
        .map(|(k, v)| {
            let mut val = var_ctx.substitute(&v, &read_bytes);
            // Support `Authorization: Basic user pass` auto-encoding (jufeng98/HttpClient & IntelliJ style)
            if k.eq_ignore_ascii_case("Authorization") {
                if let Some(rest) = val.strip_prefix("Basic ") {
                    let parts: Vec<&str> = rest.split_whitespace().collect();
                    if parts.len() == 2 {
                        let creds = format!("{}:{}", parts[0], parts[1]);
                        val = format!(
                            "Basic {}",
                            base64::engine::general_purpose::STANDARD.encode(creds)
                        );
                    }
                }
            }
            (k, val)
        })
        .collect();

    // Attach cookies from CookieJar unless `# @no-cookie-jar`
    let now_secs = (current_millis() / 1000) as i64;
    if !req.has_directive("no-cookie-jar") {
        if let Some(jar_cookie) = cookie_jar.cookie_header_for(&resolved_url, now_secs) {
            if let Some((_, existing)) = resolved_headers
                .iter_mut()
                .find(|(k, _)| k.eq_ignore_ascii_case("Cookie"))
            {
                if !existing.is_empty() && !existing.ends_with(';') {
                    existing.push_str("; ");
                }
                existing.push_str(&jar_cookie);
            } else {
                resolved_headers.push(("Cookie".to_string(), jar_cookie));
            }
        }
    }

    // Assemble request body (file ref, multipart with `< ./file`, form-urlencoded, or raw text)
    let (body_bytes, body_display) = build_request_body(
        req,
        &resolved_headers,
        &mut var_ctx,
        &|p| read_upload_bytes(project, &root, file_path, p),
    )?;

    // Timeout
    let timeout_ms = req
        .directive_value("readTimeout")
        .or_else(|| req.directive_value("timeout"))
        .and_then(|s| s.parse::<u32>().ok())
        .map(|secs| if secs < 1000 { secs * 1000 } else { secs })
        .unwrap_or(30_000);

    let start_ms = current_millis();

    // Dispatch by protocol
    if req.kind == RequestKind::Dubbo {
        return execute_dubbo_request(
            req,
            file_path,
            &resolved_url,
            &resolved_headers,
            body_display.as_deref(),
            timeout_ms,
            project,
            start_ms,
            js_ctx.logs,
        );
    }

    let http_req = HttpRequest {
        method: req.method.clone(),
        url: resolved_url.clone(),
        headers: resolved_headers.clone(),
        body: body_bytes,
        timeout_ms: Some(timeout_ms),
    };

    let fetch_res = host::fetch(&http_req);
    let elapsed_ms = current_millis().saturating_sub(start_ms);

    match fetch_res {
        Ok(resp) => {
            // Store Set-Cookie headers
            if !req.has_directive("no-cookie-jar") {
                for (hk, hv) in &resp.headers {
                    if hk.eq_ignore_ascii_case("Set-Cookie") {
                        cookie_jar.store_set_cookie(&resolved_url, hv, now_secs);
                    }
                }
            }

            let content_type = resp
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("Content-Type"))
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| "text/plain".to_string());

            let preview_kind = classify_preview_kind(&content_type, &resp.body);
            let is_binary = matches!(preview_kind.as_str(), "image" | "pdf" | "binary");
            let body_text = if is_binary {
                None
            } else {
                Some(String::from_utf8_lossy(&resp.body).to_string())
            };
            let body_base64 = if is_binary {
                Some(base64::engine::general_purpose::STANDARD.encode(&resp.body))
            } else {
                None
            };

            // Save response to file (`>> path` / `>>! path`)
            let mut saved_file = None;
            if let Some(redir) = &req.response_redirect {
                let target_path = var_ctx.substitute(&redir.path, &read_bytes);
                if let Some(proj) = project {
                    let rel_target = to_project_relative(&root, &target_path);
                    let final_rel = if !redir.overwrite && proj.exists(&rel_target).unwrap_or(false) {
                        make_unique_path(proj, &rel_target)
                    } else {
                        rel_target
                    };
                    let text_to_write = body_text
                        .clone()
                        .unwrap_or_else(|| String::from_utf8_lossy(&resp.body).to_string());
                    if proj.write_file(&final_rel, &text_to_write).is_ok() {
                        saved_file = Some(final_rel);
                    }
                }
            }

            // Run post-response JS handlers (`> {% ... %}`)
            js_ctx.response_status = resp.status;
            js_ctx.response_headers = resp.headers.clone();
            js_ctx.response_content_type = content_type.clone();
            js_ctx.response_body_raw = body_text.clone().unwrap_or_default();
            js_ctx.response_body_json = body_text
                .as_deref()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok());

            for script in &req.post_scripts {
                let code = if let Some(path) = &script.file_path {
                    project
                        .and_then(|p| {
                            p.read_file(&resolve_relative_to_file(&root, file_path, path))
                                .ok()
                        })
                        .unwrap_or_default()
                } else {
                    script.code.clone()
                };
                execute_js(&code, &mut js_ctx);
            }
            *global_vars = js_ctx.global_vars.clone();

            Ok(HttpResponseRecord {
                id: format!("req-{start_ms}"),
                timestamp_ms: start_ms,
                request_title: req.display_title(),
                protocol: "HTTP".to_string(),
                method: req.method.clone(),
                url: resolved_url,
                request_headers: resolved_headers,
                request_body: body_display,
                raw_url: Some(req.url.clone()),
                raw_headers: req.headers.iter().map(|h| (h.name.clone(), h.value.clone())).collect(),
                raw_body: req.body.clone(),
                source_file: Some(file_path.to_string()),
                status: resp.status,
                status_text: status_reason(resp.status).to_string(),
                elapsed_ms,
                size_bytes: resp.body.len(),
                headers: resp.headers,
                content_type,
                body_text,
                body_base64,
                preview_kind,
                saved_file,
                tests: js_ctx.tests,
                logs: js_ctx.logs,
                error: None,
            })
        }
        Err(err) => Ok(HttpResponseRecord {
            id: format!("req-{start_ms}"),
            timestamp_ms: start_ms,
            request_title: req.display_title(),
            protocol: "HTTP".to_string(),
            method: req.method.clone(),
            url: resolved_url,
            request_headers: resolved_headers,
            request_body: body_display,
            raw_url: Some(req.url.clone()),
            raw_headers: req.headers.iter().map(|h| (h.name.clone(), h.value.clone())).collect(),
            raw_body: req.body.clone(),
            source_file: Some(file_path.to_string()),
            status: 0,
            status_text: "Error".to_string(),
            elapsed_ms,
            size_bytes: 0,
            headers: Vec::new(),
            content_type: "text/plain".to_string(),
            body_text: None,
            body_base64: None,
            preview_kind: "text".to_string(),
            saved_file: None,
            tests: js_ctx.tests,
            logs: js_ctx.logs,
            error: Some(err.to_string()),
        }),
    }
}

/// Parse a Java/Kotlin interface file in the open project to extract `(param_name, fqn_type)`
/// for methods matching `method_name` (mirrors `jufeng98/HttpClient`'s `DubboUtils.findTargetMethod`).
pub fn resolve_java_dubbo_method_params(
    project: &Project,
    interface_fqn: &str,
    method_name: &str,
    json_keys: &[String],
) -> Option<(Vec<String>, Vec<String>)> {
    let simple_name = interface_fqn.rsplit('.').next()?.trim();
    if simple_name.is_empty() {
        return None;
    }
    let expected_pkg = interface_fqn
        .rsplit_once('.')
        .map(|(p, _)| p)
        .unwrap_or("");

    let files = project
        .find_files(&format!("**/{simple_name}.java"), 5)
        .unwrap_or_default();

    for path in files {
        let Ok(src) = project.read_file(&path) else {
            continue;
        };
        // Verify package matches when specified
        if !expected_pkg.is_empty() && !src.contains(&format!("package {expected_pkg}")) {
            continue;
        }
        let mut imports: HashMap<String, String> = HashMap::new();
        let mut has_wildcard_import = false;
        for line in src.lines() {
            let t = line.trim();
            if let Some(rest) = t.strip_prefix("import ") {
                let imp = rest.trim_end_matches(';').trim();
                if let Some(short) = imp.rsplit('.').next() {
                    if short == "*" {
                        has_wildcard_import = true;
                    } else {
                        imports.insert(short.to_string(), imp.to_string());
                    }
                }
            }
        }
        let resolve_type = |raw_ty: &str| -> String {
            // Strip annotations like `@Param("x")` and generics `<...>`
            let mut s = raw_ty.trim().to_string();
            while s.starts_with('@') {
                if let Some(idx) = s.find(|c: char| c.is_whitespace()) {
                    s = s[idx..].trim_start().to_string();
                } else {
                    break;
                }
            }
            if let Some(lt) = s.find('<') {
                s = s[..lt].trim().to_string();
            }
            let s = s.trim_start_matches("final ").trim();
            if s.contains('.') {
                return s.to_string();
            }
            if let Some(full) = imports.get(s) {
                return full.clone();
            }
            match s {
                "String" => "java.lang.String".into(),
                "Long" => "java.lang.Long".into(),
                "Integer" => "java.lang.Integer".into(),
                "Boolean" => "java.lang.Boolean".into(),
                "Double" => "java.lang.Double".into(),
                "Float" => "java.lang.Float".into(),
                "Short" => "java.lang.Short".into(),
                "Byte" => "java.lang.Byte".into(),
                "Object" => "java.lang.Object".into(),
                "List" => "java.util.List".into(),
                "Map" => "java.util.Map".into(),
                "Set" => "java.util.Set".into(),
                "Collection" => "java.util.Collection".into(),
                "BigDecimal" => "java.math.BigDecimal".into(),
                "Date" => "java.util.Date".into(),
                "boolean" | "byte" | "short" | "int" | "long" | "float" | "double" | "char" => {
                    s.to_string()
                }
                // When the file uses wildcard imports (e.g. `import ...dto.request.*;`), do NOT
                // blindly guess `{expected_pkg}.{other}` — leave empty so the Dubbo helper resolves
                // the exact JVM FQN via `ls -l <interface>`.
                _ if has_wildcard_import => String::new(),
                other if !expected_pkg.is_empty() => format!("{expected_pkg}.{other}"),
                other => other.to_string(),
            }
        };

        // Match method declarations: `<retType> <method_name>(<params>)`
        let re_str = format!(r"\b{}\s*\(([^)]*)\)", regex_lite::escape(method_name));
        let Ok(re) = regex_lite::Regex::new(&re_str) else {
            continue;
        };
        let mut overloads: Vec<(Vec<String>, Vec<String>)> = Vec::new();
        for caps in re.captures_iter(&src) {
            let params_raw = caps.get(1).map(|m| m.as_str()).unwrap_or("").trim();
            if params_raw.is_empty() {
                overloads.push((Vec::new(), Vec::new()));
                continue;
            }
            // Split top-level commas (ignoring commas inside `<...>`, `(...)`)
            let mut parts = Vec::new();
            let mut depth = 0i32;
            let mut start = 0usize;
            for (idx, ch) in params_raw.char_indices() {
                match ch {
                    '<' | '(' => depth += 1,
                    '>' | ')' => depth -= 1,
                    ',' if depth == 0 => {
                        parts.push(params_raw[start..idx].trim());
                        start = idx + 1;
                    }
                    _ => {}
                }
            }
            parts.push(params_raw[start..].trim());

            let mut names = Vec::new();
            let mut types = Vec::new();
            for p in parts {
                if p.is_empty() {
                    continue;
                }
                // Kotlin style `name: Type` vs Java style `Type name`
                if let Some((lhs, rhs)) = p.split_once(':') {
                    let pname = lhs.split_whitespace().last().unwrap_or("").trim();
                    let ptype = rhs.split('=').next().unwrap_or("").trim();
                    if !pname.is_empty() && !ptype.is_empty() {
                        names.push(pname.to_string());
                        types.push(resolve_type(ptype));
                    }
                } else {
                    let tokens: Vec<&str> = p.split_whitespace().collect();
                    if tokens.len() >= 2 {
                        let pname = tokens.last().unwrap().trim();
                        let ptype = tokens[..tokens.len() - 1].join(" ");
                        names.push(pname.to_string());
                        types.push(resolve_type(&ptype));
                    }
                }
            }
            if !names.is_empty() {
                overloads.push((names, types));
            }
        }

        if overloads.is_empty() {
            continue;
        }
        // 1. Prefer exact parameter-name set match (same as DubboUtils.findTargetMethod)
        if !json_keys.is_empty() {
            if let Some(found) = overloads.iter().find(|(names, _)| {
                names.len() == json_keys.len()
                    && names.iter().all(|n| json_keys.iter().any(|k| k == n))
            }) {
                return Some(found.clone());
            }
            // 2. Fallback to same arity
            if let Some(found) = overloads.iter().find(|(names, _)| names.len() == json_keys.len()) {
                return Some(found.clone());
            }
        }
        return Some(overloads.remove(0));
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn execute_dubbo_request(
    req: &HttpRequestBlock,
    file_path: &str,
    resolved_url: &str,
    resolved_headers: &[(String, String)],
    body_display: Option<&str>,
    timeout_ms: u32,
    project: Option<&Project>,
    start_ms: u64,
    mut logs: Vec<String>,
) -> Result<HttpResponseRecord, Error> {
    let find_h = |name: &str| -> Option<String> {
        resolved_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    };
    let interface_cls = find_h("Interface");
    let interface_name_hdr = find_h("Interface-Name");
    let (interface_mode, interface_name) = if let Some(cls) = interface_cls {
        ("interface", cls)
    } else {
        ("interface-name", interface_name_hdr.unwrap_or_default())
    };
    let method = find_h("Method").unwrap_or_default();
    let version = find_h("Version").unwrap_or_default();
    let group = find_h("Group").unwrap_or_default();
    let registry = find_h("Registry");

    let body_str = body_display.unwrap_or("{}");
    let json_keys: Vec<String> = serde_json::from_str::<serde_json::Value>(body_str)
        .ok()
        .and_then(|v| v.as_object().map(|m| m.keys().cloned().collect()))
        .unwrap_or_default();

    let mut param_names: Vec<String> = Vec::new();
    let mut arg_types: Vec<String> = Vec::new();

    if interface_mode == "interface" {
        // `Interface:` mode — resolve parameter names & FQN types from project Java/Kotlin interface
        if let Some(proj) = project {
            if let Some((names, types)) =
                resolve_java_dubbo_method_params(proj, &interface_name, &method, &json_keys)
            {
                param_names = names;
                arg_types = types;
            }
        }
    } else {
        // `Interface-Name:` mode — match each JSON body key to its corresponding request header
        // (supports both `Arg0-Type`/`Arg1-Type` and arbitrary header names like jufeng98/HttpClient)
        for key in &json_keys {
            if let Some(ty) = find_h(key) {
                param_names.push(key.clone());
                arg_types.push(ty);
            }
        }
        if arg_types.is_empty() {
            for i in 0..8 {
                let k = format!("Arg{i}-Type");
                if let Some(t) = find_h(&k) {
                    param_names.push(k);
                    arg_types.push(t);
                }
            }
        }
    }

    let payload = serde_json::json!({
        "url": resolved_url,
        "interfaceMode": interface_mode,
        "interfaceName": interface_name,
        "method": method,
        "version": version,
        "group": group,
        "registry": registry,
        "paramNames": param_names,
        "argTypes": arg_types,
        "body": body_str,
        "timeoutMs": timeout_ms,
    })
    .to_string();

    // Stage helper scripts flat inside plugin_dir() so each argv is just a short path (< 150 bytes,
    // well under OpenIDEA's 4096-byte per-argument limit) and never fails on missing subdirectories.
    let proj = project.ok_or_else(|| Error::Failed("Dubbo requests require an open trusted project".into()))?;
    let py_path = stage_flat_script("dubbo-invoke.py", include_str!("../scripts/dubbo-invoke.py"))?;
    let js_path = stage_flat_script("dubbo-invoke.mjs", include_str!("../scripts/dubbo-invoke.mjs"))?;
    let py_args = vec![py_path];
    let node_args = vec![js_path];
    let output = match proj.run_process("python3", &py_args, Some(&payload)) {
        Ok(out) => Ok(out),
        Err(py_err) => match proj.run_process("node", &node_args, Some(&payload)) {
            Ok(out) => Ok(out),
            Err(node_err) => Err(Error::Failed(format!(
                "无法启动 Dubbo 调用进程（python3 与 node 均不可用）。\n\
                 - python3 错误: {py_err}\n\
                 - node 错误: {node_err}\n\
                 请在 OpenIDEA 的 Settings › Plugins › OpenIDEA HTTP Client › Permissions 中：\n\
                 1) 允许 process:python3（或手动选择 /usr/bin/python3），或\n\
                 2) 清除 process:node 后手动指定本机 node 可执行文件路径（如 /opt/homebrew/bin/node）。"
            ))),
        },
    };
    let elapsed_ms = current_millis().saturating_sub(start_ms);

    match output {
        Ok(out) => {
            if !out.stderr.trim().is_empty() {
                logs.push(out.stderr.trim().to_string());
            }
            let parsed: serde_json::Value =
                serde_json::from_str(out.stdout.trim()).unwrap_or_else(|_| {
                    serde_json::json!({ "ok": false, "error": out.stdout.trim() })
                });
            let ok = parsed.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
            if ok {
                let body = parsed
                    .get("body")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let size_bytes = body.len();
                Ok(HttpResponseRecord {
                    id: format!("dubbo-{start_ms}"),
                    timestamp_ms: start_ms,
                    request_title: req.display_title(),
                    protocol: "DUBBO".to_string(),
                    method: format!("{interface_name}#{method}"),
                    url: resolved_url.to_string(),
                    request_headers: resolved_headers.to_vec(),
                    request_body: body_display.map(|s| s.to_string()),
                    raw_url: Some(req.url.clone()),
                    raw_headers: req.headers.iter().map(|h| (h.name.clone(), h.value.clone())).collect(),
                    raw_body: req.body.clone(),
                    source_file: Some(file_path.to_string()),
                    status: 200,
                    status_text: "OK".to_string(),
                    elapsed_ms,
                    size_bytes,
                    headers: vec![("X-Protocol".into(), "Dubbo".into())],
                    content_type: "application/json".to_string(),
                    body_text: Some(body),
                    body_base64: None,
                    preview_kind: "json".to_string(),
                    saved_file: None,
                    tests: Vec::new(),
                    logs,
                    error: None,
                })
            } else {
                let err_msg = parsed
                    .get("error")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Dubbo invocation failed")
                    .to_string();
                Ok(HttpResponseRecord {
                    id: format!("dubbo-{start_ms}"),
                    timestamp_ms: start_ms,
                    request_title: req.display_title(),
                    protocol: "DUBBO".to_string(),
                    method: format!("{interface_name}#{method}"),
                    url: resolved_url.to_string(),
                    request_headers: resolved_headers.to_vec(),
                    request_body: body_display.map(|s| s.to_string()),
                    raw_url: Some(req.url.clone()),
                    raw_headers: req.headers.iter().map(|h| (h.name.clone(), h.value.clone())).collect(),
                    raw_body: req.body.clone(),
                    source_file: Some(file_path.to_string()),
                    status: 500,
                    status_text: "Dubbo Error".to_string(),
                    elapsed_ms,
                    size_bytes: 0,
                    headers: Vec::new(),
                    content_type: "text/plain".to_string(),
                    body_text: None,
                    body_base64: None,
                    preview_kind: "text".to_string(),
                    saved_file: None,
                    tests: Vec::new(),
                    logs,
                    error: Some(err_msg),
                })
            }
        }
        Err(e) => Err(e),
    }
}

/// Connect a WebSocket via OpenIDEA's native host WebSocket API.
pub fn connect_websocket(
    project: &Project,
    url: &str,
    headers: Vec<(String, String)>,
) -> Result<WebSocket, Error> {
    let subprotocol = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Sec-WebSocket-Protocol"))
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    WebSocket::connect(
        project,
        &WebSocketRequest {
            url: url.to_string(),
            headers,
            subprotocol,
        },
    )
}

/// Start a Mock Server (`MOCK_SERVER`, `MOCK_WS`, `MOCK_DUBBO`, `MOCK_FTP`, `MOCK_SFTP`) via `host::start`.
pub fn start_mock_server(
    req: &HttpRequestBlock,
    project: Option<&Project>,
) -> Result<host::Child, Error> {
    let cfg = serde_json::json!({
        "kind": req.method,
        "url": req.url,
        "responseStatus": req.directive_value("responseStatus").and_then(|s| s.parse::<u16>().ok()).unwrap_or(200),
        "staticFolder": req.directive_value("staticFolder"),
        "timeout": req.directive_value("timeout").and_then(|s| s.parse::<u64>().ok()),
        "enableAnonymous": req.has_directive("enableAnonymous"),
        "username": req.directive_value("username"),
        "password": req.directive_value("password"),
        "headers": req.headers.iter().map(|h| (&h.name, &h.value)).collect::<Vec<_>>(),
        "body": req.body.as_deref().unwrap_or("{}"),
    });
    let encoded = base64::engine::general_purpose::STANDARD.encode(cfg.to_string());
    let py_path = stage_flat_script("mock-server.py", include_str!("../scripts/mock-server.py"))?;
    let js_path = stage_flat_script("mock-server.mjs", include_str!("../scripts/mock-server.mjs"))?;
    let py_cmd = Command::new("python3").args([py_path, encoded.clone()]);
    let node_cmd = Command::new("node").args([js_path, encoded]);

    if req.method == "MOCK_WS" {
        host::start(&node_cmd, project).or_else(|_| host::start(&py_cmd, project))
    } else {
        host::start(&py_cmd, project).or_else(|_| host::start(&node_cmd, project))
    }
}

/// Execute `run #Name` or `run other.http` request chaining.
pub fn resolve_run_targets(
    doc: &HttpDocument,
    req: &HttpRequestBlock,
    file_path: &str,
    project: Option<&Project>,
) -> Vec<(HttpDocument, HttpRequestBlock, String)> {
    let root = project.and_then(|p| p.root().ok()).unwrap_or_default();
    match &req.kind {
        RequestKind::RunRequest(target_name) => {
            // Search current file first, then imported files
            if let Some(found) = doc
                .requests
                .iter()
                .find(|r| r.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(target_name)))
            {
                return vec![(doc.clone(), found.clone(), file_path.to_string())];
            }
            if let Some(proj) = project {
                for imp in &doc.imports {
                    let imp_rel = resolve_relative_to_file(&root, file_path, &imp.path);
                    if let Ok(text) = proj.read_file(&imp_rel) {
                        let imp_doc = parse_http_document(&text);
                        if let Some(found) = imp_doc
                            .requests
                            .iter()
                            .find(|r| {
                                r.name
                                    .as_deref()
                                    .is_some_and(|n| n.eq_ignore_ascii_case(target_name))
                            })
                            .cloned()
                        {
                            return vec![(imp_doc, found, join_root(&root, &imp_rel))];
                        }
                    }
                }
            }
            Vec::new()
        }
        RequestKind::RunFile(target_file) => {
            if let Some(proj) = project {
                let rel = resolve_relative_to_file(&root, file_path, target_file);
                if let Ok(text) = proj.read_file(&rel) {
                    let target_doc = parse_http_document(&text);
                    let full = join_root(&root, &rel);
                    return target_doc
                        .requests
                        .iter()
                        .cloned()
                        .map(|r| (target_doc.clone(), r, full.clone()))
                        .collect();
                }
            }
            Vec::new()
        }
        _ => vec![(doc.clone(), req.clone(), file_path.to_string())],
    }
}

fn read_upload_bytes(
    project: Option<&Project>,
    root: &str,
    file_path: &str,
    target: &str,
) -> Result<Vec<u8>, String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("empty file path".to_string());
    }
    let mut last_err: Option<String> = None;

    // 1. Try project-relative and project-direct paths first (requires only `project.read`)
    if let Some(proj) = project {
        let rel = resolve_relative_to_file(root, file_path, trimmed);
        match proj.read_bytes(&rel) {
            Ok(bytes) => return Ok(bytes),
            Err(e) => last_err = Some(e.to_string()),
        }
        let clean = trimmed.trim_start_matches("./");
        if clean != rel {
            if let Ok(bytes) = proj.read_bytes(clean) {
                return Ok(bytes);
            }
        }
        if trimmed != rel && trimmed != clean {
            if let Ok(bytes) = proj.read_bytes(trimmed) {
                return Ok(bytes);
            }
        }
    }

    // 2. Try sibling path relative to the `.http` file (covers scratches directory)
    let norm_fp = file_path.replace('\\', "/");
    if !trimmed.starts_with('/') && !trimmed.starts_with('~') {
        if let Some((dir, _)) = norm_fp.rsplit_once('/') {
            let clean = trimmed.trim_start_matches("./");
            let sib = format!("{dir}/{clean}");
            match host::fs::read_bytes(&sib) {
                Ok(bytes) => return Ok(bytes),
                Err(e) => last_err = Some(e.to_string()),
            }
        }
    }

    // 3. Try host filesystem read for absolute paths outside project (e.g. `/Users/.../Downloads/...`)
    match host::fs::read_bytes(trimmed) {
        Ok(bytes) => Ok(bytes),
        Err(e) => Err(last_err
            .map(|prev| format!("{e} ({prev})"))
            .unwrap_or_else(|| e.to_string())),
    }
}

fn build_request_body<F>(
    req: &HttpRequestBlock,
    headers: &[(String, String)],
    var_ctx: &mut VariableContext,
    read_bytes: &F,
) -> Result<(Option<Vec<u8>>, Option<String>), Error>
where
    F: Fn(&str) -> Result<Vec<u8>, String>,
{
    let read_opt = |p: &str| read_bytes(p).ok();

    // Body directly from file `< ./file.txt`
    if let Some(file_ref) = &req.body_file_ref {
        let resolved_path = var_ctx.substitute(file_ref, &read_opt);
        let bytes = read_bytes(&resolved_path).map_err(|reason| {
            Error::Failed(format!(
                "无法读取请求体文件 `{resolved_path}`: {reason}\n\
                 请确认文件存在；若文件位于项目目录外（如 ~/Downloads），请在 Settings › Plugins › HTTP Client Pro › Permissions 中开启对应目录的 fs.read 权限，或将文件复制到项目目录内。"
            ))
        })?;
        let preview = format!("< {} ({} bytes)", resolved_path, bytes.len());
        return Ok((Some(bytes), Some(preview)));
    }

    let Some(raw_body) = &req.body else {
        return Ok((None, None));
    };

    let content_type = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("Content-Type"))
        .map(|(_, v)| v.to_ascii_lowercase())
        .unwrap_or_default();

    // Multipart form-data with embedded `< /path/to/file` binary parts (RFC 7578)
    if content_type.contains("multipart/form-data") {
        let mut out: Vec<u8> = Vec::new();
        let mut preview_lines: Vec<String> = Vec::new();
        let lines: Vec<&str> = raw_body.lines().collect();
        let mut in_part_headers = false;
        let mut header_body_sep_emitted = false;

        for idx in 0..lines.len() {
            let line = lines[idx];
            let trimmed = line.trim();

            // Part boundary line (`--WebAppBoundary` or closing `--WebAppBoundary--`)
            if trimmed.starts_with("--") && trimmed.len() > 2 && !trimmed.contains(' ') {
                out.extend_from_slice(trimmed.as_bytes());
                out.extend_from_slice(b"\r\n");
                preview_lines.push(trimmed.to_string());
                in_part_headers = !trimmed.ends_with("--");
                header_body_sep_emitted = false;
                continue;
            }

            if in_part_headers {
                if trimmed.is_empty() {
                    // Single CRLF separator between part headers and part body
                    out.extend_from_slice(b"\r\n");
                    preview_lines.push(String::new());
                    in_part_headers = false;
                    header_body_sep_emitted = true;
                } else {
                    let sub = var_ctx.substitute(line, &read_opt);
                    out.extend_from_slice(sub.as_bytes());
                    out.extend_from_slice(b"\r\n");
                    preview_lines.push(sub);
                }
                continue;
            }

            // Inside part body: skip extra blank lines immediately preceding `< /path/to/file`
            // so we never prepend stray `\r\n` bytes to binary file streams (e.g. `.xlsx` ZIP header `PK\x03\x04`).
            if trimmed.is_empty() {
                let next_non_empty = lines[idx + 1..]
                    .iter()
                    .map(|l| l.trim())
                    .find(|l| !l.is_empty());
                if next_non_empty.is_some_and(|l| l.starts_with("< ") || l.starts_with("--")) {
                    continue;
                }
            }

            if let Some(rest) = trimmed.strip_prefix("< ") {
                let p = var_ctx.substitute(rest.trim(), &read_opt);
                let file_bytes = read_bytes(&p).map_err(|reason| {
                    Error::Failed(format!(
                        "无法读取上传文件 `{p}`: {reason}\n\
                         请确认文件存在；若文件位于项目目录外（如 ~/Downloads），请在 Settings › Plugins › HTTP Client Pro › Permissions 中开启对应目录的 fs.read 权限，或将文件复制到项目目录内。"
                    ))
                })?;
                if !header_body_sep_emitted {
                    out.extend_from_slice(b"\r\n");
                    header_body_sep_emitted = true;
                }
                out.extend_from_slice(&file_bytes);
                out.extend_from_slice(b"\r\n");
                preview_lines.push(format!("< {} ({} bytes)", p, file_bytes.len()));
                continue;
            }

            let sub = var_ctx.substitute(line, &read_opt);
            out.extend_from_slice(sub.as_bytes());
            out.extend_from_slice(b"\r\n");
            preview_lines.push(sub);
        }

        let preview = preview_lines.join("\n");
        return Ok((Some(out), Some(preview)));
    }

    // Multiline form-urlencoded (`key1 = val1 &\n key2 = val2`)
    if content_type.contains("application/x-www-form-urlencoded") {
        let joined: String = raw_body
            .lines()
            .map(|l| l.trim())
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("")
            .split('&')
            .filter(|pair| !pair.trim().is_empty())
            .map(|pair| {
                if let Some((k, v)) = pair.split_once('=') {
                    format!("{}={}", k.trim(), v.trim())
                } else {
                    pair.trim().to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("&");
        let sub = var_ctx.substitute(&joined, &read_opt);
        return Ok((Some(sub.as_bytes().to_vec()), Some(sub)));
    }

    let sub = var_ctx.substitute(raw_body, &read_opt);
    Ok((Some(sub.as_bytes().to_vec()), Some(sub)))
}

fn classify_preview_kind(content_type: &str, body: &[u8]) -> String {
    let ct = content_type.to_ascii_lowercase();
    if ct.contains("image/") {
        return "image".to_string();
    }
    if ct.contains("application/pdf") || body.starts_with(b"%PDF-") {
        return "pdf".to_string();
    }
    if ct.contains("text/html") || ct.contains("application/xhtml") {
        return "html".to_string();
    }
    if ct.contains("json") {
        return "json".to_string();
    }
    if ct.contains("xml") {
        return "xml".to_string();
    }
    if ct.contains("octet-stream") || ct.contains("zip") || ct.contains("audio/") || ct.contains("video/") {
        return "binary".to_string();
    }
    if let Ok(s) = std::str::from_utf8(body) {
        let t = s.trim();
        if (t.starts_with('{') && t.ends_with('}')) || (t.starts_with('[') && t.ends_with(']')) {
            return "json".to_string();
        }
        if t.starts_with("<!DOCTYPE html") || t.starts_with("<html") {
            return "html".to_string();
        }
        if t.starts_with("<?xml") || (t.starts_with('<') && t.ends_with('>')) {
            return "xml".to_string();
        }
        return "text".to_string();
    }
    "binary".to_string()
}

fn make_unique_path(proj: &Project, rel: &str) -> String {
    let (stem, ext) = match rel.rsplit_once('.') {
        Some((s, e)) => (s, format!(".{e}")),
        None => (rel, String::new()),
    };
    for n in 1..1000 {
        let cand = format!("{stem}.{n}{ext}");
        if !proj.exists(&cand).unwrap_or(false) {
            return cand;
        }
    }
    rel.to_string()
}

fn status_reason(code: u16) -> &'static str {
    match code {
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        301 => "Moved Permanently",
        302 => "Found",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        422 => "Unprocessable Entity",
        429 => "Too Many Requests",
        500 => "Internal Server Error",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "",
    }
}

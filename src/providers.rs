use crate::HttpClientPlugin;
use crate::executor::{load_environments, resolve_relative_to_file, join_root};
use crate::headers_doc::{COMMON_HEADERS, header_doc};
use crate::model::{RequestKind, Span};
use crate::parser::request_at_line;
use crate::spring_scanner::{match_endpoint, scan_source_file};
use crate::variables::{BUILTIN_COMPLETIONS, VariableContext};
use openidea_plugin::diagnostics::DiagnosticsProvider;
use openidea_plugin::endpoints::{Endpoint, EndpointsProvider};
use openidea_plugin::hover::{Hover, HoverProvider};
use openidea_plugin::language_features::{
    CodeLens, DocumentSymbol, FoldRange, GutterAction, Injection, Injections, LanguageFeatures,
};
use openidea_plugin::providers::{
    CodeAction, CompletionItem, CompletionKind, Document, PrepareRename, Providers, RenameProvider,
};
use openidea_plugin::search::{SearchItem, SearchPage, SearchProvider, SearchTarget};
use openidea_plugin::semantic_tokens::{SemanticToken, SemanticTokens, TokenKind};
use openidea_plugin::{Diagnostic, Error, Invocation, Location, Position, Range, Severity, TextEdit};

fn span_to_range(s: Span) -> Range {
    Range::new(
        Position::new(s.start_line, s.start_col),
        Position::new(s.end_line, s.end_col),
    )
}

fn line_at<'a>(text: &'a str, line: u32) -> &'a str {
    text.lines().nth(line as usize).unwrap_or("")
}

fn json_key_at_position(line: &str, col: u32) -> Option<(String, u32, u32)> {
    // Detect `"fieldName": ...` when cursor is inside `"fieldName"`
    let mut cur_utf16 = 0u32;
    let mut in_str = false;
    let mut str_start_byte = 0usize;
    let mut str_start_col = 0u32;

    for (b_idx, ch) in line.char_indices() {
        let ch_w = ch.len_utf16() as u32;
        if ch == '"' {
            if !in_str {
                in_str = true;
                str_start_byte = b_idx + 1;
                str_start_col = cur_utf16 + 1;
            } else {
                let str_end_col = cur_utf16;
                let after = line[b_idx + 1..].trim_start();
                if after.starts_with(':') && col >= str_start_col.saturating_sub(1) && col <= str_end_col + 1 {
                    let key = line[str_start_byte..b_idx].to_string();
                    return Some((key, str_start_col, str_end_col));
                }
                in_str = false;
            }
        }
        cur_utf16 += ch_w;
    }
    None
}

impl Providers for HttpClientPlugin {
    fn completion(
        &mut self,
        doc: &Document,
        at: Position,
        _trigger: Option<&str>,
    ) -> Vec<CompletionItem> {
        if doc.language != "http" && !doc.path.ends_with(".http") && !doc.path.ends_with(".rest") {
            return Vec::new();
        }
        let parsed = self.parse_cached(&doc.path, doc.version, &doc.text);
        let line = line_at(&doc.text, at.line);
        let prefix: String = line
            .chars()
            .scan(0u32, |acc, c| {
                let next = *acc + c.len_utf16() as u32;
                if next <= at.character {
                    *acc = next;
                    Some(c)
                } else {
                    None
                }
            })
            .collect();

        let mut items = Vec::new();

        // 1. Inside `{{...` variable completion
        if let Some(open_idx) = prefix.rfind("{{") {
            if !prefix[open_idx..].contains("}}") {
                for fv in &parsed.variables {
                    let mut it = CompletionItem::new(&fv.name, CompletionKind::Variable);
                    it.detail = Some(format!("@var = {}", fv.value));
                    items.push(it);
                }
                for (k, v) in &self.global_vars {
                    let mut it = CompletionItem::new(k, CompletionKind::Variable);
                    it.detail = Some(format!("global = {v}"));
                    items.push(it);
                }
                for (k, v) in &self.cached_env_vars {
                    let mut it = CompletionItem::new(k, CompletionKind::Constant);
                    it.detail = Some(format!("env = {v}"));
                    items.push(it);
                }
                for (name, desc) in BUILTIN_COMPLETIONS {
                    let mut it = CompletionItem::new(name, CompletionKind::Function);
                    it.detail = Some((*desc).to_string());
                    items.push(it);
                }
                return items;
            }
        }

        // 2. Request line URL completion from SpringMVC Controllers
        if let Some(req) = request_at_line(&parsed, at.line) {
            if at.line == req.request_line {
                for ep in &self.api_index.endpoints {
                    let mut it = CompletionItem::new(&ep.path, CompletionKind::Method);
                    it.detail = Some(format!("{} {}#{}", ep.http_method, ep.class_name, ep.method_name));
                    it.documentation = ep.doc.clone();
                    items.push(it);
                }
                return items;
            }

            // 3. JSON body key completion from SpringMVC Controller DTO Bean
            if let (Some(bs), Some(be)) = (req.body_start_line, req.body_end_line) {
                if at.line >= bs && at.line <= be && req.is_json_body() {
                    if let Some(ep) = match_endpoint(&self.api_index, &req.method, &req.url) {
                        if let Some(dto_type) = &ep.request_body_type {
                            if let Some(bean) = self.api_index.beans.get(dto_type) {
                                for f in &bean.fields {
                                    let mut it = CompletionItem::new(&f.name, CompletionKind::Field);
                                    it.detail = Some(format!("{}: {}", bean.name, f.field_type));
                                    it.documentation = f.doc.clone();
                                    it.insert_text = format!("\"{}\": ", f.name);
                                    items.push(it);
                                }
                                return items;
                            }
                        }
                    }
                }
            }

            // 4. Dubbo Interface / Method header value completion
            if let Some((hk, _)) = prefix.split_once(':') {
                let hk_trim = hk.trim();
                if hk_trim.eq_ignore_ascii_case("Interface") || hk_trim.eq_ignore_ascii_case("Interface-Name") {
                    for iface in &self.api_index.dubbo_interfaces {
                        let mut it = CompletionItem::new(&iface.interface_name, CompletionKind::Interface);
                        it.detail = Some(iface.simple_name.clone());
                        items.push(it);
                    }
                    return items;
                }
                if hk_trim.eq_ignore_ascii_case("Method") {
                    let target_iface = req
                        .header_value("Interface-Name")
                        .or_else(|| req.header_value("Interface"))
                        .unwrap_or("");
                    for iface in &self.api_index.dubbo_interfaces {
                        if target_iface.is_empty()
                            || iface.interface_name == target_iface
                            || iface.simple_name == target_iface
                        {
                            for m in &iface.methods {
                                let mut it = CompletionItem::new(&m.name, CompletionKind::Method);
                                it.detail = Some(format!("{} -> {}", iface.simple_name, m.return_type));
                                it.documentation = m.doc.clone();
                                items.push(it);
                            }
                        }
                    }
                    return items;
                }
            }

            // 5. Header name completion
            if at.line > req.request_line
                && req.body_start_line.is_none_or(|bs| at.line < bs)
                && !prefix.contains(':')
            {
                for (name, sample, doc_str) in COMMON_HEADERS {
                    let mut it = CompletionItem::new(name, CompletionKind::Property);
                    it.detail = Some((*sample).to_string());
                    it.documentation = Some((*doc_str).to_string());
                    it.insert_text = format!("{name}: {sample}");
                    items.push(it);
                }
                return items;
            }
        }

        // 6. Top-level method completion
        if prefix.trim().is_empty() || !prefix.contains(' ') {
            for method in [
                "GET", "POST", "PUT", "DELETE", "PATCH", "HEAD", "OPTIONS",
                "WEBSOCKET", "DUBBO", "MOCK_SERVER", "MOCK_WS", "MOCK_DUBBO", "MOCK_FTP", "MOCK_SFTP",
            ] {
                let mut it = CompletionItem::new(method, CompletionKind::Keyword);
                it.insert_text = format!("{method} ");
                items.push(it);
            }
        }

        items
    }

    fn definition(&mut self, doc: &Document, at: Position) -> Vec<Location> {
        if doc.language != "http" && !doc.path.ends_with(".http") && !doc.path.ends_with(".rest") {
            return Vec::new();
        }
        let parsed = self.parse_cached(&doc.path, doc.version, &doc.text);

        // 1. Variable reference `{{var}}` -> `@var` or env JSON file
        for vref in &parsed.variable_refs {
            if vref.span.contains(at.line, at.character) {
                if let Some(fv) = parsed.variables.iter().find(|v| v.name == vref.name) {
                    return vec![Location {
                        path: doc.path.clone(),
                        range: span_to_range(fv.name_span),
                    }];
                }
                if let Some((path, line, col)) = self
                    .cached_envs
                    .find_variable_definition(&vref.name, self.active_env.as_deref())
                {
                    return vec![Location {
                        path,
                        range: Range::new(Position::new(line, col), Position::new(line, col + vref.name.len() as u32)),
                    }];
                }
            }
        }

        // 2. `import other.http` -> jump to file
        for imp in &parsed.imports {
            if imp.line == at.line && !self.project_root.is_empty() {
                let rel = resolve_relative_to_file(&self.project_root, &doc.path, &imp.path);
                return vec![Location {
                    path: join_root(&self.project_root, &rel),
                    range: Range::default(),
                }];
            }
        }

        if let Some(req) = request_at_line(&parsed, at.line) {
            // 3. URL -> SpringMVC Controller method
            if at.line == req.request_line && req.url_span.contains(at.line, at.character) {
                if let Some(ep) = match_endpoint(&self.api_index, &req.method, &req.url) {
                    return vec![Location {
                        path: ep.file_path.clone(),
                        range: Range::new(
                            Position::new(ep.line, ep.col),
                            Position::new(ep.line, ep.col + ep.method_name.len() as u32),
                        ),
                    }];
                }
            }

            // 4. Dubbo Interface / Method headers -> Java interface / method
            for h in &req.headers {
                if h.line == at.line {
                    if h.name.eq_ignore_ascii_case("Interface") || h.name.eq_ignore_ascii_case("Interface-Name") {
                        if let Some(iface) = self
                            .api_index
                            .dubbo_interfaces
                            .iter()
                            .find(|i| i.interface_name == h.value || i.simple_name == h.value)
                        {
                            return vec![Location {
                                path: iface.file_path.clone(),
                                range: Range::new(Position::new(iface.line, 0), Position::new(iface.line, 0)),
                            }];
                        }
                    }
                    if h.name.eq_ignore_ascii_case("Method") {
                        let target_iface = req
                            .header_value("Interface-Name")
                            .or_else(|| req.header_value("Interface"))
                            .unwrap_or("");
                        for iface in &self.api_index.dubbo_interfaces {
                            if target_iface.is_empty()
                                || iface.interface_name == target_iface
                                || iface.simple_name == target_iface
                            {
                                if let Some(m) = iface.methods.iter().find(|m| m.name == h.value) {
                                    return vec![Location {
                                        path: iface.file_path.clone(),
                                        range: Range::new(Position::new(m.line, 0), Position::new(m.line, 0)),
                                    }];
                                }
                            }
                        }
                    }
                }
            }

            // 5. JSON body property key -> SpringMVC Controller DTO Bean field
            if let (Some(bs), Some(be)) = (req.body_start_line, req.body_end_line) {
                if at.line >= bs && at.line <= be && req.is_json_body() {
                    let line = line_at(&doc.text, at.line);
                    if let Some((key, _, _)) = json_key_at_position(line, at.character) {
                        if let Some(ep) = match_endpoint(&self.api_index, &req.method, &req.url) {
                            let candidates = [ep.request_body_type.as_deref(), ep.return_type.as_deref()];
                            for ty in candidates.into_iter().flatten() {
                                if let Some(bean) = self.api_index.beans.get(ty) {
                                    if let Some(f) = bean.fields.iter().find(|f| f.name == key) {
                                        return vec![Location {
                                            path: f.file_path.clone(),
                                            range: Range::new(
                                                Position::new(f.line, f.col),
                                                Position::new(f.line, f.col + f.name.len() as u32),
                                            ),
                                        }];
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        Vec::new()
    }

    fn code_actions(&mut self, doc: &Document, selection: Range) -> Vec<CodeAction> {
        if doc.language != "http" && !doc.path.ends_with(".http") && !doc.path.ends_with(".rest") {
            return Vec::new();
        }
        let parsed = self.parse_cached(&doc.path, doc.version, &doc.text);
        let mut actions = Vec::new();
        if let Some(req) = request_at_line(&parsed, selection.start.line) {
            // Quick fix to format JSON body
            if let (Some(bs), Some(be), Some(body)) = (req.body_start_line, req.body_end_line, &req.body) {
                if req.is_json_body() {
                    if let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
                        if let Ok(pretty) = serde_json::to_string_pretty(&val) {
                            if pretty != *body {
                                let end_col = line_at(&doc.text, be).encode_utf16().count() as u32;
                                actions.push(CodeAction {
                                    title: "Format JSON Request Body".to_string(),
                                    kind: Some("refactor".to_string()),
                                    preferred: false,
                                    edits: vec![(
                                        doc.path.clone(),
                                        vec![TextEdit {
                                            range: Range::new(Position::new(bs, 0), Position::new(be, end_col)),
                                            text: pretty,
                                        }],
                                    )],
                                    data: None,
                                });
                            }
                        }
                    }
                }
            }
        }
        actions
    }
}

impl HoverProvider for HttpClientPlugin {
    fn hover(&mut self, doc: &Document, at: Position) -> Option<Hover> {
        if doc.language != "http" && !doc.path.ends_with(".http") && !doc.path.ends_with(".rest") {
            return None;
        }
        let parsed = self.parse_cached(&doc.path, doc.version, &doc.text);

        // 1. Variable hover `{{var}}`
        for vref in &parsed.variable_refs {
            if vref.span.contains(at.line, at.character) {
                let mut vctx = VariableContext::new(self.project_root.clone(), String::new());
                for fv in &parsed.variables {
                    vctx.file_vars.insert(fv.name.clone(), fv.value.clone());
                }
                vctx.global_vars = self.global_vars.clone();
                let (shared, pub_e, priv_e) = self.cached_envs.vars_for_env(self.active_env.as_deref());
                vctx.shared_env = shared;
                vctx.public_env = pub_e;
                vctx.private_env = priv_e;

                if let Some((val, source)) = vctx.lookup_with_source(&vref.name) {
                    let md = format!(
                        "**Variable** `{{{}}}`\n\n- **Value**: `{}`\n- **Source**: {}",
                        vref.name, val, source
                    );
                    return Some(Hover::new(md).range(span_to_range(vref.span)));
                } else {
                    return Some(
                        Hover::new(format!("**Unresolved variable** `{{{}}}`", vref.name))
                            .range(span_to_range(vref.span)),
                    );
                }
            }
        }

        if let Some(req) = request_at_line(&parsed, at.line) {
            // 2. URL hover -> SpringMVC Controller method details
            if at.line == req.request_line && req.url_span.contains(at.line, at.character) {
                if let Some(ep) = match_endpoint(&self.api_index, &req.method, &req.url) {
                    let mut md = format!(
                        "**SpringMVC Endpoint** `{} {}`\n\n```java\n{}#{}\n{}\n```",
                        ep.http_method, ep.path, ep.class_name, ep.method_name, ep.signature
                    );
                    if let Some(d) = &ep.doc {
                        md.push_str(&format!("\n\n{d}"));
                    }
                    return Some(Hover::new(md).range(span_to_range(req.url_span)));
                }
            }

            // 3. Header name hover -> HTTP/Dubbo header docs
            for h in &req.headers {
                if h.name_span.contains(at.line, at.character) {
                    if let Some(d) = header_doc(&h.name) {
                        return Some(
                            Hover::new(format!("**Header `{}`**\n\n{}", h.name, d))
                                .range(span_to_range(h.name_span)),
                        );
                    }
                }
            }

            // 4. JSON property key hover -> SpringMVC Controller DTO Bean field info
            if let (Some(bs), Some(be)) = (req.body_start_line, req.body_end_line) {
                if at.line >= bs && at.line <= be && req.is_json_body() {
                    let line = line_at(&doc.text, at.line);
                    if let Some((key, s_col, e_col)) = json_key_at_position(line, at.character) {
                        if let Some(ep) = match_endpoint(&self.api_index, &req.method, &req.url) {
                            let candidates = [ep.request_body_type.as_deref(), ep.return_type.as_deref()];
                            for ty in candidates.into_iter().flatten() {
                                if let Some(bean) = self.api_index.beans.get(ty) {
                                    if let Some(f) = bean.fields.iter().find(|f| f.name == key) {
                                        let mut md = format!(
                                            "**{}.{}** : `{}`",
                                            bean.full_name, f.name, f.field_type
                                        );
                                        if let Some(d) = &f.doc {
                                            md.push_str(&format!("\n\n{d}"));
                                        }
                                        return Some(Hover::new(md).range(Range::new(
                                            Position::new(at.line, s_col),
                                            Position::new(at.line, e_col),
                                        )));
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        None
    }
}

impl LanguageFeatures for HttpClientPlugin {
    fn code_lenses(&mut self, doc: &Document) -> Vec<CodeLens> {
        if doc.language != "http" && !doc.path.ends_with(".http") && !doc.path.ends_with(".rest") {
            return Vec::new();
        }
        self.last_http_file_path = Some(doc.path.clone());
        let env_label = self.active_env.as_deref().unwrap_or("未选择");
        let top = Range::new(Position::new(0, 0), Position::new(0, 0));
        vec![
            CodeLens {
                range: top,
                title: format!("🌐 HttpClient 环境: {env_label} ▾"),
                command: "switch-env".to_string(),
                argument: None,
            },
            CodeLens {
                range: top,
                title: "▶ 运行全部".to_string(),
                command: "run-all".to_string(),
                argument: None,
            },
        ]
    }

    fn gutter_actions(&mut self, doc: &Document) -> Vec<GutterAction> {
        // Java / Kotlin SpringMVC Controller -> "Open in HTTP Client" gutter action
        if doc.language == "java"
            || doc.language == "kotlin"
            || doc.path.ends_with(".java")
            || doc.path.ends_with(".kt")
        {
            if !doc.text.contains("Mapping") {
                return Vec::new();
            }
            let mut local_idx = crate::model::ProjectApiIndex::default();
            scan_source_file(&doc.path, &doc.text, &mut local_idx);
            return local_idx
                .endpoints
                .into_iter()
                .map(|ep| {
                    let arg = serde_json::json!({
                        "method": ep.http_method,
                        "path": ep.path,
                        "className": ep.class_name,
                        "methodName": ep.method_name,
                    })
                    .to_string();
                    GutterAction {
                        line: ep.line,
                        icon: Some("run".to_string()),
                        tooltip: format!("Open {} {} in HTTP Client", ep.http_method, ep.path),
                        command: "generate-from-endpoint".to_string(),
                        argument: Some(arg),
                    }
                })
                .collect();
        }

        // `.http` / `.rest` files -> Distinct protocol-specific custom gutter icons so our plugin's
        // run actions are immediately distinguishable from OpenIDEA's built-in plain green triangle.
        if doc.language == "http" || doc.path.ends_with(".http") || doc.path.ends_with(".rest") {
            self.last_http_file_path = Some(doc.path.clone());
            let parsed = self.parse_cached(&doc.path, doc.version, &doc.text);
            return parsed
                .requests
                .iter()
                .map(|req| {
                    let (icon, tooltip) = match req.kind {
                        RequestKind::WebSocket => (
                            "icons/run-ws.svg",
                            format!("[HttpClient] Connect WebSocket: {}", req.display_title()),
                        ),
                        RequestKind::Dubbo => (
                            "icons/run-dubbo.svg",
                            format!("[HttpClient] Invoke Dubbo: {}", req.display_title()),
                        ),
                        RequestKind::MockServer
                        | RequestKind::MockWs
                        | RequestKind::MockDubbo
                        | RequestKind::MockFtp
                        | RequestKind::MockSftp => (
                            "icons/run-mock.svg",
                            format!("[HttpClient] Start {}: {}", req.method, req.url),
                        ),
                        _ => (
                            "icons/run-http.svg",
                            format!("[HttpClient] Run {}: {}", req.method, req.display_title()),
                        ),
                    };
                    GutterAction {
                        line: req.request_line,
                        icon: Some(icon.to_string()),
                        tooltip,
                        command: "run-request".to_string(),
                        argument: Some(req.index.to_string()),
                    }
                })
                .collect();
        }

        Vec::new()
    }

    fn folding(&mut self, doc: &Document) -> Vec<FoldRange> {
        if doc.language != "http" && !doc.path.ends_with(".http") && !doc.path.ends_with(".rest") {
            return Vec::new();
        }
        let parsed = self.parse_cached(&doc.path, doc.version, &doc.text);
        let mut folds = Vec::new();
        for s in &parsed.global_scripts {
            if s.end_line > s.start_line {
                folds.push(FoldRange {
                    start_line: s.start_line,
                    end_line: s.end_line,
                    kind: "region".to_string(),
                });
            }
        }
        for r in &parsed.requests {
            if r.end_line > r.start_line {
                folds.push(FoldRange {
                    start_line: r.start_line,
                    end_line: r.end_line,
                    kind: "region".to_string(),
                });
            }
            for s in r.pre_scripts.iter().chain(r.post_scripts.iter()) {
                if s.end_line > s.start_line {
                    folds.push(FoldRange {
                        start_line: s.start_line,
                        end_line: s.end_line,
                        kind: "region".to_string(),
                    });
                }
            }
        }
        folds
    }

    fn document_symbols(&mut self, doc: &Document) -> Vec<DocumentSymbol> {
        if doc.language != "http" && !doc.path.ends_with(".http") && !doc.path.ends_with(".rest") {
            return Vec::new();
        }
        let parsed = self.parse_cached(&doc.path, doc.version, &doc.text);
        let mut syms = Vec::new();
        for fv in &parsed.variables {
            syms.push(DocumentSymbol {
                name: format!("@{}", fv.name),
                detail: fv.value.clone(),
                kind: "variable".to_string(),
                range: span_to_range(fv.name_span),
                selection_range: span_to_range(fv.name_span),
                parent: None,
            });
        }
        for r in &parsed.requests {
            let end_col = line_at(&doc.text, r.end_line).encode_utf16().count() as u32;
            syms.push(DocumentSymbol {
                name: r.display_title(),
                detail: r.method.clone(),
                kind: "method".to_string(),
                range: Range::new(Position::new(r.start_line, 0), Position::new(r.end_line, end_col)),
                selection_range: span_to_range(r.method_span),
                parent: None,
            });
        }
        syms
    }
}

impl SemanticTokens for HttpClientPlugin {
    fn semantic_tokens(&mut self, doc: &Document) -> Vec<SemanticToken> {
        if doc.language != "http" && !doc.path.ends_with(".http") && !doc.path.ends_with(".rest") {
            return Vec::new();
        }
        let parsed = self.parse_cached(&doc.path, doc.version, &doc.text);
        let mut tokens = Vec::new();
        for fv in &parsed.variables {
            tokens.push(SemanticToken::new(span_to_range(fv.name_span), TokenKind::Variable));
        }
        for r in &parsed.requests {
            if r.method_span.end_col > r.method_span.start_col {
                tokens.push(SemanticToken::new(span_to_range(r.method_span), TokenKind::Keyword));
            }
            if r.url_span.end_col > r.url_span.start_col {
                tokens.push(SemanticToken::new(span_to_range(r.url_span), TokenKind::String));
            }
            for h in &r.headers {
                tokens.push(SemanticToken::new(span_to_range(h.name_span), TokenKind::Property));
            }
        }
        for vref in &parsed.variable_refs {
            tokens.push(SemanticToken::new(span_to_range(vref.span), TokenKind::Macro));
        }
        tokens
    }
}

impl DiagnosticsProvider for HttpClientPlugin {
    fn diagnostics(&mut self, doc: &Document) -> Vec<Diagnostic> {
        if doc.language != "http" && !doc.path.ends_with(".http") && !doc.path.ends_with(".rest") {
            return Vec::new();
        }
        let parsed = self.parse_cached(&doc.path, doc.version, &doc.text);
        let mut diags = Vec::new();

        // Check Dubbo requests have Interface & Method headers
        for req in &parsed.requests {
            if req.kind == RequestKind::Dubbo {
                let has_iface = req.header_value("Interface").is_some()
                    || req.header_value("Interface-Name").is_some();
                if !has_iface {
                    diags.push(
                        Diagnostic::new(
                            span_to_range(req.url_span),
                            Severity::Warning,
                            "Dubbo request is missing `Interface:` or `Interface-Name:` header",
                        )
                        .code("dubbo-missing-interface"),
                    );
                }
                if req.header_value("Method").is_none() {
                    diags.push(
                        Diagnostic::new(
                            span_to_range(req.url_span),
                            Severity::Warning,
                            "Dubbo request is missing `Method:` header",
                        )
                        .code("dubbo-missing-method"),
                    );
                }
            }
        }

        // Check unresolved `{{variables}}`
        let (shared, pub_e, priv_e) = self.cached_envs.vars_for_env(self.active_env.as_deref());
        for vref in &parsed.variable_refs {
            let n = vref.name.as_str();
            if n.starts_with('$') {
                continue;
            }
            let known = parsed.variables.iter().any(|v| v.name == n)
                || self.global_vars.contains_key(n)
                || priv_e.contains_key(n)
                || pub_e.contains_key(n)
                || shared.contains_key(n)
                || doc.text.contains(&format!("variables.set('{n}'"))
                || doc.text.contains(&format!("variables.set(\"{n}\""))
                || doc.text.contains(&format!("global.set('{n}'"))
                || doc.text.contains(&format!("global.set(\"{n}\""));
            if !known {
                diags.push(
                    Diagnostic::new(
                        span_to_range(vref.span),
                        Severity::Warning,
                        format!("Unresolved HTTP variable `{{{n}}}` (define via `@{n}=...` or in `http-client.env.json`)"),
                    )
                    .code("http-unresolved-var"),
                );
            }
        }

        diags
    }
}

impl Injections for HttpClientPlugin {
    fn injections(&mut self, doc: &Document) -> Vec<Injection> {
        if doc.language != "http" && !doc.path.ends_with(".http") && !doc.path.ends_with(".rest") {
            return Vec::new();
        }
        let parsed = self.parse_cached(&doc.path, doc.version, &doc.text);
        let mut out = Vec::new();
        for s in &parsed.global_scripts {
            out.push(Injection {
                range: span_to_range(s.code_span),
                language: "javascript".to_string(),
            });
        }
        for r in &parsed.requests {
            for s in r.pre_scripts.iter().chain(r.post_scripts.iter()) {
                if s.file_path.is_none() {
                    out.push(Injection {
                        range: span_to_range(s.code_span),
                        language: "javascript".to_string(),
                    });
                }
            }
            if let (Some(bs), Some(be)) = (r.body_start_line, r.body_end_line) {
                if r.is_json_body() && r.body_file_ref.is_none() {
                    let end_col = line_at(&doc.text, be).encode_utf16().count() as u32;
                    out.push(Injection {
                        range: Range::new(Position::new(bs, 0), Position::new(be, end_col)),
                        language: "json".to_string(),
                    });
                }
            }
        }
        out
    }
}

impl RenameProvider for HttpClientPlugin {
    fn prepare_rename(&mut self, doc: &Document, at: Position) -> Option<PrepareRename> {
        if doc.language != "http" && !doc.path.ends_with(".http") && !doc.path.ends_with(".rest") {
            return None;
        }
        let parsed = self.parse_cached(&doc.path, doc.version, &doc.text);
        for fv in &parsed.variables {
            if fv.name_span.contains(at.line, at.character) {
                return Some(PrepareRename {
                    range: span_to_range(fv.name_span),
                    placeholder: Some(fv.name.clone()),
                });
            }
        }
        for vref in &parsed.variable_refs {
            if vref.span.contains(at.line, at.character) && !vref.name.starts_with('$') {
                let inner = Range::new(
                    Position::new(vref.span.start_line, vref.span.start_col + 2),
                    Position::new(vref.span.end_line, vref.span.end_col.saturating_sub(2)),
                );
                return Some(PrepareRename {
                    range: inner,
                    placeholder: Some(vref.name.clone()),
                });
            }
        }
        None
    }

    fn rename(
        &mut self,
        doc: &Document,
        at: Position,
        new_name: &str,
    ) -> Result<Vec<(String, Vec<TextEdit>)>, Error> {
        let parsed = self.parse_cached(&doc.path, doc.version, &doc.text);
        let mut target_name = None;
        for fv in &parsed.variables {
            if fv.name_span.contains(at.line, at.character) {
                target_name = Some(fv.name.clone());
                break;
            }
        }
        if target_name.is_none() {
            for vref in &parsed.variable_refs {
                if vref.span.contains(at.line, at.character) && !vref.name.starts_with('$') {
                    target_name = Some(vref.name.clone());
                    break;
                }
            }
        }
        let Some(old_name) = target_name else {
            return Ok(Vec::new());
        };
        let mut edits = Vec::new();
        for fv in &parsed.variables {
            if fv.name == old_name {
                edits.push(TextEdit {
                    range: span_to_range(fv.name_span),
                    text: new_name.to_string(),
                });
            }
        }
        for vref in &parsed.variable_refs {
            if vref.name == old_name {
                edits.push(TextEdit {
                    range: Range::new(
                        Position::new(vref.span.start_line, vref.span.start_col + 2),
                        Position::new(vref.span.end_line, vref.span.end_col.saturating_sub(2)),
                    ),
                    text: new_name.to_string(),
                });
            }
        }
        Ok(vec![(doc.path.clone(), edits)])
    }
}

impl EndpointsProvider for HttpClientPlugin {
    fn endpoints(&mut self, ctx: &Invocation) -> Result<Vec<Endpoint>, Error> {
        if let Some(proj) = ctx.project() {
            self.refresh_project_index(&proj);
        }
        Ok(self
            .api_index
            .endpoints
            .iter()
            .map(|ep| Endpoint {
                method: Some(ep.http_method.clone()),
                path: ep.path.clone(),
                framework: "SpringMVC".to_string(),
                handler: Some(format!("{}#{}", ep.class_name, ep.method_name)),
                location: Location {
                    path: ep.file_path.clone(),
                    range: Range::new(
                        Position::new(ep.line, ep.col),
                        Position::new(ep.line, ep.col + ep.method_name.len() as u32),
                    ),
                },
            })
            .collect())
    }
}

impl SearchProvider for HttpClientPlugin {
    fn search(
        &mut self,
        _category: &str,
        query: &str,
        limit: u32,
        ctx: &Invocation,
    ) -> Result<SearchPage, Error> {
        if !self.api_index_loaded {
            if let Some(proj) = ctx.project() {
                self.refresh_project_index(&proj);
            }
        }
        let q = query.trim().to_ascii_lowercase();
        let mut items = Vec::new();
        for (idx, ep) in self.api_index.endpoints.iter().enumerate() {
            let haystack = format!(
                "{} {} {} {}",
                ep.http_method, ep.path, ep.class_name, ep.method_name
            )
            .to_ascii_lowercase();
            if q.is_empty() || haystack.contains(&q) {
                items.push(SearchItem {
                    id: format!("ep-{idx}"),
                    title: format!("[{}] {}", ep.http_method, ep.path),
                    description: Some(format!(
                        "{}#{} — {}",
                        ep.class_name,
                        ep.method_name,
                        ep.doc.as_deref().unwrap_or(&ep.file_path)
                    )),
                    target: SearchTarget::Location(Location {
                        path: ep.file_path.clone(),
                        range: Range::new(
                            Position::new(ep.line, ep.col),
                            Position::new(ep.line, ep.col + ep.method_name.len() as u32),
                        ),
                    }),
                });
                if items.len() >= limit as usize {
                    break;
                }
            }
        }
        Ok(SearchPage {
            has_more: items.len() >= limit as usize,
            items,
        })
    }
}

/// Refresh cached env vars for completion/hover/diagnostics when a file is opened or saved.
pub fn refresh_env_cache(plugin: &mut HttpClientPlugin, project: Option<&openidea_plugin::Project>, file_path: &str) {
    let envs = load_environments(project, file_path);
    plugin.ensure_active_env(&envs);
    let (shared, pub_e, priv_e) = envs.vars_for_env(plugin.active_env.as_deref());
    let mut merged = shared;
    merged.extend(pub_e);
    merged.extend(priv_e);
    plugin.cached_envs = envs;
    plugin.cached_env_vars = merged;
    plugin.update_status_bar();
}

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 0-based line and UTF-16 column span in a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Span {
    pub start_line: u32,
    pub start_col: u32,
    pub end_line: u32,
    pub end_col: u32,
}

impl Span {
    pub fn new(start_line: u32, start_col: u32, end_line: u32, end_col: u32) -> Self {
        Self {
            start_line,
            start_col,
            end_line,
            end_col,
        }
    }

    pub fn contains(&self, line: u32, col: u32) -> bool {
        if line < self.start_line || line > self.end_line {
            return false;
        }
        if line == self.start_line && col < self.start_col {
            return false;
        }
        if line == self.end_line && col > self.end_col {
            return false;
        }
        true
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RequestKind {
    Http,
    WebSocket,
    Dubbo,
    MockServer,
    MockWs,
    MockDubbo,
    MockFtp,
    MockSftp,
    RunRequest(String),
    RunFile(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileVariable {
    pub name: String,
    pub value: String,
    pub line: u32,
    pub name_span: Span,
    pub value_span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Directive {
    pub name: String,
    pub value: Option<String>,
    pub line: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeaderLine {
    pub name: String,
    pub value: String,
    pub line: u32,
    pub name_span: Span,
    pub value_span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScriptBlock {
    pub code: String,
    pub file_path: Option<String>,
    pub start_line: u32,
    pub end_line: u32,
    pub code_span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponseRedirect {
    pub path: String,
    pub overwrite: bool,
    pub line: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VariableRef {
    pub raw: String,
    pub name: String,
    pub span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportDirective {
    pub path: String,
    pub line: u32,
    pub path_span: Span,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpRequestBlock {
    pub index: usize,
    pub name: Option<String>,
    pub kind: RequestKind,
    pub method: String,
    pub url: String,
    pub http_version: Option<String>,
    pub start_line: u32,
    pub end_line: u32,
    pub request_line: u32,
    pub method_span: Span,
    pub url_span: Span,
    pub directives: Vec<Directive>,
    pub headers: Vec<HeaderLine>,
    pub body: Option<String>,
    pub body_start_line: Option<u32>,
    pub body_end_line: Option<u32>,
    pub body_file_ref: Option<String>,
    pub pre_scripts: Vec<ScriptBlock>,
    pub post_scripts: Vec<ScriptBlock>,
    pub response_redirect: Option<ResponseRedirect>,
}

impl HttpRequestBlock {
    pub fn display_title(&self) -> String {
        if let Some(name) = &self.name {
            if !name.trim().is_empty() {
                return name.trim().to_string();
            }
        }
        format!("{} {}", self.method, self.url)
    }

    pub fn directive_value(&self, key: &str) -> Option<&str> {
        self.directives
            .iter()
            .find(|d| d.name.eq_ignore_ascii_case(key))
            .and_then(|d| d.value.as_deref())
    }

    pub fn has_directive(&self, key: &str) -> bool {
        self.directives
            .iter()
            .any(|d| d.name.eq_ignore_ascii_case(key))
    }

    pub fn header_value(&self, key: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(key))
            .map(|h| h.value.as_str())
    }

    pub fn is_json_body(&self) -> bool {
        if let Some(ct) = self.header_value("Content-Type") {
            if ct.to_ascii_lowercase().contains("json") {
                return true;
            }
        }
        if matches!(self.kind, RequestKind::Dubbo | RequestKind::MockDubbo) {
            return true;
        }
        if let Some(body) = &self.body {
            let t = body.trim();
            return (t.starts_with('{') && t.ends_with('}'))
                || (t.starts_with('[') && t.ends_with(']'));
        }
        false
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HttpDocument {
    pub imports: Vec<ImportDirective>,
    pub global_directives: Vec<Directive>,
    pub global_scripts: Vec<ScriptBlock>,
    pub variables: Vec<FileVariable>,
    pub requests: Vec<HttpRequestBlock>,
    pub variable_refs: Vec<VariableRef>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CookieEntry {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub expires: Option<i64>,
    pub secure: bool,
    pub http_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestResult {
    pub name: String,
    pub passed: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HttpResponseRecord {
    pub id: String,
    pub timestamp_ms: u64,
    pub request_title: String,
    pub protocol: String,
    pub method: String,
    pub url: String,
    pub request_headers: Vec<(String, String)>,
    pub request_body: Option<String>,
    #[serde(default)]
    pub raw_url: Option<String>,
    #[serde(default)]
    pub raw_headers: Vec<(String, String)>,
    #[serde(default)]
    pub raw_body: Option<String>,
    #[serde(default)]
    pub source_file: Option<String>,
    pub status: u16,
    pub status_text: String,
    pub elapsed_ms: u64,
    pub size_bytes: usize,
    pub headers: Vec<(String, String)>,
    pub content_type: String,
    pub body_text: Option<String>,
    pub body_base64: Option<String>,
    pub preview_kind: String, // "json" | "xml" | "html" | "image" | "pdf" | "text" | "binary"
    pub saved_file: Option<String>,
    pub tests: Vec<TestResult>,
    pub logs: Vec<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WsMessage {
    pub direction: String, // "in" | "out" | "sys"
    pub text: String,
    pub timestamp_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MockServerInfo {
    pub id: String,
    pub kind: String,
    pub url: String,
    pub status: String,
    pub logs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpringEndpoint {
    pub http_method: String,
    pub path: String,
    pub class_name: String,
    pub method_name: String,
    pub signature: String,
    pub doc: Option<String>,
    pub file_path: String,
    pub line: u32,
    pub col: u32,
    pub request_body_type: Option<String>,
    pub return_type: Option<String>,
    pub query_params: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeanField {
    pub name: String,
    pub field_type: String,
    pub doc: Option<String>,
    pub file_path: String,
    pub line: u32,
    pub col: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BeanClass {
    pub name: String,
    pub full_name: String,
    pub file_path: String,
    pub line: u32,
    pub fields: Vec<BeanField>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DubboInterfaceInfo {
    pub interface_name: String,
    pub simple_name: String,
    pub file_path: String,
    pub line: u32,
    pub methods: Vec<DubboMethodInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DubboMethodInfo {
    pub name: String,
    pub param_types: Vec<(String, String)>, // (param_name, param_type)
    pub return_type: String,
    pub doc: Option<String>,
    pub line: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectApiIndex {
    pub endpoints: Vec<SpringEndpoint>,
    pub beans: HashMap<String, BeanClass>,
    pub dubbo_interfaces: Vec<DubboInterfaceInfo>,
}

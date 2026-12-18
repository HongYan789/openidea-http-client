use crate::model::TestResult;
use base64::Engine;
use hmac::{Hmac, Mac};
use md5::Md5;
use serde_json::{Map, Value};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};
use std::collections::HashMap;

#[derive(Debug, Clone, Default)]
pub struct JsRuntimeContext {
    pub global_vars: HashMap<String, String>,
    pub request_vars: HashMap<String, String>,
    pub env_vars: HashMap<String, String>,
    pub request_headers: Vec<(String, String)>,
    pub request_body: String,
    pub response_status: u16,
    pub response_headers: Vec<(String, String)>,
    pub response_content_type: String,
    pub response_body_raw: String,
    pub response_body_json: Option<Value>,
    pub logs: Vec<String>,
    pub tests: Vec<TestResult>,
}

#[derive(Debug, Clone)]
enum JsVal {
    Null,
    Bool(bool),
    Num(f64),
    Str(String),
    Json(Value),
    Hasher {
        algo: String,
        hmac_secret: Option<String>,
        data: String,
    },
    DigestBytes(Vec<u8>),
    UrlParams(Vec<(String, String)>),
}

impl JsVal {
    fn to_string_val(&self) -> String {
        match self {
            JsVal::Null => String::new(),
            JsVal::Bool(b) => b.to_string(),
            JsVal::Num(n) => {
                if n.fract() == 0.0 {
                    format!("{}", *n as i64)
                } else {
                    n.to_string()
                }
            }
            JsVal::Str(s) => s.clone(),
            JsVal::Json(Value::String(s)) => s.clone(),
            JsVal::Json(Value::Null) => String::new(),
            JsVal::Json(v) => v.to_string(),
            JsVal::DigestBytes(b) => hex::encode(b),
            JsVal::UrlParams(pairs) => pairs
                .iter()
                .map(|(k, v)| format!("{}={}", url_encode(k), url_encode(v)))
                .collect::<Vec<_>>()
                .join("&"),
            JsVal::Hasher { .. } => "[CryptoHasher]".to_string(),
        }
    }

    fn is_truthy(&self) -> bool {
        match self {
            JsVal::Null => false,
            JsVal::Bool(b) => *b,
            JsVal::Num(n) => *n != 0.0 && !n.is_nan(),
            JsVal::Str(s) => !s.is_empty(),
            JsVal::Json(v) => match v {
                Value::Null => false,
                Value::Bool(b) => *b,
                Value::Number(n) => n.as_f64().unwrap_or(0.0) != 0.0,
                Value::String(s) => !s.is_empty(),
                _ => true,
            },
            _ => true,
        }
    }

    fn as_f64(&self) -> f64 {
        match self {
            JsVal::Num(n) => *n,
            JsVal::Str(s) => s.trim().parse::<f64>().unwrap_or(f64::NAN),
            JsVal::Bool(b) => if *b { 1.0 } else { 0.0 },
            JsVal::Json(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
            _ => f64::NAN,
        }
    }

    fn to_json(&self) -> Value {
        match self {
            JsVal::Null => Value::Null,
            JsVal::Bool(b) => Value::Bool(*b),
            JsVal::Num(n) => serde_json::Number::from_f64(*n)
                .map(Value::Number)
                .unwrap_or(Value::Null),
            JsVal::Str(s) => Value::String(s.clone()),
            JsVal::Json(v) => v.clone(),
            other => Value::String(other.to_string_val()),
        }
    }
}

struct JsInterpreter<'a> {
    ctx: &'a mut JsRuntimeContext,
    locals: HashMap<String, JsVal>,
    current_test_error: Option<String>,
}

/// Execute a JavaScript pre-request, global, or post-response handler block.
pub fn execute_js(code: &str, ctx: &mut JsRuntimeContext) {
    let mut interp = JsInterpreter {
        ctx,
        locals: HashMap::new(),
        current_test_error: None,
    };
    let cleaned = strip_comments(code);
    interp.exec_block(&cleaned);
}

impl<'a> JsInterpreter<'a> {
    fn exec_block(&mut self, block: &str) {
        for stmt in split_statements(block) {
            let s = stmt.trim();
            if s.is_empty() {
                continue;
            }
            self.exec_stmt(s);
        }
    }

    fn exec_stmt(&mut self, stmt: &str) {
        let s = stmt.trim().trim_end_matches(';').trim();
        if s.is_empty() {
            return;
        }

        // `if (...) { ... } else { ... }`
        if let Some(rest) = s.strip_prefix("if") {
            let r = rest.trim_start();
            if r.starts_with('(') {
                if let Some((cond_str, after_cond)) = extract_balanced(r, '(', ')') {
                    let cond = self.eval_expr(cond_str).is_truthy();
                    let after = after_cond.trim_start();
                    if after.starts_with('{') {
                        if let Some((then_blk, after_then)) = extract_balanced(after, '{', '}') {
                            if cond {
                                self.exec_block(then_blk);
                            } else if let Some(else_rest) = after_then.trim_start().strip_prefix("else")
                            {
                                let er = else_rest.trim_start();
                                if let Some((else_blk, _)) = extract_balanced(er, '{', '}') {
                                    self.exec_block(else_blk);
                                } else {
                                    self.exec_stmt(er);
                                }
                            }
                            return;
                        }
                    }
                }
            }
        }

        // Variable declaration: `const x = expr` / `let x = expr` / `var x = expr`
        for kw in ["const ", "let ", "var "] {
            if let Some(rest) = s.strip_prefix(kw) {
                if let Some((lhs, rhs)) = split_top_level_assign(rest) {
                    let val = self.eval_expr(rhs);
                    self.locals.insert(lhs.trim().to_string(), val);
                }
                return;
            }
        }

        // Plain assignment: `x = expr`
        if let Some((lhs, rhs)) = split_top_level_assign(s) {
            let lhs_t = lhs.trim();
            if is_ident(lhs_t) {
                let val = self.eval_expr(rhs);
                self.locals.insert(lhs_t.to_string(), val);
                return;
            }
        }

        // Otherwise evaluate as expression
        let _ = self.eval_expr(s);
    }

    fn eval_expr(&mut self, raw: &str) -> JsVal {
        let s = raw.trim();
        if s.is_empty() {
            return JsVal::Null;
        }

        // Strip enclosing parentheses if they wrap the entire expression
        if s.starts_with('(') && s.ends_with(')') {
            if let Some((inner, tail)) = extract_balanced(s, '(', ')') {
                if tail.trim().is_empty() {
                    return self.eval_expr(inner);
                }
            }
        }

        // Logical OR `||`
        if let Some((lhs, rhs)) = split_top_level_op(s, "||") {
            let lv = self.eval_expr(lhs);
            return if lv.is_truthy() {
                lv
            } else {
                self.eval_expr(rhs)
            };
        }

        // Logical AND `&&`
        if let Some((lhs, rhs)) = split_top_level_op(s, "&&") {
            let lv = self.eval_expr(lhs);
            return if !lv.is_truthy() {
                lv
            } else {
                self.eval_expr(rhs)
            };
        }

        // Equality / comparison operators
        for op in ["===", "!==", "==", "!=", "<=", ">=", "<", ">"] {
            if let Some((lhs, rhs)) = split_top_level_op(s, op) {
                let lv = self.eval_expr(lhs);
                let rv = self.eval_expr(rhs);
                return JsVal::Bool(eval_cmp(op, &lv, &rv));
            }
        }

        // Additive `+` and `-`
        if let Some((lhs, op, rhs)) = split_top_level_additive(s) {
            let lv = self.eval_expr(lhs);
            let rv = self.eval_expr(rhs);
            return match op {
                '+' => {
                    if matches!(lv, JsVal::Str(_) | JsVal::Json(Value::String(_)))
                        || matches!(rv, JsVal::Str(_) | JsVal::Json(Value::String(_)))
                    {
                        JsVal::Str(format!("{}{}", lv.to_string_val(), rv.to_string_val()))
                    } else {
                        JsVal::Num(lv.as_f64() + rv.as_f64())
                    }
                }
                '-' => JsVal::Num(lv.as_f64() - rv.as_f64()),
                _ => JsVal::Null,
            };
        }

        // Unary `!`
        if let Some(rest) = s.strip_prefix('!') {
            return JsVal::Bool(!self.eval_expr(rest).is_truthy());
        }

        // `new URLSearchParams(...)`
        if let Some(rest) = s.strip_prefix("new ") {
            let r = rest.trim();
            if r.starts_with("URLSearchParams") {
                return JsVal::UrlParams(Vec::new());
            }
        }

        // Literals
        if s == "true" {
            return JsVal::Bool(true);
        }
        if s == "false" {
            return JsVal::Bool(false);
        }
        if s == "null" || s == "undefined" {
            return JsVal::Null;
        }
        if let Ok(n) = s.parse::<f64>() {
            return JsVal::Num(n);
        }
        if (s.starts_with('"') && s.ends_with('"') && s.len() >= 2)
            || (s.starts_with('\'') && s.ends_with('\'') && s.len() >= 2)
        {
            if is_single_string_literal(s) {
                return JsVal::Str(unescape_str(&s[1..s.len() - 1]));
            }
        }
        if s.starts_with('`') && s.ends_with('`') && s.len() >= 2 && is_single_string_literal(s) {
            let interpolated = self.eval_template_literal(&s[1..s.len() - 1]);
            return JsVal::Str(interpolated);
        }

        // Chained calls & property accesses: split by top-level `.`
        let segments = split_top_level_dots(s);
        if segments.len() == 1 {
            return self.eval_atom(segments[0]);
        }

        // Handle special root namespaces: client.*, request.*, response.*, console.*, crypto.*, JSON.*
        let first = segments[0].trim();
        match first {
            "client" => self.eval_client_chain(&segments[1..]),
            "console" => self.eval_console_chain(&segments[1..]),
            "request" => self.eval_request_chain(&segments[1..]),
            "response" => self.eval_response_chain(&segments[1..]),
            "crypto" => self.eval_crypto_chain(&segments[1..]),
            "JSON" => self.eval_json_chain(&segments[1..]),
            _ => {
                let mut cur = self.eval_atom(first);
                for seg in &segments[1..] {
                    cur = self.apply_member(cur, seg.trim());
                }
                cur
            }
        }
    }

    fn eval_atom(&mut self, atom: &str) -> JsVal {
        let a = atom.trim();
        // Top-level function call: `fn(args)`
        if let Some((name, args_raw)) = split_call(a) {
            let args = split_args(args_raw);
            match name {
                "jsonPath" => {
                    if args.len() >= 2 {
                        let obj = self.eval_expr(args[0]).to_json();
                        let path = self.eval_expr(args[1]).to_string_val();
                        return JsVal::Json(eval_json_path(&obj, &path));
                    }
                    return JsVal::Null;
                }
                "xpath" => {
                    if args.len() >= 2 {
                        let xml = self.eval_expr(args[0]).to_string_val();
                        let expr = self.eval_expr(args[1]).to_string_val();
                        return JsVal::Str(eval_simple_xpath(&xml, &expr));
                    }
                    return JsVal::Null;
                }
                "btoa" => {
                    let s = args
                        .first()
                        .map(|x| self.eval_expr(x).to_string_val())
                        .unwrap_or_default();
                    return JsVal::Str(base64::engine::general_purpose::STANDARD.encode(s));
                }
                "atob" => {
                    let s = args
                        .first()
                        .map(|x| self.eval_expr(x).to_string_val())
                        .unwrap_or_default();
                    let decoded = base64::engine::general_purpose::STANDARD
                        .decode(s)
                        .ok()
                        .and_then(|b| String::from_utf8(b).ok())
                        .unwrap_or_default();
                    return JsVal::Str(decoded);
                }
                "encodeURIComponent" => {
                    let s = args
                        .first()
                        .map(|x| self.eval_expr(x).to_string_val())
                        .unwrap_or_default();
                    return JsVal::Str(url_encode(&s));
                }
                "Number" | "parseInt" | "parseFloat" => {
                    let s = args
                        .first()
                        .map(|x| self.eval_expr(x).to_string_val())
                        .unwrap_or_default();
                    return JsVal::Num(s.trim().parse::<f64>().unwrap_or(f64::NAN));
                }
                "String" => {
                    let s = args
                        .first()
                        .map(|x| self.eval_expr(x).to_string_val())
                        .unwrap_or_default();
                    return JsVal::Str(s);
                }
                _ => return JsVal::Null,
            }
        }

        // Local variable
        if let Some(v) = self.locals.get(a).cloned() {
            return v;
        }
        // Fallback: check request_vars / global_vars
        if let Some(v) = self.ctx.request_vars.get(a) {
            return JsVal::Str(v.clone());
        }
        if let Some(v) = self.ctx.global_vars.get(a) {
            return JsVal::Str(v.clone());
        }
        JsVal::Null
    }

    fn eval_client_chain(&mut self, segs: &[&str]) -> JsVal {
        let Some(first) = segs.first().map(|s| s.trim()) else {
            return JsVal::Null;
        };
        if first == "global" {
            if let Some(call) = segs.get(1) {
                if let Some((method, args_raw)) = split_call(call.trim()) {
                    let args = split_args(args_raw);
                    match method {
                        "set" if args.len() >= 2 => {
                            let k = self.eval_expr(args[0]).to_string_val();
                            let v = self.eval_expr(args[1]).to_string_val();
                            self.ctx.global_vars.insert(k, v);
                        }
                        "get" if !args.is_empty() => {
                            let k = self.eval_expr(args[0]).to_string_val();
                            return self
                                .ctx
                                .global_vars
                                .get(&k)
                                .cloned()
                                .map(JsVal::Str)
                                .unwrap_or(JsVal::Null);
                        }
                        "clear" if !args.is_empty() => {
                            let k = self.eval_expr(args[0]).to_string_val();
                            self.ctx.global_vars.remove(&k);
                        }
                        "clearAll" => {
                            self.ctx.global_vars.clear();
                        }
                        "isEmpty" => {
                            return JsVal::Bool(self.ctx.global_vars.is_empty());
                        }
                        _ => {}
                    }
                }
            }
            return JsVal::Null;
        }

        if let Some((method, args_raw)) = split_call(first) {
            let args = split_args(args_raw);
            match method {
                "log" => {
                    let msg = args
                        .iter()
                        .map(|a| self.eval_expr(a).to_string_val())
                        .collect::<Vec<_>>()
                        .join(" ");
                    self.ctx.logs.push(msg);
                }
                "assert" if !args.is_empty() => {
                    let ok = self.eval_expr(args[0]).is_truthy();
                    if !ok {
                        let msg = args
                            .get(1)
                            .map(|a| self.eval_expr(a).to_string_val())
                            .unwrap_or_else(|| "Assertion failed".to_string());
                        self.current_test_error = Some(msg);
                    }
                }
                "test" if args.len() >= 2 => {
                    let name = self.eval_expr(args[0]).to_string_val();
                    let body = extract_arrow_or_fn_body(args[1]);
                    self.current_test_error = None;
                    if let Some(b) = body {
                        self.exec_block(b);
                    }
                    let err = self.current_test_error.take();
                    self.ctx.tests.push(TestResult {
                        name,
                        passed: err.is_none(),
                        error: err,
                    });
                }
                _ => {}
            }
        }
        JsVal::Null
    }

    fn eval_console_chain(&mut self, segs: &[&str]) -> JsVal {
        if let Some(first) = segs.first() {
            if let Some((method, args_raw)) = split_call(first.trim()) {
                if matches!(method, "log" | "info" | "warn" | "error" | "debug") {
                    let args = split_args(args_raw);
                    let msg = args
                        .iter()
                        .map(|a| self.eval_expr(a).to_string_val())
                        .collect::<Vec<_>>()
                        .join(" ");
                    self.ctx.logs.push(msg);
                }
            }
        }
        JsVal::Null
    }

    fn eval_request_chain(&mut self, segs: &[&str]) -> JsVal {
        let Some(first) = segs.first().map(|s| s.trim()) else {
            return JsVal::Null;
        };
        let second = segs.get(1).map(|s| s.trim());
        match first {
            "variables" => {
                if let Some((method, args_raw)) = second.and_then(split_call) {
                    let args = split_args(args_raw);
                    match method {
                        "set" if args.len() >= 2 => {
                            let k = self.eval_expr(args[0]).to_string_val();
                            let v = self.eval_expr(args[1]).to_string_val();
                            self.ctx.request_vars.insert(k, v);
                        }
                        "get" if !args.is_empty() => {
                            let k = self.eval_expr(args[0]).to_string_val();
                            return self
                                .ctx
                                .request_vars
                                .get(&k)
                                .cloned()
                                .map(JsVal::Str)
                                .unwrap_or(JsVal::Null);
                        }
                        _ => {}
                    }
                }
            }
            "environment" => {
                if let Some(("get", args_raw)) = second.and_then(split_call) {
                    let args = split_args(args_raw);
                    if let Some(a0) = args.first() {
                        let k = self.eval_expr(a0).to_string_val();
                        return self
                            .ctx
                            .env_vars
                            .get(&k)
                            .cloned()
                            .map(JsVal::Str)
                            .unwrap_or(JsVal::Null);
                    }
                }
            }
            "headers" => {
                if let Some((method, args_raw)) = second.and_then(split_call) {
                    let args = split_args(args_raw);
                    match method {
                        "set" if args.len() >= 2 => {
                            let k = self.eval_expr(args[0]).to_string_val();
                            let v = self.eval_expr(args[1]).to_string_val();
                            self.ctx
                                .request_headers
                                .retain(|(hk, _)| !hk.eq_ignore_ascii_case(&k));
                            self.ctx.request_headers.push((k, v));
                        }
                        "add" if args.len() >= 2 => {
                            let k = self.eval_expr(args[0]).to_string_val();
                            let v = self.eval_expr(args[1]).to_string_val();
                            self.ctx.request_headers.push((k, v));
                        }
                        "findByName" if !args.is_empty() => {
                            let k = self.eval_expr(args[0]).to_string_val();
                            return self
                                .ctx
                                .request_headers
                                .iter()
                                .find(|(hk, _)| hk.eq_ignore_ascii_case(&k))
                                .map(|(_, v)| JsVal::Str(v.clone()))
                                .unwrap_or(JsVal::Null);
                        }
                        _ => {}
                    }
                }
            }
            "body" => {
                if let Some((method, _)) = second.and_then(split_call) {
                    if method == "tryGetSubstituted" || method == "getRaw" {
                        return JsVal::Str(self.ctx.request_body.clone());
                    }
                }
            }
            _ => {}
        }
        JsVal::Null
    }

    fn eval_response_chain(&mut self, segs: &[&str]) -> JsVal {
        let Some(first) = segs.first().map(|s| s.trim()) else {
            return JsVal::Null;
        };
        let mut cur = match first {
            "status" => JsVal::Num(self.ctx.response_status as f64),
            "contentType" => {
                let mime = self
                    .ctx
                    .response_content_type
                    .split(';')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let mut m = Map::new();
                m.insert("mimeType".to_string(), Value::String(mime));
                JsVal::Json(Value::Object(m))
            }
            "headers" => {
                if let Some(second) = segs.get(1) {
                    if let Some(("valueOf", args_raw)) = split_call(second.trim()) {
                        let args = split_args(args_raw);
                        if let Some(a0) = args.first() {
                            let k = self.eval_expr(a0).to_string_val();
                            return self
                                .ctx
                                .response_headers
                                .iter()
                                .find(|(hk, _)| hk.eq_ignore_ascii_case(&k))
                                .map(|(_, v)| JsVal::Str(v.clone()))
                                .unwrap_or(JsVal::Null);
                        }
                    }
                }
                return JsVal::Null;
            }
            "body" => {
                if let Some(json) = &self.ctx.response_body_json {
                    JsVal::Json(json.clone())
                } else {
                    JsVal::Str(self.ctx.response_body_raw.clone())
                }
            }
            _ => JsVal::Null,
        };
        for seg in &segs[1..] {
            cur = self.apply_member(cur, seg.trim());
        }
        cur
    }

    fn eval_crypto_chain(&mut self, segs: &[&str]) -> JsVal {
        let Some(first) = segs.first().map(|s| s.trim()) else {
            return JsVal::Null;
        };
        let (mut cur, rest) = if first == "hmac" {
            let algo = segs
                .get(1)
                .and_then(|s| split_call(s.trim()).map(|(m, _)| m))
                .unwrap_or("sha256");
            (
                JsVal::Hasher {
                    algo: format!("hmac-{algo}"),
                    hmac_secret: Some(String::new()),
                    data: String::new(),
                },
                if segs.len() > 2 { &segs[2..] } else { &[] },
            )
        } else {
            let algo = split_call(first).map(|(m, _)| m).unwrap_or(first);
            (
                JsVal::Hasher {
                    algo: algo.to_string(),
                    hmac_secret: None,
                    data: String::new(),
                },
                &segs[1..],
            )
        };
        for seg in rest {
            cur = self.apply_member(cur, seg.trim());
        }
        cur
    }

    fn eval_json_chain(&mut self, segs: &[&str]) -> JsVal {
        if let Some(first) = segs.first() {
            if let Some((method, args_raw)) = split_call(first.trim()) {
                let args = split_args(args_raw);
                match method {
                    "parse" if !args.is_empty() => {
                        let s = self.eval_expr(args[0]).to_string_val();
                        return serde_json::from_str::<Value>(&s)
                            .map(JsVal::Json)
                            .unwrap_or(JsVal::Null);
                    }
                    "stringify" if !args.is_empty() => {
                        let v = self.eval_expr(args[0]).to_json();
                        return JsVal::Str(v.to_string());
                    }
                    _ => {}
                }
            }
        }
        JsVal::Null
    }

    fn apply_member(&mut self, obj: JsVal, seg: &str) -> JsVal {
        // Method call on obj
        if let Some((method, args_raw)) = split_call(seg) {
            let args = split_args(args_raw);
            match obj {
                JsVal::Hasher {
                    algo,
                    mut hmac_secret,
                    mut data,
                } => match method {
                    "withTextSecret" => {
                        if let Some(a0) = args.first() {
                            hmac_secret = Some(self.eval_expr(a0).to_string_val());
                        }
                        return JsVal::Hasher {
                            algo,
                            hmac_secret,
                            data,
                        };
                    }
                    "updateWithText" => {
                        if let Some(a0) = args.first() {
                            data.push_str(&self.eval_expr(a0).to_string_val());
                        }
                        return JsVal::Hasher {
                            algo,
                            hmac_secret,
                            data,
                        };
                    }
                    "digest" => {
                        let bytes = compute_digest(&algo, hmac_secret.as_deref(), data.as_bytes());
                        return JsVal::DigestBytes(bytes);
                    }
                    _ => return JsVal::Null,
                },
                JsVal::DigestBytes(bytes) => match method {
                    "toHex" => return JsVal::Str(hex::encode(bytes)),
                    "toBase64" => {
                        return JsVal::Str(base64::engine::general_purpose::STANDARD.encode(bytes));
                    }
                    _ => return JsVal::Str(hex::encode(bytes)),
                },
                JsVal::UrlParams(mut pairs) => match method {
                    "append" if args.len() >= 2 => {
                        let k = self.eval_expr(args[0]).to_string_val();
                        let v = self.eval_expr(args[1]).to_string_val();
                        pairs.push((k, v));
                        // Update in locals if applicable (best-effort)
                        return JsVal::UrlParams(pairs);
                    }
                    "toString" => {
                        return JsVal::Str(JsVal::UrlParams(pairs).to_string_val());
                    }
                    _ => return JsVal::UrlParams(pairs),
                },
                JsVal::Json(ref v) => match method {
                    "hasOwnProperty" if !args.is_empty() => {
                        let k = self.eval_expr(args[0]).to_string_val();
                        return JsVal::Bool(v.as_object().is_some_and(|m| m.contains_key(&k)));
                    }
                    "toString" => return JsVal::Str(obj.to_string_val()),
                    _ => {}
                },
                JsVal::Str(ref s) => match method {
                    "trim" => return JsVal::Str(s.trim().to_string()),
                    "toUpperCase" => return JsVal::Str(s.to_uppercase()),
                    "toLowerCase" => return JsVal::Str(s.to_lowercase()),
                    "includes" if !args.is_empty() => {
                        let sub = self.eval_expr(args[0]).to_string_val();
                        return JsVal::Bool(s.contains(&sub));
                    }
                    "startsWith" if !args.is_empty() => {
                        let sub = self.eval_expr(args[0]).to_string_val();
                        return JsVal::Bool(s.starts_with(&sub));
                    }
                    "endsWith" if !args.is_empty() => {
                        let sub = self.eval_expr(args[0]).to_string_val();
                        return JsVal::Bool(s.ends_with(&sub));
                    }
                    "toString" => return JsVal::Str(s.clone()),
                    _ => {}
                },
                _ => {}
            }
            return JsVal::Null;
        }

        // Property access on obj
        match obj {
            JsVal::Json(Value::Object(map)) => {
                if seg == "length" {
                    return JsVal::Num(map.len() as f64);
                }
                map.get(seg)
                    .cloned()
                    .map(JsVal::Json)
                    .unwrap_or(JsVal::Null)
            }
            JsVal::Json(Value::Array(arr)) => {
                if seg == "length" {
                    return JsVal::Num(arr.len() as f64);
                }
                if let Ok(idx) = seg.parse::<usize>() {
                    return arr.get(idx).cloned().map(JsVal::Json).unwrap_or(JsVal::Null);
                }
                JsVal::Null
            }
            JsVal::Str(s) => {
                if seg == "length" {
                    return JsVal::Num(s.chars().count() as f64);
                }
                JsVal::Null
            }
            _ => JsVal::Null,
        }
    }

    fn eval_template_literal(&mut self, tpl: &str) -> String {
        let mut out = String::new();
        let bytes = tpl.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if i + 2 < bytes.len() && bytes[i] == b'$' && bytes[i + 1] == b'{' {
                if let Some((expr, rest)) = extract_balanced(&tpl[i + 1..], '{', '}') {
                    out.push_str(&self.eval_expr(expr).to_string_val());
                    i = tpl.len() - rest.len();
                    continue;
                }
            }
            let ch = tpl[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
        out
    }
}

fn compute_digest(algo: &str, hmac_secret: Option<&str>, data: &[u8]) -> Vec<u8> {
    match (algo, hmac_secret) {
        ("md5", None) => Md5::digest(data).to_vec(),
        ("sha1", None) => Sha1::digest(data).to_vec(),
        ("sha256", None) => Sha256::digest(data).to_vec(),
        ("sha512", None) => Sha512::digest(data).to_vec(),
        ("hmac-md5", Some(secret)) => {
            let mut mac = <Hmac<Md5>>::new_from_slice(secret.as_bytes()).unwrap();
            mac.update(data);
            mac.finalize().into_bytes().to_vec()
        }
        ("hmac-sha1", Some(secret)) => {
            let mut mac = <Hmac<Sha1>>::new_from_slice(secret.as_bytes()).unwrap();
            mac.update(data);
            mac.finalize().into_bytes().to_vec()
        }
        ("hmac-sha256", Some(secret)) => {
            let mut mac = <Hmac<Sha256>>::new_from_slice(secret.as_bytes()).unwrap();
            mac.update(data);
            mac.finalize().into_bytes().to_vec()
        }
        ("hmac-sha512", Some(secret)) => {
            let mut mac = <Hmac<Sha512>>::new_from_slice(secret.as_bytes()).unwrap();
            mac.update(data);
            mac.finalize().into_bytes().to_vec()
        }
        _ => Sha256::digest(data).to_vec(),
    }
}

/// Evaluate a JSONPath expression like `$.data.items[0].id` or `$.errno`.
pub fn eval_json_path(root: &Value, path: &str) -> Value {
    let trimmed = path.trim().trim_start_matches('$').trim_start_matches('.');
    if trimmed.is_empty() {
        return root.clone();
    }
    let mut cur = root;
    for part in trimmed.split('.') {
        if let Some((key, rest)) = part.split_once('[') {
            if !key.is_empty() {
                let Some(next) = cur.get(key) else {
                    return Value::Null;
                };
                cur = next;
            }
            if let Some(idx_str) = rest.strip_suffix(']') {
                if let Ok(idx) = idx_str.parse::<usize>() {
                    let Some(next) = cur.get(idx) else {
                        return Value::Null;
                    };
                    cur = next;
                }
            }
        } else {
            let Some(next) = cur.get(part) else {
                return Value::Null;
            };
            cur = next;
        }
    }
    cur.clone()
}

/// Evaluate a simple XPath like `/slideshow/slide/title` or `//title` against XML text.
pub fn eval_simple_xpath(xml: &str, expr: &str) -> String {
    let tag = expr
        .trim()
        .rsplit('/')
        .next()
        .unwrap_or("")
        .split('[')
        .next()
        .unwrap_or("")
        .trim();
    if tag.is_empty() {
        return String::new();
    }
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    if let Some(start) = xml.find(&open) {
        if let Some(gt) = xml[start..].find('>') {
            let content_start = start + gt + 1;
            if let Some(end) = xml[content_start..].find(&close) {
                return xml[content_start..content_start + end].trim().to_string();
            }
        }
    }
    String::new()
}

fn eval_cmp(op: &str, lv: &JsVal, rv: &JsVal) -> bool {
    match op {
        "===" | "==" => lv.to_string_val() == rv.to_string_val(),
        "!==" | "!=" => lv.to_string_val() != rv.to_string_val(),
        "<" => lv.as_f64() < rv.as_f64(),
        "<=" => lv.as_f64() <= rv.as_f64(),
        ">" => lv.as_f64() > rv.as_f64(),
        ">=" => lv.as_f64() >= rv.as_f64(),
        _ => false,
    }
}

fn strip_comments(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    let chars: Vec<char> = code.chars().collect();
    let mut i = 0;
    let mut quote: Option<char> = None;
    while i < chars.len() {
        let c = chars[i];
        if let Some(q) = quote {
            out.push(c);
            if c == '\\' && i + 1 < chars.len() {
                i += 1;
                out.push(chars[i]);
            } else if c == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if c == '\'' || c == '"' || c == '`' {
            quote = Some(c);
            out.push(c);
            i += 1;
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if c == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i += 2;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

fn split_statements(code: &str) -> Vec<String> {
    let mut stmts = Vec::new();
    let mut cur = String::new();
    let mut paren = 0i32;
    let mut brace = 0i32;
    let mut bracket = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;

    for ch in code.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' | '`' => {
                quote = Some(ch);
                cur.push(ch);
            }
            '(' => {
                paren += 1;
                cur.push(ch);
            }
            ')' => {
                paren -= 1;
                cur.push(ch);
            }
            '{' => {
                brace += 1;
                cur.push(ch);
            }
            '}' => {
                brace -= 1;
                cur.push(ch);
                if paren == 0 && brace == 0 && bracket == 0 {
                    stmts.push(std::mem::take(&mut cur));
                }
            }
            '[' => {
                bracket += 1;
                cur.push(ch);
            }
            ']' => {
                bracket -= 1;
                cur.push(ch);
            }
            ';' | '\n' if paren == 0 && brace == 0 && bracket == 0 => {
                if !cur.trim().is_empty() {
                    stmts.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
            }
            _ => cur.push(ch),
        }
    }
    if !cur.trim().is_empty() {
        stmts.push(cur);
    }
    stmts
}

fn extract_balanced(s: &str, open: char, close: char) -> Option<(&str, &str)> {
    if !s.starts_with(open) {
        return None;
    }
    let mut depth = 0i32;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (idx, ch) in s.char_indices() {
        if let Some(q) = quote {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        if ch == '\'' || ch == '"' || ch == '`' {
            quote = Some(ch);
        } else if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some((&s[open.len_utf8()..idx], &s[idx + close.len_utf8()..]));
            }
        }
    }
    None
}

fn extract_arrow_or_fn_body(arg: &str) -> Option<&str> {
    let t = arg.trim();
    if let Some(idx) = t.find('{') {
        if let Some((inner, _)) = extract_balanced(&t[idx..], '{', '}') {
            return Some(inner);
        }
    }
    None
}

fn split_top_level_assign(s: &str) -> Option<(&str, &str)> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => quote = Some(b),
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => depth -= 1,
            b'=' if depth == 0 => {
                let prev = if i > 0 { bytes[i - 1] } else { 0 };
                let next = if i + 1 < bytes.len() { bytes[i + 1] } else { 0 };
                if prev != b'=' && prev != b'!' && prev != b'<' && prev != b'>' && next != b'=' && next != b'>' {
                    return Some((&s[..i], &s[i + 1..]));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_level_op<'a>(s: &'a str, op: &str) -> Option<(&'a str, &'a str)> {
    let bytes = s.as_bytes();
    let op_bytes = op.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0;
    while i + op_bytes.len() <= bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => quote = Some(b),
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => depth -= 1,
            _ if depth == 0 && &bytes[i..i + op_bytes.len()] == op_bytes => {
                // Avoid matching `=` inside `===` or `=>`
                let next = bytes.get(i + op_bytes.len()).copied().unwrap_or(0);
                if (op == "==" || op == "!=") && next == b'=' {
                    i += 1;
                    continue;
                }
                if (op == "<" || op == ">") && (next == b'=' || next == b'>') {
                    i += 1;
                    continue;
                }
                if op == ">" && i > 0 && bytes[i - 1] == b'=' {
                    i += 1;
                    continue;
                }
                return Some((&s[..i], &s[i + op_bytes.len()..]));
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn split_top_level_additive(s: &str) -> Option<(&str, char, &str)> {
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut last_match: Option<(usize, char)> = None;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => quote = Some(b),
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => depth -= 1,
            b'+' | b'-' if depth == 0 && i > 0 => {
                last_match = Some((i, b as char));
            }
            _ => {}
        }
        i += 1;
    }
    last_match.map(|(idx, ch)| (&s[..idx], ch, &s[idx + 1..]))
}

fn split_top_level_dots(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => quote = Some(b),
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => depth -= 1,
            b'.' if depth == 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(&s[start..]);
    out
}

fn split_call(seg: &str) -> Option<(&str, &str)> {
    let open = seg.find('(')?;
    if !seg.ends_with(')') {
        return None;
    }
    let name = seg[..open].trim();
    if !is_ident(name) {
        return None;
    }
    Some((name, &seg[open + 1..seg.len() - 1]))
}

fn split_args(args: &str) -> Vec<&str> {
    if args.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let bytes = args.as_bytes();
    let mut depth = 0i32;
    let mut quote: Option<u8> = None;
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        match b {
            b'\'' | b'"' | b'`' => quote = Some(b),
            b'(' | b'{' | b'[' => depth += 1,
            b')' | b'}' | b']' => depth -= 1,
            b',' if depth == 0 => {
                out.push(args[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    out.push(args[start..].trim());
    out
}

fn is_ident(s: &str) -> bool {
    !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

fn is_single_string_literal(s: &str) -> bool {
    let q = s.chars().next().unwrap();
    let mut escaped = false;
    for (idx, ch) in s.char_indices().skip(1) {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == q {
            return idx == s.len() - ch.len_utf8();
        }
    }
    false
}

fn unescape_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('\'') => out.push('\''),
                Some('"') => out.push('"'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

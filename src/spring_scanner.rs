use crate::model::{BeanClass, BeanField, DubboInterfaceInfo, DubboMethodInfo, ProjectApiIndex, SpringEndpoint};
use regex_lite::Regex;
use std::sync::OnceLock;

fn re_named_path() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"(?:value|path)\s*=\s*\{?\s*"([^"]*)""#).unwrap())
}

fn re_first_str() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#""([^"]*)""#).unwrap())
}

fn re_class_decl() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\b(?:class|interface)\s+([A-Z][A-Za-z0-9_]*)"#).unwrap())
}

fn re_bean_decl() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\b(?:data\s+)?(?:class|record)\s+([A-Z][A-Za-z0-9_]*)"#).unwrap())
}

fn re_java_method() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"(?:public|protected|private)?\s*(?:static\s+)?([A-Za-z0-9_<>,\.\?\s]+?)\s+([a-zA-Z_][A-Za-z0-9_]*)\s*\(([^)]*)\)"#,
        )
        .unwrap()
    })
}

fn re_kt_method() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"\bfun\s+([a-zA-Z_][A-Za-z0-9_]*)\s*\(([^)]*)\)(?:\s*:\s*([A-Za-z0-9_<>,\.\?]+))?"#)
            .unwrap()
    })
}

fn re_req_body() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"@RequestBody(?:\([^)]*\))?\s+(?:final\s+)?(?:@[\w]+(?:\([^)]*\))?\s+)*([A-Z][A-Za-z0-9_<>]*)"#)
            .unwrap()
    })
}

fn re_req_param() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"@RequestParam(?:\([^)]*\))?\s+(?:[A-Za-z0-9_<>]+\s+)?([a-zA-Z_][A-Za-z0-9_]*)"#)
            .unwrap()
    })
}

fn re_java_field() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(
            r#"^\s*(?:private|protected|public)\s+(?:final\s+)?([A-Za-z0-9_<>,\.\?\[\]]+)\s+([a-zA-Z_][A-Za-z0-9_]*)\s*(?:=|;)"#,
        )
        .unwrap()
    })
}

fn re_kt_field() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"\b(?:val|var)\s+([a-zA-Z_][A-Za-z0-9_]*)\s*:\s*([A-Za-z0-9_<>,\.\?]+)"#)
            .unwrap()
    })
}

fn re_iface_decl() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r#"\binterface\s+([A-Z][A-Za-z0-9_]*)"#).unwrap())
}

fn re_iface_method() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r#"^\s*(?:public\s+)?([A-Za-z0-9_<>,\.\?]+)\s+([a-zA-Z_][A-Za-z0-9_]*)\s*\(([^)]*)\)\s*;"#)
            .unwrap()
    })
}

/// Scan a Java or Kotlin source file and merge discovered SpringMVC controllers,
/// DTO/Bean classes, and Dubbo interfaces into `index`.
pub fn scan_source_file(file_path: &str, content: &str, index: &mut ProjectApiIndex) {
    let is_java = file_path.ends_with(".java");
    let is_kotlin = file_path.ends_with(".kt");
    if !is_java && !is_kotlin {
        return;
    }

    let pkg = extract_package(content);
    scan_spring_controller(file_path, content, &pkg, index);
    scan_bean_class(file_path, content, &pkg, index);
    scan_dubbo_interface(file_path, content, &pkg, index);
}

fn extract_package(content: &str) -> String {
    for line in content.lines().take(20) {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("package ") {
            return rest.trim_end_matches(';').trim().to_string();
        }
    }
    String::new()
}

fn extract_leading_doc(lines: &[&str], target_line: usize) -> Option<String> {
    if target_line == 0 {
        return None;
    }
    let mut idx = target_line - 1;
    // Skip annotations and blank lines right above target
    while idx > 0 {
        let t = lines[idx].trim();
        if t.is_empty() || t.starts_with('@') {
            idx -= 1;
        } else {
            break;
        }
    }
    let last = lines[idx].trim();
    if last.ends_with("*/") {
        let mut doc_lines = Vec::new();
        let mut cur = idx;
        loop {
            let l = lines[cur].trim();
            doc_lines.push(l);
            if l.starts_with("/**") || l.starts_with("/*") || cur == 0 {
                break;
            }
            cur -= 1;
        }
        doc_lines.reverse();
        let cleaned = doc_lines
            .into_iter()
            .map(|l| {
                l.trim_start_matches("/**")
                    .trim_start_matches("/*")
                    .trim_end_matches("*/")
                    .trim_start_matches('*')
                    .trim()
            })
            .filter(|l| !l.is_empty())
            .collect::<Vec<_>>()
            .join("\n");
        if !cleaned.is_empty() {
            return Some(cleaned);
        }
    } else if last.starts_with("//") {
        let mut doc_lines = Vec::new();
        let mut cur = idx;
        loop {
            let l = lines[cur].trim();
            if let Some(rest) = l.strip_prefix("//") {
                doc_lines.push(rest.trim());
                if cur == 0 {
                    break;
                }
                cur -= 1;
            } else {
                break;
            }
        }
        doc_lines.reverse();
        let cleaned = doc_lines.join("\n");
        if !cleaned.is_empty() {
            return Some(cleaned);
        }
    }
    None
}

fn extract_mapping_path(annotation_line: &str) -> Option<String> {
    let open = annotation_line.find('(')?;
    let close = annotation_line.rfind(')')?;
    if close <= open {
        return Some(String::new());
    }
    let inside = &annotation_line[open + 1..close];
    // Look for `value = "..."` or `path = "..."` or first `"..."`
    if let Some(caps) = re_named_path().captures(inside) {
        return Some(caps[1].to_string());
    }
    if let Some(caps) = re_first_str().captures(inside) {
        return Some(caps[1].to_string());
    }
    Some(String::new())
}

fn extract_request_mapping_method(annotation_line: &str) -> String {
    if annotation_line.contains("RequestMethod.POST") {
        "POST".into()
    } else if annotation_line.contains("RequestMethod.PUT") {
        "PUT".into()
    } else if annotation_line.contains("RequestMethod.DELETE") {
        "DELETE".into()
    } else if annotation_line.contains("RequestMethod.PATCH") {
        "PATCH".into()
    } else if annotation_line.contains("RequestMethod.HEAD") {
        "HEAD".into()
    } else if annotation_line.contains("RequestMethod.OPTIONS") {
        "OPTIONS".into()
    } else {
        "GET".into()
    }
}

fn join_paths(base: &str, sub: &str) -> String {
    let b = base.trim().trim_end_matches('/');
    let s = sub.trim().trim_start_matches('/');
    if b.is_empty() && s.is_empty() {
        "/".to_string()
    } else if b.is_empty() {
        format!("/{s}")
    } else if s.is_empty() {
        if b.starts_with('/') {
            b.to_string()
        } else {
            format!("/{b}")
        }
    } else if b.starts_with('/') {
        format!("{b}/{s}")
    } else {
        format!("/{b}/{s}")
    }
}

fn scan_spring_controller(
    file_path: &str,
    content: &str,
    pkg: &str,
    index: &mut ProjectApiIndex,
) {
    if !content.contains("@RestController")
        && !content.contains("@Controller")
        && !content.contains("Mapping")
    {
        return;
    }

    let lines: Vec<&str> = content.lines().collect();
    let mut class_name = String::new();
    let mut class_base_path = String::new();
    let mut in_class = false;

    let re_class = re_class_decl();
    let re_java_method = re_java_method();
    let re_kt_method = re_kt_method();
    let re_req_body = re_req_body();
    let re_req_param = re_req_param();

    let mut i = 0;
    while i < lines.len() {
        let trimmed = lines[i].trim();

        if !in_class {
            if trimmed.starts_with("@RequestMapping") {
                if let Some(p) = extract_mapping_path(trimmed) {
                    class_base_path = p;
                }
            }
            if let Some(caps) = re_class.captures(trimmed) {
                class_name = if pkg.is_empty() {
                    caps[1].to_string()
                } else {
                    format!("{pkg}.{}", &caps[1])
                };
                in_class = true;
            }
            i += 1;
            continue;
        }

        // Method-level mapping annotation
        let method_mapping = if trimmed.starts_with("@GetMapping") {
            Some(("GET".to_string(), extract_mapping_path(trimmed).unwrap_or_default()))
        } else if trimmed.starts_with("@PostMapping") {
            Some(("POST".to_string(), extract_mapping_path(trimmed).unwrap_or_default()))
        } else if trimmed.starts_with("@PutMapping") {
            Some(("PUT".to_string(), extract_mapping_path(trimmed).unwrap_or_default()))
        } else if trimmed.starts_with("@DeleteMapping") {
            Some(("DELETE".to_string(), extract_mapping_path(trimmed).unwrap_or_default()))
        } else if trimmed.starts_with("@PatchMapping") {
            Some(("PATCH".to_string(), extract_mapping_path(trimmed).unwrap_or_default()))
        } else if trimmed.starts_with("@RequestMapping") {
            Some((
                extract_request_mapping_method(trimmed),
                extract_mapping_path(trimmed).unwrap_or_default(),
            ))
        } else {
            None
        };

        if let Some((http_method, sub_path)) = method_mapping {
            let full_path = join_paths(&class_base_path, &sub_path);
            let doc = extract_leading_doc(&lines, i);

            // Look ahead up to 12 lines for the method signature
            let mut sig_buf = String::new();
            let mut method_line = i;
            let mut found_sig = false;
            for j in (i + 1)..(i + 13).min(lines.len()) {
                let lt = lines[j].trim();
                if lt.starts_with('@') || lt.is_empty() || lt.starts_with("//") {
                    continue;
                }
                if !found_sig {
                    method_line = j;
                    found_sig = true;
                }
                sig_buf.push_str(lt);
                sig_buf.push(' ');
                if lt.contains(')') {
                    break;
                }
            }

            let (method_name, return_type, params_str) =
                if let Some(caps) = re_kt_method.captures(&sig_buf) {
                    (
                        caps[1].to_string(),
                        caps.get(3).map(|m| m.as_str().trim().to_string()),
                        caps[2].to_string(),
                    )
                } else if let Some(caps) = re_java_method.captures(&sig_buf) {
                    (
                        caps[2].to_string(),
                        Some(caps[1].trim().to_string()),
                        caps[3].to_string(),
                    )
                } else {
                    ("handler".to_string(), None, String::new())
                };

            let request_body_type = re_req_body
                .captures(&params_str)
                .map(|c| strip_generic(&c[1]).to_string());

            let query_params: Vec<String> = re_req_param
                .captures_iter(&params_str)
                .map(|c| c[1].to_string())
                .collect();

            let col = lines[method_line]
                .find(&method_name)
                .map(|b| lines[method_line][..b].encode_utf16().count() as u32)
                .unwrap_or(0);

            index.endpoints.push(SpringEndpoint {
                http_method,
                path: full_path,
                class_name: class_name.clone(),
                method_name,
                signature: sig_buf.trim().trim_end_matches('{').trim().to_string(),
                doc,
                file_path: file_path.to_string(),
                line: method_line as u32,
                col,
                request_body_type,
                return_type: return_type.map(|r| extract_inner_type(&r)),
                query_params,
            });
        }

        i += 1;
    }
}

fn scan_bean_class(file_path: &str, content: &str, pkg: &str, index: &mut ProjectApiIndex) {
    let lines: Vec<&str> = content.lines().collect();
    let re_class = re_bean_decl();
    let re_java_field = re_java_field();
    let re_kt_field = re_kt_field();

    let mut current_class: Option<BeanClass> = None;

    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.trim();
        if current_class.is_none() {
            if let Some(caps) = re_class.captures(trimmed) {
                let simple = caps[1].to_string();
                let full = if pkg.is_empty() {
                    simple.clone()
                } else {
                    format!("{pkg}.{simple}")
                };
                current_class = Some(BeanClass {
                    name: simple,
                    full_name: full,
                    file_path: file_path.to_string(),
                    line: idx as u32,
                    fields: Vec::new(),
                });
            }
            continue;
        }

        if let Some(cls) = current_class.as_mut() {
            if let Some(caps) = re_java_field.captures(line) {
                let field_type = caps[1].to_string();
                let name = caps[2].to_string();
                if field_type != "static" && name != "serialVersionUID" {
                    let col = line
                        .find(&name)
                        .map(|b| line[..b].encode_utf16().count() as u32)
                        .unwrap_or(0);
                    cls.fields.push(BeanField {
                        name,
                        field_type,
                        doc: extract_leading_doc(&lines, idx),
                        file_path: file_path.to_string(),
                        line: idx as u32,
                        col,
                    });
                }
            } else if let Some(caps) = re_kt_field.captures(trimmed) {
                let name = caps[1].to_string();
                let field_type = caps[2].to_string();
                let col = line
                    .find(&name)
                    .map(|b| line[..b].encode_utf16().count() as u32)
                    .unwrap_or(0);
                cls.fields.push(BeanField {
                    name,
                    field_type,
                    doc: extract_leading_doc(&lines, idx),
                    file_path: file_path.to_string(),
                    line: idx as u32,
                    col,
                });
            }
        }
    }

    if let Some(cls) = current_class {
        if !cls.fields.is_empty() {
            index.beans.insert(cls.name.clone(), cls.clone());
            index.beans.insert(cls.full_name.clone(), cls);
        }
    }
}

fn scan_dubbo_interface(file_path: &str, content: &str, pkg: &str, index: &mut ProjectApiIndex) {
    if !content.contains("interface ") {
        return;
    }
    let lines: Vec<&str> = content.lines().collect();
    let re_iface = re_iface_decl();
    let re_method = re_iface_method();

    let mut iface: Option<DubboInterfaceInfo> = None;
    for (idx, line) in lines.iter().enumerate() {
        if iface.is_none() {
            if let Some(caps) = re_iface.captures(line) {
                let simple = caps[1].to_string();
                // Heuristic: interfaces containing Dubbo / Service / Api / Rpc
                if simple.contains("Dubbo")
                    || simple.contains("Service")
                    || simple.contains("Api")
                    || content.contains("org.apache.dubbo")
                    || content.contains("com.alibaba.dubbo")
                {
                    let full = if pkg.is_empty() {
                        simple.clone()
                    } else {
                        format!("{pkg}.{simple}")
                    };
                    iface = Some(DubboInterfaceInfo {
                        interface_name: full,
                        simple_name: simple,
                        file_path: file_path.to_string(),
                        line: idx as u32,
                        methods: Vec::new(),
                    });
                }
            }
            continue;
        }
        if let Some(info) = iface.as_mut() {
            if let Some(caps) = re_method.captures(line) {
                let ret = caps[1].trim().to_string();
                let name = caps[2].trim().to_string();
                let params_raw = caps[3].trim();
                let mut param_types = Vec::new();
                if !params_raw.is_empty() {
                    for p in params_raw.split(',') {
                        let toks: Vec<&str> = p.split_whitespace().collect();
                        if toks.len() >= 2 {
                            let p_name = toks[toks.len() - 1].to_string();
                            let p_type = toks[toks.len() - 2].to_string();
                            param_types.push((p_name, p_type));
                        }
                    }
                }
                info.methods.push(DubboMethodInfo {
                    name,
                    param_types,
                    return_type: ret,
                    doc: extract_leading_doc(&lines, idx),
                    line: idx as u32,
                });
            }
        }
    }
    if let Some(info) = iface {
        if !info.methods.is_empty() {
            index.dubbo_interfaces.push(info);
        }
    }
}

fn strip_generic(ty: &str) -> &str {
    ty.split('<').next().unwrap_or(ty).trim()
}

fn extract_inner_type(ty: &str) -> String {
    // e.g. ResponseEntity<UserDto> or Result<List<UserDto>> -> UserDto
    if let Some(open) = ty.rfind('<') {
        if let Some(close) = ty[open + 1..].find('>') {
            let inner = ty[open + 1..open + 1 + close].trim();
            if !inner.is_empty() {
                return inner.to_string();
            }
        }
    }
    ty.trim().to_string()
}

/// Match a `.http` URL against indexed SpringMVC endpoints (ignoring scheme/host/query and handling `{id}` path variables).
pub fn match_endpoint<'a>(
    index: &'a ProjectApiIndex,
    http_method: &str,
    url: &str,
) -> Option<&'a SpringEndpoint> {
    let url_path = extract_url_path(url);
    index.endpoints.iter().find(|ep| {
        let method_ok = ep.http_method.eq_ignore_ascii_case(http_method) || http_method.is_empty();
        method_ok && path_matches_template(&url_path, &ep.path)
    })
}

pub fn extract_url_path(url: &str) -> String {
    let no_query = url.split(['?', '#']).next().unwrap_or(url);
    if let Some(scheme_end) = no_query.find("://") {
        let after = &no_query[scheme_end + 3..];
        if let Some(slash) = after.find('/') {
            return after[slash..].to_string();
        }
        return "/".to_string();
    }
    // Handle `{{host}}/api/users`
    if let Some(close_var) = no_query.find("}}") {
        let after = &no_query[close_var + 2..];
        if after.starts_with('/') {
            return after.to_string();
        }
        return format!("/{after}");
    }
    if no_query.starts_with('/') {
        no_query.to_string()
    } else {
        format!("/{no_query}")
    }
}

fn path_matches_template(actual: &str, template: &str) -> bool {
    let a_segs: Vec<&str> = actual.split('/').filter(|s| !s.is_empty()).collect();
    let t_segs: Vec<&str> = template.split('/').filter(|s| !s.is_empty()).collect();
    if a_segs.len() != t_segs.len() {
        return false;
    }
    for (a, t) in a_segs.iter().zip(t_segs.iter()) {
        if (t.starts_with('{') && t.ends_with('}')) || (a.starts_with("{{") && a.ends_with("}}")) {
            continue;
        }
        if a != t {
            return false;
        }
    }
    true
}

/// Generate a sample `.http` request snippet from a SpringMVC endpoint + its DTO bean fields.
pub fn generate_http_for_endpoint(ep: &SpringEndpoint, index: &ProjectApiIndex) -> String {
    let mut url = format!("http://localhost:8080{}", ep.path);
    if !ep.query_params.is_empty() {
        let qs = ep
            .query_params
            .iter()
            .map(|p| format!("{p}="))
            .collect::<Vec<_>>()
            .join("&");
        url.push('?');
        url.push_str(&qs);
    }
    let mut out = format!(
        "### {} ({}#{})\n{} {}\nAccept: application/json\n",
        ep.method_name, ep.class_name, ep.method_name, ep.http_method, url
    );
    if let Some(dto_name) = &ep.request_body_type {
        out.push_str("Content-Type: application/json\n\n");
        if let Some(bean) = index.beans.get(dto_name) {
            out.push_str("{\n");
            for (idx, f) in bean.fields.iter().enumerate() {
                let sample = sample_json_value(&f.field_type);
                let comma = if idx + 1 < bean.fields.len() { "," } else { "" };
                out.push_str(&format!("  \"{}\": {}{}\n", f.name, sample, comma));
            }
            out.push_str("}\n");
        } else {
            out.push_str("{\n}\n");
        }
    }
    out
}

fn sample_json_value(java_type: &str) -> &'static str {
    match java_type {
        "int" | "Integer" | "long" | "Long" | "short" | "Short" => "0",
        "double" | "Double" | "float" | "Float" | "BigDecimal" => "0.0",
        "boolean" | "Boolean" => "false",
        t if t.starts_with("List<") || t.starts_with("Set<") || t.ends_with("[]") => "[]",
        "String" => "\"\"",
        _ => "{}",
    }
}

use crate::model::*;

const HTTP_METHODS: &[&str] = &[
    "GET",
    "POST",
    "PUT",
    "DELETE",
    "PATCH",
    "HEAD",
    "OPTIONS",
    "TRACE",
    "CONNECT",
    "WEBSOCKET",
    "DUBBO",
    "MOCK_SERVER",
    "MOCK_WS",
    "MOCK_DUBBO",
    "MOCK_FTP",
    "MOCK_SFTP",
];

fn utf16_len(s: &str) -> u32 {
    s.encode_utf16().count() as u32
}

fn byte_to_utf16_col(line: &str, byte_idx: usize) -> u32 {
    let clamped = byte_idx.min(line.len());
    line[..clamped].encode_utf16().count() as u32
}

fn classify_method(method: &str) -> RequestKind {
    match method {
        "WEBSOCKET" => RequestKind::WebSocket,
        "DUBBO" => RequestKind::Dubbo,
        "MOCK_SERVER" => RequestKind::MockServer,
        "MOCK_WS" => RequestKind::MockWs,
        "MOCK_DUBBO" => RequestKind::MockDubbo,
        "MOCK_FTP" => RequestKind::MockFtp,
        "MOCK_SFTP" => RequestKind::MockSftp,
        _ => RequestKind::Http,
    }
}

/// Extract all `{{...}}` variable references across the document.
fn extract_variable_refs(lines: &[&str]) -> Vec<VariableRef> {
    let mut refs = Vec::new();
    for (line_idx, line) in lines.iter().enumerate() {
        let bytes = line.as_bytes();
        let mut i = 0;
        while i + 3 < bytes.len() {
            if bytes[i] == b'{' && bytes[i + 1] == b'{' {
                if let Some(rel_end) = line[i + 2..].find("}}") {
                    let end_byte = i + 2 + rel_end + 2;
                    let inner = line[i + 2..i + 2 + rel_end].trim();
                    if !inner.is_empty() {
                        let start_col = byte_to_utf16_col(line, i);
                        let end_col = byte_to_utf16_col(line, end_byte);
                        refs.push(VariableRef {
                            raw: line[i..end_byte].to_string(),
                            name: inner.to_string(),
                            span: Span::new(line_idx as u32, start_col, line_idx as u32, end_col),
                        });
                    }
                    i = end_byte;
                    continue;
                }
            }
            i += 1;
        }
    }
    refs
}

/// Parse an `.http` / `.rest` document into a structured `HttpDocument`.
pub fn parse_http_document(text: &str) -> HttpDocument {
    let lines: Vec<&str> = text.lines().collect();
    let mut doc = HttpDocument {
        variable_refs: extract_variable_refs(&lines),
        ..Default::default()
    };

    // Split document into top-level preamble + `###` sections, while also supporting
    // requests without a leading `###`.
    let mut i: usize = 0;
    let total = lines.len();

    // First, parse global preamble items until we hit `###` or a request line
    let mut pending_directives: Vec<Directive> = Vec::new();
    let mut pending_pre_scripts: Vec<ScriptBlock> = Vec::new();
    let mut pending_name: Option<String> = None;
    let mut pending_start_line: Option<u32> = None;

    while i < total {
        let raw_line = lines[i];
        let trimmed = raw_line.trim();

        // Separator `###`
        if trimmed.starts_with("###") {
            let title = trimmed.trim_start_matches('#').trim();
            pending_name = if title.is_empty() {
                None
            } else {
                Some(title.to_string())
            };
            pending_start_line = Some(i as u32);
            pending_directives.clear();
            pending_pre_scripts.clear();
            i += 1;
            continue;
        }

        // Blank line
        if trimmed.is_empty() {
            i += 1;
            continue;
        }

        // Global script `<! {% ... %}`
        if trimmed.starts_with("<!") {
            let (script, next_i) = parse_script_block(&lines, i, "<!");
            if let Some(s) = script {
                doc.global_scripts.push(s);
            }
            i = next_i;
            continue;
        }

        // Pre-request script `< {% ... %}` or `< script.js` (before request line)
        if trimmed.starts_with("< {%") || trimmed.starts_with("<{%") {
            if pending_start_line.is_none() {
                pending_start_line = Some(i as u32);
            }
            let (script, next_i) = parse_script_block(&lines, i, "<");
            if let Some(s) = script {
                pending_pre_scripts.push(s);
            }
            i = next_i;
            continue;
        }

        // `import other.http`
        if let Some(rest) = trimmed.strip_prefix("import ") {
            let path = rest.trim().to_string();
            let col_start = byte_to_utf16_col(raw_line, raw_line.find(&path).unwrap_or(0));
            let col_end = col_start + utf16_len(&path);
            doc.imports.push(ImportDirective {
                path,
                line: i as u32,
                path_span: Span::new(i as u32, col_start, i as u32, col_end),
            });
            i += 1;
            continue;
        }

        // File variable `@name = value`
        if trimmed.starts_with('@') {
            if let Some((lhs, rhs)) = trimmed[1..].split_once('=') {
                let name = lhs.trim().to_string();
                let value = rhs.trim().to_string();
                if !name.is_empty() {
                    let at_pos = raw_line.find('@').unwrap_or(0);
                    let name_byte = raw_line[at_pos + 1..]
                        .find(&name)
                        .map(|o| at_pos + 1 + o)
                        .unwrap_or(at_pos + 1);
                    let eq_byte = raw_line.find('=').unwrap_or(name_byte + name.len());
                    let val_byte = raw_line[eq_byte + 1..]
                        .find(&value)
                        .map(|o| eq_byte + 1 + o)
                        .unwrap_or(eq_byte + 1);
                    doc.variables.push(FileVariable {
                        name: name.clone(),
                        value: value.clone(),
                        line: i as u32,
                        name_span: Span::new(
                            i as u32,
                            byte_to_utf16_col(raw_line, name_byte),
                            i as u32,
                            byte_to_utf16_col(raw_line, name_byte + name.len()),
                        ),
                        value_span: Span::new(
                            i as u32,
                            byte_to_utf16_col(raw_line, val_byte),
                            i as u32,
                            byte_to_utf16_col(raw_line, val_byte + value.len()),
                        ),
                    });
                    i += 1;
                    continue;
                }
            }
        }

        // Comment or directive `# @key val` / `// @key val`
        if trimmed.starts_with('#') || trimmed.starts_with("//") {
            if let Some(dir) = parse_directive(trimmed, i as u32) {
                if dir.name.eq_ignore_ascii_case("name") {
                    if let Some(v) = &dir.value {
                        pending_name = Some(v.clone());
                    }
                }
                if dir.name.eq_ignore_ascii_case("require")
                    || (dir.name.eq_ignore_ascii_case("import") && pending_start_line.is_none())
                {
                    doc.global_directives.push(dir);
                } else {
                    if pending_start_line.is_none() {
                        pending_start_line = Some(i as u32);
                    }
                    pending_directives.push(dir);
                }
            }
            i += 1;
            continue;
        }

        // `run #Name` or `run other.http`
        if let Some(rest) = trimmed.strip_prefix("run ") {
            let target = rest.trim().to_string();
            let kind = if let Some(req_name) = target.strip_prefix('#') {
                RequestKind::RunRequest(req_name.trim().to_string())
            } else {
                RequestKind::RunFile(target.clone())
            };
            let start_line = pending_start_line.unwrap_or(i as u32);
            let idx = doc.requests.len();
            let col_url = byte_to_utf16_col(raw_line, raw_line.find(&target).unwrap_or(0));
            doc.requests.push(HttpRequestBlock {
                index: idx,
                name: pending_name.take(),
                kind,
                method: "RUN".to_string(),
                url: target.clone(),
                http_version: None,
                start_line,
                end_line: i as u32,
                request_line: i as u32,
                method_span: Span::new(i as u32, 0, i as u32, 3),
                url_span: Span::new(i as u32, col_url, i as u32, col_url + utf16_len(&target)),
                directives: std::mem::take(&mut pending_directives),
                headers: Vec::new(),
                body: None,
                body_start_line: None,
                body_end_line: None,
                body_file_ref: None,
                pre_scripts: std::mem::take(&mut pending_pre_scripts),
                post_scripts: Vec::new(),
                response_redirect: None,
            });
            pending_start_line = None;
            i += 1;
            continue;
        }

        // Request line: METHOD URL [HTTP/x.y] or bare URL (defaults to GET)
        if let Some((method, url, http_ver, method_span, url_span)) =
            parse_request_line(raw_line, i as u32)
        {
            let start_line = pending_start_line.unwrap_or(i as u32);
            let request_line = i as u32;
            let kind = classify_method(&method);
            let mut full_url = url;
            i += 1;

            // Multiline query parameters
            while i < total {
                let next_trimmed = lines[i].trim();
                if next_trimmed.is_empty()
                    || next_trimmed.starts_with("###")
                    || next_trimmed.starts_with('#')
                    || next_trimmed.starts_with("//")
                {
                    break;
                }
                let starts_query = next_trimmed.starts_with('?') || next_trimmed.starts_with('&');
                let prev_continues = full_url.ends_with('?') || full_url.ends_with('&');
                let looks_like_query_line = (starts_query || prev_continues)
                    && !next_trimmed.contains(": ")
                    && !is_request_starter(next_trimmed);
                if looks_like_query_line {
                    full_url.push_str(next_trimmed);
                    i += 1;
                } else {
                    break;
                }
            }

            // Headers
            let mut headers = Vec::new();
            while i < total {
                let hline = lines[i];
                let htrim = hline.trim();
                if htrim.is_empty() {
                    i += 1;
                    break;
                }
                if htrim.starts_with("###")
                    || htrim.starts_with("> {%")
                    || htrim.starts_with(">{%")
                    || htrim.starts_with("> ")
                    || htrim.starts_with(">>")
                {
                    break;
                }
                if htrim.starts_with('#') || htrim.starts_with("//") {
                    i += 1;
                    continue;
                }
                if let Some((k, v)) = hline.split_once(':') {
                    let k_trim = k.trim();
                    if !k_trim.is_empty() && !k_trim.contains(' ') {
                        let v_trim = v.trim();
                        let k_byte = hline.find(k_trim).unwrap_or(0);
                        let colon_byte = hline.find(':').unwrap_or(k_byte + k_trim.len());
                        let v_byte = hline[colon_byte + 1..]
                            .find(v_trim)
                            .map(|o| colon_byte + 1 + o)
                            .unwrap_or(colon_byte + 1);
                        headers.push(HeaderLine {
                            name: k_trim.to_string(),
                            value: v_trim.to_string(),
                            line: i as u32,
                            name_span: Span::new(
                                i as u32,
                                byte_to_utf16_col(hline, k_byte),
                                i as u32,
                                byte_to_utf16_col(hline, k_byte + k_trim.len()),
                            ),
                            value_span: Span::new(
                                i as u32,
                                byte_to_utf16_col(hline, v_byte),
                                i as u32,
                                byte_to_utf16_col(hline, v_byte + v_trim.len()),
                            ),
                        });
                        i += 1;
                        continue;
                    }
                }
                // Not a header -> body begins right here
                break;
            }

            // Body, post-scripts, and response redirection (`>>` / `>>!`)
            let mut body_lines: Vec<&str> = Vec::new();
            let mut body_start_line: Option<u32> = None;
            let mut body_end_line: Option<u32> = None;
            let mut body_file_ref: Option<String> = None;
            let mut post_scripts: Vec<ScriptBlock> = Vec::new();
            let mut response_redirect: Option<ResponseRedirect> = None;

            while i < total {
                let bline = lines[i];
                let btrim = bline.trim();

                if btrim.starts_with("###") {
                    break;
                }
                // Post-response script `> {% ... %}` or `> path.js`
                if btrim.starts_with("> {%") || btrim.starts_with(">{%") {
                    let (script, next_i) = parse_script_block(&lines, i, ">");
                    if let Some(s) = script {
                        post_scripts.push(s);
                    }
                    i = next_i;
                    continue;
                }
                if let Some(rest) = btrim.strip_prefix("> ") {
                    let path = rest.trim();
                    if !path.is_empty() && !path.starts_with('{') {
                        post_scripts.push(ScriptBlock {
                            code: String::new(),
                            file_path: Some(path.to_string()),
                            start_line: i as u32,
                            end_line: i as u32,
                            code_span: Span::new(i as u32, 0, i as u32, utf16_len(bline)),
                        });
                        i += 1;
                        continue;
                    }
                }
                // Response redirect `>>! path` or `>> path`
                if let Some(rest) = btrim.strip_prefix(">>!") {
                    let path = rest.trim().to_string();
                    if !path.is_empty() {
                        response_redirect = Some(ResponseRedirect {
                            path,
                            overwrite: true,
                            line: i as u32,
                        });
                    }
                    i += 1;
                    continue;
                }
                if let Some(rest) = btrim.strip_prefix(">>") {
                    let path = rest.trim().to_string();
                    if !path.is_empty() {
                        response_redirect = Some(ResponseRedirect {
                            path,
                            overwrite: false,
                            line: i as u32,
                        });
                    }
                    i += 1;
                    continue;
                }

                // Body from file `< ./file.txt` (when not inside multipart)
                if body_lines.is_empty() && btrim.starts_with("< ") && !btrim.starts_with("< {%") {
                    let path = btrim[2..].trim().to_string();
                    if !path.is_empty() {
                        body_file_ref = Some(path);
                        body_start_line = Some(i as u32);
                        body_end_line = Some(i as u32);
                        i += 1;
                        continue;
                    }
                }

                // Skip leading blank lines before body starts
                if body_lines.is_empty() && btrim.is_empty() {
                    i += 1;
                    continue;
                }

                // If we already parsed post-scripts or redirect, stop collecting body
                if !post_scripts.is_empty() || response_redirect.is_some() {
                    if btrim.is_empty() {
                        i += 1;
                        continue;
                    }
                    break;
                }

                if body_start_line.is_none() {
                    body_start_line = Some(i as u32);
                }
                body_end_line = Some(i as u32);
                body_lines.push(bline);
                i += 1;
            }

            // Trim trailing empty lines and trailing separator comment lines (`// ...` or `# ...`)
            // that belong before the next `###` request separator.
            while body_lines.last().is_some_and(|l| {
                let t = l.trim();
                t.is_empty() || t.starts_with("//") || t.starts_with('#')
            }) {
                body_lines.pop();
                if let Some(end) = body_end_line {
                    if end > body_start_line.unwrap_or(0) {
                        body_end_line = Some(end - 1);
                    }
                }
            }

            let body = if body_lines.is_empty() {
                None
            } else {
                Some(body_lines.join("\n"))
            };

            let end_line = if i > 0 { (i - 1) as u32 } else { request_line };
            let idx = doc.requests.len();
            doc.requests.push(HttpRequestBlock {
                index: idx,
                name: pending_name.take(),
                kind,
                method,
                url: full_url,
                http_version: http_ver,
                start_line,
                end_line,
                request_line,
                method_span,
                url_span,
                directives: std::mem::take(&mut pending_directives),
                headers,
                body,
                body_start_line,
                body_end_line,
                body_file_ref,
                pre_scripts: std::mem::take(&mut pending_pre_scripts),
                post_scripts,
                response_redirect,
            });
            pending_start_line = None;
            continue;
        }

        i += 1;
    }

    doc
}

fn parse_directive(trimmed: &str, line: u32) -> Option<Directive> {
    let without_comment = trimmed
        .strip_prefix('#')
        .or_else(|| trimmed.strip_prefix("//"))?
        .trim();
    let rest = without_comment.strip_prefix('@')?;
    let mut parts = rest.splitn(2, char::is_whitespace);
    let name = parts.next()?.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let value = parts
        .next()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    Some(Directive { name, value, line })
}

fn parse_script_block(lines: &[&str], start: usize, prefix: &str) -> (Option<ScriptBlock>, usize) {
    let first = lines[start];
    let Some(open_pos) = first.find("{%") else {
        return (None, start + 1);
    };
    let after_open = &first[open_pos + 2..];
    if let Some(close_rel) = after_open.find("%}") {
        let code = after_open[..close_rel].trim().to_string();
        let start_col = byte_to_utf16_col(first, open_pos + 2);
        let end_col = byte_to_utf16_col(first, open_pos + 2 + close_rel);
        let _ = prefix;
        return (
            Some(ScriptBlock {
                code,
                file_path: None,
                start_line: start as u32,
                end_line: start as u32,
                code_span: Span::new(start as u32, start_col, start as u32, end_col),
            }),
            start + 1,
        );
    }

    let mut code_lines = Vec::new();
    let code_start_col = byte_to_utf16_col(first, open_pos + 2);
    if !after_open.trim().is_empty() {
        code_lines.push(after_open.to_string());
    }
    let mut idx = start + 1;
    while idx < lines.len() {
        let l = lines[idx];
        if let Some(close_pos) = l.find("%}") {
            let before = &l[..close_pos];
            if !before.trim().is_empty() {
                code_lines.push(before.to_string());
            }
            let end_col = byte_to_utf16_col(l, close_pos);
            return (
                Some(ScriptBlock {
                    code: code_lines.join("\n"),
                    file_path: None,
                    start_line: start as u32,
                    end_line: idx as u32,
                    code_span: Span::new(start as u32, code_start_col, idx as u32, end_col),
                }),
                idx + 1,
            );
        }
        code_lines.push(l.to_string());
        idx += 1;
    }

    // Unterminated script block
    let last_line = (lines.len().saturating_sub(1)) as u32;
    let last_col = lines.last().map(|l| utf16_len(l)).unwrap_or(0);
    (
        Some(ScriptBlock {
            code: code_lines.join("\n"),
            file_path: None,
            start_line: start as u32,
            end_line: last_line,
            code_span: Span::new(start as u32, code_start_col, last_line, last_col),
        }),
        lines.len(),
    )
}

fn is_request_starter(trimmed: &str) -> bool {
    let first_word = trimmed.split_whitespace().next().unwrap_or("");
    HTTP_METHODS.contains(&first_word)
}

fn parse_request_line(raw: &str, line: u32) -> Option<(String, String, Option<String>, Span, Span)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut tokens = trimmed.split_whitespace();
    let first = tokens.next()?;

    if HTTP_METHODS.contains(&first) {
        let url = tokens.next()?.to_string();
        let http_ver = tokens.next().map(|s| s.to_string());
        let m_byte = raw.find(first).unwrap_or(0);
        let u_byte = raw[m_byte + first.len()..]
            .find(&url)
            .map(|o| m_byte + first.len() + o)
            .unwrap_or(m_byte + first.len() + 1);
        let m_span = Span::new(
            line,
            byte_to_utf16_col(raw, m_byte),
            line,
            byte_to_utf16_col(raw, m_byte + first.len()),
        );
        let u_span = Span::new(
            line,
            byte_to_utf16_col(raw, u_byte),
            line,
            byte_to_utf16_col(raw, u_byte + url.len()),
        );
        return Some((first.to_string(), url, http_ver, m_span, u_span));
    }

    // Bare URL (e.g. `https://example.com/api`) defaults to GET
    if first.starts_with("http://")
        || first.starts_with("https://")
        || first.starts_with("ws://")
        || first.starts_with("wss://")
        || first.starts_with("dubbo://")
    {
        let method = if first.starts_with("ws://") || first.starts_with("wss://") {
            "WEBSOCKET"
        } else if first.starts_with("dubbo://") {
            "DUBBO"
        } else {
            "GET"
        };
        let u_byte = raw.find(first).unwrap_or(0);
        let u_span = Span::new(
            line,
            byte_to_utf16_col(raw, u_byte),
            line,
            byte_to_utf16_col(raw, u_byte + first.len()),
        );
        let http_ver = tokens.next().map(|s| s.to_string());
        return Some((
            method.to_string(),
            first.to_string(),
            http_ver,
            Span::new(line, 0, line, 0),
            u_span,
        ));
    }

    None
}

/// Find the request block containing the given 0-based line.
pub fn request_at_line(doc: &HttpDocument, line: u32) -> Option<&HttpRequestBlock> {
    doc.requests
        .iter()
        .find(|r| line >= r.start_line && line <= r.end_line)
}

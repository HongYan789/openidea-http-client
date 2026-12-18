use crate::model::HttpRequestBlock;

/// Convert an `HttpRequestBlock` into a ready-to-run `curl` command.
pub fn request_to_curl(req: &HttpRequestBlock, resolved_url: &str, resolved_headers: &[(String, String)], resolved_body: Option<&str>) -> String {
    let mut parts = Vec::new();
    parts.push("curl".to_string());
    if !req.method.eq_ignore_ascii_case("GET") {
        parts.push(format!("-X {}", req.method));
    }
    parts.push(format!("'{}'", escape_single_quote(resolved_url)));
    for (k, v) in resolved_headers {
        parts.push(format!("-H '{}: {}'", escape_single_quote(k), escape_single_quote(v)));
    }
    if let Some(body) = resolved_body {
        if !body.trim().is_empty() {
            parts.push(format!("--data-raw '{}'", escape_single_quote(body)));
        }
    }
    parts.join(" \\\n  ")
}

/// Convert a `curl` command string into `.http` request syntax.
pub fn curl_to_http(curl_cmd: &str) -> Option<String> {
    let tokens = shell_split(curl_cmd);
    if tokens.is_empty() {
        return None;
    }
    let start = if tokens[0].eq_ignore_ascii_case("curl") { 1 } else { 0 };
    let mut method: Option<String> = None;
    let mut url: Option<String> = None;
    let mut headers: Vec<(String, String)> = Vec::new();
    let mut data_parts: Vec<String> = Vec::new();

    let mut i = start;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        match tok {
            "-X" | "--request" => {
                if i + 1 < tokens.len() {
                    method = Some(tokens[i + 1].to_ascii_uppercase());
                    i += 2;
                    continue;
                }
            }
            "-H" | "--header" => {
                if i + 1 < tokens.len() {
                    if let Some((k, v)) = tokens[i + 1].split_once(':') {
                        headers.push((k.trim().to_string(), v.trim().to_string()));
                    }
                    i += 2;
                    continue;
                }
            }
            "-d" | "--data" | "--data-raw" | "--data-binary" | "--data-urlencode" => {
                if i + 1 < tokens.len() {
                    data_parts.push(tokens[i + 1].clone());
                    i += 2;
                    continue;
                }
            }
            "-b" | "--cookie" => {
                if i + 1 < tokens.len() {
                    headers.push(("Cookie".to_string(), tokens[i + 1].clone()));
                    i += 2;
                    continue;
                }
            }
            "-u" | "--user" => {
                if i + 1 < tokens.len() {
                    let cred = tokens[i + 1].replace(':', " ");
                    headers.push(("Authorization".to_string(), format!("Basic {cred}")));
                    i += 2;
                    continue;
                }
            }
            "-A" | "--user-agent" => {
                if i + 1 < tokens.len() {
                    headers.push(("User-Agent".to_string(), tokens[i + 1].clone()));
                    i += 2;
                    continue;
                }
            }
            "--url" => {
                if i + 1 < tokens.len() {
                    url = Some(tokens[i + 1].clone());
                    i += 2;
                    continue;
                }
            }
            s if s.starts_with("http://") || s.starts_with("https://") || s.starts_with("ws://") || s.starts_with("wss://") => {
                if url.is_none() {
                    url = Some(s.to_string());
                }
            }
            _ => {}
        }
        i += 1;
    }

    let url = url?;
    let method = method.unwrap_or_else(|| {
        if data_parts.is_empty() {
            "GET".to_string()
        } else {
            "POST".to_string()
        }
    });

    let mut out = format!("### Imported from cURL\n{method} {url}\n");
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\n"));
    }
    if !data_parts.is_empty() {
        out.push('\n');
        out.push_str(&data_parts.join("&"));
        out.push('\n');
    }
    Some(out)
}

fn escape_single_quote(s: &str) -> String {
    s.replace('\'', "'\\''")
}

fn shell_split(input: &str) -> Vec<String> {
    let cleaned = input.replace("\\\r\n", " ").replace("\\\n", " ");
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = cleaned.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            } else {
                cur.push(c);
            }
            continue;
        }
        match c {
            '\'' | '"' => quote = Some(c),
            '\\' => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            w if w.is_whitespace() => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            _ => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

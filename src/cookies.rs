use crate::model::CookieEntry;

/// In-memory cookie jar that serializes cleanly to JSON for OpenIDEA `host::storage`.
#[derive(Debug, Clone, Default)]
pub struct CookieJar {
    pub entries: Vec<CookieEntry>,
}

impl CookieJar {
    pub fn from_json(raw: &str) -> Self {
        let entries = serde_json::from_str::<Vec<CookieEntry>>(raw).unwrap_or_default();
        Self { entries }
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(&self.entries).unwrap_or_else(|_| "[]".to_string())
    }

    /// Parse a `Set-Cookie` header value and store/update the cookie for `request_url`.
    pub fn store_set_cookie(&mut self, request_url: &str, set_cookie: &str, now_secs: i64) {
        let (default_domain, default_path, is_https) = parse_url_parts(request_url);
        if default_domain.is_empty() {
            return;
        }
        let mut parts = set_cookie.split(';');
        let Some(first) = parts.next() else {
            return;
        };
        let Some((name, value)) = first.split_once('=') else {
            return;
        };
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        let value = value.trim().to_string();

        let mut domain = default_domain.to_ascii_lowercase();
        let mut path = default_path;
        let mut expires: Option<i64> = None;
        let mut secure = false;
        let mut http_only = false;

        for attr in parts {
            let attr = attr.trim();
            if attr.is_empty() {
                continue;
            }
            if let Some((k, v)) = attr.split_once('=') {
                let k_low = k.trim().to_ascii_lowercase();
                let v = v.trim();
                match k_low.as_str() {
                    "domain" => {
                        let d = v.trim_start_matches('.').to_ascii_lowercase();
                        if !d.is_empty() {
                            domain = d;
                        }
                    }
                    "path" => {
                        if v.starts_with('/') {
                            path = v.to_string();
                        }
                    }
                    "max-age" => {
                        if let Ok(secs) = v.parse::<i64>() {
                            expires = Some(now_secs.saturating_add(secs));
                        }
                    }
                    _ => {}
                }
            } else {
                let k_low = attr.to_ascii_lowercase();
                match k_low.as_str() {
                    "secure" => secure = true,
                    "httponly" => http_only = true,
                    _ => {}
                }
            }
        }

        // Remove expired or duplicate entry
        self.entries.retain(|e| {
            !(e.name == name && e.domain.eq_ignore_ascii_case(&domain) && e.path == path)
        });

        if let Some(exp) = expires {
            if exp <= now_secs {
                return; // deleted cookie
            }
        }
        let _ = is_https;
        self.entries.push(CookieEntry {
            name,
            value,
            domain,
            path,
            expires,
            secure,
            http_only,
        });
    }

    /// Build a `Cookie` header value matching `request_url`.
    pub fn cookie_header_for(&self, request_url: &str, now_secs: i64) -> Option<String> {
        let (host, req_path, is_https) = parse_url_parts(request_url);
        if host.is_empty() {
            return None;
        }
        let host_low = host.to_ascii_lowercase();
        let mut pairs = Vec::new();
        for c in &self.entries {
            if let Some(exp) = c.expires {
                if exp <= now_secs {
                    continue;
                }
            }
            if c.secure && !is_https {
                continue;
            }
            if !domain_matches(&host_low, &c.domain) {
                continue;
            }
            if !path_matches(&req_path, &c.path) {
                continue;
            }
            pairs.push(format!("{}={}", c.name, c.value));
        }
        if pairs.is_empty() {
            None
        } else {
            Some(pairs.join("; "))
        }
    }

    pub fn delete(&mut self, domain: &str, name: &str) {
        self.entries
            .retain(|c| !(c.domain.eq_ignore_ascii_case(domain) && c.name == name));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

fn parse_url_parts(url: &str) -> (String, String, bool) {
    let trimmed = url.trim();
    let (is_https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else if let Some(r) = trimmed.strip_prefix("wss://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("ws://") {
        (false, r)
    } else {
        (false, trimmed)
    };
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let host = authority
        .split('@')
        .last()
        .unwrap_or(authority)
        .split(':')
        .next()
        .unwrap_or("")
        .to_string();
    let path = path_and_query
        .split(['?', '#'])
        .next()
        .unwrap_or("/")
        .to_string();
    (host, path, is_https)
}

fn domain_matches(host: &str, cookie_domain: &str) -> bool {
    let cd = cookie_domain.trim_start_matches('.').to_ascii_lowercase();
    if host == cd {
        return true;
    }
    host.ends_with(&format!(".{cd}"))
}

fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    if cookie_path == "/" || req_path == cookie_path {
        return true;
    }
    if req_path.starts_with(cookie_path) {
        return cookie_path.ends_with('/')
            || req_path.as_bytes().get(cookie_path.len()) == Some(&b'/');
    }
    false
}

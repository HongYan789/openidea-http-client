use base64::Engine;
use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

/// Multi-layer variable context matching IntelliJ / jufeng98 HttpClient precedence:
/// request_vars > file_vars > global_vars > private_env > public_env > shared_env > built-ins
#[derive(Debug, Clone, Default)]
pub struct VariableContext {
    pub request_vars: HashMap<String, String>,
    pub file_vars: HashMap<String, String>,
    pub global_vars: HashMap<String, String>,
    pub private_env: HashMap<String, String>,
    pub public_env: HashMap<String, String>,
    pub shared_env: HashMap<String, String>,
    pub project_root: String,
    pub history_folder: String,
    pub rng_seed: u64,
}

impl VariableContext {
    pub fn new(project_root: String, history_folder: String) -> Self {
        let now = current_millis();
        Self {
            project_root,
            history_folder,
            rng_seed: now ^ 0x9E37_79B9_7F4A_7C15,
            ..Default::default()
        }
    }

    pub fn next_u64(&mut self) -> u64 {
        // xorshift64*
        let mut x = if self.rng_seed == 0 {
            0x9E37_79B9_7F4A_7C15
        } else {
            self.rng_seed
        };
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng_seed = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Resolve a variable name without side effects for hover/preview.
    pub fn lookup_with_source(&self, name: &str) -> Option<(String, &'static str)> {
        let key = name.trim();
        if let Some(v) = self.request_vars.get(key) {
            return Some((v.clone(), "request variable"));
        }
        if let Some(v) = self.file_vars.get(key) {
            return Some((v.clone(), "file variable (@)"));
        }
        if let Some(v) = self.global_vars.get(key) {
            return Some((v.clone(), "client.global"));
        }
        if let Some(v) = self.private_env.get(key) {
            return Some((v.clone(), "http-client.private.env.json"));
        }
        if let Some(v) = self.public_env.get(key) {
            return Some((v.clone(), "http-client.env.json"));
        }
        if let Some(v) = self.shared_env.get(key) {
            return Some((v.clone(), "http-client.env.json ($shared)"));
        }
        if key.starts_with('$') {
            return Some((describe_builtin(key), "built-in"));
        }
        None
    }

    /// Resolve a single variable/expression (including built-in `$uuid`, `$timestamp`, `$random.*`, `$fileToBase64(...)`).
    pub fn resolve<F>(&mut self, expr: &str, read_file_bytes: &F) -> Option<String>
    where
        F: Fn(&str) -> Option<Vec<u8>>,
    {
        let key = expr.trim();
        if let Some(v) = self.request_vars.get(key).cloned() {
            return Some(v);
        }
        if let Some(v) = self.file_vars.get(key).cloned() {
            return Some(v);
        }
        if let Some(v) = self.global_vars.get(key).cloned() {
            return Some(v);
        }
        if let Some(v) = self.private_env.get(key).cloned() {
            return Some(v);
        }
        if let Some(v) = self.public_env.get(key).cloned() {
            return Some(v);
        }
        if let Some(v) = self.shared_env.get(key).cloned() {
            return Some(v);
        }
        if key.starts_with('$') {
            return self.eval_builtin(key, read_file_bytes);
        }
        None
    }

    /// Substitute all `{{...}}` placeholders in `input` (up to 4 recursive passes).
    pub fn substitute<F>(&mut self, input: &str, read_file_bytes: &F) -> String
    where
        F: Fn(&str) -> Option<Vec<u8>>,
    {
        let mut current = input.to_string();
        for _ in 0..4 {
            let mut out = String::with_capacity(current.len());
            let mut changed = false;
            let bytes = current.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if i + 3 < bytes.len() && bytes[i] == b'{' && bytes[i + 1] == b'{' {
                    if let Some(rel_end) = current[i + 2..].find("}}") {
                        let inner = current[i + 2..i + 2 + rel_end].trim();
                        if let Some(val) = self.resolve(inner, read_file_bytes) {
                            out.push_str(&val);
                            changed = true;
                            i = i + 2 + rel_end + 2;
                            continue;
                        }
                    }
                }
                let ch = current[i..].chars().next().unwrap();
                out.push(ch);
                i += ch.len_utf8();
            }
            current = out;
            if !changed {
                break;
            }
        }
        current
    }

    fn eval_builtin<F>(&mut self, expr: &str, read_file_bytes: &F) -> Option<String>
    where
        F: Fn(&str) -> Option<Vec<u8>>,
    {
        match expr {
            "$uuid" | "$random.uuid" => Some(self.gen_uuid()),
            "$timestamp" => Some((current_millis() / 1000).to_string()),
            "$timestampMs" => Some(current_millis().to_string()),
            "$isoTimestamp" | "$datetime" | "$localDatetime" => Some(format_iso_now()),
            "$randomInt" => Some((self.next_u64() % 1000).to_string()),
            "$random.email" => {
                let n = self.gen_alnum(8).to_ascii_lowercase();
                Some(format!("user_{n}@example.com"))
            }
            "$random.name" => {
                const NAMES: &[&str] = &[
                    "Alice Chen",
                    "Bob Zhang",
                    "Carol Wang",
                    "David Li",
                    "Eve Liu",
                    "Frank Wu",
                    "Grace Lin",
                    "Henry Zhao",
                ];
                let idx = (self.next_u64() as usize) % NAMES.len();
                Some(NAMES[idx].to_string())
            }
            "$random.book.title" => {
                const BOOKS: &[&str] = &[
                    "Designing Data-Intensive Applications",
                    "Clean Architecture",
                    "The Pragmatic Programmer",
                    "Effective Java",
                    "Programming Rust",
                    "Refactoring",
                ];
                let idx = (self.next_u64() as usize) % BOOKS.len();
                Some(BOOKS[idx].to_string())
            }
            "$random.university" => {
                const UNIS: &[&str] = &[
                    "Tsinghua University",
                    "Peking University",
                    "Stanford University",
                    "MIT",
                    "Zhejiang University",
                    "Shanghai Jiao Tong University",
                ];
                let idx = (self.next_u64() as usize) % UNIS.len();
                Some(UNIS[idx].to_string())
            }
            "$projectRoot" => Some(self.project_root.clone()),
            "$historyFolder" => Some(self.history_folder.clone()),
            _ => {
                // Parameterized built-ins:
                if let Some(arg) = strip_call(expr, "$random.alphabetic") {
                    let len = arg.trim().parse::<usize>().unwrap_or(10).min(1024);
                    return Some(self.gen_alpha(len));
                }
                if let Some(arg) = strip_call(expr, "$random.alphanumeric") {
                    let len = arg.trim().parse::<usize>().unwrap_or(10).min(1024);
                    return Some(self.gen_alnum(len));
                }
                if let Some(arg) = strip_call(expr, "$random.numeric") {
                    let len = arg.trim().parse::<usize>().unwrap_or(10).min(1024);
                    return Some(self.gen_numeric(len));
                }
                if let Some(arg) = strip_call(expr, "$random.hexadecimal") {
                    let len = arg.trim().parse::<usize>().unwrap_or(16).min(1024);
                    return Some(self.gen_hex(len));
                }
                if let Some(arg) = strip_call(expr, "$random.integer") {
                    let parts: Vec<&str> = arg.split(',').collect();
                    let min = parts
                        .first()
                        .and_then(|s| s.trim().parse::<i64>().ok())
                        .unwrap_or(0);
                    let max = parts
                        .get(1)
                        .and_then(|s| s.trim().parse::<i64>().ok())
                        .unwrap_or(1000);
                    let span = (max - min).max(1) as u64;
                    let val = min + (self.next_u64() % span) as i64;
                    return Some(val.to_string());
                }
                if let Some(arg) = strip_call(expr, "$random.float") {
                    let parts: Vec<&str> = arg.split(',').collect();
                    let min = parts
                        .first()
                        .and_then(|s| s.trim().parse::<f64>().ok())
                        .unwrap_or(0.0);
                    let max = parts
                        .get(1)
                        .and_then(|s| s.trim().parse::<f64>().ok())
                        .unwrap_or(1.0);
                    let ratio = (self.next_u64() % 10_000) as f64 / 10_000.0;
                    return Some(format!("{:.4}", min + (max - min) * ratio));
                }
                if let Some(arg) = strip_call(expr, "$fileToBase64") {
                    let path = arg.trim().trim_matches(|c| c == '\'' || c == '"');
                    if let Some(bytes) = read_file_bytes(path) {
                        return Some(base64::engine::general_purpose::STANDARD.encode(bytes));
                    }
                    return Some(String::new());
                }
                if let Some(var_name) = expr.strip_prefix("$env.") {
                    return std::env::var(var_name.trim()).ok();
                }
                if let Some(prop_name) = expr.strip_prefix("$property.") {
                    return std::env::var(prop_name.trim()).ok();
                }
                None
            }
        }
    }

    fn gen_uuid(&mut self) -> String {
        let a = self.next_u64();
        let b = self.next_u64();
        let time_low = (a >> 32) as u32;
        let time_mid = ((a >> 16) & 0xffff) as u16;
        let time_hi = (((a & 0x0fff) | 0x4000) & 0xffff) as u16;
        let clock_seq = (((b >> 48) & 0x3fff) | 0x8000) as u16;
        let node = b & 0xffff_ffff_ffff;
        format!("{time_low:08x}-{time_mid:04x}-{time_hi:04x}-{clock_seq:04x}-{node:012x}")
    }

    fn gen_from_alphabet(&mut self, alphabet: &[u8], len: usize) -> String {
        let mut s = String::with_capacity(len);
        for _ in 0..len {
            let idx = (self.next_u64() as usize) % alphabet.len();
            s.push(alphabet[idx] as char);
        }
        s
    }

    fn gen_alpha(&mut self, len: usize) -> String {
        self.gen_from_alphabet(
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz",
            len,
        )
    }

    fn gen_alnum(&mut self, len: usize) -> String {
        self.gen_from_alphabet(
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
            len,
        )
    }

    fn gen_numeric(&mut self, len: usize) -> String {
        self.gen_from_alphabet(b"0123456789", len)
    }

    fn gen_hex(&mut self, len: usize) -> String {
        self.gen_from_alphabet(b"0123456789abcdef", len)
    }
}

fn strip_call<'a>(expr: &'a str, fn_name: &str) -> Option<&'a str> {
    let rest = expr.strip_prefix(fn_name)?.trim();
    let inner = rest.strip_prefix('(')?.strip_suffix(')')?;
    Some(inner)
}

pub fn current_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub fn format_iso_now() -> String {
    let secs = (current_millis() / 1000) as i64;
    // Civil date from Unix timestamp (Howard Hinnant's algorithm)
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + if m <= 2 { 1 } else { 0 };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}Z")
}

pub fn describe_builtin(name: &str) -> String {
    match name {
        "$uuid" | "$random.uuid" => "Generates a random UUID v4".to_string(),
        "$timestamp" => "Current Unix timestamp (seconds)".to_string(),
        "$timestampMs" => "Current Unix timestamp (milliseconds)".to_string(),
        "$isoTimestamp" | "$datetime" | "$localDatetime" => {
            "Current ISO-8601 UTC timestamp".to_string()
        }
        "$randomInt" => "Random integer in [0, 1000)".to_string(),
        "$random.email" => "Random example email address".to_string(),
        "$random.name" => "Random full name".to_string(),
        "$random.book.title" => "Random technical book title".to_string(),
        "$random.university" => "Random university name".to_string(),
        "$projectRoot" => "Current project root directory".to_string(),
        "$historyFolder" => "HTTP Client history folder (.idea/httpRequests)".to_string(),
        _ if name.starts_with("$random.alphabetic") => "Random alphabetic string of length N".into(),
        _ if name.starts_with("$random.alphanumeric") => {
            "Random alphanumeric string of length N".into()
        }
        _ if name.starts_with("$random.numeric") => "Random numeric string of length N".into(),
        _ if name.starts_with("$random.hexadecimal") => "Random hex string of length N".into(),
        _ if name.starts_with("$random.integer") => "Random integer in [min, max)".into(),
        _ if name.starts_with("$random.float") => "Random float in [min, max)".into(),
        _ if name.starts_with("$fileToBase64") => "Reads a file and encodes it as Base64".into(),
        _ if name.starts_with("$env.") => "Reads an OS environment variable".into(),
        _ if name.starts_with("$property.") => "Reads a system property".into(),
        _ => "Built-in dynamic variable".to_string(),
    }
}

/// All built-in variable completion items: (insert_text, detail)
pub const BUILTIN_COMPLETIONS: &[(&str, &str)] = &[
    ("$uuid", "Random UUID v4"),
    ("$random.uuid", "Random UUID v4"),
    ("$timestamp", "Unix timestamp in seconds"),
    ("$timestampMs", "Unix timestamp in milliseconds"),
    ("$isoTimestamp", "ISO-8601 timestamp"),
    ("$datetime", "Current ISO-8601 datetime"),
    ("$localDatetime", "Current local datetime"),
    ("$randomInt", "Random integer [0, 1000)"),
    ("$random.integer(0, 100)", "Random integer in range"),
    ("$random.float(0, 1)", "Random float in range"),
    ("$random.alphabetic(10)", "Random alphabetic string"),
    ("$random.alphanumeric(10)", "Random alphanumeric string"),
    ("$random.numeric(10)", "Random numeric string"),
    ("$random.hexadecimal(16)", "Random hex string"),
    ("$random.email", "Random email address"),
    ("$random.name", "Random full name"),
    ("$random.book.title", "Random book title"),
    ("$random.university", "Random university name"),
    ("$fileToBase64('file.txt')", "Encode local file to Base64"),
    ("$projectRoot", "Project root path"),
    ("$historyFolder", "HTTP history folder"),
];

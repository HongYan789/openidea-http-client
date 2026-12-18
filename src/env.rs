use serde_json::Value;
use std::collections::{BTreeSet, HashMap};

pub const ENV_FILE_PUBLIC: &str = "http-client.env.json";
pub const ENV_FILE_PRIVATE: &str = "http-client.private.env.json";

#[derive(Debug, Clone, Default)]
pub struct LoadedEnvironments {
    pub public_path: Option<String>,
    pub private_path: Option<String>,
    pub env_names: Vec<String>,
    pub shared: HashMap<String, String>,
    pub public_envs: HashMap<String, HashMap<String, String>>,
    pub private_envs: HashMap<String, HashMap<String, String>>,
    pub public_raw: Option<String>,
    pub private_raw: Option<String>,
}

impl LoadedEnvironments {
    pub fn parse(
        public_path: Option<String>,
        public_raw: Option<String>,
        private_path: Option<String>,
        private_raw: Option<String>,
    ) -> Self {
        let mut loaded = Self {
            public_path,
            private_path,
            public_raw: public_raw.clone(),
            private_raw: private_raw.clone(),
            ..Default::default()
        };
        let mut names = BTreeSet::new();

        if let Some(raw) = &public_raw {
            parse_env_json(raw, &mut loaded.shared, &mut loaded.public_envs, &mut names);
        }
        if let Some(raw) = &private_raw {
            let mut private_shared = HashMap::new();
            parse_env_json(
                raw,
                &mut private_shared,
                &mut loaded.private_envs,
                &mut names,
            );
            for (k, v) in private_shared {
                loaded.shared.insert(k, v);
            }
        }
        loaded.env_names = names.into_iter().collect();
        loaded
    }

    pub fn vars_for_env(
        &self,
        env_name: Option<&str>,
    ) -> (HashMap<String, String>, HashMap<String, String>, HashMap<String, String>) {
        let shared = self.shared.clone();
        let Some(name) = env_name else {
            return (shared, HashMap::new(), HashMap::new());
        };
        let pub_map = self.public_envs.get(name).cloned().unwrap_or_default();
        let priv_map = self.private_envs.get(name).cloned().unwrap_or_default();
        (shared, pub_map, priv_map)
    }

    /// Find the (file_path, 0-based line, 0-based col) where a variable key is defined in env JSON.
    pub fn find_variable_definition(
        &self,
        var_name: &str,
        active_env: Option<&str>,
    ) -> Option<(String, u32, u32)> {
        // Check private env first, then public env
        if let (Some(path), Some(raw)) = (&self.private_path, &self.private_raw) {
            if let Some((line, col)) = find_json_key_location(raw, var_name, active_env) {
                return Some((path.clone(), line, col));
            }
        }
        if let (Some(path), Some(raw)) = (&self.public_path, &self.public_raw) {
            if let Some((line, col)) = find_json_key_location(raw, var_name, active_env) {
                return Some((path.clone(), line, col));
            }
        }
        None
    }
}

fn parse_env_json(
    raw: &str,
    shared: &mut HashMap<String, String>,
    envs: &mut HashMap<String, HashMap<String, String>>,
    names: &mut BTreeSet<String>,
) {
    let Ok(Value::Object(root)) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    for (env_key, val) in root {
        let Value::Object(map) = val else {
            continue;
        };
        let mut flat = HashMap::new();
        for (k, v) in map {
            match v {
                Value::String(s) => {
                    flat.insert(k, s);
                }
                Value::Number(n) => {
                    flat.insert(k, n.to_string());
                }
                Value::Bool(b) => {
                    flat.insert(k, b.to_string());
                }
                _ => {
                    flat.insert(k, v.to_string());
                }
            }
        }
        if env_key == "$shared" {
            shared.extend(flat);
        } else {
            names.insert(env_key.clone());
            envs.entry(env_key).or_default().extend(flat);
        }
    }
}

fn find_json_key_location(raw: &str, key: &str, active_env: Option<&str>) -> Option<(u32, u32)> {
    let needle = format!("\"{key}\"");
    let mut current_env: Option<String> = None;
    let mut brace_depth: i32 = 0;
    let mut fallback: Option<(u32, u32)> = None;

    for (idx, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if brace_depth == 1 && trimmed.starts_with('"') {
            if let Some(end_q) = trimmed[1..].find('"') {
                let top_key = &trimmed[1..1 + end_q];
                if trimmed[1 + end_q + 1..].contains('{') {
                    current_env = Some(top_key.to_string());
                }
            }
        }
        if let Some(pos) = line.find(&needle) {
            // Ensure it's a key (followed by ':')
            let after = line[pos + needle.len()..].trim_start();
            if after.starts_with(':') {
                let col = line[..pos + 1].encode_utf16().count() as u32;
                if let (Some(want), Some(cur)) = (active_env, &current_env) {
                    if want == cur {
                        return Some((idx as u32, col));
                    }
                }
                if fallback.is_none() {
                    fallback = Some((idx as u32, col));
                }
            }
        }
        for ch in line.chars() {
            match ch {
                '{' => brace_depth += 1,
                '}' => {
                    brace_depth -= 1;
                    if brace_depth <= 1 {
                        current_env = None;
                    }
                }
                _ => {}
            }
        }
    }
    fallback
}

/// Candidate relative paths searching upward from `http_file_rel_path` to project root.
pub fn candidate_env_paths(http_file_rel_path: &str, filename: &str) -> Vec<String> {
    let mut dirs = Vec::new();
    let normalized = http_file_rel_path.replace('\\', "/");
    let mut cur = match normalized.rsplit_once('/') {
        Some((dir, _)) => dir.to_string(),
        None => String::new(),
    };
    loop {
        if cur.is_empty() {
            dirs.push(filename.to_string());
            break;
        } else {
            dirs.push(format!("{cur}/{filename}"));
        }
        match cur.rsplit_once('/') {
            Some((parent, _)) => cur = parent.to_string(),
            None => cur = String::new(),
        }
    }
    dirs
}

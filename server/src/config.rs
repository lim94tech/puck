use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Repository root (the parent of the `server/` crate).
pub fn product_root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest.parent().map(|p| p.to_path_buf()).unwrap_or_else(|| manifest.to_path_buf())
}

fn load_env_file(file: &Path) {
    let Ok(text) = fs::read_to_string(file) else { return };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') { continue; }
        let Some(i) = line.find('=') else { continue };
        let key = line[..i].trim();
        let mut val = line[i + 1..].trim().to_string();
        if (val.starts_with('"') && val.ends_with('"')) || (val.starts_with('\'') && val.ends_with('\'')) {
            val = val[1..val.len() - 1].to_string();
        }
        if env::var(key).is_err() { env::set_var(key, val); }
    }
}

fn env_or(key: &str, default: &str) -> String {
    env::var(key).unwrap_or_else(|_| default.to_string())
}
fn env_num<T: std::str::FromStr>(key: &str, default: T) -> T {
    env::var(key).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[derive(Clone, Debug)]
pub struct Config {
    pub port: u16,
    pub data_dir: PathBuf,
    pub workspace_root: PathBuf,
    pub web_dist: PathBuf,
    pub public_base_url: String,
    /// Display name / handle of the local operator. Used for task requesters and git
    /// fallback identity. Never contains a fixed personal identity.
    pub owner_username: String,
    pub owner_name: String,
    /// Fallback git identity for task workspaces when no global git config exists.
    pub git_user_name: String,
    pub git_email: String,
    pub dsh_bin: String,
    pub dsh_args: Vec<String>,
    pub dsh_model: String,
    pub run_timeout_ms: u64,
    pub runtime_skills_dir: PathBuf,
    pub runtime_mcp_config: PathBuf,
    pub runtime_url: String,
}

impl Config {
    pub fn load() -> Self {
        let root = product_root();
        load_env_file(&root.join(".env"));
        let port: u16 = env_num("PORT", 8000);
        let data_dir = env::var("PUCK_DATA_DIR").map(PathBuf::from).unwrap_or_else(|_| root.join("data"));
        let workspace_root = env::var("PUCK_WORKSPACE_ROOT").map(PathBuf::from).unwrap_or_else(|_| data_dir.join("workspaces"));
        let web_dist = env::var("PUCK_WEB_DIST").map(PathBuf::from).unwrap_or_else(|_| root.join("web").join("dist"));
        let public_base_url = env_or("PUCK_PUBLIC_BASE_URL", &format!("http://127.0.0.1:{port}")).trim_end_matches('/').to_string();
        let home = env::var("HOME").unwrap_or_else(|_| "/tmp".into());
        let dsh_args_raw = env_or("DSH_ACP_ARGS", "--profile acp");
        let dsh_args: Vec<String> = dsh_args_raw.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
        let owner_username = env_or("PUCK_OWNER_USERNAME", "local");
        let owner_name = env_or("PUCK_OWNER_NAME", "本地用户");
        let git_user_name = env_or("PUCK_GIT_USERNAME", &owner_name);
        let git_email = env_or("PUCK_GIT_EMAIL", "puck@localhost");
        Config {
            port,
            data_dir: data_dir.clone(),
            workspace_root,
            web_dist,
            public_base_url,
            owner_username,
            owner_name,
            git_user_name,
            git_email,
            dsh_bin: env_or("DSH_BIN", "dsh"),
            dsh_args,
            dsh_model: env_or("DSH_MODEL", ""),
            run_timeout_ms: env_num("PUCK_RUN_TIMEOUT_MS", 720_000u64),
            runtime_skills_dir: env::var("PUCK_RUNTIME_SKILLS_DIR").map(PathBuf::from).unwrap_or_else(|_| Path::new(&home).join(".agents").join("skills")),
            runtime_mcp_config: env::var("PUCK_RUNTIME_MCP_CONFIG").map(PathBuf::from).unwrap_or_else(|_| Path::new(&home).join(".config").join("mcp").join("mcp.json")),
            // Platform/runtime separation: run agents in the standalone puck-runtime service (default :8011).
            // Set PUCK_RUNTIME_URL=local to embed execution in the platform process (single-process dev mode).
            runtime_url: env_or("PUCK_RUNTIME_URL", "http://127.0.0.1:8011"),
        }
    }

    pub fn ensure_dirs(&self) {
        let _ = fs::create_dir_all(&self.data_dir);
        let _ = fs::create_dir_all(&self.workspace_root);
        let _ = fs::create_dir_all(self.data_dir.join("logs"));
    }

    /// Default settings merged under stored settings.
    pub fn default_settings(&self) -> HashMap<String, serde_json::Value> {
        let mut m = HashMap::new();
        m.insert("activeGroupId".into(), serde_json::json!("default"));
        m.insert("softHandoffPct".into(), serde_json::json!(70));
        m.insert("hardHandoffPct".into(), serde_json::json!(85));
        m.insert("estimateTriggerPct".into(), serde_json::json!(65));
        m.insert("reuseSession".into(), serde_json::json!(true));
        m.insert("reviewer".into(), serde_json::json!(true));
        m.insert("tester".into(), serde_json::json!(true));
        m.insert("maxReviewRounds".into(), serde_json::json!(2));
        m.insert("maxTestRounds".into(), serde_json::json!(1));
        m.insert("maxSteerPerRun".into(), serde_json::json!(5));
        m.insert("coalesceSec".into(), serde_json::json!(2));
        m.insert("archiveOldSessions".into(), serde_json::json!(true));
        m.insert("workflowLabel".into(), serde_json::json!("标准交付（Builder → Reviewer → Tester）"));
        // Platform feedback is a shared, platform-level inbox. Converting a feedback item
        // creates the iteration task in this target workspace/project instead of the
        // workspace the reporter happened to be viewing (which is only the origin).
        m.insert("feedbackTargetGroupId".into(), serde_json::json!(""));
        m.insert("feedbackTargetProjectId".into(), serde_json::json!(""));
        m
    }
}

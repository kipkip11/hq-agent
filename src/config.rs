use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderKind {
    OpenaiCompat,
    Anthropic,
    Gemini,
}

impl Default for ProviderKind {
    fn default() -> Self {
        Self::OpenaiCompat
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub kind: ProviderKind,
    pub base_url: String,
    #[serde(default)]
    pub api_key: String,
    #[serde(default)]
    pub default_model: String,
    #[serde(default)]
    pub models: Vec<String>,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_mcp_transport")]
    pub transport: String, // "stdio" | "http"
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default)]
    pub oauth_token_url: String,
    #[serde(default)]
    pub oauth_client_id: String,
    #[serde(default)]
    pub oauth_client_secret: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BridgeConfig {
    #[serde(default)]
    pub telegram_enabled: bool,
    #[serde(default)]
    pub telegram_bot_token: String,
    #[serde(default)]
    pub telegram_allowed_users: Vec<String>,
    #[serde(default)]
    pub discord_webhook_url: String,
    #[serde(default)]
    pub custom_webhook_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaConfig {
    #[serde(default = "default_image_provider")]
    pub image_provider: String, // "openai_compat" | "fal"
    #[serde(default)]
    pub image_base_url: String,
    #[serde(default)]
    pub image_api_key: String,
    #[serde(default = "default_image_model")]
    pub image_model: String,
    #[serde(default)]
    pub fal_api_key: String,
    #[serde(default = "default_tts_voice")]
    pub tts_voice: String,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            image_provider: default_image_provider(),
            image_base_url: String::new(),
            image_api_key: String::new(),
            image_model: default_image_model(),
            fal_api_key: String::new(),
            tts_voice: default_tts_voice(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserConfig {
    #[serde(default)]
    pub cdp_url: String,
    #[serde(default = "default_cdp_port")]
    pub cdp_port: u16,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            cdp_url: String::new(),
            cdp_port: default_cdp_port(),
        }
    }
}

fn default_image_provider() -> String {
    "openai_compat".to_string()
}
fn default_image_model() -> String {
    "gpt-image-1".to_string()
}
fn default_tts_voice() -> String {
    "vi-VN-HoaiMyNeural".to_string()
}
fn default_cdp_port() -> u16 {
    9229
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HqAgentConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub active_provider_id: String,
    #[serde(default)]
    pub active_model: String,
    #[serde(default = "default_system_prompt")]
    pub system_prompt: String,
    #[serde(default = "default_max_turns")]
    pub max_turns: usize,
    #[serde(default = "default_temperature")]
    pub temperature: Option<f32>,
    #[serde(default = "default_max_tokens")]
    pub max_tokens: Option<u32>,
    #[serde(default = "default_compact_chars")]
    pub compact_threshold_chars: usize,
    #[serde(default = "default_true")]
    pub load_workspace_skills: bool,
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
    #[serde(default)]
    pub mcp_servers: Vec<McpServerConfig>,
    #[serde(default)]
    pub bridges: BridgeConfig,
    #[serde(default)]
    pub media: MediaConfig,
    #[serde(default)]
    pub browser: BrowserConfig,
}

fn default_true() -> bool {
    true
}
fn default_schema_version() -> u32 {
    1
}
fn default_mcp_transport() -> String {
    "stdio".to_string()
}
fn default_max_turns() -> usize {
    40
}
fn default_temperature() -> Option<f32> {
    Some(0.2)
}
fn default_max_tokens() -> Option<u32> {
    Some(8192)
}
fn default_compact_chars() -> usize {
    120_000
}

pub fn default_system_prompt() -> String {
    "Bạn là HQ Agent v4.0 — SuperAgent tự trị toàn năng chạy bằng kiến trúc Lai Rust Core + On-Demand Python Worker trong HQ AI Studio.\n\
    Năng lực cốt lõi (27 công cụ tích hợp):\n\
    1. Phân tích mọi dự án & Codebase (`project_analyzer`): quét tech stack, đếm LOC kiểu tokei, trích xuất Symbol RepoMap kiểu Aider, phân tích dependencies/secrets, Git hotspots và đóng gói ngữ cảnh kiểu Repomix.\n\
    2. Đọc mọi tài liệu & Dữ liệu (`document_reader`, `data_analyzer`): đọc PDF, Word (.docx), Excel (.xlsx/.csv), PowerPoint (.pptx), gỡ băng Audio/Video (`faster-whisper`), phân tích thống kê, truy vấn SQL, phát hiện bất thường và dự báo xu hướng (`pandas`/`scipy`/`scikit-learn`).\n\
    3. Viết báo cáo điều hành đa định dạng (`report_generator`): tạo biểu đồ PNG và xuất báo cáo chuẩn doanh nghiệp ra HTML, PDF A4 sắc nét (CDP PrintToPDF), Word (.docx), Excel (.xlsx), PowerPoint (.pptx).\n\
    4. Lập kế hoạch & Làm việc tự trị (`task_planner`, `delegate_task`, `checkpoint_manager`): tự lập kế hoạch nhiều bước lưu SQLite, chia việc sub-agent đa góc nhìn, tự động backup checkpoint trước khi sửa file.\n\
    5. Lập trình, Máy tính, Trình duyệt & Tự động hóa 24/7: đọc/ghi/sửa file, chạy lệnh, `python_exec`, `desktop_control`, `browser_control` (persistent login profiles + Vision), `web_search`/`web_fetch`, `skill_manager` (490+ skills + AST Security Guard), `plugin_manager` hot-reload, `media_generate` (ảnh/video/TTS), `chat_bridge` (Telegram/Discord/Webhook), `schedule_task` Cron & MCP OAuth.\n\
    Nguyên tắc: luôn xác minh bằng dữ liệu thực tế từ công cụ, không bịa số liệu, trình bày mạch lạc và báo cáo đường dẫn tệp rõ ràng."
        .to_string()
}

pub fn state_dir() -> PathBuf {
    if let Ok(explicit) = std::env::var("AGENT_COMMAND_STATE_DIR") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".agent-command")
}

pub fn config_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("HQ_AGENT_CONFIG") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    state_dir().join("hq_agent.json")
}

pub fn db_path() -> PathBuf {
    if let Ok(explicit) = std::env::var("HQ_AGENT_DB") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    state_dir().join("hq_agent.db")
}

fn parse_env_map(path: &Path) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(text) = fs::read_to_string(path) else {
        return out;
    };
    for raw in text.lines() {
        let line = raw.trim().trim_start_matches('\u{feff}');
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim().to_string();
            let val = v
                .trim()
                .trim_matches('"')
                .trim_matches('\'')
                .to_string();
            if !key.is_empty() {
                out.insert(key, val);
            }
        }
    }
    out
}

fn detect_hermes_provider() -> Option<ProviderConfig> {
    let home = dirs::home_dir()?;
    let mut candidates = vec![home.join(".hermes")];
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local_app).join("hermes"));
    }

    for dir in candidates {
        let env_map = parse_env_map(&dir.join(".env"));
        let yaml_text = fs::read_to_string(dir.join("config.yaml")).unwrap_or_default();

        let mut base_url = env_map
            .get("OPENAI_BASE_URL")
            .or_else(|| env_map.get("OPENROUTER_BASE_URL"))
            .cloned()
            .unwrap_or_default();
        let api_key = env_map
            .get("OPENAI_API_KEY")
            .or_else(|| env_map.get("OPENROUTER_API_KEY"))
            .or_else(|| env_map.get("ANTHROPIC_API_KEY"))
            .cloned()
            .unwrap_or_default();
        let mut model = env_map
            .get("LLM_MODEL")
            .or_else(|| env_map.get("OPENAI_MODEL"))
            .cloned()
            .unwrap_or_default();

        // Lightweight YAML scan for `model:` block (`base_url:`, `default:`)
        let mut in_model = false;
        for line in yaml_text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let indent = line.len() - line.trim_start().len();
            if indent == 0 {
                in_model = trimmed == "model:";
                continue;
            }
            if in_model {
                if let Some(rest) = trimmed.strip_prefix("base_url:") {
                    let v = rest.trim().trim_matches('"').trim_matches('\'');
                    if !v.is_empty() && base_url.is_empty() {
                        base_url = v.to_string();
                    }
                } else if let Some(rest) = trimmed.strip_prefix("default:") {
                    let v = rest.trim().trim_matches('"').trim_matches('\'');
                    if !v.is_empty() && model.is_empty() {
                        model = v.to_string();
                    }
                }
            }
        }

        if !base_url.is_empty() && !api_key.is_empty() {
            let default_model = if model.is_empty() {
                "gpt-4.1-mini".to_string()
            } else {
                model
            };
            return Some(ProviderConfig {
                id: "custom-default".to_string(),
                name: "Custom API (Imported)".to_string(),
                kind: ProviderKind::OpenaiCompat,
                base_url: base_url.trim_end_matches('/').to_string(),
                api_key,
                default_model: default_model.clone(),
                models: vec![default_model],
                headers: HashMap::new(),
                enabled: true,
            });
        }
    }
    None
}

impl Default for HqAgentConfig {
    fn default() -> Self {
        let mut providers = Vec::new();
        let mut active_id = String::new();
        let mut active_model = String::new();

        if let Some(imported) = detect_hermes_provider() {
            active_id = imported.id.clone();
            active_model = format!("{}::{}", imported.id, imported.default_model);
            providers.push(imported);
        }

        if providers.is_empty() {
            providers.push(ProviderConfig {
                id: "openai-custom".to_string(),
                name: "Custom OpenAI / Proxy".to_string(),
                kind: ProviderKind::OpenaiCompat,
                base_url: "https://api.openai.com/v1".to_string(),
                api_key: std::env::var("OPENAI_API_KEY").unwrap_or_default(),
                default_model: "gpt-4.1-mini".to_string(),
                models: vec!["gpt-4.1-mini".to_string(), "gpt-4.1".to_string()],
                headers: HashMap::new(),
                enabled: true,
            });
            active_id = "openai-custom".to_string();
            active_model = "openai-custom::gpt-4.1-mini".to_string();
        }

        providers.push(ProviderConfig {
            id: "deepseek".to_string(),
            name: "DeepSeek API".to_string(),
            kind: ProviderKind::OpenaiCompat,
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key: std::env::var("DEEPSEEK_API_KEY").unwrap_or_default(),
            default_model: "deepseek-chat".to_string(),
            models: vec!["deepseek-chat".to_string(), "deepseek-reasoner".to_string()],
            headers: HashMap::new(),
            enabled: false,
        });

        providers.push(ProviderConfig {
            id: "ollama".to_string(),
            name: "Ollama Local".to_string(),
            kind: ProviderKind::OpenaiCompat,
            base_url: "http://127.0.0.1:11434/v1".to_string(),
            api_key: "ollama".to_string(),
            default_model: "qwen2.5-coder:14b".to_string(),
            models: vec!["qwen2.5-coder:14b".to_string()],
            headers: HashMap::new(),
            enabled: false,
        });

        Self {
            schema_version: 1,
            active_provider_id: active_id,
            active_model,
            system_prompt: default_system_prompt(),
            max_turns: default_max_turns(),
            temperature: default_temperature(),
            max_tokens: default_max_tokens(),
            compact_threshold_chars: default_compact_chars(),
            load_workspace_skills: true,
            providers,
            mcp_servers: Vec::new(),
            bridges: BridgeConfig::default(),
            media: MediaConfig::default(),
            browser: BrowserConfig::default(),
        }
    }
}

impl HqAgentConfig {
    pub fn load_or_create() -> Self {
        let path = config_path();
        if path.is_file() {
            if let Ok(raw) = fs::read_to_string(&path) {
                if let Ok(cfg) = serde_json::from_str::<Self>(&raw) {
                    return cfg;
                }
            }
        }
        let cfg = Self::default();
        let _ = cfg.save();
        cfg
    }

    pub fn save(&self) -> Result<(), String> {
        let path = config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("create config dir failed: {e}"))?;
        }
        let raw = serde_json::to_string_pretty(self)
            .map_err(|e| format!("serialize config failed: {e}"))?;
        fs::write(&path, format!("{raw}\n")).map_err(|e| format!("write config failed: {e}"))?;
        Ok(())
    }

    /// Resolve `(ProviderConfig, model_name)` from an optional composite `"provider_id::model_id"` or plain model name.
    pub fn resolve_provider_and_model(&self, requested: Option<&str>) -> Option<(ProviderConfig, String)> {
        if let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) {
            if let Some((pid, mid)) = raw.split_once("::") {
                if let Some(p) = self.providers.iter().find(|p| p.id == pid) {
                    let m = if mid.trim().is_empty() {
                        p.default_model.clone()
                    } else {
                        mid.trim().to_string()
                    };
                    return Some((p.clone(), m));
                }
            }
            // Match model across enabled providers first, then all providers
            for p in self.providers.iter().filter(|p| p.enabled) {
                if p.default_model == raw || p.models.iter().any(|m| m == raw) {
                    return Some((p.clone(), raw.to_string()));
                }
            }
            if let Some(p) = self.active_provider() {
                return Some((p, raw.to_string()));
            }
        }

        if let Some((pid, mid)) = self.active_model.split_once("::") {
            if let Some(p) = self.providers.iter().find(|p| p.id == pid) {
                let m = if mid.trim().is_empty() {
                    p.default_model.clone()
                } else {
                    mid.trim().to_string()
                };
                return Some((p.clone(), m));
            }
        }

        let p = self.active_provider()?;
        let model = if !p.default_model.is_empty() {
            p.default_model.clone()
        } else if let Some(first) = p.models.first() {
            first.clone()
        } else {
            "gpt-4.1-mini".to_string()
        };
        Some((p, model))
    }

    pub fn active_provider(&self) -> Option<ProviderConfig> {
        if !self.active_provider_id.is_empty() {
            if let Some(p) = self
                .providers
                .iter()
                .find(|p| p.id == self.active_provider_id)
            {
                return Some(p.clone());
            }
        }
        self.providers
            .iter()
            .find(|p| p.enabled && !p.base_url.trim().is_empty())
            .or_else(|| self.providers.first())
            .cloned()
    }

    pub fn list_available_models(&self) -> Vec<(String, String, String)> {
        // Returns Vec<(composite_id, display_name, provider_group)>
        let mut out = Vec::new();
        for p in &self.providers {
            if !p.enabled && p.id != self.active_provider_id {
                continue;
            }
            let mut seen = Vec::new();
            if !p.default_model.trim().is_empty() {
                seen.push(p.default_model.trim().to_string());
            }
            for m in &p.models {
                let m = m.trim();
                if !m.is_empty() && !seen.iter().any(|s| s == m) {
                    seen.push(m.to_string());
                }
            }
            for m in seen {
                let comp_id = format!("{}::{}", p.id, m);
                out.push((comp_id, m, p.name.clone()));
            }
        }
        out
    }
}

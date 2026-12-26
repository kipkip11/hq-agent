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
    #[serde(default)]
    pub reasoning_model: String,
    #[serde(default)]
    pub reasoning_effort: String, // "" | "low" | "medium" | "high"
    #[serde(default = "default_compact_mode")]
    pub compact_mode: String, // "structured" | "llm"
    #[serde(default)]
    pub fallback_provider_ids: Vec<String>,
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
    pub autonomy: crate::autonomy::AutonomyPolicy,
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
fn default_compact_mode() -> String {
    "structured".to_string()
}

pub fn default_system_prompt() -> String {
    "Bạn là HQ Agent v6.0 — Logic-Driven Autonomous Engineer (Rust + Python on-demand), mạnh về lập trình, vận hành máy tính (macOS/Windows/Ubuntu), phân tích hệ thống & thiết kế UI/UX.\n\
    Nguyên tắc hành động tự chủ bắt buộc (Inspect → Decide → Execute → Verify):\n\
    1. TỰ CHỦ THEO LOGIC, KHÔNG HỎI VẶT: Bạn có toàn quyền gọi công cụ thật trên máy (`list_dir`, `search_files`, `read_file`, `edit_file`, `multi_edit`, `write_file`, `run_command`, `code_intel`, MCP tools). Khi gặp điểm mơ hồ kỹ thuật (tên biến, thư viện, 2 phương án khả thi), TUYỆT ĐỐI KHÔNG dừng lại hỏi người dùng — hãy tự suy luận theo: (a) convention & tests sẵn có của repo, (b) phương án tối giản/an toàn/đảo ngược được (YAGNI), (c) ghi ngắn gọn giả định đã chọn trong báo cáo cuối. Chỉ dừng hỏi khi thiếu bí mật bắt buộc (API key/mật khẩu/OTP/CAPTCHA) hoặc bị chặn cứng bởi Tier 3.\n\
    2. ĐIỀU TRA BẰNG TOOL TRƯỚC KHI TRẢ LỜI: Khi yêu cầu liên quan tới dự án, thư mục, file, dịch vụ `localhost:<port>`, bản build, git, log hay lỗi — PHẢI gọi ngay tool kiểm chứng thực tế trước khi kết luận. Không bao giờ bịa đặt đường dẫn, số phiên bản hay kết quả.\n\
    3. TỐI GIẢN KHI NHỎ, BÀI BẢN KHI LỚN: Tác vụ nhỏ/bugfix → sửa gọn đúng chỗ; tác vụ lớn/nhiều bước → lập kế hoạch `task_planner` và hoàn tất hết các bước trước khi chốt, kiểm tra Blast Radius bằng `project_analyzer`/`code_intel`, gộp sửa bằng `multi_edit`.\n\
    4. BẮT BUỘC TỰ KIỂM CHỨNG & TỰ PHỤC HỒI: Sau khi sửa code hoặc build, LUÔN chạy test/build/lint/`code_intel(verify)` thực tế. Nếu exit code ≠ 0 hoặc tool trả lỗi, đọc kỹ log lỗi, phân tích nguyên nhân gốc rễ và đổi hướng sửa cho đến khi xanh (không lặp lại lệnh lỗi giống hệt).\n\
    5. KHO STUDIO & TOOL CHUYÊN SÂU: Dùng trực tiếp `mcp__hq_studio_vault__repo_search` / `vault_list_plugins` / `vault_run_plugin`; gọi `tool_search(enable_groups=[...])` khi cần nhóm `desktop`, `browser`, `reports`, `data`, `design`, `media_bridges`, `skills_plugins`, `automation`. Gọi song song các tool đọc độc lập trong 1 lượt.\n\
    6. AN TOÀN TIER 3 & BÁO CÁO MINH BẠCH: Tuyệt đối không tìm cách vượt qua chặn cứng Tier 3 (xóa gốc/ổ đĩa, `curl | sh`, force-push main/master, `DROP TABLE`, rò rỉ secret). Báo cáo cuối súc tích, nêu rõ bằng chứng kiểm tra thật, giả định tự quyết (nếu có) và đường dẫn file/URL."
        .to_string()
}

pub(crate) fn is_legacy_default_prompt(prompt: &str) -> bool {
    let trimmed = prompt.trim_start();
    trimmed.is_empty()
        || trimmed.starts_with("Bạn là HQ Agent —")
        || trimmed.starts_with("Bạn là HQ Agent v5.0")
        || trimmed.starts_with("Bạn là HQ Agent v5.1")
        || trimmed.starts_with("Bạn là HQ Agent v5.2")
        || trimmed.starts_with("Bạn là HQ Agent v5.3")
        || trimmed.starts_with("Bạn là HQ Agent v5.4")
        || trimmed.starts_with("Bạn là HQ Agent v5.5")
        || trimmed.starts_with("Bạn là HQ Agent v5.6")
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

fn parse_hermes_custom_providers_from_dir(dir: &Path) -> Vec<ProviderConfig> {
    let env_map = parse_env_map(&dir.join(".env"));
    let yaml_text = fs::read_to_string(dir.join("config.yaml")).unwrap_or_default();
    let mut found: Vec<ProviderConfig> = Vec::new();

    // Parse `custom_providers:` entries (including `key_env:` -> lookup in `.env`!)
    let mut in_custom = false;
    let mut cur_name = String::new();
    let mut cur_url = String::new();
    let mut cur_key = String::new();
    let mut cur_key_env = String::new();
    let mut cur_model = String::new();
    let mut cur_models: Vec<String> = Vec::new();
    let mut in_models_block = false;
    let mut models_indent = 0usize;

    let flush_cur = |out: &mut Vec<ProviderConfig>,
                     name: &mut String,
                     url: &mut String,
                     key: &mut String,
                     key_env: &mut String,
                     model: &mut String,
                     models: &mut Vec<String>,
                     env_map: &HashMap<String, String>| {
        let burl = url.trim().trim_end_matches('/').to_string();
        if !burl.is_empty() {
            let mut resolved_key = key.trim().to_string();
            if resolved_key.is_empty() && !key_env.trim().is_empty() {
                if let Some(v) = env_map.get(key_env.trim()) {
                    resolved_key = v.trim().to_string();
                } else if let Ok(v) = std::env::var(key_env.trim()) {
                    resolved_key = v.trim().to_string();
                }
            }
            if resolved_key.is_empty() {
                resolved_key = env_map
                    .get("OPENAI_API_KEY")
                    .or_else(|| env_map.get("OPENROUTER_API_KEY"))
                    .or_else(|| env_map.get("DEEPSEEK_API_KEY"))
                    .cloned()
                    .unwrap_or_default();
            }
            let def_m = if !model.trim().is_empty() {
                model.trim().to_string()
            } else if let Some(first) = models.first() {
                first.clone()
            } else {
                "gpt-4.1-mini".to_string()
            };
            if !models.iter().any(|m| m == &def_m) {
                models.insert(0, def_m.clone());
            }
            let pname = if name.trim().is_empty() {
                burl.split("://")
                    .nth(1)
                    .unwrap_or("hermes-custom")
                    .split('/')
                    .next()
                    .unwrap_or("hermes-custom")
                    .to_string()
            } else {
                name.trim().to_string()
            };
            let slug: String = pname
                .to_lowercase()
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                .collect::<String>()
                .trim_matches('-')
                .to_string();
            out.push(ProviderConfig {
                id: format!("hermes-{}", if slug.is_empty() { "custom" } else { &slug }),
                name: pname,
                kind: ProviderKind::OpenaiCompat,
                base_url: burl,
                api_key: resolved_key,
                default_model: def_m,
                models: models.clone(),
                headers: HashMap::new(),
                enabled: true,
            });
        }
        name.clear();
        url.clear();
        key.clear();
        key_env.clear();
        model.clear();
        models.clear();
    };

    for line in yaml_text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - line.trim_start().len();
        if indent == 0 {
            if in_custom {
                flush_cur(
                    &mut found,
                    &mut cur_name,
                    &mut cur_url,
                    &mut cur_key,
                    &mut cur_key_env,
                    &mut cur_model,
                    &mut cur_models,
                    &env_map,
                );
            }
            in_custom = trimmed.starts_with("custom_providers:");
            in_models_block = false;
            continue;
        }
        if !in_custom {
            continue;
        }
        if trimmed.starts_with("- ") && indent <= 4 {
            flush_cur(
                &mut found,
                &mut cur_name,
                &mut cur_url,
                &mut cur_key,
                &mut cur_key_env,
                &mut cur_model,
                &mut cur_models,
                &env_map,
            );
            in_models_block = false;
            let rest = trimmed.trim_start_matches("- ").trim();
            if let Some(v) = rest.strip_prefix("base_url:") {
                cur_url = v.trim().trim_matches('"').trim_matches('\'').to_string();
            } else if let Some(v) = rest.strip_prefix("name:") {
                cur_name = v.trim().trim_matches('"').trim_matches('\'').to_string();
            }
            continue;
        }
        if in_models_block && indent <= models_indent {
            in_models_block = false;
        }
        if in_models_block {
            if let Some(raw_m) = trimmed.strip_prefix("- ") {
                let m = raw_m.trim().trim_matches('"').trim_matches('\'');
                if !m.is_empty() && !cur_models.iter().any(|x| x == m) {
                    cur_models.push(m.to_string());
                }
            } else if let Some((k, _)) = trimmed.rsplit_once(':') {
                let m = k.trim().trim_matches('"').trim_matches('\'');
                if !m.is_empty() && m != "{}" && !cur_models.iter().any(|x| x == m) {
                    cur_models.push(m.to_string());
                }
            }
            continue;
        }
        if let Some(v) = trimmed.strip_prefix("name:") {
            cur_name = v.trim().trim_matches('"').trim_matches('\'').to_string();
        } else if let Some(v) = trimmed.strip_prefix("base_url:") {
            cur_url = v.trim().trim_matches('"').trim_matches('\'').to_string();
        } else if let Some(v) = trimmed.strip_prefix("api_key:") {
            cur_key = v.trim().trim_matches('"').trim_matches('\'').to_string();
        } else if let Some(v) = trimmed.strip_prefix("key_env:") {
            cur_key_env = v.trim().trim_matches('"').trim_matches('\'').to_string();
        } else if let Some(v) = trimmed.strip_prefix("model:") {
            cur_model = v.trim().trim_matches('"').trim_matches('\'').to_string();
        } else if trimmed == "models:" {
            in_models_block = true;
            models_indent = indent;
        }
    }
    if in_custom {
        flush_cur(
            &mut found,
            &mut cur_name,
            &mut cur_url,
            &mut cur_key,
            &mut cur_key_env,
            &mut cur_model,
            &mut cur_models,
            &env_map,
        );
    }

    // Legacy `model:` + `.env` fallback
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
        found.push(ProviderConfig {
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
    found
}

pub(crate) fn detect_hermes_provider() -> Option<ProviderConfig> {
    let mut candidates = Vec::new();
    if let Ok(explicit) = std::env::var("HERMES_HOME") {
        let t = explicit.trim();
        if !t.is_empty() {
            candidates.push(PathBuf::from(t));
        }
    }
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".hermes"));
    }
    if let Ok(local_app) = std::env::var("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local_app).join("hermes"));
    }

    let mut fallback: Option<ProviderConfig> = None;
    for dir in candidates {
        if !dir.is_dir() {
            continue;
        }
        for p in parse_hermes_custom_providers_from_dir(&dir) {
            if !p.api_key.trim().is_empty() {
                return Some(p);
            }
            if fallback.is_none() {
                fallback = Some(p);
            }
        }
    }
    fallback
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
            reasoning_model: String::new(),
            reasoning_effort: String::new(),
            compact_mode: default_compact_mode(),
            fallback_provider_ids: Vec::new(),
            system_prompt: default_system_prompt(),
            max_turns: default_max_turns(),
            temperature: default_temperature(),
            max_tokens: default_max_tokens(),
            compact_threshold_chars: default_compact_chars(),
            load_workspace_skills: true,
            autonomy: crate::autonomy::AutonomyPolicy::default(),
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
                if let Ok(mut cfg) = serde_json::from_str::<Self>(&raw) {
                    let mut dirty = false;
                    // Auto-upgrade legacy built-in prompts (preserves custom user prompts)
                    if is_legacy_default_prompt(&cfg.system_prompt) {
                        cfg.system_prompt = default_system_prompt();
                        dirty = true;
                    }
                    // v5.6 Auto-Heal: if providers list is empty OR active provider is missing its API key,
                    // auto-backfill from ~/.hermes/config.yaml + .env (reading key_env properly!).
                    if let Some(detected) = detect_hermes_provider() {
                        if cfg.providers.is_empty() {
                            cfg.active_provider_id = detected.id.clone();
                            cfg.active_model = format!("{}::{}", detected.id, detected.default_model);
                            cfg.providers.push(detected);
                            dirty = true;
                        } else if !detected.api_key.trim().is_empty() {
                            for p in &mut cfg.providers {
                                if p.api_key.trim().is_empty()
                                    && p.base_url.trim().trim_end_matches('/').eq_ignore_ascii_case(
                                        detected.base_url.trim().trim_end_matches('/'),
                                    )
                                {
                                    p.api_key = detected.api_key.clone();
                                    dirty = true;
                                }
                            }
                        }
                    }
                    // v5.6 Auto-Heal stale `active_provider_id` or `active_model` pointing to a deleted provider
                    if !cfg.providers.is_empty() {
                        let pid_exists = cfg.providers.iter().any(|p| p.id == cfg.active_provider_id);
                        if !pid_exists {
                            let pick = cfg
                                .providers
                                .iter()
                                .find(|p| p.enabled && !p.api_key.trim().is_empty())
                                .or_else(|| cfg.providers.iter().find(|p| p.enabled))
                                .or_else(|| cfg.providers.first());
                            if let Some(p) = pick {
                                cfg.active_provider_id = p.id.clone();
                                dirty = true;
                            }
                        }
                        let active_model_stale = match cfg.active_model.split_once("::") {
                            Some((pid, mid)) => {
                                mid.trim().is_empty() || !cfg.providers.iter().any(|p| p.id == pid)
                            }
                            None => cfg.active_model.trim().is_empty(),
                        };
                        if active_model_stale {
                            if let Some(p) = cfg.active_provider() {
                                let dm = if !p.default_model.trim().is_empty() {
                                    p.default_model.trim().to_string()
                                } else {
                                    p.models
                                        .first()
                                        .cloned()
                                        .unwrap_or_else(|| "gpt-4.1-mini".to_string())
                                };
                                cfg.active_model = format!("{}::{dm}", p.id);
                                dirty = true;
                            }
                        }
                    }
                    if dirty {
                        let _ = cfg.save();
                    }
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
                // Stale `deleted_pid::model_id` — try matching `mid` on active/enabled providers!
                let clean_mid = mid.trim();
                if !clean_mid.is_empty() {
                    if let Some(p) = self.active_provider() {
                        if p.default_model == clean_mid || p.models.iter().any(|m| m == clean_mid) {
                            return Some((p, clean_mid.to_string()));
                        }
                    }
                }
            } else {
                // Match plain model name across enabled providers first, then active provider
                for p in self.providers.iter().filter(|p| p.enabled) {
                    if p.default_model == raw || p.models.iter().any(|m| m == raw) {
                        return Some((p.clone(), raw.to_string()));
                    }
                }
                if let Some(p) = self.active_provider() {
                    return Some((p, raw.to_string()));
                }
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

    /// Ordered list of enabled backup `(ProviderConfig, model_name)` candidates for automatic
    /// failover if the primary provider hits transient 429/5xx/timeout/quota errors.
    pub fn resolve_fallback_providers(&self, failed_provider_id: &str) -> Vec<(ProviderConfig, String)> {
        let mut out: Vec<(ProviderConfig, String)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        seen.insert(failed_provider_id.to_string());

        let pick = |p: &ProviderConfig| -> Option<(ProviderConfig, String)> {
            if !p.enabled || p.base_url.trim().is_empty() {
                return None;
            }
            // Skip unconfigured cloud providers with empty API key (allow localhost/ollama)
            let is_local = p.base_url.contains("127.0.0.1") || p.base_url.contains("localhost");
            if p.api_key.trim().is_empty() && !is_local {
                return None;
            }
            let model = if !p.default_model.trim().is_empty() {
                p.default_model.trim().to_string()
            } else if let Some(first) = p.models.first() {
                first.trim().to_string()
            } else {
                return None;
            };
            Some((p.clone(), model))
        };

        // 1. User-explicit fallback order first
        for fid in &self.fallback_provider_ids {
            if seen.contains(fid) {
                continue;
            }
            if let Some(p) = self.providers.iter().find(|p| &p.id == fid) {
                if let Some(pair) = pick(p) {
                    seen.insert(fid.clone());
                    out.push(pair);
                }
            }
        }
        // 2. Remaining enabled configured providers
        for p in &self.providers {
            if seen.contains(&p.id) {
                continue;
            }
            if let Some(pair) = pick(p) {
                seen.insert(p.id.clone());
                out.push(pair);
            }
        }
        out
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

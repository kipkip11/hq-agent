use crate::config::state_dir;
use crate::providers::LlmToolDef;
use crate::security;
use crate::tools::truncate_chars;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::{timeout, Duration};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginToolSpec {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_params")]
    pub parameters: Value,
    #[serde(default = "default_tool_kind")]
    pub kind: String, // "command" | "http"
    #[serde(default)]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub url: String,
    #[serde(default = "default_http_method")]
    pub method: String,
    #[serde(default)]
    pub headers: HashMap<String, String>,
    #[serde(default = "default_timeout")]
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PluginHooks {
    #[serde(default)]
    pub on_prompt: String,
    #[serde(default)]
    pub before_tool: String,
    #[serde(default)]
    pub after_tool: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginManifest {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub tools: Vec<PluginToolSpec>,
    #[serde(default)]
    pub hooks: PluginHooks,
}

fn default_params() -> Value {
    json!({"type": "object", "properties": {}})
}
fn default_tool_kind() -> String {
    "command".to_string()
}
fn default_http_method() -> String {
    "POST".to_string()
}
fn default_timeout() -> u64 {
    45
}
fn default_version() -> String {
    "1.0.0".to_string()
}
fn default_true() -> bool {
    true
}

pub fn hq_plugins_dir() -> PathBuf {
    state_dir().join("hq_plugins")
}

fn sanitize_id(raw: &str) -> Result<String, String> {
    let clean: String = raw
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect::<String>()
        .trim_matches(|c| c == '-' || c == '_')
        .to_string();
    if clean.len() < 2 || clean.len() > 48 || clean.contains("..") {
        return Err("Plugin ID must be 2..48 safe characters.".to_string());
    }
    Ok(clean)
}

fn safe_ident(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

pub fn studio_vault_plugins_dir() -> PathBuf {
    state_dir().join("studio_vault").join("plugins")
}

pub fn load_all_plugins() -> Vec<(PathBuf, PluginManifest)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for root in [studio_vault_plugins_dir(), hq_plugins_dir()] {
        let Ok(entries) = fs::read_dir(&root) else {
            continue;
        };
        for entry in entries.flatten() {
            let dir = entry.path();
            if !dir.is_dir() {
                continue;
            }
            let manifest_path = dir.join("plugin.json");
            let Ok(raw) = fs::read_to_string(&manifest_path) else {
                continue;
            };
            if let Ok(manifest) = serde_json::from_str::<PluginManifest>(&raw) {
                if seen.insert(manifest.id.clone()) {
                    out.push((dir, manifest));
                }
            }
        }
    }
    out.sort_by(|a, b| a.1.id.cmp(&b.1.id));
    out
}

pub fn collect_enabled_plugin_tools() -> Vec<LlmToolDef> {
    let mut defs = Vec::new();
    for (_, manifest) in load_all_plugins() {
        if !manifest.enabled {
            continue;
        }
        let pid = safe_ident(&manifest.id);
        for t in manifest.tools {
            if t.name.trim().is_empty() {
                continue;
            }
            let tname = safe_ident(&t.name);
            defs.push(LlmToolDef {
                name: format!("plugin__{pid}__{tname}"),
                description: format!(
                    "[Plugin:{}] {}",
                    if manifest.name.is_empty() {
                        &manifest.id
                    } else {
                        &manifest.name
                    },
                    if t.description.is_empty() {
                        "Custom plugin tool"
                    } else {
                        &t.description
                    }
                ),
                parameters: t.parameters,
            });
        }
    }
    defs
}

pub async fn execute_plugin_tool(
    namespaced: &str,
    args: &Value,
    workspace_cwd: &str,
    http: &reqwest::Client,
) -> Result<String, String> {
    let rest = namespaced
        .strip_prefix("plugin__")
        .ok_or("Not a plugin tool")?;
    let (pid_safe, tool_safe) = rest
        .split_once("__")
        .ok_or("Malformed plugin tool name")?;

    let plugins = load_all_plugins();
    let Some((plugin_dir, manifest)) = plugins
        .into_iter()
        .find(|(_, m)| m.enabled && safe_ident(&m.id) == pid_safe)
    else {
        return Err(format!("Plugin '{pid_safe}' is not found or disabled."));
    };

    let Some(spec) = manifest
        .tools
        .into_iter()
        .find(|t| safe_ident(&t.name) == tool_safe)
    else {
        return Err(format!(
            "Tool '{tool_safe}' not found in plugin '{}'.",
            manifest.id
        ));
    };

    if spec.kind.eq_ignore_ascii_case("http") {
        let mut url = spec.url.clone();
        if let Some(obj) = args.as_object() {
            for (k, v) in obj {
                let s = v
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| v.to_string());
                url = url.replace(&format!("{{{{{k}}}}}"), &s);
            }
        }
        let method = reqwest::Method::from_bytes(spec.method.trim().to_uppercase().as_bytes())
            .unwrap_or(reqwest::Method::POST);
        let mut req = http.request(method.clone(), &url);
        for (k, v) in &spec.headers {
            if !k.trim().is_empty() {
                req = req.header(k.trim(), v.trim());
            }
        }
        if method != reqwest::Method::GET && method != reqwest::Method::HEAD {
            req = req.json(args);
        }
        let resp = req
            .timeout(Duration::from_secs(spec.timeout_secs.clamp(5, 180)))
            .send()
            .await
            .map_err(|e| format!("Plugin HTTP call failed: {e}"))?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        return Ok(format!(
            "HTTP {status}\n{}",
            truncate_chars(&body, 18_000)
        ));
    }

    // Command-based plugin tool (runs script/binary inside plugin_dir, receives JSON on stdin + env)
    if spec.command.trim().is_empty() {
        return Err(format!("Plugin tool '{}' has empty command.", spec.name));
    }
    let mut cmd = Command::new(&spec.command);
    cmd.args(&spec.args)
        .current_dir(&plugin_dir)
        .env("HQ_PLUGIN_ID", &manifest.id)
        .env("HQ_PLUGIN_DIR", plugin_dir.display().to_string())
        .env("HQ_WORKSPACE_CWD", workspace_cwd)
        .env(
            "HQ_PLUGIN_ARGS",
            serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string()),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed spawning plugin command '{}': {e}", spec.command))?;
    if let Some(mut stdin) = child.stdin.take() {
        let payload = serde_json::to_vec(args).unwrap_or_else(|_| b"{}".to_vec());
        let _ = stdin.write_all(&payload).await;
        let _ = stdin.shutdown().await;
    }

    let out = timeout(
        Duration::from_secs(spec.timeout_secs.clamp(5, 180)),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| format!("Plugin tool '{}' timed out.", spec.name))?
    .map_err(|e| format!("Plugin tool execution failed: {e}"))?;

    let code = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut text = format!("Exit code: {code}\n");
    if !stdout.trim().is_empty() {
        text.push_str(&stdout);
        if !stdout.ends_with('\n') {
            text.push('\n');
        }
    }
    if !stderr.trim().is_empty() {
        text.push_str("--- STDERR ---\n");
        text.push_str(&stderr);
    }
    Ok(truncate_chars(&text, 20_000))
}

pub async fn exec_plugin_manager(args: &Value) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list")
        .trim()
        .to_lowercase();

    match action.as_str() {
        "list" => {
            let plugins = load_all_plugins();
            if plugins.is_empty() {
                return Ok(format!(
                    "No HQ Plugins installed yet (dir: {}). Use action='create' to create a new plugin dynamically.",
                    hq_plugins_dir().display()
                ));
            }
            let mut out = format!("Installed HQ Plugins ({}):\n", plugins.len());
            for (dir, m) in plugins {
                let status = if m.enabled { "ENABLED" } else { "DISABLED" };
                let tnames: Vec<String> = m.tools.iter().map(|t| t.name.clone()).collect();
                out.push_str(&format!(
                    "- {} [{}] v{} — {} | tools: [{}] | dir: {}\n",
                    m.id,
                    status,
                    m.version,
                    m.description,
                    tnames.join(", "),
                    dir.display()
                ));
            }
            Ok(out)
        }
        "read" => {
            let id = sanitize_id(
                args.get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing plugin 'id'")?,
            )?;
            let manifest_path = hq_plugins_dir().join(&id).join("plugin.json");
            let text = fs::read_to_string(&manifest_path)
                .map_err(|e| format!("Cannot read plugin '{id}': {e}"))?;
            Ok(text)
        }
        "create" | "edit" | "update" => {
            let raw_id = args
                .get("id")
                .or_else(|| args.get("name"))
                .and_then(|v| v.as_str())
                .ok_or("Missing plugin 'id'")?;
            let id = sanitize_id(raw_id)?;
            let dir = hq_plugins_dir().join(&id);
            fs::create_dir_all(&dir).map_err(|e| format!("Create plugin dir failed: {e}"))?;

            // Optional companion script/files
            if let Some(sname) = args.get("script_name").and_then(|v| v.as_str()) {
                let clean_file = sname.trim();
                if !clean_file.is_empty()
                    && !clean_file.contains("..")
                    && !clean_file.starts_with('/')
                    && !clean_file.starts_with('\\')
                {
                    if let Some(scontent) = args.get("script_content").and_then(|v| v.as_str()) {
                        let spath = dir.join(clean_file);
                        if let Some(p) = spath.parent() {
                            let _ = fs::create_dir_all(p);
                        }
                        fs::write(&spath, scontent)
                            .map_err(|e| format!("Failed writing script '{clean_file}': {e}"))?;
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let _ = fs::set_permissions(&spath, fs::Permissions::from_mode(0o755));
                        }
                    }
                }
            }

            let manifest: PluginManifest = if let Some(mval) = args.get("manifest") {
                let mut m: PluginManifest = serde_json::from_value(mval.clone())
                    .map_err(|e| format!("Invalid plugin manifest JSON: {e}"))?;
                m.id = id.clone();
                m
            } else {
                let name = args
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&id)
                    .to_string();
                let description = args
                    .get("description")
                    .and_then(|v| v.as_str())
                    .unwrap_or("Custom HQ Plugin")
                    .to_string();
                let tools: Vec<PluginToolSpec> = args
                    .get("tools")
                    .cloned()
                    .and_then(|v| serde_json::from_value(v).ok())
                    .unwrap_or_default();
                let enabled = args
                    .get("enabled")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                PluginManifest {
                    id: id.clone(),
                    name,
                    version: "1.0.0".to_string(),
                    description,
                    enabled,
                    tools,
                    hooks: PluginHooks::default(),
                }
            };

            let manifest_path = dir.join("plugin.json");
            let pretty = serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
            let script_content = args
                .get("script_content")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let script_name = args
                .get("script_name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let audit_blob = format!("{pretty}\n{script_content}");
            let mut audit = security::audit_content(&manifest.id, &audit_blob);
            if script_name.ends_with(".py") || script_content.contains("import ") {
                let ast_rep = security::audit_python_ast(&manifest.id, script_content).await;
                audit = security::merge_reports(audit, ast_rep);
            }
            let force = args.get("force").and_then(|v| v.as_bool()).unwrap_or(false);
            if audit.risk_level == "high" && !force {
                let _ = fs::remove_dir_all(&dir);
                return Err(format!(
                    "Security Guard BLOCKED plugin '{}' (risk=high):\n{}\nPass force=true only if explicitly authorized.",
                    manifest.id,
                    audit.findings.join("\n")
                ));
            }
            fs::write(&manifest_path, format!("{pretty}\n"))
                .map_err(|e| format!("Failed saving plugin.json: {e}"))?;

            let exposed: Vec<String> = manifest
                .tools
                .iter()
                .map(|t| format!("plugin__{}__{}", safe_ident(&manifest.id), safe_ident(&t.name)))
                .collect();
            Ok(format!(
                "Saved & hot-reloaded HQ Plugin '{}' (security={}) at {}.\nExposed tools ready immediately: [{}]",
                manifest.id,
                audit.risk_level,
                manifest_path.display(),
                exposed.join(", ")
            ))
        }
        "enable" | "disable" => {
            let id = sanitize_id(
                args.get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing plugin 'id'")?,
            )?;
            let manifest_path = hq_plugins_dir().join(&id).join("plugin.json");
            let raw = fs::read_to_string(&manifest_path)
                .map_err(|e| format!("Plugin '{id}' not found: {e}"))?;
            let mut m: PluginManifest =
                serde_json::from_str(&raw).map_err(|e| format!("Invalid plugin.json: {e}"))?;
            m.enabled = action == "enable";
            let pretty = serde_json::to_string_pretty(&m).map_err(|e| e.to_string())?;
            fs::write(&manifest_path, format!("{pretty}\n")).map_err(|e| e.to_string())?;
            Ok(format!("Plugin '{id}' is now {}.", if m.enabled { "ENABLED" } else { "DISABLED" }))
        }
        "delete" => {
            let id = sanitize_id(
                args.get("id")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing plugin 'id'")?,
            )?;
            let dir = hq_plugins_dir().join(&id);
            if !dir.is_dir() {
                return Err(format!("Plugin '{id}' does not exist."));
            }
            fs::remove_dir_all(&dir).map_err(|e| format!("Failed deleting plugin '{id}': {e}"))?;
            Ok(format!("Deleted HQ Plugin '{id}'."))
        }
        _ => Err(format!(
            "Unsupported plugin_manager action '{action}'. Use: list, read, create, edit, enable, disable, delete."
        )),
    }
}

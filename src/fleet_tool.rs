//! HQ Agent v7.2 Fleet & Omni-Gateway Supreme Commander Tool (Chặng 3):
//! Gives `hq-agent` native, structured control over:
//! - `health`: Hub Gateway version + TTS engine status (VieNeu-TTS-Rust).
//! - `machines`: Lists online/offline machines across the Mac/Windows/Ubuntu fleet.
//! - `exec`: Runs commands remotely on any connected Windows/Ubuntu/Mac spoke via Hub Relay.
//! - `omni_run`: Dispatches 4-lane Omni-Command tasks (Fast-Path OS, Excel/Word/PPTX reports,
//!   Direct Browser search, Desktop GUI) locally or on a remote machine.

use crate::config::state_dir;
use crate::security;
use crate::tools::truncate_chars;
use serde_json::{json, Value};
use std::fs;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct HubCredentials {
    pub base_url: String,
    pub token: String,
}

/// Read Hub Gateway URL & API token from environment or `~/.agent-command/gateway.env`.
pub fn resolve_hub_credentials() -> HubCredentials {
    let mut url = std::env::var("AGENT_GATEWAY_URL")
        .or_else(|_| std::env::var("HQ_HUB_URL"))
        .unwrap_or_default()
        .trim()
        .to_string();
    let mut token = std::env::var("AGENT_GATEWAY_TOKEN")
        .or_else(|_| std::env::var("GATEWAY_API_TOKEN"))
        .unwrap_or_default()
        .trim()
        .to_string();

    let env_file = state_dir().join("gateway.env");
    if let Ok(raw) = fs::read_to_string(&env_file) {
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if let Some((k, v)) = trimmed.split_once('=') {
                let key = k.trim();
                let val = v.trim().trim_matches('"').trim_matches('\'');
                if token.is_empty()
                    && matches!(key, "GATEWAY_API_TOKEN" | "AGENT_GATEWAY_TOKEN" | "API_TOKEN")
                    && !val.is_empty()
                {
                    token = val.to_string();
                }
                if url.is_empty()
                    && matches!(key, "AGENT_GATEWAY_URL" | "HUB_URL" | "RELAY_HUB_URL")
                    && !val.is_empty()
                {
                    url = val.to_string();
                }
            }
        }
    }

    if url.is_empty() {
        url = "http://127.0.0.1:8765".to_string();
    }
    HubCredentials {
        base_url: url.trim_end_matches('/').to_string(),
        token,
    }
}

fn target_base_url(hub_base: &str, machine_id: Option<&str>) -> String {
    match machine_id.map(str::trim).filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("local") && !s.eq_ignore_ascii_case("hub")) {
        Some(mid) => format!("{hub_base}/relay/m/{mid}"),
        None => hub_base.to_string(),
    }
}

pub async fn exec_fleet_control(args: &Value, http: &reqwest::Client) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("machines")
        .trim()
        .to_lowercase();

    let creds = resolve_hub_credentials();
    let machine = args.get("machine").and_then(|v| v.as_str());

    match action.as_str() {
        "health" => {
            let base = target_base_url(&creds.base_url, machine);
            let mut req = http
                .get(format!("{base}/health"))
                .timeout(Duration::from_secs(10));
            if !creds.token.is_empty() {
                req = req.bearer_auth(&creds.token);
            }
            let resp = req
                .send()
                .await
                .map_err(|e| format!("Không kết nối được Gateway ({base}): {e}"))?;
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            Ok(format!("Gateway Health (HTTP {}): {}", status.as_u16(), security::redact_secrets(&body)))
        }
        "machines" => {
            if creds.token.is_empty() {
                return Err("Thiếu GATEWAY_API_TOKEN trong ~/.agent-command/gateway.env.".to_string());
            }
            let resp = http
                .get(format!("{}/v1/relay/machines", creds.base_url))
                .bearer_auth(&creds.token)
                .timeout(Duration::from_secs(12))
                .send()
                .await
                .map_err(|e| format!("Lỗi gọi /v1/relay/machines: {e}"))?;
            if !resp.status().is_success() {
                return Err(format!("HTTP {} từ /v1/relay/machines", resp.status().as_u16()));
            }
            let data: Value = resp.json().await.map_err(|e| format!("JSON parse error: {e}"))?;
            let list = data
                .get("machines")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if list.is_empty() {
                return Ok("Chưa có máy spoke nào kết nối vào Hub Relay (chỉ có máy Hub cục bộ).".to_string());
            }
            let mut out = format!("=== HQ Fleet Machines ({} máy) ===\n", list.len());
            for m in list {
                let id = m.get("machine_id").or_else(|| m.get("id")).and_then(|v| v.as_str()).unwrap_or("?");
                let name = m.get("name").and_then(|v| v.as_str()).unwrap_or(id);
                let os = m.get("os").and_then(|v| v.as_str()).unwrap_or("?");
                let ver = m.get("gateway_version").or_else(|| m.get("version")).and_then(|v| v.as_str()).unwrap_or("?");
                let online = m.get("online").and_then(|v| v.as_bool()).unwrap_or(false);
                out.push_str(&format!(
                    "- [{}] id=`{id}` | name={name} | os={os} | ver={ver}\n",
                    if online { "ONLINE" } else { "OFFLINE" }
                ));
            }
            Ok(out)
        }
        "exec" => {
            if creds.token.is_empty() {
                return Err("Thiếu GATEWAY_API_TOKEN trong ~/.agent-command/gateway.env.".to_string());
            }
            let target = machine
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Missing 'machine' (machine_id, vd 'admin-pc-d102') for fleet_control(action='exec').")?;
            let command = args
                .get("command")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Missing 'command' for fleet_control(action='exec').")?;
            let cwd = args.get("cwd").and_then(|v| v.as_str()).unwrap_or("");
            let shell = args.get("shell").and_then(|v| v.as_str()).unwrap_or("auto");
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .map(|n| n.clamp(5, 300))
                .unwrap_or(90);

            let base = target_base_url(&creds.base_url, Some(target));
            let resp = http
                .post(format!("{base}/v1/remote/exec"))
                .bearer_auth(&creds.token)
                .json(&json!({
                    "command": command,
                    "cwd": cwd,
                    "shell": shell,
                    "timeout_seconds": timeout_secs,
                    "wait_seconds": 3.0,
                }))
                .timeout(Duration::from_secs(45))
                .send()
                .await
                .map_err(|e| format!("Remote exec failed on {target}: {e}"))?;
            if !resp.status().is_success() {
                let txt = resp.text().await.unwrap_or_default();
                return Err(format!("Remote exec error on {target}: {}", truncate_chars(&txt, 300)));
            }
            let mut data: Value = resp.json().await.map_err(|e| format!("Invalid remote exec JSON: {e}"))?;
            let job_id = data.get("job_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let mut combined = data.get("output").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let mut offset = data.get("next_offset").and_then(|v| v.as_u64()).unwrap_or(0);
            let mut status = data.get("status").and_then(|v| v.as_str()).unwrap_or("done").to_string();
            let mut exit_code = data.get("exit_code").and_then(|v| v.as_i64());

            let deadline = Instant::now() + Duration::from_secs(timeout_secs + 15);
            while status == "running" && !job_id.is_empty() && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(1200)).await;
                let poll = http
                    .get(format!("{base}/v1/remote/exec/{job_id}?offset={offset}"))
                    .bearer_auth(&creds.token)
                    .timeout(Duration::from_secs(20))
                    .send()
                    .await;
                let Ok(pr) = poll else { break; };
                if !pr.status().is_success() {
                    break;
                }
                if let Ok(pv) = pr.json::<Value>().await {
                    data = pv;
                    if let Some(chunk) = data.get("output").and_then(|v| v.as_str()) {
                        combined.push_str(chunk);
                    }
                    offset = data.get("next_offset").and_then(|v| v.as_u64()).unwrap_or(offset);
                    status = data.get("status").and_then(|v| v.as_str()).unwrap_or(&status).to_string();
                    exit_code = data.get("exit_code").and_then(|v| v.as_i64());
                }
            }
            let safe_out = security::redact_secrets(&truncate_chars(&combined, 6000));
            Ok(format!(
                "[Remote `{target}` | status={status} | exit_code={}]\n{safe_out}",
                exit_code.map(|c| c.to_string()).unwrap_or_else(|| "?".to_string())
            ))
        }
        "omni_run" => {
            if creds.token.is_empty() {
                return Err("Thiếu GATEWAY_API_TOKEN trong ~/.agent-command/gateway.env.".to_string());
            }
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Missing 'text' for fleet_control(action='omni_run').")?;
            let mode = args.get("mode").and_then(|v| v.as_str()).unwrap_or("dry-run");
            let base = target_base_url(&creds.base_url, machine);
            let resp = http
                .post(format!("{base}/v1/studio/omni/run"))
                .bearer_auth(&creds.token)
                .json(&json!({
                    "text": text,
                    "mode": mode,
                    "engine": "omni",
                    "replace_active": true,
                }))
                .timeout(Duration::from_secs(60))
                .send()
                .await
                .map_err(|e| format!("Omni run failed: {e}"))?;
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                return Err(format!("Omni run HTTP {}: {}", status.as_u16(), truncate_chars(&body, 300)));
            }
            Ok(format!("Omni-Command Result:\n{}", security::redact_secrets(&truncate_chars(&body, 4000))))
        }
        "corel" => {
            if creds.token.is_empty() {
                return Err("Thiếu GATEWAY_API_TOKEN trong ~/.agent-command/gateway.env.".to_string());
            }
            let op = args
                .get("corel_op")
                .and_then(|v| v.as_str())
                .unwrap_or("status")
                .trim()
                .to_lowercase()
                .replace('_', "-");
            let mut payload = args
                .get("payload")
                .cloned()
                .filter(|v| v.is_object())
                .unwrap_or_else(|| json!({}));
            if let Some(m) = machine.map(str::trim).filter(|s| !s.is_empty()) {
                if let Some(obj) = payload.as_object_mut() {
                    obj.entry("machine").or_insert_with(|| json!(m));
                }
            }
            let endpoint = match op.as_str() {
                "status" => format!("{}/v1/studio/corel/status", creds.base_url),
                "list-fonts" | "fonts" => format!("{}/v1/studio/corel/fonts", creds.base_url),
                "inspect" => format!("{}/v1/studio/corel/inspect", creds.base_url),
                "create-design" => format!("{}/v1/studio/corel/create-design", creds.base_url),
                "import-html" => format!("{}/v1/studio/corel/import-html", creds.base_url),
                "import-svg" => format!("{}/v1/studio/corel/import-svg", creds.base_url),
                "export" => format!("{}/v1/studio/corel/export", creds.base_url),
                "freefall-control" => format!("{}/v1/studio/corel/freefall-control", creds.base_url),
                other => {
                    return Err(format!(
                        "Unsupported corel_op '{other}'. Use: status, list_fonts, inspect, create_design, import_html, import_svg, export, freefall_control."
                    ));
                }
            };
            let resp = if op == "status" {
                let url = if let Some(m) = machine.map(str::trim).filter(|s| !s.is_empty()) {
                    format!("{endpoint}?machine={m}")
                } else {
                    endpoint
                };
                http.get(url)
                    .bearer_auth(&creds.token)
                    .timeout(Duration::from_secs(30))
                    .send()
                    .await
                    .map_err(|e| format!("Corel status failed: {e}"))?
            } else {
                http.post(endpoint)
                    .bearer_auth(&creds.token)
                    .json(&payload)
                    .timeout(Duration::from_secs(120))
                    .send()
                    .await
                    .map_err(|e| format!("Corel '{op}' failed: {e}"))?
            };
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                return Err(format!("Corel HTTP {}: {}", status.as_u16(), truncate_chars(&body, 400)));
            }
            Ok(format!("CorelDRAW ({op}) Result:\n{}", security::redact_secrets(&truncate_chars(&body, 5000))))
        }
        "vector" => {
            if creds.token.is_empty() {
                return Err("Thiếu GATEWAY_API_TOKEN trong ~/.agent-command/gateway.env.".to_string());
            }
            let op = args
                .get("vector_op")
                .and_then(|v| v.as_str())
                .unwrap_or("extract")
                .trim()
                .to_lowercase()
                .replace('_', "-");
            let payload = args
                .get("payload")
                .cloned()
                .filter(|v| v.is_object())
                .unwrap_or_else(|| json!({}));
            let endpoint = match op.as_str() {
                "status" => format!("{}/v1/studio/vector/status", creds.base_url),
                "detect" | "detect-objects" => format!("{}/v1/studio/vector/detect", creds.base_url),
                "extract" | "extract-object" | "vectorize" => format!("{}/v1/studio/vector/extract", creds.base_url),
                other => {
                    return Err(format!(
                        "Unsupported vector_op '{other}'. Use: status, detect, extract."
                    ));
                }
            };
            let resp = if op == "status" {
                http.get(endpoint)
                    .bearer_auth(&creds.token)
                    .timeout(Duration::from_secs(20))
                    .send()
                    .await
                    .map_err(|e| format!("Vector status failed: {e}"))?
            } else {
                http.post(endpoint)
                    .bearer_auth(&creds.token)
                    .json(&payload)
                    .timeout(Duration::from_secs(150))
                    .send()
                    .await
                    .map_err(|e| format!("Vector '{op}' failed: {e}"))?
            };
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                return Err(format!("Vector HTTP {}: {}", status.as_u16(), truncate_chars(&body, 400)));
            }
            Ok(format!("Object Vectorizer ({op}) Result:\n{}", security::redact_secrets(&truncate_chars(&body, 6000))))
        }
        _ => Err(format!(
            "Unsupported fleet_control action '{action}'. Use: health, machines, exec, omni_run, corel, vector."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_base_url_routes_local_and_spoke_cleanly() {
        assert_eq!(target_base_url("http://127.0.0.1:8765", None), "http://127.0.0.1:8765");
        assert_eq!(target_base_url("http://127.0.0.1:8765", Some("hub")), "http://127.0.0.1:8765");
        assert_eq!(
            target_base_url("http://127.0.0.1:8765", Some("admin-pc-d102")),
            "http://127.0.0.1:8765/relay/m/admin-pc-d102"
        );
    }
}

use crate::config::state_dir;
use crate::tools::truncate_chars;
use base64::Engine;
use chrono::Utc;
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tokio::time::{sleep, timeout, Duration};
use tokio_tungstenite::tungstenite::Message;

pub struct BrowserManager {
    child: Mutex<Option<Child>>,
    active_profile: Mutex<String>,
    cdp_port: AtomicU64,
    cmd_id: AtomicU64,
}

impl BrowserManager {
    pub fn new() -> Self {
        Self {
            child: Mutex::new(None),
            active_profile: Mutex::new("default".to_string()),
            cdp_port: AtomicU64::new(9229),
            cmd_id: AtomicU64::new(1),
        }
    }

    fn sanitize_profile(raw: &str) -> String {
        let clean: String = raw
            .trim()
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
            .collect::<String>()
            .trim_matches(|c| c == '-' || c == '_')
            .to_string();
        if clean.is_empty() || clean.len() > 40 {
            "default".to_string()
        } else {
            clean
        }
    }

    fn profiles_root() -> PathBuf {
        state_dir().join("hq_browser_profiles")
    }

    fn find_browser_binary() -> Option<String> {
        #[cfg(target_os = "macos")]
        let candidates = [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/BrowserOS.app/Contents/MacOS/BrowserOS",
            "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
            "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ];
        #[cfg(target_os = "windows")]
        let candidates = [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
            r"C:\Program Files\BraveSoftware\Brave-Browser\Application\brave.exe",
        ];
        #[cfg(target_os = "linux")]
        let candidates = [
            "/usr/bin/google-chrome",
            "/usr/bin/google-chrome-stable",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            "/usr/bin/microsoft-edge",
        ];

        for c in candidates {
            if std::path::Path::new(c).is_file() {
                return Some(c.to_string());
            }
        }
        if let Ok(path_var) = std::env::var("PATH") {
            let names = if cfg!(windows) {
                &["chrome.exe", "msedge.exe"][..]
            } else {
                &["google-chrome", "chromium", "chromium-browser", "microsoft-edge"][..]
            };
            for dir in std::env::split_paths(&path_var) {
                for n in names {
                    let p = dir.join(n);
                    if p.is_file() {
                        return Some(p.display().to_string());
                    }
                }
            }
        }
        None
    }

    fn base_cdp_url(&self, custom_url: &str) -> String {
        let trimmed = custom_url.trim().trim_end_matches('/');
        if !trimmed.is_empty() {
            return trimmed.to_string();
        }
        format!("http://127.0.0.1:{}", self.cdp_port.load(Ordering::SeqCst))
    }

    async fn is_cdp_alive(&self, http: &reqwest::Client, base_url: &str) -> bool {
        http.get(format!("{base_url}/json/version"))
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
    }

    async fn ensure_browser(
        &self,
        http: &reqwest::Client,
        custom_cdp_url: &str,
        headed: bool,
        profile: &str,
    ) -> Result<String, String> {
        let profile_name = Self::sanitize_profile(profile);
        let base_url = self.base_cdp_url(custom_cdp_url);

        if custom_cdp_url.trim().is_empty() {
            let mut active = self.active_profile.lock().await;
            if *active != profile_name {
                let mut guard = self.child.lock().await;
                if let Some(mut ch) = guard.take() {
                    let _ = ch.kill().await;
                }
                *active = profile_name.clone();
            }
        }

        if self.is_cdp_alive(http, &base_url).await {
            return Ok(base_url);
        }
        if !custom_cdp_url.trim().is_empty() {
            return Err(format!(
                "Custom CDP URL '{}' is not responding. Start Chrome/BrowserOS with remote debugging enabled.",
                base_url
            ));
        }

        let Some(bin) = Self::find_browser_binary() else {
            return Err("No Chrome/Edge/Chromium binary found on this machine.".to_string());
        };

        let port = self.cdp_port.load(Ordering::SeqCst);
        let profile_dir = Self::profiles_root().join(&profile_name);
        let _ = fs::create_dir_all(&profile_dir);

        let mut guard = self.child.lock().await;
        if let Some(ch) = guard.as_mut() {
            if let Ok(None) = ch.try_wait() {
                if self.is_cdp_alive(http, &base_url).await {
                    return Ok(base_url);
                }
            }
        }

        let mut cmd = Command::new(&bin);
        cmd.arg(format!("--remote-debugging-port={port}"))
            .arg("--remote-allow-origins=*")
            .arg(format!("--user-data-dir={}", profile_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-blink-features=AutomationControlled")
            .arg("--disable-gpu")
            .arg("--window-size=1280,860");
        #[cfg(target_os = "linux")]
        {
            cmd.arg("--no-sandbox").arg("--disable-dev-shm-usage");
        }
        if !headed {
            cmd.arg("--headless=new");
        }
        cmd.arg("about:blank")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let child = cmd
            .spawn()
            .map_err(|e| format!("Failed launching browser '{bin}': {e}"))?;
        *guard = Some(child);
        drop(guard);

        for _ in 0..40 {
            sleep(Duration::from_millis(250)).await;
            if self.is_cdp_alive(http, &base_url).await {
                return Ok(base_url);
            }
        }
        Err(format!("Browser launched ('{bin}') but CDP did not become ready on {base_url}."))
    }

    async fn active_page_ws(&self, http: &reqwest::Client, base_url: &str) -> Result<(String, String, String), String> {
        let resp = http
            .get(format!("{base_url}/json/list"))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| format!("CDP /json/list failed: {e}"))?;
        let tabs: Vec<Value> = resp.json().await.map_err(|e| format!("Invalid /json/list JSON: {e}"))?;
        for t in &tabs {
            if t.get("type").and_then(|v| v.as_str()) == Some("page") {
                if let Some(ws) = t.get("webSocketDebuggerUrl").and_then(|v| v.as_str()) {
                    let title = t.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let url = t.get("url").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    return Ok((ws.to_string(), title, url));
                }
            }
        }
        // Create a fresh tab if none exist
        let created = http
            .put(format!("{base_url}/json/new?about:blank"))
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|e| format!("CDP /json/new failed: {e}"))?
            .json::<Value>()
            .await
            .map_err(|e| e.to_string())?;
        let ws = created
            .get("webSocketDebuggerUrl")
            .and_then(|v| v.as_str())
            .ok_or("CDP tab has no webSocketDebuggerUrl")?;
        Ok((ws.to_string(), String::new(), "about:blank".to_string()))
    }

    async fn cdp_call(&self, ws_url: &str, method: &str, params: Value) -> Result<Value, String> {
        let (mut ws, _) = timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async(ws_url),
        )
        .await
        .map_err(|_| "CDP WebSocket connect timed out")?
        .map_err(|e| format!("CDP WebSocket error: {e}"))?;

        let id = self.cmd_id.fetch_add(1, Ordering::SeqCst);
        let req = json!({
            "id": id,
            "method": method,
            "params": params
        });
        ws.send(Message::Text(req.to_string().into()))
            .await
            .map_err(|e| format!("CDP send failed: {e}"))?;

        let result = timeout(Duration::from_secs(25), async {
            while let Some(msg_res) = ws.next().await {
                let msg = msg_res.map_err(|e| format!("CDP read error: {e}"))?;
                if let Message::Text(txt) = msg {
                    if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                        if v.get("id").and_then(|x| x.as_u64()) == Some(id) {
                            if let Some(err) = v.get("error") {
                                return Err(format!("CDP {method} error: {err}"));
                            }
                            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
                        }
                    }
                }
            }
            Err("CDP WebSocket closed before response".to_string())
        })
        .await
        .map_err(|_| format!("CDP '{method}' timed out"))??;

        let _ = ws.close(None).await;
        Ok(result)
    }

    async fn eval_js(&self, ws_url: &str, expr: &str) -> Result<Value, String> {
        let res = self
            .cdp_call(
                ws_url,
                "Runtime.evaluate",
                json!({
                    "expression": expr,
                    "returnByValue": true,
                    "awaitPromise": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            let msg = exc
                .pointer("/exception/description")
                .or_else(|| exc.get("text"))
                .and_then(|v| v.as_str())
                .unwrap_or("JS evaluation error");
            return Err(msg.to_string());
        }
        Ok(res.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }

    pub async fn exec_tool(
        &self,
        args: &Value,
        http: &reqwest::Client,
        custom_cdp_url: &str,
        default_port: u16,
    ) -> Result<String, String> {
        if default_port >= 1024 {
            self.cdp_port.store(default_port as u64, Ordering::SeqCst);
        }
        let action = args
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("snapshot_dom")
            .trim()
            .to_lowercase();
        let headed = args.get("headed").and_then(|v| v.as_bool()).unwrap_or(false);
        let profile = args
            .get("profile")
            .and_then(|v| v.as_str())
            .unwrap_or("default");

        if action == "list_profiles" {
            let root = Self::profiles_root();
            let mut names = Vec::new();
            if let Ok(rd) = fs::read_dir(&root) {
                for entry in rd.flatten() {
                    if entry.path().is_dir() {
                        if let Some(n) = entry.file_name().to_str() {
                            names.push(n.to_string());
                        }
                    }
                }
            }
            names.sort();
            let active = self.active_profile.lock().await.clone();
            return Ok(format!(
                "Persistent Browser Profiles (dir: {}, active: {}): [{}]",
                root.display(),
                active,
                if names.is_empty() {
                    "default".to_string()
                } else {
                    names.join(", ")
                }
            ));
        }

        if action == "close" {
            let mut guard = self.child.lock().await;
            if let Some(mut ch) = guard.take() {
                let _ = ch.kill().await;
                return Ok("Closed managed headless browser (persistent profile cookies preserved).".to_string());
            }
            return Ok("No managed browser process was running.".to_string());
        }

        let base_url = self
            .ensure_browser(http, custom_cdp_url, headed, profile)
            .await?;

        if action == "tabs" {
            let tabs: Vec<Value> = http
                .get(format!("{base_url}/json/list"))
                .timeout(Duration::from_secs(5))
                .send()
                .await
                .map_err(|e| e.to_string())?
                .json()
                .await
                .map_err(|e| e.to_string())?;
            let mut out = format!("Open browser tabs ({}):\n", tabs.len());
            for (i, t) in tabs.iter().enumerate() {
                if t.get("type").and_then(|v| v.as_str()) == Some("page") {
                    out.push_str(&format!(
                        "- [{}] {} ({})\n",
                        i + 1,
                        t.get("title").and_then(|v| v.as_str()).unwrap_or("Untitled"),
                        t.get("url").and_then(|v| v.as_str()).unwrap_or("")
                    ));
                }
            }
            return Ok(out);
        }

        let (ws_url, cur_title, cur_url) = self.active_page_ws(http, &base_url).await?;

        match action.as_str() {
            "open" | "navigate" => {
                let url = args
                    .get("url")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing 'url' for browser_control(navigate).")?
                    .trim();
                crate::security::validate_safe_url(url, false)?;
                let wait_ms = args
                    .get("wait_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1800)
                    .clamp(300, 15000);
                let _ = self.cdp_call(&ws_url, "Page.enable", json!({})).await;
                let _ = self
                    .cdp_call(&ws_url, "Page.navigate", json!({ "url": url }))
                    .await?;
                sleep(Duration::from_millis(wait_ms)).await;
                let meta = self
                    .eval_js(&ws_url, "JSON.stringify({title: document.title, url: location.href})")
                    .await
                    .ok()
                    .and_then(|v| v.as_str().map(String::from))
                    .unwrap_or_default();
                Ok(format!("Navigated to {url}.\nPage info: {meta}"))
            }
            "snapshot_dom" | "snapshot" => {
                let js = r#"(() => {
                    const els = Array.from(document.querySelectorAll('a,button,input,textarea,select,[role="button"],[onclick]'));
                    const out = [];
                    let idx = 1;
                    for (const el of els) {
                        const rect = el.getBoundingClientRect();
                        if (rect.width === 0 && rect.height === 0) continue;
                        el.setAttribute('data-hq-idx', String(idx));
                        const tag = el.tagName.toLowerCase();
                        const txt = (el.innerText || el.value || el.placeholder || el.getAttribute('aria-label') || '').replace(/\s+/g, ' ').trim().slice(0, 80);
                        const href = tag === 'a' ? (el.getAttribute('href') || '').slice(0, 90) : '';
                        out.push(`[${idx}] <${tag}> ${txt}${href ? ' -> ' + href : ''}`);
                        idx++;
                        if (idx > 80) break;
                    }
                    return JSON.stringify({
                        title: document.title,
                        url: location.href,
                        elements: out
                    });
                })()"#;
                let raw = self.eval_js(&ws_url, js).await?;
                let parsed: Value = raw
                    .as_str()
                    .and_then(|s| serde_json::from_str(s).ok())
                    .unwrap_or_else(|| json!({"title": cur_title, "url": cur_url, "elements": []}));
                let elems = parsed
                    .get("elements")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                Ok(format!(
                    "Page: {} ({})\nInteractive Elements (use click/type with index):\n{}",
                    parsed.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                    parsed.get("url").and_then(|v| v.as_str()).unwrap_or(""),
                    if elems.is_empty() { "(no interactive elements)" } else { &elems }
                ))
            }
            "click" => {
                let sel = resolve_element_selector(args)?;
                let js = crate::ui_audit::build_actionable_click_js(&sel);
                let res = self.eval_js(&ws_url, &js).await?;
                let raw = res.as_str().unwrap_or("{}");
                let parsed: Value = serde_json::from_str(raw).unwrap_or_else(|_| json!({ "ok": true, "raw": raw }));
                if !parsed.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                    let err_code = parsed.get("error").and_then(|v| v.as_str()).unwrap_or("CLICK_FAILED");
                    let blocker = parsed.get("blocker").and_then(|v| v.as_str()).unwrap_or("");
                    return Err(if blocker.is_empty() {
                        format!("Click failed ({err_code}) on selector '{sel}'. Check snapshot_a11y/snapshot_dom or fix CSS visibility.")
                    } else {
                        format!("Click blocked ({err_code}) on '{sel}' — covered by '{blocker}'.")
                    });
                }
                sleep(Duration::from_millis(600)).await;
                Ok(format!(
                    "CLICKED: {} {}",
                    parsed.get("tag").and_then(|v| v.as_str()).unwrap_or(""),
                    parsed.get("text").and_then(|v| v.as_str()).unwrap_or("")
                ))
            }
            "type" => {
                let sel = resolve_element_selector(args)?;
                let text = args
                    .get("text")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing 'text' for browser_control(type).")?;
                let submit = args.get("submit").and_then(|v| v.as_bool()).unwrap_or(false);
                let js = format!(
                    r#"(() => {{
                        const el = document.querySelector({sel});
                        if (!el) return 'NOT_FOUND';
                        el.focus();
                        el.value = {val};
                        el.dispatchEvent(new Event('input', {{bubbles: true}}));
                        el.dispatchEvent(new Event('change', {{bubbles: true}}));
                        if ({submit}) {{
                            if (el.form) el.form.submit();
                            else el.dispatchEvent(new KeyboardEvent('keydown', {{key: 'Enter', bubbles: true}}));
                        }}
                        return 'TYPED into ' + el.tagName;
                    }})()"#,
                    sel = serde_json::to_string(&sel).unwrap_or_else(|_| "\"\"".to_string()),
                    val = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string()),
                    submit = if submit { "true" } else { "false" }
                );
                let res = self.eval_js(&ws_url, &js).await?;
                Ok(res.as_str().unwrap_or("Typed").to_string())
            }
            "extract_text" => {
                let selector = args
                    .get("selector")
                    .and_then(|v| v.as_str())
                    .unwrap_or("body");
                let max_chars = args
                    .get("max_chars")
                    .and_then(|v| v.as_u64())
                    .map(|n| n.clamp(500, 20_000) as usize)
                    .unwrap_or(10_000);
                let js = format!(
                    "(() => {{ const el = document.querySelector({}); return el ? el.innerText : ''; }})()",
                    serde_json::to_string(selector).unwrap_or_else(|_| "\"body\"".to_string())
                );
                let res = self.eval_js(&ws_url, &js).await?;
                let txt = res.as_str().unwrap_or("");
                Ok(format!(
                    "URL: {cur_url}\nTitle: {cur_title}\n\n{}",
                    truncate_chars(txt.trim(), max_chars)
                ))
            }
            "eval_js" => {
                let expr = args
                    .get("expression")
                    .and_then(|v| v.as_str())
                    .ok_or("Missing 'expression' for eval_js.")?;
                let res = self.eval_js(&ws_url, expr).await?;
                Ok(truncate_chars(&res.to_string(), 16_000))
            }
            "screenshot" => {
                let res = self
                    .cdp_call(
                        &ws_url,
                        "Page.captureScreenshot",
                        json!({ "format": "png" }),
                    )
                    .await?;
                let b64 = res
                    .get("data")
                    .and_then(|v| v.as_str())
                    .ok_or("CDP screenshot returned no data")?;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| format!("Decode screenshot base64 failed: {e}"))?;
                let dir = state_dir().join("screenshots");
                let _ = fs::create_dir_all(&dir);
                let path: PathBuf =
                    dir.join(format!("web_{}.png", Utc::now().format("%Y%m%d_%H%M%S")));
                fs::write(&path, bytes).map_err(|e| format!("Save screenshot failed: {e}"))?;
                Ok(format!(
                    "Captured browser screenshot of {cur_url}.\n[HQ_VISION_IMAGE:{}]",
                    path.display()
                ))
            }
            "audit_page" | "verify_ui" | "audit_diff" => {
                let url = args
                    .get("url")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or(&cur_url)
                    .trim();
                crate::security::validate_safe_url(url, false)?;
                let viewport = args
                    .get("viewport")
                    .and_then(|v| v.as_str())
                    .unwrap_or("desktop")
                    .trim()
                    .to_lowercase();
                let dark_mode = args
                    .get("dark_mode")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let wait_ms = args
                    .get("wait_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(2500)
                    .clamp(600, 15_000);
                let take_shot = args
                    .get("screenshot")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(true);
                let save_baseline_id = args
                    .get("save_baseline")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty());
                let diff_baseline_id = if action == "audit_diff" {
                    args.get("baseline_id")
                        .or_else(|| args.get("compare_baseline"))
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .or(Some("default"))
                } else {
                    args.get("compare_baseline")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                };

                let specs = crate::ui_audit::viewport_spec(&viewport);
                if specs.len() > 1 {
                    let mut matrix_reports = Vec::new();
                    let mut overall_pass = true;
                    let mut last_shot = String::new();
                    for (label, vw, vh, dpr, is_mob) in specs {
                        let (rep_text, verdict, _, _, _, _, _, shot_path) = self
                            .audit_page_single_cdp(&ws_url, url, label, vw, vh, dpr, is_mob, dark_mode, wait_ms, take_shot)
                            .await?;
                        if verdict != "UI_PASS" {
                            overall_pass = false;
                        }
                        if let Some(sp) = shot_path {
                            last_shot = format!("\n[HQ_VISION_IMAGE:{}]", sp.display());
                        }
                        matrix_reports.push(rep_text);
                    }
                    let ov = if overall_pass { "UI_PASS" } else { "UI_FAIL" };
                    Ok(format!(
                        "# Responsive UI Audit Matrix (`{url}` | dark_mode={dark_mode})\n**OVERALL VERDICT: {ov}**\n\n{}{last_shot}",
                        matrix_reports.join("\n\n---\n\n")
                    ))
                } else {
                    let (label, vw, vh, dpr, is_mob) = specs[0];
                    let (mut rep_text, _verdict, doc_st, c_cnt, e_cnt, n_cnt, metrics, shot_path) = self
                        .audit_page_single_cdp(&ws_url, url, label, vw, vh, dpr, is_mob, dark_mode, wait_ms, take_shot)
                        .await?;
                    if let Some(bid) = save_baseline_id {
                        let bl = crate::ui_audit::UiBaseline {
                            id: bid.to_string(),
                            url: url.to_string(),
                            viewport: format!("{vw}x{vh}"),
                            captured_at: Utc::now().to_rfc3339(),
                            doc_status: doc_st,
                            console_errors: c_cnt,
                            page_exceptions: e_cnt,
                            failed_requests: n_cnt,
                            metrics: metrics.clone(),
                            screenshot_path: shot_path.as_ref().map(|p| p.display().to_string()),
                        };
                        let saved = crate::ui_audit::save_baseline(&bl)?;
                        rep_text.push_str(&format!("\n- Baseline saved: `{bid}` ({})", saved.display()));
                    }
                    if let Some(bid) = diff_baseline_id {
                        match crate::ui_audit::load_baseline(bid) {
                            Ok(before) => {
                                let delta = crate::ui_audit::compute_metric_diff(&before, &metrics, c_cnt, e_cnt, n_cnt);
                                rep_text.push_str(&format!(
                                    "\n\n## Before/After Diff vs baseline `{bid}`\n```json\n{}\n```",
                                    serde_json::to_string_pretty(&delta).unwrap_or_else(|_| delta.to_string())
                                ));
                                if let (Some(bp_str), Some(ref ap)) = (before.screenshot_path.as_deref(), &shot_path) {
                                    let diff_out = state_dir()
                                        .join("screenshots")
                                        .join(format!("ui_diff_{}.png", Utc::now().format("%Y%m%d_%H%M%S")));
                                    if let Some((pct, dp)) = crate::ui_audit::compute_pixel_diff_png(std::path::Path::new(bp_str), ap, &diff_out).await {
                                        rep_text.push_str(&format!(
                                            "\n- Pixel Diff: **{pct}%** changed\n[HQ_VISION_IMAGE:{}]",
                                            dp.display()
                                        ));
                                    }
                                }
                            }
                            Err(e) => {
                                rep_text.push_str(&format!("\n- Diff skipped: {e}"));
                            }
                        }
                    }
                    if let Some(sp) = shot_path {
                        rep_text.push_str(&format!("\n[HQ_VISION_IMAGE:{}]", sp.display()));
                    }
                    Ok(rep_text)
                }
            }
            "inspect_styles" => {
                let sel = args
                    .get("selector")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .ok_or("Missing 'selector' for browser_control(inspect_styles).")?;
                let js = crate::ui_audit::build_inspect_styles_js(sel);
                let res = self.eval_js(&ws_url, &js).await?;
                let raw = res.as_str().unwrap_or("{}");
                let parsed: Value = serde_json::from_str(raw).unwrap_or_else(|_| json!({}));
                Ok(format!(
                    "# Computed Styles for `{sel}` ({cur_url})\n```json\n{}\n```",
                    serde_json::to_string_pretty(&parsed).unwrap_or_else(|_| raw.to_string())
                ))
            }
            "snapshot_a11y" => {
                let _ = self.cdp_call(&ws_url, "Accessibility.enable", json!({})).await;
                let res = self
                    .cdp_call(&ws_url, "Accessibility.getFullAXTree", json!({}))
                    .await?;
                let nodes = res
                    .get("nodes")
                    .and_then(|v| v.as_array())
                    .map(|v| v.as_slice())
                    .unwrap_or(&[]);
                let tree = crate::ui_audit::format_ax_tree(nodes, 120);
                Ok(format!(
                    "# Accessibility Tree ({cur_title} | {cur_url})\n{tree}"
                ))
            }
            "verify_flow" => {
                let steps = args
                    .get("steps")
                    .and_then(|v| v.as_array())
                    .ok_or("Missing 'steps' array for browser_control(verify_flow).")?;
                if steps.is_empty() {
                    return Err("'steps' array must not be empty.".to_string());
                }
                let mut logs: Vec<String> = Vec::new();
                let mut all_ok = true;
                for (i, st) in steps.iter().enumerate() {
                    let act = st.get("action").and_then(|v| v.as_str()).unwrap_or("").trim().to_lowercase();
                    let sel = st.get("selector").and_then(|v| v.as_str()).unwrap_or("");
                    match act.as_str() {
                        "navigate" | "open" => {
                            let u = st.get("url").and_then(|v| v.as_str()).unwrap_or("");
                            crate::security::validate_safe_url(u, false)?;
                            let _ = self.cdp_call(&ws_url, "Page.navigate", json!({ "url": u })).await?;
                            let ms = st.get("wait_ms").and_then(|v| v.as_u64()).unwrap_or(1500).clamp(200, 10_000);
                            sleep(Duration::from_millis(ms)).await;
                            logs.push(format!("[{}] PASS navigate {u}", i + 1));
                        }
                        "click" => {
                            let js = crate::ui_audit::build_actionable_click_js(sel);
                            let res = self.eval_js(&ws_url, &js).await?;
                            let parsed: Value = res.as_str().and_then(|s| serde_json::from_str(s).ok()).unwrap_or(json!({}));
                            if parsed.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                                sleep(Duration::from_millis(450)).await;
                                logs.push(format!("[{}] PASS click {sel}", i + 1));
                            } else {
                                all_ok = false;
                                logs.push(format!("[{}] FAIL click {sel}: {}", i + 1, parsed));
                                break;
                            }
                        }
                        "type" => {
                            let txt = st.get("text").and_then(|v| v.as_str()).unwrap_or("");
                            let submit = st.get("submit").and_then(|v| v.as_bool()).unwrap_or(false);
                            let js = format!(
                                r#"(() => {{ const el = document.querySelector({}); if (!el) return false; el.focus(); el.value = {}; el.dispatchEvent(new Event('input', {{bubbles:true}})); el.dispatchEvent(new Event('change', {{bubbles:true}})); if ({}) {{ if (el.form) el.form.submit(); else el.dispatchEvent(new KeyboardEvent('keydown', {{key:'Enter',bubbles:true}})); }} return true; }})()"#,
                                serde_json::to_string(sel).unwrap_or_default(),
                                serde_json::to_string(txt).unwrap_or_default(),
                                if submit { "true" } else { "false" }
                            );
                            let ok = self.eval_js(&ws_url, &js).await?.as_bool().unwrap_or(false);
                            if ok {
                                sleep(Duration::from_millis(400)).await;
                                logs.push(format!("[{}] PASS type {sel}", i + 1));
                            } else {
                                all_ok = false;
                                logs.push(format!("[{}] FAIL type {sel}: NOT_FOUND", i + 1));
                                break;
                            }
                        }
                        "wait_ms" | "wait" => {
                            let ms = st.get("ms").or_else(|| st.get("wait_ms")).and_then(|v| v.as_u64()).unwrap_or(800).clamp(100, 10_000);
                            sleep(Duration::from_millis(ms)).await;
                            logs.push(format!("[{}] PASS wait {ms}ms", i + 1));
                        }
                        "assert_text" => {
                            let needle = st.get("text").and_then(|v| v.as_str()).unwrap_or("");
                            let js = format!(
                                "(() => {{ const el = document.querySelector({}); const t = el ? (el.innerText||'') : ''; return t.includes({}); }})()",
                                serde_json::to_string(if sel.is_empty() { "body" } else { sel }).unwrap_or_default(),
                                serde_json::to_string(needle).unwrap_or_default()
                            );
                            let ok = self.eval_js(&ws_url, &js).await?.as_bool().unwrap_or(false);
                            if ok {
                                logs.push(format!("[{}] PASS assert_text '{needle}'", i + 1));
                            } else {
                                all_ok = false;
                                logs.push(format!("[{}] FAIL assert_text '{needle}' not found in '{sel}'", i + 1));
                                break;
                            }
                        }
                        "assert_visible" => {
                            let js = format!(
                                "(() => {{ const el = document.querySelector({}); if (!el) return false; const st=getComputedStyle(el); const r=el.getBoundingClientRect(); return st.display!=='none'&&st.visibility!=='hidden'&&parseFloat(st.opacity)>0.05&&r.width>1&&r.height>1; }})()",
                                serde_json::to_string(sel).unwrap_or_default()
                            );
                            let ok = self.eval_js(&ws_url, &js).await?.as_bool().unwrap_or(false);
                            if ok {
                                logs.push(format!("[{}] PASS assert_visible {sel}", i + 1));
                            } else {
                                all_ok = false;
                                logs.push(format!("[{}] FAIL assert_visible {sel}", i + 1));
                                break;
                            }
                        }
                        _ => {
                            all_ok = false;
                            logs.push(format!("[{}] FAIL unsupported flow action '{act}'", i + 1));
                            break;
                        }
                    }
                }
                let verdict = if all_ok { "FLOW_PASS" } else { "FLOW_FAIL" };
                Ok(format!("# Interactive UI Flow Verification\n**VERDICT: {verdict}**\n{}", logs.join("\n")))
            }
            "upload_file" => {
                let sel = resolve_element_selector(args)?;
                let file_path = args
                    .get("file_path")
                    .or_else(|| args.get("path"))
                    .and_then(|v| v.as_str())
                    .ok_or("Missing 'file_path' for browser_control(upload_file).")?;
                let abs_path = std::fs::canonicalize(file_path)
                    .map_err(|e| format!("Upload file not accessible '{file_path}': {e}"))?;
                let _ = self.cdp_call(&ws_url, "DOM.enable", json!({})).await?;
                let doc = self.cdp_call(&ws_url, "DOM.getDocument", json!({})).await?;
                let root_id = doc
                    .pointer("/root/nodeId")
                    .and_then(|v| v.as_i64())
                    .ok_or("DOM.getDocument missing root nodeId")?;
                let q = self
                    .cdp_call(
                        &ws_url,
                        "DOM.querySelector",
                        json!({ "nodeId": root_id, "selector": sel }),
                    )
                    .await?;
                let node_id = q
                    .get("nodeId")
                    .and_then(|v| v.as_i64())
                    .filter(|id| *id > 0)
                    .ok_or_else(|| format!("File input element not found for selector '{sel}'"))?;
                let _ = self
                    .cdp_call(
                        &ws_url,
                        "DOM.setFileInputFiles",
                        json!({ "nodeId": node_id, "files": [abs_path.display().to_string()] }),
                    )
                    .await?;
                Ok(format!("Uploaded '{}' to element ({sel}).", abs_path.display()))
            }
            "handle_dialog" => {
                let accept = args.get("accept").and_then(|v| v.as_bool()).unwrap_or(true);
                let mut params = json!({ "accept": accept });
                if let Some(pt) = args.get("prompt_text").and_then(|v| v.as_str()) {
                    params["promptText"] = json!(pt);
                }
                let _ = self
                    .cdp_call(&ws_url, "Page.handleJavaScriptDialog", params)
                    .await?;
                Ok(format!(
                    "Handled JavaScript dialog (accept={accept})."
                ))
            }
            "get_cookies" => {
                let _ = self.cdp_call(&ws_url, "Network.enable", json!({})).await;
                let res = self
                    .cdp_call(&ws_url, "Network.getCookies", json!({}))
                    .await?;
                let mut summary = Vec::new();
                if let Some(arr) = res.get("cookies").and_then(|v| v.as_array()) {
                    for c in arr.iter().take(60) {
                        let name = c.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let domain = c.get("domain").and_then(|v| v.as_str()).unwrap_or("");
                        let secure = c.get("secure").and_then(|v| v.as_bool()).unwrap_or(false);
                        let http_only = c.get("httpOnly").and_then(|v| v.as_bool()).unwrap_or(false);
                        // Redact cookie values for safety while exposing session presence metadata
                        summary.push(format!("- {name} @ {domain} (secure={secure}, httpOnly={http_only}, value=[REDACTED])"));
                    }
                    Ok(format!("Active cookies ({} total, showing up to 60):\n{}", arr.len(), summary.join("\n")))
                } else {
                    Ok("No cookies returned.".to_string())
                }
            }
            "set_cookie" => {
                let name = args
                    .get("cookie_name")
                    .or_else(|| args.get("name"))
                    .and_then(|v| v.as_str())
                    .ok_or("Missing 'cookie_name' for set_cookie.")?;
                let value = args
                    .get("cookie_value")
                    .or_else(|| args.get("value"))
                    .and_then(|v| v.as_str())
                    .ok_or("Missing 'cookie_value' for set_cookie.")?;
                let mut params = json!({
                    "name": name,
                    "value": value,
                    "url": args.get("url").and_then(|v| v.as_str()).unwrap_or(&cur_url),
                });
                if let Some(dom) = args.get("domain").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                    params["domain"] = json!(dom);
                }
                let _ = self.cdp_call(&ws_url, "Network.enable", json!({})).await;
                let res = self.cdp_call(&ws_url, "Network.setCookie", params).await?;
                let ok = res.get("success").and_then(|v| v.as_bool()).unwrap_or(false);
                Ok(format!("set_cookie '{name}' -> success={ok}"))
            }
            "download_wait" => {
                let dl_dir = state_dir().join("downloads");
                let _ = fs::create_dir_all(&dl_dir);
                let _ = self
                    .cdp_call(
                        &ws_url,
                        "Browser.setDownloadBehavior",
                        json!({
                            "behavior": "allow",
                            "downloadPath": dl_dir.display().to_string()
                        }),
                    )
                    .await;
                let wait_ms = args
                    .get("wait_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(2000)
                    .clamp(300, 30_000);
                sleep(Duration::from_millis(wait_ms)).await;
                let mut files = Vec::new();
                if let Ok(rd) = fs::read_dir(&dl_dir) {
                    for entry in rd.flatten() {
                        if let Ok(meta) = entry.metadata() {
                            if meta.is_file() {
                                files.push(format!("- {} ({} bytes)", entry.path().display(), meta.len()));
                            }
                        }
                    }
                }
                if files.is_empty() {
                    Ok(format!("Download dir ready at {} (no files found yet).", dl_dir.display()))
                } else {
                    Ok(format!("Downloads in {}:\n{}", dl_dir.display(), files.join("\n")))
                }
            }
            _ => Err(format!(
                "Unsupported browser_control action '{action}'. Use: open, navigate, audit_page, audit_diff, inspect_styles, snapshot_a11y, verify_flow, snapshot_dom, click, type, extract_text, eval_js, screenshot, upload_file, handle_dialog, get_cookies, set_cookie, download_wait, tabs, list_profiles, close."
            )),
        }
    }

    /// Runtime Web UI Auditor (v6.5.0 — culprits, dark mode, responsive matrix, baseline diff):
    #[allow(clippy::too_many_arguments)]
    async fn audit_page_single_cdp(
        &self,
        ws_url: &str,
        url: &str,
        vp_label: &str,
        vw: u64,
        vh: u64,
        dpr: f64,
        is_mobile: bool,
        dark_mode: bool,
        wait_ms: u64,
        take_shot: bool,
    ) -> Result<(String, &'static str, Option<u64>, usize, usize, usize, Value, Option<PathBuf>), String> {
        let (mut ws, _) = timeout(
            Duration::from_secs(10),
            tokio_tungstenite::connect_async(ws_url),
        )
        .await
        .map_err(|_| "CDP WebSocket connect timed out")?
        .map_err(|e| format!("CDP WebSocket error: {e}"))?;

        let mut next_id = self.cmd_id.fetch_add(15, Ordering::SeqCst);
        let mut send_cmd = |method: &str, params: Value| {
            let id = next_id;
            next_id += 1;
            let msg = json!({ "id": id, "method": method, "params": params });
            (id, Message::Text(msg.to_string().into()))
        };

        let mut console_errors: Vec<String> = Vec::new();
        let mut page_exceptions: Vec<String> = Vec::new();
        let mut failed_requests: Vec<String> = Vec::new();
        let mut req_urls: std::collections::HashMap<String, String> = std::collections::HashMap::new();

        // 1. Viewport preset + optional dark mode emulation
        let (_, m_vp) = send_cmd(
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": vw, "height": vh, "deviceScaleFactor": dpr, "mobile": is_mobile }),
        );
        let _ = ws.send(m_vp).await;
        if dark_mode {
            let (_, m_dm) = send_cmd(
                "Emulation.setEmulatedMedia",
                json!({ "features": [{ "name": "prefers-color-scheme", "value": "dark" }] }),
            );
            let _ = ws.send(m_dm).await;
        }

        // 2. Enable Runtime/Network/Page & disable HTTP cache so fresh edits are always audited
        for (method, params) in [
            ("Page.enable", json!({})),
            ("Runtime.enable", json!({})),
            ("Network.enable", json!({})),
            ("Network.setCacheDisabled", json!({ "cacheDisabled": true })),
        ] {
            let (_, m) = send_cmd(method, params);
            let _ = ws.send(m).await;
        }

        // Drain stale replayed console/exception events buffered from previous page on same tab
        let drain_until = tokio::time::Instant::now() + Duration::from_millis(120);
        loop {
            let remain = drain_until.saturating_duration_since(tokio::time::Instant::now());
            if remain.is_zero() {
                break;
            }
            match timeout(remain, ws.next()).await {
                Ok(Some(Ok(_))) => continue,
                _ => break,
            }
        }
        let mut doc_status: Option<u64> = None;

        // 3. Navigate
        let (_, m_nav) = send_cmd("Page.navigate", json!({ "url": url }));
        ws.send(m_nav)
            .await
            .map_err(|e| format!("CDP navigate send failed: {e}"))?;

        // 4. Listen for runtime/network events until wait_ms elapses
        let deadline = tokio::time::Instant::now() + Duration::from_millis(wait_ms);
        loop {
            let remain = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remain.is_zero() {
                break;
            }
            match timeout(remain, ws.next()).await {
                Ok(Some(Ok(Message::Text(txt)))) => {
                    let Ok(v) = serde_json::from_str::<Value>(&txt) else {
                        continue;
                    };
                    let method = v.get("method").and_then(|x| x.as_str()).unwrap_or("");
                    let params = v.get("params").unwrap_or(&Value::Null);
                    match method {
                        "Runtime.consoleAPICalled" => {
                            if params.get("type").and_then(|x| x.as_str()) == Some("error") {
                                let args_txt = params
                                    .get("args")
                                    .and_then(|a| a.as_array())
                                    .map(|arr| {
                                        arr.iter()
                                            .filter_map(|x| {
                                                x.get("value")
                                                    .map(|val| {
                                                        val.as_str()
                                                            .map(String::from)
                                                            .unwrap_or_else(|| val.to_string())
                                                    })
                                                    .or_else(|| {
                                                        x.get("description")
                                                            .and_then(|d| d.as_str())
                                                            .map(String::from)
                                                    })
                                            })
                                            .collect::<Vec<_>>()
                                            .join(" ")
                                    })
                                    .unwrap_or_default();
                                if !args_txt.trim().is_empty() && console_errors.len() < 15 {
                                    console_errors.push(truncate_chars(args_txt.trim(), 240));
                                }
                            }
                        }
                        "Runtime.exceptionThrown" => {
                            let ed = params.get("exceptionDetails").unwrap_or(&Value::Null);
                            let desc = ed
                                .pointer("/exception/description")
                                .or_else(|| ed.get("text"))
                                .and_then(|x| x.as_str())
                                .unwrap_or("Uncaught JS exception");
                            let line = ed.get("lineNumber").and_then(|x| x.as_u64()).unwrap_or(0);
                            if page_exceptions.len() < 15 {
                                page_exceptions.push(format!(
                                    "L{}: {}",
                                    line + 1,
                                    truncate_chars(desc.trim(), 260)
                                ));
                            }
                        }
                        "Network.requestWillBeSent" => {
                            if let (Some(rid), Some(rurl)) = (
                                params.get("requestId").and_then(|x| x.as_str()),
                                params.pointer("/request/url").and_then(|x| x.as_str()),
                            ) {
                                req_urls.insert(rid.to_string(), rurl.to_string());
                            }
                        }
                        "Network.responseReceived" => {
                            let rtype = params.get("type").and_then(|x| x.as_str()).unwrap_or("");
                            let status = params
                                .pointer("/response/status")
                                .and_then(|x| x.as_u64())
                                .unwrap_or(0);
                            let rurl = params
                                .pointer("/response/url")
                                .and_then(|x| x.as_str())
                                .unwrap_or("");
                            if rtype == "Document" && doc_status.is_none() {
                                doc_status = Some(status);
                            }
                            if status >= 400
                                && !rurl.ends_with("/favicon.ico")
                                && failed_requests.len() < 15
                            {
                                failed_requests.push(format!("HTTP {status} [{rtype}] {rurl}"));
                            }
                        }
                        "Network.loadingFailed" => {
                            let canceled = params
                                .get("canceled")
                                .and_then(|x| x.as_bool())
                                .unwrap_or(false);
                            if !canceled {
                                let rid = params.get("requestId").and_then(|x| x.as_str()).unwrap_or("");
                                let rurl = req_urls.get(rid).map(|s| s.as_str()).unwrap_or("unknown");
                                let err_txt = params
                                    .get("errorText")
                                    .and_then(|x| x.as_str())
                                    .unwrap_or("loadingFailed");
                                if !rurl.ends_with("/favicon.ico") && failed_requests.len() < 15 {
                                    failed_requests.push(format!("NET_FAIL ({err_txt}) {rurl}"));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                Ok(Some(Ok(_))) => continue,
                _ => break,
            }
        }

        // 5. Deep DOM / CSS / Culprits / Contrast / A11y runtime probe
        let (eval_id, m_eval) = send_cmd(
            "Runtime.evaluate",
            json!({ "expression": crate::ui_audit::DEEP_DOM_PROBE_JS, "returnByValue": true, "awaitPromise": true }),
        );
        let _ = ws.send(m_eval).await;

        let mut metrics = json!({});
        let _ = timeout(Duration::from_secs(10), async {
            while let Some(Ok(Message::Text(txt))) = ws.next().await {
                if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                    if v.get("id").and_then(|x| x.as_u64()) == Some(eval_id) {
                        if let Some(s) = v.pointer("/result/result/value").and_then(|x| x.as_str()) {
                            metrics = serde_json::from_str(s).unwrap_or_else(|_| json!({}));
                        }
                        break;
                    }
                }
            }
        })
        .await;

        // 6. Optional screenshot
        let mut shot_path: Option<PathBuf> = None;
        if take_shot {
            let (shot_id, m_shot) = send_cmd("Page.captureScreenshot", json!({ "format": "png" }));
            if ws.send(m_shot).await.is_ok() {
                let mut shot_b64: Option<String> = None;
                let _ = timeout(Duration::from_secs(12), async {
                    while let Some(Ok(Message::Text(txt))) = ws.next().await {
                        if let Ok(v) = serde_json::from_str::<Value>(&txt) {
                            if v.get("id").and_then(|x| x.as_u64()) == Some(shot_id) {
                                shot_b64 = v
                                    .pointer("/result/data")
                                    .and_then(|x| x.as_str())
                                    .map(String::from);
                                break;
                            }
                        }
                    }
                })
                .await;
                if let Some(b64) = shot_b64 {
                    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64) {
                        let dir = state_dir().join("screenshots");
                        let _ = fs::create_dir_all(&dir);
                        let p = dir.join(format!("ui_audit_{vp_label}_{}.png", Utc::now().format("%Y%m%d_%H%M%S")));
                        if fs::write(&p, bytes).is_ok() {
                            shot_path = Some(p);
                        }
                    }
                }
            }
        }
        let _ = ws.close(None).await;

        // 7. Compute deterministic UI verdict
        let (verdict, reasons) = classify_ui_audit(
            doc_status,
            &console_errors,
            &page_exceptions,
            &failed_requests,
            &metrics,
        );
        let report_json = json!({
            "verdict": verdict,
            "viewport": format!("{vw}x{vh}"),
            "preset": vp_label,
            "dark_mode": dark_mode,
            "http_status": doc_status,
            "fail_reasons": reasons,
            "console_errors": console_errors,
            "page_exceptions": page_exceptions,
            "failed_requests": failed_requests,
            "dom_metrics": metrics,
        });
        let pretty = serde_json::to_string_pretty(&report_json).unwrap_or_else(|_| report_json.to_string());
        let rep = format!(
            "# Live Browser UI Audit (`{url}` | {vp_label} {vw}x{vh})\n**VERDICT: {verdict}**\n```json\n{pretty}\n```"
        );
        Ok((
            rep,
            verdict,
            doc_status,
            console_errors.len(),
            page_exceptions.len(),
            failed_requests.len(),
            metrics,
            shot_path,
        ))
    }

    /// Render a local HTML file to a print-ready A4 PDF via native Chrome CDP `Page.printToPDF`.
    /// Zero LaTeX/WeasyPrint bloat, 100% Unicode Vietnamese & CSS/Chart fidelity across macOS/Windows/Linux.
    pub async fn print_html_to_pdf(
        &self,
        http: &reqwest::Client,
        custom_cdp_url: &str,
        default_port: u16,
        html_path: &std::path::Path,
        out_pdf: &std::path::Path,
    ) -> Result<usize, String> {
        if default_port >= 1024 {
            self.cdp_port.store(default_port as u64, Ordering::SeqCst);
        }
        let file_url = path_to_file_url(html_path);

        let base_url = self
            .ensure_browser(http, custom_cdp_url, false, "pdf_renderer")
            .await?;
        let (ws_url, _, _) = self.active_page_ws(http, &base_url).await?;
        let _ = self.cdp_call(&ws_url, "Page.enable", json!({})).await;
        let _ = self
            .cdp_call(&ws_url, "Page.navigate", json!({ "url": file_url }))
            .await?;
        sleep(Duration::from_millis(750)).await;

        let pdf_res = self
            .cdp_call(
                &ws_url,
                "Page.printToPDF",
                json!({
                    "printBackground": true,
                    "preferCSSPageSize": true,
                    "paperWidth": 8.27,
                    "paperHeight": 11.69,
                    "marginTop": 0.45,
                    "marginBottom": 0.45,
                    "marginLeft": 0.45,
                    "marginRight": 0.45,
                    "displayHeaderFooter": false
                }),
            )
            .await?;
        let b64 = pdf_res
            .get("data")
            .and_then(|v| v.as_str())
            .ok_or("CDP Page.printToPDF returned no PDF data")?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("Decode PDF base64 failed: {e}"))?;
        if let Some(parent) = out_pdf.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(out_pdf, &bytes).map_err(|e| format!("Save PDF failed: {e}"))?;
        // Close temporary headless PDF browser cleanly so zero background Chrome lingers
        let mut guard = self.child.lock().await;
        if let Some(mut ch) = guard.take() {
            let _ = ch.kill().await;
        }
        Ok(bytes.len())
    }

    /// Render a local HTML/SVG file to a crisp Retina PNG screenshot (and optional print-ready PDF)
    /// at exact viewport dimensions & deviceScaleFactor via Chrome/Edge CDP.
    pub async fn capture_html_preview(
        &self,
        http: &reqwest::Client,
        custom_cdp_url: &str,
        default_port: u16,
        html_path: &std::path::Path,
        out_png: &std::path::Path,
        width: u32,
        height: u32,
        scale: f64,
        full_page: bool,
        mobile: bool,
        out_pdf: Option<&std::path::Path>,
    ) -> Result<(usize, Option<usize>), String> {
        if default_port >= 1024 {
            self.cdp_port.store(default_port as u64, Ordering::SeqCst);
        }
        let file_url = path_to_file_url(html_path);

        let base_url = self
            .ensure_browser(http, custom_cdp_url, false, "design_renderer")
            .await?;
        let (ws_url, _, _) = self.active_page_ws(http, &base_url).await?;
        let _ = self.cdp_call(&ws_url, "Page.enable", json!({})).await;
        let _ = self.cdp_call(&ws_url, "Runtime.enable", json!({})).await;

        let clamped_w = width.clamp(16, 4096);
        let clamped_h = height.clamp(16, 8192);
        let clamped_scale = scale.clamp(1.0, 3.0);

        let _ = self
            .cdp_call(
                &ws_url,
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width": clamped_w,
                    "height": clamped_h,
                    "deviceScaleFactor": clamped_scale,
                    "mobile": mobile,
                }),
            )
            .await;

        let _ = self
            .cdp_call(&ws_url, "Page.navigate", json!({ "url": file_url }))
            .await?;
        // Wait for layout, web fonts, and SVG filters to settle
        sleep(Duration::from_millis(650)).await;
        let _ = self
            .cdp_call(
                &ws_url,
                "Runtime.evaluate",
                json!({
                    "expression": "Promise.race([document.fonts ? document.fonts.ready : Promise.resolve(), new Promise(r => setTimeout(r, 1200))])",
                    "awaitPromise": true,
                    "returnByValue": true
                }),
            )
            .await;
        sleep(Duration::from_millis(180)).await;

        if full_page {
            if let Ok(metrics) = self
                .cdp_call(
                    &ws_url,
                    "Runtime.evaluate",
                    json!({
                        "expression": "Math.max(document.body ? document.body.scrollHeight : 0, document.documentElement ? document.documentElement.scrollHeight : 0)",
                        "returnByValue": true
                    }),
                )
                .await
            {
                if let Some(sh) = metrics
                    .get("result")
                    .and_then(|r| r.get("value"))
                    .and_then(|v| v.as_f64())
                {
                    let target_h = (sh.ceil() as u32).clamp(clamped_h, 8192);
                    if target_h > clamped_h {
                        let _ = self
                            .cdp_call(
                                &ws_url,
                                "Emulation.setDeviceMetricsOverride",
                                json!({
                                    "width": clamped_w,
                                    "height": target_h,
                                    "deviceScaleFactor": clamped_scale,
                                    "mobile": mobile,
                                }),
                            )
                            .await;
                        sleep(Duration::from_millis(150)).await;
                    }
                }
            }
        }

        let shot = self
            .cdp_call(
                &ws_url,
                "Page.captureScreenshot",
                json!({
                    "format": "png",
                    "fromSurface": true,
                    "captureBeyondViewport": full_page
                }),
            )
            .await?;
        let b64 = shot
            .get("data")
            .and_then(|v| v.as_str())
            .ok_or("CDP Page.captureScreenshot returned no image data")?;
        let png_bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| format!("Decode PNG base64 failed: {e}"))?;
        if let Some(parent) = out_png.parent() {
            let _ = fs::create_dir_all(parent);
        }
        fs::write(out_png, &png_bytes).map_err(|e| format!("Save preview PNG failed: {e}"))?;

        let mut pdf_size = None;
        if let Some(pdf_path) = out_pdf {
            let paper_w = (clamped_w as f64 / 96.0).clamp(2.0, 24.0);
            let paper_h = (clamped_h as f64 / 96.0).clamp(2.0, 36.0);
            let pdf_res = self
                .cdp_call(
                    &ws_url,
                    "Page.printToPDF",
                    json!({
                        "printBackground": true,
                        "preferCSSPageSize": true,
                        "paperWidth": paper_w,
                        "paperHeight": paper_h,
                        "marginTop": 0.0,
                        "marginBottom": 0.0,
                        "marginLeft": 0.0,
                        "marginRight": 0.0,
                        "displayHeaderFooter": false
                    }),
                )
                .await?;
            if let Some(pb64) = pdf_res.get("data").and_then(|v| v.as_str()) {
                let pbytes = base64::engine::general_purpose::STANDARD
                    .decode(pb64)
                    .map_err(|e| format!("Decode PDF base64 failed: {e}"))?;
                if let Some(parent) = pdf_path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                fs::write(pdf_path, &pbytes).map_err(|e| format!("Save preview PDF failed: {e}"))?;
                pdf_size = Some(pbytes.len());
            }
        }

        // Close temporary headless design renderer cleanly so zero background Chrome lingers
        let mut guard = self.child.lock().await;
        if let Some(mut ch) = guard.take() {
            let _ = ch.kill().await;
        }
        Ok((png_bytes.len(), pdf_size))
    }
}

pub fn classify_ui_audit(
    doc_status: Option<u64>,
    console_errors: &[String],
    page_exceptions: &[String],
    failed_requests: &[String],
    metrics: &Value,
) -> (&'static str, Vec<String>) {
    let mut reasons: Vec<String> = Vec::new();
    if let Some(st) = doc_status {
        if st >= 400 {
            reasons.push(format!("Main document HTTP {st}"));
        }
    }
    if !page_exceptions.is_empty() {
        reasons.push(format!("{} uncaught JS exception(s)", page_exceptions.len()));
    }
    if !console_errors.is_empty() {
        reasons.push(format!("{} console.error message(s)", console_errors.len()));
    }
    if !failed_requests.is_empty() {
        reasons.push(format!("{} failed network request(s)", failed_requests.len()));
    }
    let body_text_len = metrics
        .get("body_text_len")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let visible_elements = metrics
        .get("visible_elements")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let root_height = metrics
        .get("root_height")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let broken_images = metrics
        .get("broken_images")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let blocking_overlays = metrics
        .get("blocking_overlays")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let oversized_svgs = metrics
        .get("oversized_svgs")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    let overflow_x = metrics
        .get("overflow_x")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    if body_text_len < 15 && visible_elements < 3 {
        reasons.push("Page appears blank (no visible text or UI elements)".to_string());
    }
    if root_height < 80 {
        reasons.push(format!("Collapsed body height ({root_height}px < 80px)"));
    }
    if broken_images > 0 {
        reasons.push(format!("{broken_images} broken image(s) (naturalWidth=0)"));
    }
    if oversized_svgs > 0 {
        reasons.push(format!(
            "{oversized_svgs} oversized unstyled SVG(s) (>=250x250px) — likely missing CSS width/height rules"
        ));
    }
    if overflow_x {
        let sw = metrics.get("scroll_width").and_then(|v| v.as_u64()).unwrap_or(0);
        let cw = metrics.get("client_width").and_then(|v| v.as_u64()).unwrap_or(0);
        reasons.push(format!("Horizontal layout overflow ({sw}px > {cw}px)"));
    }
    if blocking_overlays > 0 {
        reasons.push(format!("{blocking_overlays} opaque fixed full-screen overlay(s)"));
    }

    if reasons.is_empty() {
        ("UI_PASS", reasons)
    } else {
        ("UI_FAIL", reasons)
    }
}

fn path_to_file_url(path: &std::path::Path) -> String {
    let abs = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = abs.display().to_string();
    let cleaned = if cfg!(windows) {
        let stripped = raw
            .strip_prefix(r"\\?\UNC\")
            .map(|r| format!(r"\\{r}"))
            .or_else(|| raw.strip_prefix(r"\\?\").map(String::from))
            .unwrap_or(raw);
        stripped.replace('\\', "/")
    } else {
        raw
    };
    let encoded = cleaned.replace('%', "%25").replace(' ', "%20").replace('#', "%23");
    if cfg!(windows) {
        format!("file:///{}", encoded.trim_start_matches('/'))
    } else {
        format!("file://{encoded}")
    }
}

fn resolve_element_selector(args: &Value) -> Result<String, String> {
    if let Some(idx) = args.get("index").and_then(|v| v.as_u64()) {
        return Ok(format!("[data-hq-idx=\"{idx}\"]"));
    }
    if let Some(sel) = args.get("selector").and_then(|v| v.as_str()) {
        if !sel.trim().is_empty() {
            return Ok(sel.trim().to_string());
        }
    }
    Err("Provide either 'index' (from snapshot_dom) or CSS 'selector'.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classify_ui_audit_catches_blank_page_and_js_errors() {
        let healthy = json!({
            "body_text_len": 1200,
            "visible_elements": 48,
            "root_height": 1800,
            "broken_images": 0,
            "overflow_x": false,
            "blocking_overlays": 0,
        });
        let (v_ok, r_ok) = classify_ui_audit(Some(200), &[], &[], &[], &healthy);
        assert_eq!(v_ok, "UI_PASS");
        assert!(r_ok.is_empty());

        let blank = json!({ "body_text_len": 0, "visible_elements": 1, "root_height": 0 });
        let (v_blank, r_blank) = classify_ui_audit(Some(200), &[], &[], &[], &blank);
        assert_eq!(v_blank, "UI_FAIL");
        assert!(r_blank.iter().any(|x| x.contains("blank")));

        let exc = vec!["L42: TypeError: Cannot read properties of undefined".to_string()];
        let (v_exc, r_exc) = classify_ui_audit(Some(200), &[], &exc, &[], &healthy);
        assert_eq!(v_exc, "UI_FAIL");
        assert!(r_exc.iter().any(|x| x.contains("exception")));

        let net = vec!["HTTP 404 [Stylesheet] http://localhost:8090/app.css".to_string()];
        let (v_net, _) = classify_ui_audit(Some(200), &[], &[], &net, &healthy);
        assert_eq!(v_net, "UI_FAIL");

        let unstyled_svg = json!({
            "body_text_len": 2000,
            "visible_elements": 80,
            "root_height": 20000,
            "oversized_svgs": 3,
            "overflow_x": true,
            "scroll_width": 1762,
            "client_width": 1425,
        });
        let (v_svg, r_svg) = classify_ui_audit(Some(200), &[], &[], &[], &unstyled_svg);
        assert_eq!(v_svg, "UI_FAIL");
        assert!(r_svg.iter().any(|x| x.contains("oversized unstyled SVG")));
        assert!(r_svg.iter().any(|x| x.contains("overflow")));
    }
}

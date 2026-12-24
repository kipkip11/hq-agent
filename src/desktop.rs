use crate::config::state_dir;
use crate::tools::truncate_chars;
use chrono::Utc;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::process::Command;
use tokio::time::{timeout, Duration};

fn find_binary(names: &[&str]) -> Option<String> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let extra_dirs = [
        home.join(".local").join("bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
    ];
    for name in names {
        for dir in &extra_dirs {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p.display().to_string());
            }
        }
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let p = dir.join(name);
                if p.is_file() {
                    return Some(p.display().to_string());
                }
            }
        }
    }
    None
}

async fn run_cmd_raw(program: &str, args: &[&str], timeout_secs: u64) -> Result<String, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| format!("'{program}' timed out after {timeout_secs}s"))?
        .map_err(|e| format!("Failed executing '{program}': {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() && stdout.trim().is_empty() {
        return Err(format!(
            "Command '{program}' failed (exit {:?}): {}",
            out.status.code(),
            truncate_chars(stderr.trim(), 1000)
        ));
    }
    Ok(stdout)
}

/// Parse `agent-desktop list-windows` JSON output and return a compact summary of visible windows
/// so large desktop window lists never truncate mid-JSON.
pub fn format_windows_json(raw: &str, include_hidden: bool) -> String {
    let trimmed = raw.trim();
    let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
        return truncate_chars(trimmed, 18_000);
    };
    let Some(arr) = val.get("data").and_then(|v| v.as_array()) else {
        return truncate_chars(trimmed, 18_000);
    };
    let total = arr.len();
    let mut visible_rows = Vec::new();
    let mut app_counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();

    for w in arr {
        let app = w
            .get("app_name")
            .and_then(|v| v.as_str())
            .unwrap_or("Unknown");
        let title = w
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim();
        let is_vis = w
            .get("visible")
            .or_else(|| w.get("is_visible"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let is_focused = w
            .get("is_focused")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let id = w.get("id").and_then(|v| v.as_str()).unwrap_or("");
        *app_counts.entry(app.to_string()).or_insert(0) += 1;

        if include_hidden || is_vis || is_focused || !title.is_empty() {
            let b = w.get("bounds");
            let dims = match (
                b.and_then(|x| x.get("width")).and_then(|v| v.as_f64()),
                b.and_then(|x| x.get("height")).and_then(|v| v.as_f64()),
            ) {
                (Some(wd), Some(ht)) => format!("{}x{}", wd.round() as i64, ht.round() as i64),
                _ => String::new(),
            };
            let tag = if is_focused {
                " [FOCUSED]"
            } else if is_vis {
                " [VISIBLE]"
            } else {
                ""
            };
            visible_rows.push(format!(
                "- [{app}] {}{} (id={}, {}){}",
                if title.is_empty() { "(untitled)" } else { title },
                tag,
                id,
                dims,
                ""
            ));
        }
    }

    let mut out = format!(
        "Desktop Windows Summary: {} total window(s), {} shown (include_hidden={}):\n",
        total,
        visible_rows.len(),
        include_hidden
    );
    for row in visible_rows.iter().take(80) {
        out.push_str(row);
        out.push('\n');
    }
    if visible_rows.len() > 80 {
        out.push_str(&format!("… ({} more omitted)\n", visible_rows.len() - 80));
    }
    if !app_counts.is_empty() {
        let apps: Vec<String> = app_counts
            .iter()
            .take(25)
            .map(|(k, v)| format!("{k}({v})"))
            .collect();
        out.push_str(&format!("Apps: {}\n", apps.join(", ")));
    }
    truncate_chars(out.trim(), 18_000)
}

async fn run_cmd(program: &str, args: &[&str], timeout_secs: u64) -> Result<String, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| format!("'{program}' timed out after {timeout_secs}s"))?
        .map_err(|e| format!("Failed executing '{program}': {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() && stdout.trim().is_empty() {
        return Err(format!(
            "Command '{program}' failed (exit {:?}): {}",
            out.status.code(),
            truncate_chars(stderr.trim(), 1000)
        ));
    }
    let mut combined = stdout;
    if !stderr.trim().is_empty() {
        if !combined.is_empty() {
            combined.push_str("\n--- STDERR ---\n");
        }
        combined.push_str(&stderr);
    }
    Ok(truncate_chars(combined.trim(), 18_000))
}

pub async fn exec_desktop_control(args: &Value) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("status")
        .trim()
        .to_lowercase();

    match action.as_str() {
        "status" => {
            if let Some(ad) = find_binary(&["agent-desktop"]) {
                return run_cmd(&ad, &["status"], 15).await;
            }
            Ok(format!(
                "OS: {} ({}). Native screenshot, open_app, list_windows, clipboard, and keyboard/mouse automation ready.",
                std::env::consts::OS,
                std::env::consts::ARCH
            ))
        }
        "screenshot" => {
            let shots_dir = state_dir().join("screenshots");
            fs::create_dir_all(&shots_dir).map_err(|e| e.to_string())?;
            let path = shots_dir.join(format!("shot_{}.png", Utc::now().format("%Y%m%d_%H%M%S")));
            let path_str = path.display().to_string();

            #[cfg(target_os = "macos")]
            {
                run_cmd("screencapture", &["-x", &path_str], 15).await?;
            }
            #[cfg(target_os = "windows")]
            {
                let ps = format!(
                    "Add-Type -AssemblyName System.Windows.Forms,System.Drawing; \
                     $b = [System.Windows.Forms.SystemInformation]::VirtualScreen; \
                     $bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height; \
                     $g = [System.Drawing.Graphics]::FromImage($bmp); \
                     $g.CopyFromScreen($b.Location, [System.Drawing.Point]::Empty, $b.Size); \
                     $bmp.Save('{}', [System.Drawing.Imaging.ImageFormat]::Png); \
                     $g.Dispose(); $bmp.Dispose();",
                    path_str.replace('\'', "''")
                );
                run_cmd("powershell", &["-NoProfile", "-Command", &ps], 20).await?;
            }
            #[cfg(target_os = "linux")]
            {
                if let Some(bin) = find_binary(&["grim", "scrot", "gnome-screenshot"]) {
                    if bin.ends_with("gnome-screenshot") {
                        run_cmd(&bin, &["-f", &path_str], 15).await?;
                    } else {
                        run_cmd(&bin, &[&path_str], 15).await?;
                    }
                } else {
                    return Err("No screenshot tool (grim/scrot/gnome-screenshot) found.".to_string());
                }
            }

            if !path.is_file() {
                return Err("Screenshot command succeeded but image file was not created.".to_string());
            }
            Ok(format!(
                "Captured desktop screenshot.\n[HQ_VISION_IMAGE:{path_str}]"
            ))
        }
        "snapshot" => {
            let app = args.get("app").and_then(|v| v.as_str()).unwrap_or("").trim();
            if let Some(ad) = find_binary(&["agent-desktop"]) {
                if app.is_empty() {
                    return run_cmd(&ad, &["snapshot"], 25).await;
                }
                return run_cmd(&ad, &["snapshot", "--app", app], 25).await;
            }
            #[cfg(target_os = "windows")]
            {
                let ps = "Get-Process | Where-Object {$_.MainWindowTitle -ne ''} | Select-Object Id,ProcessName,MainWindowTitle | Format-Table -AutoSize";
                return run_cmd("powershell", &["-NoProfile", "-Command", ps], 15).await;
            }
            #[cfg(not(target_os = "windows"))]
            {
                Err("agent-desktop is not installed; use action='list_windows' or action='screenshot'.".to_string())
            }
        }
        "click" => {
            let target = args
                .get("ref")
                .or_else(|| args.get("target"))
                .and_then(|v| v.as_str())
                .ok_or("Missing 'ref' (e.g. @snap:e5) or coordinates for click.")?;
            if let Some(ad) = find_binary(&["agent-desktop"]) {
                return run_cmd(&ad, &["click", target], 20).await;
            }
            Err("agent-desktop CLI is required for accessibility click.".to_string())
        }
        "type" => {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'text' to type.")?;
            let target = args.get("ref").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(ad) = find_binary(&["agent-desktop"]) {
                if !target.is_empty() {
                    return run_cmd(&ad, &["type", target, text], 20).await;
                }
                return run_cmd(&ad, &["type", text], 20).await;
            }
            #[cfg(target_os = "windows")]
            {
                let escaped = text.replace('\'', "''");
                let ps = format!(
                    "$ws = New-Object -ComObject WScript.Shell; $ws.SendKeys('{}')",
                    escaped
                );
                return run_cmd("powershell", &["-NoProfile", "-Command", &ps], 15).await;
            }
            #[cfg(not(target_os = "windows"))]
            {
                Err("agent-desktop is not available for GUI typing.".to_string())
            }
        }
        "press" => {
            let key = args
                .get("key")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'key' to press.")?;
            if let Some(ad) = find_binary(&["agent-desktop"]) {
                return run_cmd(&ad, &["press", key], 15).await;
            }
            #[cfg(target_os = "windows")]
            {
                let ps = format!(
                    "$ws = New-Object -ComObject WScript.Shell; $ws.SendKeys('{}')",
                    key.replace('\'', "''")
                );
                return run_cmd("powershell", &["-NoProfile", "-Command", &ps], 15).await;
            }
            #[cfg(not(target_os = "windows"))]
            {
                Err("agent-desktop is not available for key press.".to_string())
            }
        }
        "open_app" => {
            let app = args
                .get("app")
                .or_else(|| args.get("target"))
                .and_then(|v| v.as_str())
                .ok_or("Missing 'app' name or path to launch.")?;
            #[cfg(target_os = "macos")]
            {
                return run_cmd("open", &["-a", app], 15).await.map(|_| format!("Launched app '{app}'."));
            }
            #[cfg(target_os = "windows")]
            {
                let ps = format!("Start-Process '{}'", app.replace('\'', "''"));
                return run_cmd("powershell", &["-NoProfile", "-Command", &ps], 15)
                    .await
                    .map(|_| format!("Launched '{app}'."));
            }
            #[cfg(target_os = "linux")]
            {
                return run_cmd("xdg-open", &[app], 15).await.map(|_| format!("Opened '{app}'."));
            }
        }
        "list_windows" => {
            let include_hidden = args
                .get("include_hidden")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            #[cfg(target_os = "macos")]
            {
                if let Some(ad) = find_binary(&["agent-desktop"]) {
                    let raw = run_cmd_raw(&ad, &["list-windows"], 15).await?;
                    return Ok(format_windows_json(&raw, include_hidden));
                }
                return run_cmd(
                    "osascript",
                    &[
                        "-e",
                        "tell application \"System Events\" to get name of every application process whose visible is true",
                    ],
                    15,
                )
                .await;
            }
            #[cfg(target_os = "windows")]
            {
                let ps = "Get-Process | Where-Object {$_.MainWindowTitle -ne ''} | Select-Object Id,ProcessName,MainWindowTitle | Format-Table -AutoSize";
                return run_cmd("powershell", &["-NoProfile", "-Command", ps], 15).await;
            }
            #[cfg(target_os = "linux")]
            {
                let _ = include_hidden;
                if let Some(wm) = find_binary(&["wmctrl"]) {
                    return run_cmd(&wm, &["-l"], 15).await;
                }
                return Err("wmctrl not installed.".to_string());
            }
        }
        "clipboard_read" => {
            #[cfg(target_os = "macos")]
            return run_cmd("pbpaste", &[], 10).await;
            #[cfg(target_os = "windows")]
            return run_cmd("powershell", &["-NoProfile", "-Command", "Get-Clipboard"], 10).await;
            #[cfg(target_os = "linux")]
            {
                if let Some(b) = find_binary(&["wl-paste", "xclip"]) {
                    return if b.ends_with("xclip") {
                        run_cmd(&b, &["-o", "-selection", "clipboard"], 10).await
                    } else {
                        run_cmd(&b, &[], 10).await
                    };
                }
                return Err("No clipboard utility found.".to_string());
            }
        }
        _ => Err(format!(
            "Unsupported desktop_control action '{action}'. Use: status, screenshot, snapshot, click, type, press, open_app, list_windows, clipboard_read."
        )),
    }
}

pub async fn exec_web_search(args: &Value, http: &reqwest::Client) -> Result<String, String> {
    let query = args
        .get("query")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'query'")?
        .trim();
    let channel = args
        .get("channel")
        .and_then(|v| v.as_str())
        .unwrap_or("web")
        .trim();

    if let Some(ar) = find_binary(&["agent-reach"]) {
        if let Ok(out) = run_cmd(&ar, &["search", channel, query], 30).await {
            if !out.trim().is_empty() {
                return Ok(out);
            }
        }
    }

    // Fallback: lightweight DuckDuckGo HTML search via pure Rust reqwest
    let resp = http
        .get("https://html.duckduckgo.com/html/")
        .query(&[("q", query)])
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("web_search failed: {e}"))?;
    let body = resp.text().await.unwrap_or_default();
    let link_re = regex::Regex::new(r#"(?is)<a[^>]*class="result__a"[^>]*href="([^"]+)"[^>]*>(.*?)</a>"#).ok();
    let tag_re = regex::Regex::new(r"(?s)<[^>]+>").ok();
    let mut results = Vec::new();
    if let Some(re) = link_re {
        for cap in re.captures_iter(&body).take(10) {
            let href = cap[1].to_string();
            let raw_title = cap[2].to_string();
            let title = if let Some(tre) = &tag_re {
                tre.replace_all(&raw_title, "").trim().to_string()
            } else {
                raw_title
            };
            results.push(format!("- {title}\n  {href}"));
        }
    }
    if results.is_empty() {
        return Ok(format!("No search results returned for '{query}'."));
    }
    Ok(format!("Search results for '{query}':\n{}", results.join("\n")))
}

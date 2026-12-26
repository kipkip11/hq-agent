use crate::browser::BrowserManager;
use crate::config::{state_dir, HqAgentConfig};
use crate::tools::truncate_chars;
use chrono::Utc;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::{timeout, Duration};

/// Pinned fallback release if GitHub latest lookup is unavailable.
const OFFICECLI_FALLBACK_TAG: &str = "v1.0.166";

pub fn officecli_install_path() -> PathBuf {
    let bin = if cfg!(windows) {
        "officecli.exe"
    } else {
        "officecli"
    };
    state_dir().join("bin").join(bin)
}

/// Auto-discovers installed `officecli` binary without spawning anything when idle (0 MB RAM).
pub fn find_officecli_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("HQ_OFFICECLI_BIN") {
        let p = PathBuf::from(explicit.trim());
        if p.is_file() {
            return Some(p);
        }
    }
    let managed = officecli_install_path();
    if managed.is_file() {
        return Some(managed);
    }
    let names: &[&str] = if cfg!(windows) {
        &["officecli.exe"]
    } else {
        &["officecli"]
    };
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for n in names {
                let p = dir.join(n);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    // Check common Homebrew / user-local locations on Unix
    if !cfg!(windows) {
        if let Some(home) = dirs::home_dir() {
            for cand in [
                home.join(".local/bin/officecli"),
                PathBuf::from("/opt/homebrew/bin/officecli"),
                PathBuf::from("/usr/local/bin/officecli"),
            ] {
                if cand.is_file() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn platform_asset_name() -> Result<&'static str, String> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Ok("officecli-mac-arm64"),
        ("macos", "x86_64") => Ok("officecli-mac-x64"),
        ("linux", "x86_64") => Ok("officecli-linux-x64"),
        ("linux", "aarch64") => Ok("officecli-linux-arm64"),
        ("windows", "x86_64") => Ok("officecli-win-x64.exe"),
        ("windows", "aarch64") => Ok("officecli-win-arm64.exe"),
        (os, arch) => Err(format!(
            "Unsupported platform for OfficeCLI prebuilt binary: {os}/{arch}"
        )),
    }
}

async fn sha256_file_hex(path: &Path) -> Result<String, String> {
    let p_str = path.display().to_string();
    let out = if cfg!(windows) {
        Command::new("certutil")
            .args(["-hashfile", &p_str, "SHA256"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| format!("Failed running certutil for SHA256: {e}"))?
    } else if cfg!(target_os = "macos") {
        Command::new("shasum")
            .args(["-a", "256", &p_str])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| format!("Failed running shasum: {e}"))?
    } else {
        Command::new("sha256sum")
            .arg(&p_str)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            .await
            .map_err(|e| format!("Failed running sha256sum: {e}"))?
    };

    if !out.status.success() {
        return Err(format!(
            "SHA256 verification tool exited with error: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let hex = if cfg!(windows) {
        stdout
            .lines()
            .map(str::trim)
            .find(|ln| ln.len() == 64 && ln.chars().all(|c| c.is_ascii_hexdigit()))
            .unwrap_or("")
            .to_lowercase()
    } else {
        stdout
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim()
            .to_lowercase()
    };

    if hex.len() != 64 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("Could not parse SHA256 digest from output: {stdout}"));
    }
    Ok(hex)
}

pub async fn install_officecli(http: &reqwest::Client, version_tag: Option<&str>) -> Result<PathBuf, String> {
    let asset = platform_asset_name()?;
    let tag = if let Some(t) = version_tag.map(str::trim).filter(|s| !s.is_empty()) {
        t.to_string()
    } else {
        // Resolve latest release tag with graceful fallback to pinned known-good tag
        match http
            .get("https://api.github.com/repos/iOfficeAI/OfficeCLI/releases/latest")
            .header("User-Agent", "hq-agent-office-studio")
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => resp
                .json::<Value>()
                .await
                .ok()
                .and_then(|v| v.get("tag_name").and_then(|t| t.as_str()).map(|s| s.to_string()))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| OFFICECLI_FALLBACK_TAG.to_string()),
            _ => OFFICECLI_FALLBACK_TAG.to_string(),
        }
    };

    let base = format!("https://github.com/iOfficeAI/OfficeCLI/releases/download/{tag}");
    let bin_url = format!("{base}/{asset}");
    let sums_url = format!("{base}/SHA256SUMS");

    let dest = officecli_install_path();
    let parent = dest.parent().ok_or("Invalid OfficeCLI install path")?;
    fs::create_dir_all(parent).map_err(|e| format!("Failed creating bin dir: {e}"))?;
    let tmp_path = dest.with_extension("download.tmp");

    let sums_resp = timeout(
        Duration::from_secs(30),
        http.get(&sums_url)
            .header("User-Agent", "hq-agent-office-studio")
            .send(),
    )
    .await
    .map_err(|_| "Timed out downloading OfficeCLI SHA256SUMS")?
    .map_err(|e| format!("Failed downloading OfficeCLI SHA256SUMS: {e}"))?;
    if !sums_resp.status().is_success() {
        return Err(format!(
            "Failed downloading OfficeCLI SHA256SUMS (HTTP {}) from {sums_url}",
            sums_resp.status()
        ));
    }
    let sums_text = sums_resp
        .text()
        .await
        .map_err(|e| format!("Failed reading SHA256SUMS body: {e}"))?;
    let expected_hash = sums_text
        .lines()
        .find_map(|line| {
            let mut parts = line.split_whitespace();
            let hash = parts.next()?;
            let name = parts.next()?.trim_start_matches('*');
            if name == asset && hash.len() == 64 {
                Some(hash.to_lowercase())
            } else {
                None
            }
        })
        .ok_or_else(|| format!("SHA256SUMS for {tag} did not contain checksum for '{asset}'"))?;

    let bin_resp = timeout(
        Duration::from_secs(180),
        http.get(&bin_url)
            .header("User-Agent", "hq-agent-office-studio")
            .send(),
    )
    .await
    .map_err(|_| "Timed out downloading OfficeCLI binary")?
    .map_err(|e| format!("Failed downloading OfficeCLI binary: {e}"))?;
    if !bin_resp.status().is_success() {
        return Err(format!(
            "Failed downloading OfficeCLI binary (HTTP {}) from {bin_url}",
            bin_resp.status()
        ));
    }
    let bytes = bin_resp
        .bytes()
        .await
        .map_err(|e| format!("Failed reading OfficeCLI binary stream: {e}"))?;
    fs::write(&tmp_path, &bytes).map_err(|e| format!("Failed writing OfficeCLI temp file: {e}"))?;

    let actual_hash = match sha256_file_hex(&tmp_path).await {
        Ok(h) => h,
        Err(e) => {
            let _ = fs::remove_file(&tmp_path);
            return Err(e);
        }
    };
    if actual_hash != expected_hash {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "OfficeCLI SHA256 mismatch! expected={expected_hash}, actual={actual_hash}"
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let perms = fs::Permissions::from_mode(0o755);
        fs::set_permissions(&tmp_path, perms)
            .map_err(|e| format!("Failed setting executable permission on OfficeCLI: {e}"))?;
    }

    if dest.exists() {
        let _ = fs::remove_file(&dest);
    }
    fs::rename(&tmp_path, &dest).map_err(|e| format!("Failed finalizing OfficeCLI binary: {e}"))?;
    Ok(dest)
}

fn resolve_file_path(cwd: &str, raw: &str) -> Result<PathBuf, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("Missing 'path' to Office document (.docx/.xlsx/.pptx).".to_string());
    }
    let p = if let Some(rest) = t.strip_prefix("~/") {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(rest)
    } else if Path::new(t).is_absolute() {
        PathBuf::from(t)
    } else {
        PathBuf::from(cwd).join(t)
    };
    Ok(p)
}

async fn run_officecli(
    bin: &Path,
    args: &[String],
    stdin_payload: Option<&str>,
    cwd: &str,
    timeout_secs: u64,
    truncate_limit: Option<usize>,
) -> Result<String, String> {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .current_dir(cwd)
        .env("OFFICECLI_NO_AUTO_RESIDENT", "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if stdin_payload.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("Failed launching officecli ({}): {e}", bin.display()))?;

    if let Some(payload) = stdin_payload {
        if let Some(mut stdin) = child.stdin.take() {
            stdin
                .write_all(payload.as_bytes())
                .await
                .map_err(|e| format!("Failed writing batch JSON to officecli stdin: {e}"))?;
            let _ = stdin.shutdown().await;
        }
    }

    let out = timeout(Duration::from_secs(timeout_secs.clamp(5, 180)), child.wait_with_output())
        .await
        .map_err(|_| format!("officecli timed out after {timeout_secs}s"))?
        .map_err(|e| format!("officecli process error: {e}"))?;

    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if !out.status.success() {
        let detail = if !stderr.trim().is_empty() {
            stderr.trim()
        } else {
            stdout.trim()
        };
        return Err(format!(
            "officecli exited with code {}: {}",
            out.status.code().unwrap_or(-1),
            truncate_chars(detail, 4000)
        ));
    }

    let mut combined = stdout;
    if !stderr.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(stderr.trim());
    }
    let trimmed = combined.trim();
    if let Some(lim) = truncate_limit {
        Ok(truncate_chars(trimmed, lim))
    } else {
        Ok(trimmed.to_string())
    }
}

async fn ensure_officecli(http: &reqwest::Client, auto_install: bool) -> Result<PathBuf, String> {
    if let Some(bin) = find_officecli_binary() {
        return Ok(bin);
    }
    if auto_install {
        return install_officecli(http, None).await;
    }
    Err(format!(
        "OfficeCLI is not installed yet (expected at {}). Call office_studio(action='install') or pass auto_install=true, or use report_generator fallback.",
        officecli_install_path().display()
    ))
}

fn preview_output_dir() -> PathBuf {
    let d = state_dir().join("reports").join("previews");
    let _ = fs::create_dir_all(&d);
    d
}

/// Safe Rust wrapper around `iOfficeAI/OfficeCLI` (Apache-2.0, single binary, no LibreOffice needed).
/// All batch mutations pass JSON over stdin — zero shell string interpolation or glob/quoting bugs.
pub async fn exec_office_studio(
    args: &Value,
    cwd: &str,
    http: &reqwest::Client,
    browser: &BrowserManager,
) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("status")
        .trim()
        .to_lowercase();
    let auto_install = args
        .get("auto_install")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    match action.as_str() {
        "status" => {
            if let Some(bin) = find_officecli_binary() {
                let ver = run_officecli(&bin, &["--version".to_string()], None, cwd, 15, Some(200))
                    .await
                    .unwrap_or_else(|_| "unknown".to_string());
                Ok(format!(
                    "OfficeCLI READY\n- binary: {}\n- version: {}",
                    bin.display(),
                    ver.trim()
                ))
            } else {
                Ok(format!(
                    "OfficeCLI NOT INSTALLED\n- managed path: {}\n- install: call office_studio(action='install') to download SHA256-verified release from iOfficeAI/OfficeCLI.",
                    officecli_install_path().display()
                ))
            }
        }
        "install" => {
            let tag = args.get("version").and_then(|v| v.as_str());
            let bin = install_officecli(http, tag).await?;
            let ver = run_officecli(&bin, &["--version".to_string()], None, cwd, 15, Some(200))
                .await
                .unwrap_or_else(|_| "installed".to_string());
            Ok(format!(
                "Installed SHA256-verified OfficeCLI ({}) -> {}",
                ver.trim(),
                bin.display()
            ))
        }
        "help" => {
            let bin = ensure_officecli(http, auto_install).await?;
            let mut cli_args = vec!["help".to_string()];
            if let Some(fmt) = args.get("format").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                cli_args.push(fmt.trim().to_string());
            }
            if let Some(elem) = args.get("element").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                cli_args.push(elem.trim().to_string());
            }
            if args.get("json").and_then(|v| v.as_bool()).unwrap_or(false) {
                cli_args.push("--json".to_string());
            }
            run_officecli(&bin, &cli_args, None, cwd, 20, Some(20_000)).await
        }
        "load_skill" => {
            let bin = ensure_officecli(http, auto_install).await?;
            let skill = args
                .get("skill")
                .or_else(|| args.get("format"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Missing 'skill' (e.g. word, excel, pptx, pitch-deck, financial-model, data-dashboard, academic-paper, morph-ppt).")?;
            run_officecli(
                &bin,
                &["load_skill".to_string(), skill.to_string()],
                None,
                cwd,
                20,
                Some(20_000),
            )
            .await
        }
        "create" => {
            let bin = ensure_officecli(http, auto_install).await?;
            let raw = args
                .get("path")
                .or_else(|| args.get("output_path"))
                .and_then(|v| v.as_str())
                .ok_or("Missing 'path' for office_studio(create).")?;
            let path = resolve_file_path(cwd, raw)?;
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            let out = run_officecli(
                &bin,
                &["create".to_string(), path.display().to_string()],
                None,
                cwd,
                30,
                Some(4_000),
            )
            .await?;
            Ok(format!("Created {} ({})", path.display(), out))
        }
        "read" | "view" => {
            let bin = ensure_officecli(http, auto_install).await?;
            let raw = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'path' for office_studio(read).")?;
            let path = resolve_file_path(cwd, raw)?;
            if !path.is_file() {
                return Err(format!("Office document not found: {}", path.display()));
            }
            let mode = args
                .get("mode")
                .and_then(|v| v.as_str())
                .unwrap_or("outline")
                .trim()
                .to_lowercase();
            if !matches!(
                mode.as_str(),
                "outline" | "stats" | "issues" | "text" | "annotated" | "html"
            ) {
                return Err(format!(
                    "Unsupported view mode '{mode}'. Use: outline, stats, issues, text, annotated, html."
                ));
            }
            let mut cli_args = vec!["view".to_string(), path.display().to_string(), mode];
            if let Some(limit) = args.get("limit").and_then(|v| v.as_u64()) {
                cli_args.push("--limit".to_string());
                cli_args.push(limit.to_string());
            }
            if let Some(start) = args.get("start").and_then(|v| v.as_u64()) {
                cli_args.push("--start".to_string());
                cli_args.push(start.to_string());
            }
            if let Some(end) = args.get("end").and_then(|v| v.as_u64()) {
                cli_args.push("--end".to_string());
                cli_args.push(end.to_string());
            }
            run_officecli(&bin, &cli_args, None, cwd, 45, Some(20_000)).await
        }
        "get" => {
            let bin = ensure_officecli(http, auto_install).await?;
            let raw = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'path' for office_studio(get).")?;
            let path = resolve_file_path(cwd, raw)?;
            if !path.is_file() {
                return Err(format!("Office document not found: {}", path.display()));
            }
            let node = args
                .get("node")
                .and_then(|v| v.as_str())
                .unwrap_or("/")
                .trim();
            let depth = args.get("depth").and_then(|v| v.as_u64()).unwrap_or(2);
            let mut cli_args = vec![
                "get".to_string(),
                path.display().to_string(),
                node.to_string(),
                "--depth".to_string(),
                depth.to_string(),
            ];
            if args.get("json").and_then(|v| v.as_bool()).unwrap_or(true) {
                cli_args.push("--json".to_string());
            }
            run_officecli(&bin, &cli_args, None, cwd, 30, Some(20_000)).await
        }
        "query" => {
            let bin = ensure_officecli(http, auto_install).await?;
            let raw = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'path' for office_studio(query).")?;
            let path = resolve_file_path(cwd, raw)?;
            let selector = args
                .get("selector")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .ok_or("Missing 'selector' for office_studio(query).")?;
            run_officecli(
                &bin,
                &[
                    "query".to_string(),
                    path.display().to_string(),
                    selector.trim().to_string(),
                ],
                None,
                cwd,
                30,
                Some(20_000),
            )
            .await
        }
        "batch" => {
            let bin = ensure_officecli(http, auto_install).await?;
            let raw = args
                .get("path")
                .or_else(|| args.get("output_path"))
                .and_then(|v| v.as_str())
                .ok_or("Missing 'path' for office_studio(batch).")?;
            let path = resolve_file_path(cwd, raw)?;
            let commands = args
                .get("commands")
                .ok_or("Missing 'commands' array for office_studio(batch).")?;
            if !commands.is_array() {
                return Err("'commands' must be a JSON array of OfficeCLI batch ops.".to_string());
            }
            if !path.is_file() {
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = run_officecli(
                    &bin,
                    &["create".to_string(), path.display().to_string()],
                    None,
                    cwd,
                    30,
                    Some(4_000),
                )
                .await?;
            }
            let payload = serde_json::to_string(commands)
                .map_err(|e| format!("Failed serializing batch commands: {e}"))?;
            let mut cli_args = vec![
                "batch".to_string(),
                path.display().to_string(),
                "--json".to_string(),
            ];
            if args.get("best_effort").and_then(|v| v.as_bool()).unwrap_or(false) {
                cli_args.push("--best-effort".to_string());
            }
            run_officecli(&bin, &cli_args, Some(&payload), cwd, 120, Some(20_000)).await
        }
        "validate" => {
            let bin = ensure_officecli(http, auto_install).await?;
            let raw = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'path' for office_studio(validate).")?;
            let path = resolve_file_path(cwd, raw)?;
            if !path.is_file() {
                return Err(format!("Office document not found: {}", path.display()));
            }
            let val_out = run_officecli(
                &bin,
                &["validate".to_string(), path.display().to_string()],
                None,
                cwd,
                30,
                Some(12_000),
            )
            .await?;
            let issues_out = run_officecli(
                &bin,
                &[
                    "view".to_string(),
                    path.display().to_string(),
                    "issues".to_string(),
                    "--limit".to_string(),
                    "30".to_string(),
                ],
                None,
                cwd,
                30,
                Some(12_000),
            )
            .await
            .unwrap_or_else(|e| format!("(view issues warning: {e})"));
            Ok(format!("=== OPENXML VALIDATE ===\n{val_out}\n\n=== FORMATTING/CONTENT ISSUES ===\n{issues_out}"))
        }
        "preview" | "render_preview" => {
            let bin = ensure_officecli(http, auto_install).await?;
            let raw = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'path' for office_studio(preview).")?;
            let path = resolve_file_path(cwd, raw)?;
            if !path.is_file() {
                return Err(format!("Office document not found: {}", path.display()));
            }
            let mut cli_args = vec![
                "view".to_string(),
                path.display().to_string(),
                "html".to_string(),
            ];
            if let Some(page) = args.get("page").and_then(|v| v.as_u64()) {
                cli_args.push("--page".to_string());
                cli_args.push(page.to_string());
            }
            if let Some(start) = args.get("start").and_then(|v| v.as_u64()) {
                cli_args.push("--start".to_string());
                cli_args.push(start.to_string());
            }
            if let Some(end) = args.get("end").and_then(|v| v.as_u64()) {
                cli_args.push("--end".to_string());
                cli_args.push(end.to_string());
            }
            // Untruncated HTML snapshot so multi-page DOCX (with base64 images), multi-sheet XLSX,
            // and multi-slide PPTX render completely instead of cutting off mid-HTML!
            let html = run_officecli(&bin, &cli_args, None, cwd, 60, None).await?;
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("office_doc");
            let stamp = Utc::now().format("%Y%m%d_%H%M%S");
            let out_dir = preview_output_dir();
            let html_path = out_dir.join(format!("{stem}_{stamp}.html"));
            let png_path = out_dir.join(format!("{stem}_{stamp}.png"));
            fs::write(&html_path, html.as_bytes())
                .map_err(|e| format!("Failed writing preview HTML: {e}"))?;

            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("")
                .to_lowercase();
            let (vw, vh, full_page) = match ext.as_str() {
                "pptx" => (1280u32, 720u32, true),
                "xlsx" => (1360u32, 860u32, true),
                _ => (960u32, 1280u32, true),
            };
            let cfg = HqAgentConfig::load_or_create();
            let (png_bytes, _) = browser
                .capture_html_preview(
                    http,
                    &cfg.browser.cdp_url,
                    cfg.browser.cdp_port,
                    &html_path,
                    &png_path,
                    vw,
                    vh,
                    2.0,
                    full_page,
                    false,
                    None,
                )
                .await?;
            let _ = fs::remove_file(&html_path);
            Ok(format!(
                "Rendered visual QA preview for {} ({png_bytes} bytes PNG @2x) -> {}\n[HQ_VISION_IMAGE:{}]\nInspect carefully for overlapping text, clipped Vietnamese diacritics, alignment, or empty space before finalizing.",
                path.display(),
                png_path.display(),
                png_path.display()
            ))
        }
        _ => Err(format!(
            "Unsupported office_studio action '{action}'. Use: status, install, help, load_skill, create, read, get, query, batch, validate, preview."
        )),
    }
}

/// Optional helper used by `reports.rs` to validate and preview a generated Office file in one call.
pub async fn quick_validate_if_available(path: &Path, cwd: &str) -> Option<String> {
    let bin = find_officecli_binary()?;
    let p_str = path.display().to_string();
    let val = run_officecli(&bin, &["validate".to_string(), p_str.clone()], None, cwd, 25, Some(2_000)).await;
    let issues = run_officecli(
        &bin,
        &[
            "view".to_string(),
            p_str,
            "issues".to_string(),
            "--limit".to_string(),
            "15".to_string(),
        ],
        None,
        cwd,
        25,
        Some(4_000),
    )
    .await;
    match (val, issues) {
        (Ok(v), Ok(i)) => Some(format!("OfficeCLI QA:\n- validate: {}\n- issues: {}", truncate_chars(&v, 240), truncate_chars(&i, 420))),
        (Ok(v), Err(e)) => Some(format!("OfficeCLI validate: {} (issues skipped: {})", truncate_chars(&v, 240), truncate_chars(&e, 140))),
        (Err(e), _) => Some(format!("OfficeCLI validate warning: {}", truncate_chars(&e, 300))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn platform_asset_resolves_supported_os() {
        let name = platform_asset_name().expect("current test platform should map to an asset");
        assert!(name.starts_with("officecli-"));
    }

    #[test]
    fn officecli_install_path_matches_os() {
        let p = officecli_install_path();
        if cfg!(windows) {
            assert!(p.to_string_lossy().ends_with("officecli.exe"));
        } else {
            assert!(p.to_string_lossy().ends_with("officecli"));
        }
    }
}

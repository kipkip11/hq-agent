use crate::config::state_dir;
use crate::tools::truncate_chars;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::process::Command;
use tokio::time::{timeout, Duration};

/// Auto-discovers Gateway's already-installed `.venv` Python first (which already ships httpx,
/// websockets, PIL, edge_tts, yaml) before falling back to system python3.
/// Runs strictly on-demand and exits immediately -> 0 MB RAM overhead when idle!
pub fn find_python_binary() -> Option<String> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let st = state_dir();
    let py_rel = if cfg!(windows) {
        PathBuf::from("Scripts").join("python.exe")
    } else {
        PathBuf::from("bin").join("python")
    };

    let candidates = [
        st.join("runtime").join("gateway").join(".venv").join(&py_rel),
        home.join("Development")
            .join("agent_command_ios")
            .join("gateway")
            .join(".venv")
            .join(&py_rel),
        home.join(".agent-command")
            .join("runtime")
            .join("gateway")
            .join(".venv")
            .join(&py_rel),
    ];
    for c in candidates {
        if c.is_file() {
            return Some(c.display().to_string());
        }
    }

    let names = if cfg!(windows) {
        &["python.exe", "python3.exe"][..]
    } else {
        &["python3", "python"][..]
    };
    if let Ok(path_var) = std::env::var("PATH") {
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

pub async fn run_python_snippet(
    code: &str,
    cwd: &str,
    timeout_secs: u64,
    install_packages: &[String],
) -> Result<String, String> {
    run_python_snippet_with_env(code, cwd, timeout_secs, install_packages, &[]).await
}

pub async fn run_python_snippet_with_env(
    code: &str,
    cwd: &str,
    timeout_secs: u64,
    install_packages: &[String],
    extra_envs: &[(&str, String)],
) -> Result<String, String> {
    let py = find_python_binary()
        .ok_or("No Python interpreter found (checked Gateway .venv and system PATH).")?;
    let extras_dir = state_dir().join("hq_py_extras");

    if !install_packages.is_empty() {
        let _ = fs::create_dir_all(&extras_dir);
        let sep = if cfg!(windows) { ";" } else { ":" };
        let existing_pp = std::env::var("PYTHONPATH").unwrap_or_default();
        let combined_pp = if existing_pp.is_empty() {
            extras_dir.display().to_string()
        } else {
            format!("{}{sep}{existing_pp}", extras_dir.display())
        };

        // Check which packages are actually missing before hitting pip/PyPI (instant offline execution!)
        let pkg_list_json = serde_json::to_string(install_packages).unwrap_or_else(|_| "[]".to_string());
        let pkg_list_py_str = serde_json::to_string(&pkg_list_json).unwrap_or_else(|_| "\"[]\"".to_string());
        let check_code = format!(
            concat!(
                "import importlib.util, json, sys\n",
                "ALIASES = {{'python-docx':'docx','python-pptx':'pptx','pillow':'PIL','pyyaml':'yaml','beautifulsoup4':'bs4','scikit-learn':'sklearn','opencv-python':'cv2'}}\n",
                "missing = []\n",
                "for raw in json.loads({pkg_list_py_str}):\n",
                "    base = raw.split('==')[0].split('>=')[0].split('[')[0].strip().lower()\n",
                "    mod = ALIASES.get(base, base.replace('-', '_'))\n",
                "    if importlib.util.find_spec(mod) is None and importlib.util.find_spec(base) is None:\n",
                "        missing.append(raw)\n",
                "print(json.dumps(missing))\n"
            ),
            pkg_list_py_str = pkg_list_py_str
        );
        let mut chk_cmd = Command::new(&py);
        chk_cmd
            .args(["-c", &check_code])
            .env("PYTHONPATH", &combined_pp)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            chk_cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let missing_pkgs: Vec<String> = match timeout(Duration::from_secs(15), chk_cmd.output()).await {
            Ok(Ok(o)) if o.status.success() => serde_json::from_slice(&o.stdout).unwrap_or_else(|_| install_packages.to_vec()),
            _ => install_packages.to_vec(),
        };

        if !missing_pkgs.is_empty() {
            let mut pip_cmd = Command::new(&py);
            pip_cmd
                .args([
                    "-m",
                    "pip",
                    "install",
                    "--quiet",
                    "--target",
                    &extras_dir.display().to_string(),
                ])
                .args(&missing_pkgs)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            {
                const CREATE_NO_WINDOW: u32 = 0x08000000;
                pip_cmd.creation_flags(CREATE_NO_WINDOW);
            }
            let pip_out = timeout(Duration::from_secs(120), pip_cmd.output())
                .await
                .map_err(|_| "pip install timed out")?
                .map_err(|e| format!("pip install failed: {e}"))?;
            if !pip_out.status.success() {
                let err = String::from_utf8_lossy(&pip_out.stderr);
                return Err(format!("pip install error: {}", truncate_chars(&err, 1200)));
            }
        }
    }

    let mut cmd = Command::new(&py);
    cmd.args(["-c", code])
        .current_dir(cwd)
        .env("PYTHONUNBUFFERED", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env("HQ_WORKSPACE_CWD", cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    for (k, v) in extra_envs {
        cmd.env(k, v);
    }

    if extras_dir.is_dir() {
        let sep = if cfg!(windows) { ";" } else { ":" };
        let existing = std::env::var("PYTHONPATH").unwrap_or_default();
        let combined = if existing.is_empty() {
            extras_dir.display().to_string()
        } else {
            format!("{}{sep}{existing}", extras_dir.display())
        };
        cmd.env("PYTHONPATH", combined);
    }

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let out = timeout(Duration::from_secs(timeout_secs.clamp(5, 300)), cmd.output())
        .await
        .map_err(|_| format!("python_exec timed out after {timeout_secs}s"))?
        .map_err(|e| format!("Failed executing python '{py}': {e}"))?;

    let code_num = out.status.code().unwrap_or(-1);
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);

    let mut report = format!("Python ({py}) exit code: {code_num}\n");
    if !stdout.trim().is_empty() {
        report.push_str("--- STDOUT ---\n");
        report.push_str(&stdout);
        if !stdout.ends_with('\n') {
            report.push('\n');
        }
    }
    if !stderr.trim().is_empty() {
        report.push_str("--- STDERR ---\n");
        report.push_str(&stderr);
        if !stderr.ends_with('\n') {
            report.push('\n');
        }
    }
    Ok(truncate_chars(&report, 20_000))
}

pub async fn exec_python_tool(args: &Value, default_cwd: &str) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("run")
        .trim()
        .to_lowercase();
    let session_id = args
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty());

    match action.as_str() {
        "list_sessions" => return Ok(crate::py_kernel::global_kernel_manager().list_sessions().await),
        "reset_session" => {
            let sid = session_id.ok_or("Missing 'session_id' for action='reset_session'.")?;
            return crate::py_kernel::global_kernel_manager().reset_session(sid).await;
        }
        _ => {}
    }

    let code = args
        .get("code")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'code' for python_exec.")?;
    let cwd = args
        .get("cwd")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(default_cwd);
    let timeout_secs = args
        .get("timeout_secs")
        .and_then(|v| v.as_u64())
        .unwrap_or(60);
    let pkgs: Vec<String> = args
        .get("install_packages")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    if let Some(sid) = session_id {
        if !pkgs.is_empty() {
            // Ensure requested packages exist before running stateful cell
            let _ = run_python_snippet("pass", cwd, 60, &pkgs).await?;
        }
        return crate::py_kernel::global_kernel_manager()
            .exec_stateful(sid, code, cwd, timeout_secs)
            .await;
    }

    run_python_snippet(code, cwd, timeout_secs, &pkgs).await
}

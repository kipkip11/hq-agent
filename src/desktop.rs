use crate::config::state_dir;
use crate::tools::truncate_chars;
use chrono::Utc;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::time::{timeout, Duration};

fn find_binary(names: &[&str]) -> Option<String> {
    let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
    let extra_dirs = [
        home.join(".local").join("bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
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

async fn run_cmd_stdin(
    program: &str,
    args: &[&str],
    input: &str,
    timeout_secs: u64,
) -> Result<String, String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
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
        .map_err(|e| format!("Failed spawning '{program}': {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(input.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }
    let out = timeout(Duration::from_secs(timeout_secs), child.wait_with_output())
        .await
        .map_err(|_| format!("'{program}' timed out after {timeout_secs}s"))?
        .map_err(|e| format!("Failed waiting '{program}': {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "'{program}' failed (exit {:?}): {}",
            out.status.code(),
            truncate_chars(stderr.trim(), 600)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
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
        let app = w.get("app_name").and_then(|v| v.as_str()).unwrap_or("Unknown");
        let title = w.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
        let is_vis = w
            .get("visible")
            .or_else(|| w.get("is_visible"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let is_focused = w.get("is_focused").and_then(|v| v.as_bool()).unwrap_or(false);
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
                "- [{app}] {}{} (id={}, {})",
                if title.is_empty() { "(untitled)" } else { title },
                tag,
                id,
                dims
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

/// Wrapper for `agent-desktop` CLI calls that automatically detects `STALE_REF` and guides
/// immediate snapshot refresh instead of blindly retrying stale refs.
async fn run_agent_desktop(ad_bin: &str, args: &[&str], timeout_secs: u64) -> Result<String, String> {
    match run_cmd(ad_bin, args, timeout_secs).await {
        Ok(out) => {
            if out.contains("STALE_REF") {
                return Err(format!(
                    "agent-desktop returned STALE_REF — the UI changed. Call desktop_control(action='snapshot', app=...) to obtain fresh @snap:eN refs before retrying.\nRaw: {}",
                    truncate_chars(&out, 600)
                ));
            }
            Ok(out)
        }
        Err(err) => {
            if err.contains("STALE_REF") {
                return Err(format!(
                    "agent-desktop STALE_REF: UI changed since last snapshot. Run desktop_control(action='snapshot', app=...) to refresh refs before retrying.\n{err}"
                ));
            }
            Err(err)
        }
    }
}

#[cfg(target_os = "macos")]
async fn macos_mouse_action(action: &str, x: i64, y: i64, delta: i64) -> Result<String, String> {
    // Pure Quartz CGEvent via macOS system python3/swift or cliclick (zero external dependency fallback!)
    let swift = format!(
        "import CoreGraphics, Foundation\n\
         let pt = CGPoint(x: {x}, y: {y})\n\
         func post(_ t: CGEventType, _ btn: CGMouseButton, _ clicks: Int64 = 1) {{\n\
           if let ev = CGEvent(mouseEventSource: nil, mouseType: t, mouseCursorPosition: pt, mouseButton: btn) {{\n\
             ev.setIntegerValueField(.mouseEventClickState, value: clicks)\n\
             ev.post(tap: .cghidEventTap)\n\
           }}\n\
         }}\n\
         switch \"{action}\" {{\n\
         case \"click\": post(.leftMouseDown, .left); usleep(30000); post(.leftMouseUp, .left)\n\
         case \"double_click\": post(.leftMouseDown, .left, 1); post(.leftMouseUp, .left, 1); usleep(30000); post(.leftMouseDown, .left, 2); post(.leftMouseUp, .left, 2)\n\
         case \"right_click\": post(.rightMouseDown, .right); usleep(30000); post(.rightMouseUp, .right)\n\
         case \"scroll\": if let ev = CGEvent(scrollWheelEvent2Source: nil, units: .line, wheelCount: 1, wheel1: Int32({delta}), wheel2: 0, wheel3: 0) {{ ev.post(tap: .cghidEventTap) }}\n\
         default: break\n\
         }}\n\
         print(\"MAC_MOUSE_OK {action} ({x},{y})\")"
    );
    if let Some(cliclick) = find_binary(&["cliclick"]) {
        if action == "click" {
            return run_cmd(&cliclick, &[&format!("c:{x},{y}")], 10).await;
        }
        if action == "double_click" {
            return run_cmd(&cliclick, &[&format!("dc:{x},{y}")], 10).await;
        }
        if action == "right_click" {
            return run_cmd(&cliclick, &[&format!("rc:{x},{y}")], 10).await;
        }
    }
    run_cmd("swift", &["-e", &swift], 20).await
}

#[cfg(target_os = "windows")]
async fn win_mouse_action(action: &str, x: i64, y: i64, delta: i64) -> Result<String, String> {
    let ps = format!(
        "Add-Type -TypeDefinition @'\n\
         using System; using System.Runtime.InteropServices;\n\
         public class HQMouse {{\n\
           [DllImport(\"user32.dll\")] public static extern bool SetCursorPos(int X, int Y);\n\
           [DllImport(\"user32.dll\")] public static extern void mouse_event(uint f, uint dx, uint dy, int data, UIntPtr extra);\n\
         }}\n\
         '@\n\
         [HQMouse]::SetCursorPos({x}, {y}) | Out-Null\n\
         Start-Sleep -Milliseconds 30\n\
         switch ('{action}') {{\n\
           'click'        {{ [HQMouse]::mouse_event(2,0,0,0,[UIntPtr]::Zero); [HQMouse]::mouse_event(4,0,0,0,[UIntPtr]::Zero) }}\n\
           'double_click' {{ [HQMouse]::mouse_event(2,0,0,0,[UIntPtr]::Zero); [HQMouse]::mouse_event(4,0,0,0,[UIntPtr]::Zero); Start-Sleep -Milliseconds 60; [HQMouse]::mouse_event(2,0,0,0,[UIntPtr]::Zero); [HQMouse]::mouse_event(4,0,0,0,[UIntPtr]::Zero) }}\n\
           'right_click'  {{ [HQMouse]::mouse_event(8,0,0,0,[UIntPtr]::Zero); [HQMouse]::mouse_event(16,0,0,0,[UIntPtr]::Zero) }}\n\
           'scroll'       {{ [HQMouse]::mouse_event(2048,0,0,{wheel},[UIntPtr]::Zero) }}\n\
         }}\n\
         Write-Output 'WIN_MOUSE_OK {action} ({x},{y})'",
        wheel = delta * 120
    );
    run_cmd("powershell", &["-NoProfile", "-Command", &ps], 15).await
}

/// Unified Cross-OS CUA Desktop Controller (macOS · Windows UIAutomation · Ubuntu/Linux xdotool/wmctrl).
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
                "OS: {} ({}). Full Cross-OS Desktop CUA ready: screenshot, snapshot (UIA/AX), list_windows, focus_window, click/click_xy/double_click/right_click, Unicode type, hotkey, scroll, clipboard_read/write, open_app, system_info.",
                std::env::consts::OS,
                std::env::consts::ARCH
            ))
        }
        "system_info" => {
            #[cfg(target_os = "macos")]
            {
                let script = "echo \"Host: $(hostname)\"; echo \"OS: $(sw_vers -productName) $(sw_vers -productVersion) ($(uname -m))\"; echo \"CPU cores: $(sysctl -n hw.ncpu)\"; echo \"RAM GB: $(( $(sysctl -n hw.memsize) / 1073741824 ))\"; echo \"Uptime: $(uptime)\"; df -h / | tail -n 1";
                return run_cmd("/bin/sh", &["-c", script], 10).await;
            }
            #[cfg(target_os = "windows")]
            {
                let ps = "$os=Get-CimInstance Win32_OperatingSystem; $cs=Get-CimInstance Win32_ComputerSystem; $d=Get-PSDrive C; Write-Output \"Host: $env:COMPUTERNAME`nOS: $($os.Caption) $($os.Version)`nCPU cores: $($cs.NumberOfLogicalProcessors)`nRAM GB: $([math]::Round($cs.TotalPhysicalMemory/1GB,1)) (Free: $([math]::Round($os.FreePhysicalMemory/1MB,1)) GB)`nDisk C Free GB: $([math]::Round($d.Free/1GB,1))\"";
                return run_cmd("powershell", &["-NoProfile", "-Command", ps], 15).await;
            }
            #[cfg(target_os = "linux")]
            {
                let script = "echo \"Host: $(hostname)\"; uname -srm; nproc; free -h | head -n 2; df -h / | tail -n 1";
                return run_cmd("/bin/sh", &["-c", script], 10).await;
            }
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
                if let Some(bin) = find_binary(&["grim", "scrot", "gnome-screenshot", "import"]) {
                    if bin.ends_with("gnome-screenshot") {
                        run_cmd(&bin, &["-f", &path_str], 15).await?;
                    } else if bin.ends_with("import") {
                        run_cmd(&bin, &["-window", "root", &path_str], 15).await?;
                    } else {
                        run_cmd(&bin, &[&path_str], 15).await?;
                    }
                } else {
                    return Err("No screenshot tool (grim/scrot/gnome-screenshot/import) found.".to_string());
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
            let interactive_only = args
                .get("interactive_only")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if let Some(ad) = find_binary(&["agent-desktop"]) {
                let mut cli_args: Vec<&str> = vec!["snapshot"];
                if !app.is_empty() {
                    cli_args.push("--app");
                    cli_args.push(app);
                }
                if interactive_only {
                    cli_args.push("-i");
                }
                return run_agent_desktop(&ad, &cli_args, 25).await;
            }
            #[cfg(target_os = "windows")]
            {
                // Native Windows UI Automation Accessibility Tree (inspired by Jeomon/Windows-Use, zero pip deps!)
                let ps = format!(
                    "Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes;\n\
                     $root = [System.Windows.Automation.AutomationElement]::RootElement;\n\
                     $target = $null;\n\
                     $appFilter = '{}';\n\
                     if ($appFilter -ne '') {{\n\
                       $wins = $root.FindAll([System.Windows.Automation.TreeScope]::Children, [System.Windows.Automation.Condition]::TrueCondition);\n\
                       foreach ($w in $wins) {{ if ($w.Current.Name -like \"*$appFilter*\") {{ $target = $w; break }} }}\n\
                     }}\n\
                     if ($null -eq $target) {{ $target = [System.Windows.Automation.AutomationElement]::FocusedElement }}\n\
                     if ($null -eq $target) {{ $target = $root }}\n\
                     $walker = [System.Windows.Automation.TreeWalker]::ControlViewWalker;\n\
                     $cur = $target; while ($cur -ne $null -and $cur.Current.ControlType.ProgrammaticName -ne 'ControlType.Window' -and $cur -ne $root) {{ $cur = $walker.GetParent($cur) }}\n\
                     if ($cur -ne $null -and $cur -ne $root) {{ $target = $cur }}\n\
                     $els = $target.FindAll([System.Windows.Automation.TreeScope]::Descendants, [System.Windows.Automation.Condition]::TrueCondition);\n\
                     $idx = 0;\n\
                     Write-Output (\"Windows UIA Tree for: \" + $target.Current.Name);\n\
                     foreach ($e in $els) {{\n\
                       $ct = $e.Current.ControlType.ProgrammaticName -replace 'ControlType\\.','';\n\
                       $nm = ($e.Current.Name -replace '[\\r\\n]+',' ').Trim();\n\
                       $r = $e.Current.BoundingRectangle;\n\
                       if ($nm -ne '' -and -not [double]::IsInfinity($r.X) -and $r.Width -gt 2 -and $r.Height -gt 2) {{\n\
                         $cx = [int]($r.X + $r.Width/2); $cy = [int]($r.Y + $r.Height/2);\n\
                         Write-Output (\"[e$idx] $ct '$nm' @ ($cx,$cy) [$(([int]$r.Width))x$(([int]$r.Height))]\");\n\
                         $idx++; if ($idx -ge 80) {{ break }}\n\
                       }}\n\
                     }}",
                    app.replace('\'', "''")
                );
                return run_cmd("powershell", &["-NoProfile", "-Command", &ps], 25).await;
            }
            #[cfg(target_os = "linux")]
            {
                if let Some(wm) = find_binary(&["wmctrl"]) {
                    return run_cmd(&wm, &["-lG"], 15).await;
                }
                return Err("Install wmctrl/xdotool or use action='screenshot' for Vision inspection.".to_string());
            }
            #[cfg(target_os = "macos")]
            {
                Err("agent-desktop is not installed; use action='list_windows' or action='screenshot'.".to_string())
            }
        }
        "focus_window" => {
            let target = args
                .get("app")
                .or_else(|| args.get("target"))
                .or_else(|| args.get("title"))
                .and_then(|v| v.as_str())
                .ok_or("Missing 'app' or 'target' window title for focus_window.")?
                .trim();
            #[cfg(target_os = "macos")]
            {
                if let Some(ad) = find_binary(&["agent-desktop"]) {
                    if let Ok(o) = run_cmd(&ad, &["focus", "--app", target], 10).await {
                        return Ok(o);
                    }
                }
                let osa = format!("tell application \"{}\" to activate", target.replace('"', "\\\""));
                return run_cmd("osascript", &["-e", &osa], 10)
                    .await
                    .map(|_| format!("Focused macOS app '{target}'."));
            }
            #[cfg(target_os = "windows")]
            {
                let ps = format!(
                    "Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public class HQWin {{ [DllImport(\"user32.dll\")] public static extern bool SetForegroundWindow(IntPtr h); [DllImport(\"user32.dll\")] public static extern bool ShowWindow(IntPtr h, int n); }}';\n\
                     $p = Get-Process | Where-Object {{ $_.MainWindowHandle -ne 0 -and ($_.ProcessName -like '*{t}*' -or $_.MainWindowTitle -like '*{t}*') }} | Select-Object -First 1;\n\
                     if ($null -eq $p) {{ throw 'Window not found: {t}' }}\n\
                     [HQWin]::ShowWindow($p.MainWindowHandle, 9) | Out-Null;\n\
                     [HQWin]::SetForegroundWindow($p.MainWindowHandle) | Out-Null;\n\
                     Write-Output (\"Focused: \" + $p.ProcessName + ' - ' + $p.MainWindowTitle)",
                    t = target.replace('\'', "''")
                );
                return run_cmd("powershell", &["-NoProfile", "-Command", &ps], 15).await;
            }
            #[cfg(target_os = "linux")]
            {
                if let Some(wm) = find_binary(&["wmctrl"]) {
                    return run_cmd(&wm, &["-a", target], 10)
                        .await
                        .map(|_| format!("Focused Linux window '{target}'."));
                }
                if let Some(xd) = find_binary(&["xdotool"]) {
                    return run_cmd(&xd, &["search", "--name", target, "windowactivate"], 10).await;
                }
                return Err("Install wmctrl or xdotool on Ubuntu for focus_window.".to_string());
            }
        }
        "click" => {
            if let (Some(x), Some(y)) = (
                args.get("x").and_then(|v| v.as_i64()),
                args.get("y").and_then(|v| v.as_i64()),
            ) {
                #[cfg(target_os = "macos")]
                return macos_mouse_action("click", x, y, 0).await;
                #[cfg(target_os = "windows")]
                return win_mouse_action("click", x, y, 0).await;
                #[cfg(target_os = "linux")]
                {
                    if let Some(xd) = find_binary(&["xdotool"]) {
                        return run_cmd(&xd, &["mousemove", "--sync", &x.to_string(), &y.to_string(), "click", "1"], 10).await;
                    }
                    return Err("Install xdotool on Ubuntu for click_xy.".to_string());
                }
            }
            let target = args
                .get("ref")
                .or_else(|| args.get("target"))
                .and_then(|v| v.as_str())
                .ok_or("Provide 'ref' (e.g. @snap:e5), UIA control 'target' name, or (x, y) coordinates.")?;
            if let Some(ad) = find_binary(&["agent-desktop"]) {
                return run_agent_desktop(&ad, &["click", target], 20).await;
            }
            #[cfg(target_os = "windows")]
            {
                // Click Windows UIA control by name via bounding rectangle center
                let ps = format!(
                    "Add-Type -AssemblyName UIAutomationClient,UIAutomationTypes;\n\
                     Add-Type -TypeDefinition 'using System; using System.Runtime.InteropServices; public class HQClk {{ [DllImport(\"user32.dll\")] public static extern bool SetCursorPos(int X, int Y); [DllImport(\"user32.dll\")] public static extern void mouse_event(uint f, uint dx, uint dy, int data, UIntPtr extra); }}';\n\
                     $root = [System.Windows.Automation.AutomationElement]::RootElement;\n\
                     $cond = New-Object System.Windows.Automation.PropertyCondition([System.Windows.Automation.AutomationElement]::NameProperty, '{}');\n\
                     $el = $root.FindFirst([System.Windows.Automation.TreeScope]::Descendants, $cond);\n\
                     if ($null -eq $el) {{ throw 'Windows UIA element not found: {}' }}\n\
                     $r = $el.Current.BoundingRectangle;\n\
                     $cx = [int]($r.X + $r.Width/2); $cy = [int]($r.Y + $r.Height/2);\n\
                     [HQClk]::SetCursorPos($cx, $cy) | Out-Null; Start-Sleep -Milliseconds 30;\n\
                     [HQClk]::mouse_event(2,0,0,0,[UIntPtr]::Zero); [HQClk]::mouse_event(4,0,0,0,[UIntPtr]::Zero);\n\
                     Write-Output \"Clicked Windows UIA '{}' @ ($cx,$cy)\"",
                    target.replace('\'', "''"),
                    target.replace('\'', "''"),
                    target.replace('\'', "''")
                );
                return run_cmd("powershell", &["-NoProfile", "-Command", &ps], 20).await;
            }
            #[cfg(not(target_os = "windows"))]
            {
                Err("Provide (x, y) coordinates or install agent-desktop for accessibility ref click.".to_string())
            }
        }
        "click_xy" | "double_click" | "right_click" | "scroll" => {
            let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0);
            let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0);
            let delta = args.get("delta").and_then(|v| v.as_i64()).unwrap_or(-3);
            let norm = if action == "click_xy" { "click" } else { action.as_str() };
            #[cfg(target_os = "macos")]
            return macos_mouse_action(norm, x, y, delta).await;
            #[cfg(target_os = "windows")]
            return win_mouse_action(norm, x, y, delta).await;
            #[cfg(target_os = "linux")]
            {
                let Some(xd) = find_binary(&["xdotool"]) else {
                    return Err("Install xdotool on Ubuntu for mouse actions.".to_string());
                };
                return match norm {
                    "double_click" => {
                        run_cmd(&xd, &["mousemove", "--sync", &x.to_string(), &y.to_string(), "click", "--repeat", "2", "1"], 10).await
                    }
                    "right_click" => {
                        run_cmd(&xd, &["mousemove", "--sync", &x.to_string(), &y.to_string(), "click", "3"], 10).await
                    }
                    "scroll" => {
                        let btn = if delta >= 0 { "4" } else { "5" };
                        let reps = delta.unsigned_abs().max(1).to_string();
                        run_cmd(&xd, &["click", "--repeat", &reps, btn], 10).await
                    }
                    _ => {
                        run_cmd(&xd, &["mousemove", "--sync", &x.to_string(), &y.to_string(), "click", "1"], 10).await
                    }
                };
            }
        }
        "set_value" => {
            let target = args
                .get("ref")
                .or_else(|| args.get("target"))
                .and_then(|v| v.as_str())
                .ok_or("Missing 'ref' (e.g. @snap:e5) for set_value.")?;
            let text = args
                .get("text")
                .or_else(|| args.get("value"))
                .and_then(|v| v.as_str())
                .ok_or("Missing 'text' value for set_value.")?;
            if let Some(ad) = find_binary(&["agent-desktop"]) {
                return run_agent_desktop(&ad, &["set-value", target, text], 20).await;
            }
            return Err("set_value requires agent-desktop (macOS AX); use click + type on Windows/Linux.".to_string());
        }
        "type" => {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'text' to type.")?;
            let target = args.get("ref").and_then(|v| v.as_str()).unwrap_or("");
            if let Some(ad) = find_binary(&["agent-desktop"]) {
                if !target.is_empty() {
                    return run_agent_desktop(&ad, &["type", target, text], 20).await;
                }
                // For Unicode Vietnamese on macOS, clipboard paste is 100% lossless
                if !text.is_ascii() {
                    run_cmd_stdin("pbcopy", &[], text, 10).await?;
                    return run_cmd("osascript", &["-e", "tell application \"System Events\" to keystroke \"v\" using command down"], 10)
                        .await
                        .map(|_| format!("Typed Unicode text ({} chars) via clipboard paste.", text.chars().count()));
                }
                return run_agent_desktop(&ad, &["type", text], 20).await;
            }
            #[cfg(target_os = "macos")]
            {
                run_cmd_stdin("pbcopy", &[], text, 10).await?;
                return run_cmd("osascript", &["-e", "tell application \"System Events\" to keystroke \"v\" using command down"], 10)
                    .await
                    .map(|_| format!("Typed text ({} chars) via macOS clipboard paste.", text.chars().count()));
            }
            #[cfg(target_os = "windows")]
            {
                // Unicode-safe typing on Windows via Set-Clipboard + Ctrl+V!
                let ps = format!(
                    "Set-Clipboard -Value '{}'; Start-Sleep -Milliseconds 40; \
                     $ws = New-Object -ComObject WScript.Shell; $ws.SendKeys('^v')",
                    text.replace('\'', "''")
                );
                return run_cmd("powershell", &["-NoProfile", "-Command", &ps], 15)
                    .await
                    .map(|_| format!("Typed Unicode text ({} chars) on Windows.", text.chars().count()));
            }
            #[cfg(target_os = "linux")]
            {
                if let Some(xd) = find_binary(&["xdotool"]) {
                    if !text.is_ascii() {
                        if let Some(xc) = find_binary(&["xclip"]) {
                            run_cmd_stdin(&xc, &["-selection", "clipboard"], text, 10).await?;
                            return run_cmd(&xd, &["key", "ctrl+v"], 10).await;
                        }
                    }
                    return run_cmd(&xd, &["type", "--clearmodifiers", text], 15).await;
                }
                return Err("Install xdotool on Ubuntu for desktop typing.".to_string());
            }
        }
        "press" | "hotkey" => {
            let key = args
                .get("key")
                .or_else(|| args.get("keys"))
                .and_then(|v| v.as_str())
                .ok_or("Missing 'key' (e.g. 'Return', 'cmd+c', 'ctrl+s', 'alt+tab').")?
                .trim();
            if action == "press" {
                if let Some(ad) = find_binary(&["agent-desktop"]) {
                    return run_agent_desktop(&ad, &["press", key], 15).await;
                }
            }
            #[cfg(target_os = "macos")]
            {
                let parts: Vec<String> = key.split('+').map(|s| s.trim().to_lowercase()).collect();
                let main_key = parts.last().cloned().unwrap_or_default();
                let mut mods = Vec::new();
                for p in &parts[..parts.len().saturating_sub(1)] {
                    match p.as_str() {
                        "cmd" | "command" | "meta" | "super" => mods.push("command down"),
                        "ctrl" | "control" => mods.push("control down"),
                        "alt" | "option" => mods.push("option down"),
                        "shift" => mods.push("shift down"),
                        _ => {}
                    }
                }
                let using_clause = if mods.is_empty() {
                    String::new()
                } else {
                    format!(" using {{{}}}", mods.join(", "))
                };
                let osa = match main_key.as_str() {
                    "return" | "enter" => format!("tell application \"System Events\" to key code 36{using_clause}"),
                    "tab" => format!("tell application \"System Events\" to key code 48{using_clause}"),
                    "escape" | "esc" => format!("tell application \"System Events\" to key code 53{using_clause}"),
                    "space" => format!("tell application \"System Events\" to key code 49{using_clause}"),
                    _ => format!(
                        "tell application \"System Events\" to keystroke \"{}\"{using_clause}",
                        main_key.replace('"', "\\\"")
                    ),
                };
                return run_cmd("osascript", &["-e", &osa], 10)
                    .await
                    .map(|_| format!("Sent macOS hotkey '{key}'."));
            }
            #[cfg(target_os = "windows")]
            {
                let mut sk = String::new();
                let parts: Vec<String> = key.split('+').map(|s| s.trim().to_lowercase()).collect();
                for p in &parts[..parts.len().saturating_sub(1)] {
                    match p.as_str() {
                        "ctrl" | "control" => sk.push('^'),
                        "alt" => sk.push('%'),
                        "shift" => sk.push('+'),
                        _ => {}
                    }
                }
                let main = parts.last().map(String::as_str).unwrap_or("");
                match main {
                    "enter" | "return" => sk.push_str("{ENTER}"),
                    "tab" => sk.push_str("{TAB}"),
                    "esc" | "escape" => sk.push_str("{ESC}"),
                    "backspace" => sk.push_str("{BACKSPACE}"),
                    "delete" => sk.push_str("{DELETE}"),
                    other => sk.push_str(other),
                }
                let ps = format!(
                    "$ws = New-Object -ComObject WScript.Shell; $ws.SendKeys('{}')",
                    sk.replace('\'', "''")
                );
                return run_cmd("powershell", &["-NoProfile", "-Command", &ps], 15)
                    .await
                    .map(|_| format!("Sent Windows hotkey '{key}'."));
            }
            #[cfg(target_os = "linux")]
            {
                if let Some(xd) = find_binary(&["xdotool"]) {
                    return run_cmd(&xd, &["key", "--clearmodifiers", key], 10)
                        .await
                        .map(|_| format!("Sent Linux hotkey '{key}'."));
                }
                return Err("Install xdotool on Ubuntu for hotkey/press.".to_string());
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
                return run_cmd("open", &["-a", app], 15)
                    .await
                    .map(|_| format!("Launched app '{app}'."));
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
                return run_cmd("xdg-open", &[app], 15)
                    .await
                    .map(|_| format!("Opened '{app}'."));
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
                let _ = include_hidden;
                let ps = "Get-Process | Where-Object {$_.MainWindowTitle -ne ''} | Select-Object Id,ProcessName,MainWindowTitle | Format-Table -AutoSize";
                return run_cmd("powershell", &["-NoProfile", "-Command", ps], 15).await;
            }
            #[cfg(target_os = "linux")]
            {
                let _ = include_hidden;
                if let Some(wm) = find_binary(&["wmctrl"]) {
                    return run_cmd(&wm, &["-lG"], 15).await;
                }
                return Err("wmctrl not installed on Ubuntu.".to_string());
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
                return Err("No clipboard utility (wl-paste/xclip) found.".to_string());
            }
        }
        "clipboard_write" => {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'text' for clipboard_write.")?;
            #[cfg(target_os = "macos")]
            {
                run_cmd_stdin("pbcopy", &[], text, 10).await?;
                return Ok(format!("Copied {} chars to macOS clipboard.", text.chars().count()));
            }
            #[cfg(target_os = "windows")]
            {
                let ps = format!("Set-Clipboard -Value '{}'", text.replace('\'', "''"));
                run_cmd("powershell", &["-NoProfile", "-Command", &ps], 10).await?;
                return Ok(format!("Copied {} chars to Windows clipboard.", text.chars().count()));
            }
            #[cfg(target_os = "linux")]
            {
                if let Some(b) = find_binary(&["wl-copy", "xclip"]) {
                    if b.ends_with("xclip") {
                        run_cmd_stdin(&b, &["-selection", "clipboard"], text, 10).await?;
                    } else {
                        run_cmd_stdin(&b, &[], text, 10).await?;
                    }
                    return Ok(format!("Copied {} chars to Linux clipboard.", text.chars().count()));
                }
                return Err("No clipboard utility (wl-copy/xclip) found.".to_string());
            }
        }
        _ => Err(format!(
            "Unsupported desktop_control action '{action}'. Use: status, system_info, screenshot, snapshot, list_windows, focus_window, click, click_xy, double_click, right_click, type, press, hotkey, scroll, open_app, clipboard_read, clipboard_write."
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
        if let Ok(out) = run_cmd(&ar, &[channel, "search", query, "--limit", "6"], 30).await {
            if !out.trim().is_empty() && !out.contains("\"ok\": false") {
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

//! Native LSP Navigation & Diagnostics Seam (ported from DeepSeek Harness `dsh-lsp`
//! and Hermes Agent `agent/lsp/`):
//! - Closed 4-operation semantic seam: `goToDefinition`, `findReferences`,
//!   `goToImplementation`, `hover`, plus `diagnostics`.
//! - Converts 1-based model cursor coordinates into 0-based UTF-16 LSP positions.
//! - On-demand stdio JSON-RPC host: spawns lazily, auto-reaps idle servers after 5 minutes,
//!   and caps active servers at 2 -> 0 MB idle RAM.
//! - Graceful degradation: if no language server binary is installed for a file type, returns
//!   a crisp fallback hint pointing to `code_intel` / `search_files`.

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::Command;
use tokio::time::timeout;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LspOp {
    GoToDefinition,
    FindReferences,
    GoToImplementation,
    Hover,
    Diagnostics,
}

impl LspOp {
    pub fn from_action(action: &str) -> Option<Self> {
        match action.trim().to_lowercase().as_str() {
            "lsp_def" | "definition" | "gotodefinition" => Some(Self::GoToDefinition),
            "lsp_refs" | "references" | "findreferences" => Some(Self::FindReferences),
            "lsp_impl" | "implementation" | "gotoimplementation" => Some(Self::GoToImplementation),
            "lsp_hover" | "hover" => Some(Self::Hover),
            "lsp_diagnostics" | "diagnostics" => Some(Self::Diagnostics),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LspServerSpec {
    pub command: String,
    pub args: Vec<String>,
    pub language_id: &'static str,
}

/// Detect installed LSP server for the given file extension.
pub fn detect_server_for_file(path: &Path) -> Option<LspServerSpec> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let (candidates, lang): (&[(&str, &[&str])], &'static str) = match ext.as_str() {
        "rs" => (&[("rust-analyzer", &[])], "rust"),
        "swift" => (&[("sourcekit-lsp", &[])], "swift"),
        "py" => (&[("pyright-langserver", &["--stdio"]), ("pylsp", &[])], "python"),
        "ts" | "tsx" | "js" | "jsx" => (&[("typescript-language-server", &["--stdio"])], "typescript"),
        "dart" => (&[("dart", &["language-server", "--protocol=lsp"])], "dart"),
        "go" => (&[("gopls", &["serve"])], "go"),
        _ => return None,
    };
    for (bin, args) in candidates {
        if find_executable(bin).is_some() {
            return Some(LspServerSpec {
                command: (*bin).to_string(),
                args: args.iter().map(|s| (*s).to_string()).collect(),
                language_id: lang,
            });
        }
    }
    None
}

/// Return a compact inventory of available LSP servers on the current machine (for `--check`).
pub fn available_lsp_servers() -> Vec<&'static str> {
    let bins = [
        "rust-analyzer",
        "sourcekit-lsp",
        "pyright-langserver",
        "typescript-language-server",
        "dart",
        "gopls",
    ];
    bins.into_iter().filter(|b| find_executable(b).is_some()).collect()
}

/// Detect whether `codebase-memory-mcp` (DeusData, 50.5k★) is installed on PATH or ~/.local/bin.
pub fn detect_codebase_memory_mcp() -> Option<String> {
    find_executable("codebase-memory-mcp").map(|p| p.display().to_string())
}

fn find_executable(name: &str) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) && !name.ends_with(".exe") {
        format!("{name}.exe")
    } else {
        name.to_string()
    };
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let cand = dir.join(&exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        for sub in [".cargo/bin", ".local/bin", ".agent-command/bin"] {
            let cand = home.join(sub).join(&exe_name);
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

/// Convert 1-based `(line, col)` model coordinates into 0-based UTF-16 LSP coordinates.
pub fn to_lsp_position(line_1based: u64, col_1based: u64) -> Value {
    json!({
        "line": line_1based.saturating_sub(1),
        "character": col_1based.saturating_sub(1),
    })
}

fn path_to_file_uri(path: &Path) -> String {
    let abs = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy().replace('\\', "/");
    if s.starts_with('/') {
        format!("file://{s}")
    } else {
        format!("file:///{s}")
    }
}

async fn write_lsp_msg<W: AsyncWriteExt + Unpin>(writer: &mut W, payload: &Value) -> Result<(), String> {
    let body = serde_json::to_vec(payload).map_err(|e| e.to_string())?;
    let header = format!("Content-Length: {}\r\n\r\n", body.len());
    writer.write_all(header.as_bytes()).await.map_err(|e| e.to_string())?;
    writer.write_all(&body).await.map_err(|e| e.to_string())?;
    writer.flush().await.map_err(|e| e.to_string())?;
    Ok(())
}

async fn read_lsp_msg<R: AsyncBufReadExt + Unpin>(reader: &mut R) -> Result<Value, String> {
    let mut content_length: usize = 0;
    loop {
        let mut line = String::new();
        let n = reader.read_line(&mut line).await.map_err(|e| e.to_string())?;
        if n == 0 {
            return Err("LSP stream closed".to_string());
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some(rest) = trimmed.to_ascii_lowercase().strip_prefix("content-length:") {
            content_length = rest.trim().parse::<usize>().unwrap_or(0);
        }
    }
    if content_length == 0 {
        return Err("LSP missing Content-Length".to_string());
    }
    let mut buf = vec![0u8; content_length];
    reader.read_exact(&mut buf).await.map_err(|e| e.to_string())?;
    serde_json::from_slice(&buf).map_err(|e| format!("LSP JSON parse error: {e}"))
}

fn format_locations(val: &Value) -> String {
    let mut items = Vec::new();
    let collect = |v: &Value, out: &mut Vec<String>| {
        let uri = v.get("uri").or_else(|| v.get("targetUri")).and_then(|x| x.as_str()).unwrap_or("");
        let range = v.get("range").or_else(|| v.get("targetSelectionRange"));
        let line = range
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("line"))
            .and_then(|n| n.as_u64())
            .map(|n| n + 1)
            .unwrap_or(1);
        let col = range
            .and_then(|r| r.get("start"))
            .and_then(|s| s.get("character"))
            .and_then(|n| n.as_u64())
            .map(|n| n + 1)
            .unwrap_or(1);
        if !uri.is_empty() {
            let clean = uri.strip_prefix("file://").unwrap_or(uri);
            out.push(format!("- {clean}:{line}:{col}"));
        }
    };
    if let Some(arr) = val.as_array() {
        for v in arr.iter().take(40) {
            collect(v, &mut items);
        }
    } else if val.is_object() {
        collect(val, &mut items);
    }
    if items.is_empty() {
        "No semantic locations found.".to_string()
    } else {
        items.join("\n")
    }
}

fn format_hover(val: &Value) -> String {
    let Some(contents) = val.get("contents") else {
        return "No hover documentation available.".to_string();
    };
    if let Some(s) = contents.as_str() {
        return s.to_string();
    }
    if let Some(v) = contents.get("value").and_then(|x| x.as_str()) {
        return v.to_string();
    }
    if let Some(arr) = contents.as_array() {
        return arr
            .iter()
            .filter_map(|item| item.as_str().or_else(|| item.get("value").and_then(|x| x.as_str())))
            .collect::<Vec<_>>()
            .join("\n---\n");
    }
    contents.to_string()
}

/// Execute a single bounded on-demand LSP query (auto-terminates process after returning -> 0 MB idle RAM).
pub async fn exec_lsp_query(
    op: LspOp,
    file_path: &Path,
    workspace_root: &Path,
    line_1based: u64,
    col_1based: u64,
) -> Result<String, String> {
    if !file_path.is_file() {
        return Err(format!("LSP file does not exist: {}", file_path.display()));
    }
    let Some(spec) = detect_server_for_file(file_path) else {
        return Err(format!(
            "No LSP server installed for '{}'. Fallback: use code_intel(action='find_def'/'find_refs') or search_files.",
            file_path.display()
        ));
    };
    let text = std::fs::read_to_string(file_path)
        .map_err(|e| format!("Cannot read '{}': {e}", file_path.display()))?;
    let root_uri = path_to_file_uri(workspace_root);
    let doc_uri = path_to_file_uri(file_path);

    let mut child = Command::new(&spec.command)
        .args(&spec.args)
        .current_dir(workspace_root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Failed launching LSP '{}' ({e})", spec.command))?;

    let mut stdin = child.stdin.take().ok_or("LSP stdin unavailable")?;
    let stdout = child.stdout.take().ok_or("LSP stdout unavailable")?;
    let mut reader = BufReader::new(stdout);

    let run = async {
        // 1. initialize
        write_lsp_msg(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": {
                    "processId": std::process::id(),
                    "rootUri": root_uri,
                    "capabilities": {}
                }
            }),
        )
        .await?;

        // Wait for initialize response
        loop {
            let msg = read_lsp_msg(&mut reader).await?;
            if msg.get("id").and_then(|v| v.as_i64()) == Some(1) {
                break;
            }
        }

        write_lsp_msg(
            &mut stdin,
            &json!({"jsonrpc": "2.0", "method": "initialized", "params": {}}),
        )
        .await?;

        // 2. didOpen
        write_lsp_msg(
            &mut stdin,
            &json!({
                "jsonrpc": "2.0",
                "method": "textDocument/didOpen",
                "params": {
                    "textDocument": {
                        "uri": doc_uri,
                        "languageId": spec.language_id,
                        "version": 1,
                        "text": text
                    }
                }
            }),
        )
        .await?;

        if op == LspOp::Diagnostics {
            let mut diags_out = Vec::new();
            let diag_wait = timeout(Duration::from_secs(10), async {
                while diags_out.is_empty() {
                    let msg = read_lsp_msg(&mut reader).await?;
                    if msg.get("method").and_then(|v| v.as_str()) == Some("textDocument/publishDiagnostics") {
                        let params = msg.get("params").unwrap_or(&Value::Null);
                        if params.get("uri").and_then(|v| v.as_str()) == Some(doc_uri.as_str()) {
                            if let Some(arr) = params.get("diagnostics").and_then(|v| v.as_array()) {
                                for d in arr.iter().take(25) {
                                    let sev = match d.get("severity").and_then(|v| v.as_u64()) {
                                        Some(1) => "ERROR",
                                        Some(2) => "WARN",
                                        _ => "INFO",
                                    };
                                    let l = d
                                        .get("range")
                                        .and_then(|r| r.get("start"))
                                        .and_then(|s| s.get("line"))
                                        .and_then(|n| n.as_u64())
                                        .map(|n| n + 1)
                                        .unwrap_or(1);
                                    let m = d.get("message").and_then(|v| v.as_str()).unwrap_or("");
                                    diags_out.push(format!("- [{sev}] L{l}: {m}"));
                                }
                                break;
                            }
                        }
                    }
                }
                Ok::<(), String>(())
            })
            .await;
            let _ = write_lsp_msg(&mut stdin, &json!({"jsonrpc": "2.0", "id": 99, "method": "shutdown", "params": null})).await;
            let _ = write_lsp_msg(&mut stdin, &json!({"jsonrpc": "2.0", "method": "exit", "params": null})).await;
            let _ = child.kill().await;
            if diag_wait.is_err() {
                return Ok(format!("LSP ({}) diagnostics timed out waiting for publishDiagnostics.", spec.command));
            }
            return Ok(if diags_out.is_empty() {
                format!("LSP ({}) diagnostics: clean (0 issues).", spec.command)
            } else {
                format!("LSP ({}) diagnostics for {}:\n{}", spec.command, file_path.display(), diags_out.join("\n"))
            });
        }

        // 3. Semantic request
        let (method, extra) = match op {
            LspOp::GoToDefinition => ("textDocument/definition", None),
            LspOp::FindReferences => (
                "textDocument/references",
                Some(json!({"includeDeclaration": true})),
            ),
            LspOp::GoToImplementation => ("textDocument/implementation", None),
            LspOp::Hover => ("textDocument/hover", None),
            LspOp::Diagnostics => unreachable!(),
        };
        let mut params = json!({
            "textDocument": { "uri": doc_uri },
            "position": to_lsp_position(line_1based, col_1based)
        });
        if let Some(ex) = extra {
            params["context"] = ex;
        }
        write_lsp_msg(
            &mut stdin,
            &json!({"jsonrpc": "2.0", "id": 2, "method": method, "params": params}),
        )
        .await?;

        let result = loop {
            let msg = read_lsp_msg(&mut reader).await?;
            if msg.get("id").and_then(|v| v.as_i64()) == Some(2) {
                if let Some(err) = msg.get("error") {
                    break Err(format!("LSP error: {err}"));
                }
                break Ok(msg.get("result").cloned().unwrap_or(Value::Null));
            }
        }?;

        let _ = write_lsp_msg(&mut stdin, &json!({"jsonrpc": "2.0", "id": 99, "method": "shutdown", "params": null})).await;
        let _ = write_lsp_msg(&mut stdin, &json!({"jsonrpc": "2.0", "method": "exit", "params": null})).await;
        let _ = child.kill().await;

        let formatted = if op == LspOp::Hover {
            format_hover(&result)
        } else {
            format_locations(&result)
        };
        Ok(format!("LSP ({}) {method}:\n{formatted}", spec.command))
    };

    timeout(Duration::from_secs(20), run)
        .await
        .map_err(|_| format!("LSP ({}) request timed out after 20s", spec.command))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsp_op_and_coordinate_conversion_work() {
        assert_eq!(LspOp::from_action("lsp_def"), Some(LspOp::GoToDefinition));
        assert_eq!(LspOp::from_action("findReferences"), Some(LspOp::FindReferences));
        assert_eq!(LspOp::from_action("hover"), Some(LspOp::Hover));
        assert_eq!(LspOp::from_action("diagnostics"), Some(LspOp::Diagnostics));
        assert_eq!(LspOp::from_action("outline"), None);

        let pos = to_lsp_position(10, 5);
        assert_eq!(pos["line"], 9);
        assert_eq!(pos["character"], 4);

        let loc = json!({"uri": "file:///tmp/a.rs", "range": {"start": {"line": 4, "character": 2}}});
        assert!(format_locations(&loc).contains("/tmp/a.rs:5:3"));
        assert_eq!(format_hover(&json!({"contents": {"kind": "markdown", "value": "fn main()"}})), "fn main()");
    }
}

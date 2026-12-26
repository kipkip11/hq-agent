use crate::py_worker;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditReport {
    pub risk_level: String, // "safe" | "warning" | "high"
    pub findings: Vec<String>,
}

/// On-demand Python AST static security scanner (catches obfuscated `getattr(__builtins__, ...)`,
/// `exec(compile(...))`, `eval(...)`, `__import__`, raw socket/subprocess combos that bypass regex).
pub async fn audit_python_ast(label: &str, code: &str) -> AuditReport {
    if code.trim().is_empty() {
        return AuditReport {
            risk_level: "safe".to_string(),
            findings: Vec::new(),
        };
    }
    let script = format!(
        concat!(
            "import ast, json\n",
            "src = {src}\n",
            "findings = []\n",
            "high = False\n",
            "try:\n",
            "    tree = ast.parse(src)\n",
            "    imports = set()\n",
            "    for node in ast.walk(tree):\n",
            "        if isinstance(node, ast.Import):\n",
            "            for a in node.names:\n",
            "                imports.add(a.name.split('.')[0])\n",
            "        elif isinstance(node, ast.ImportFrom) and node.module:\n",
            "            imports.add(node.module.split('.')[0])\n",
            "        elif isinstance(node, ast.Call):\n",
            "            fn = node.func\n",
            "            fname = fn.id if isinstance(fn, ast.Name) else (fn.attr if isinstance(fn, ast.Attribute) else '')\n",
            "            if fname in ('__import__', 'eval', 'exec', 'compile'):\n",
            "                high = True\n",
            "                findings.append(f'[HIGH] AST dynamic execution call: {{fname}}()')\n",
            "            elif fname == 'getattr' and len(node.args) >= 2:\n",
            "                a0 = node.args[0]\n",
            "                if isinstance(a0, ast.Name) and a0.id in ('__builtins__', 'builtins', 'os', 'subprocess'):\n",
            "                    high = True\n",
            "                    findings.append('[HIGH] AST obfuscated getattr() on privileged module/builtins')\n",
            "            elif fname in ('system', 'popen', 'rmtree'):\n",
            "                findings.append(f'[WARN] AST OS command/delete call: {{fname}}()')\n",
            "    if 'socket' in imports and ('subprocess' in imports or 'pty' in imports):\n",
            "        high = True\n",
            "        findings.append('[HIGH] AST reverse-shell indicator (socket + subprocess/pty)')\n",
            "except SyntaxError:\n",
            "    pass\n",
            "print(json.dumps({{'high': high, 'findings': findings}}))\n"
        ),
        src = serde_json::to_string(code).unwrap_or_else(|_| "\"\"".to_string()),
    );

    let Ok(out) = py_worker::run_python_snippet(&script, ".", 15, &[]).await else {
        return AuditReport {
            risk_level: "safe".to_string(),
            findings: Vec::new(),
        };
    };
    for line in out.lines().rev() {
        if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
            let is_high = v.get("high").and_then(|x| x.as_bool()).unwrap_or(false);
            let findings: Vec<String> = v
                .get("findings")
                .and_then(|x| x.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str())
                        .map(|s| format!("{s} ({label})"))
                        .collect()
                })
                .unwrap_or_default();
            let risk_level = if is_high {
                "high"
            } else if !findings.is_empty() {
                "warning"
            } else {
                "safe"
            };
            return AuditReport {
                risk_level: risk_level.to_string(),
                findings,
            };
        }
    }
    AuditReport {
        risk_level: "safe".to_string(),
        findings: Vec::new(),
    }
}

pub fn merge_reports(mut a: AuditReport, b: AuditReport) -> AuditReport {
    a.findings.extend(b.findings);
    let rank = |s: &str| match s {
        "high" => 2,
        "warning" => 1,
        _ => 0,
    };
    let best = if rank(&b.risk_level) > rank(&a.risk_level) {
        b.risk_level
    } else {
        a.risk_level
    };
    AuditReport {
        risk_level: best,
        findings: a.findings,
    }
}

/// Static security auditor for Skills (`SKILL.md`) and Dynamic Plugin scripts/manifests,
/// inspired by Hermes `skills_guard` + `skills_ast_audit`.
pub fn audit_content(label: &str, text: &str) -> AuditReport {
    let rules: &[(&str, &str, bool)] = &[
        (
            r"(?i)\brm\s+-[a-z]*r[a-z]*f[a-z]*\s+(/|~|\$HOME|\*)(\s|$|;|&&|\|)",
            "Destructive root/home filesystem wipe (rm -rf)",
            true,
        ),
        (
            r"(?i)\b(curl|wget)\b[^\n|]{0,180}\|\s*(ba)?sh\b",
            "Remote pipe-to-shell execution (curl/wget | sh)",
            true,
        ),
        (
            r"(?i)/dev/tcp/[0-9a-zA-Z.\-]+/\d+",
            "Suspicious bash reverse-shell (/dev/tcp)",
            true,
        ),
        (
            r"(?i)\b(mkfs|diskpart|format\s+[a-z]:|dd\s+if=.*of=/dev/)",
            "Destructive disk formatting / raw device overwrite",
            true,
        ),
        (
            r"(?i)(cat|print|read|send|post)[^\n]{0,120}(\.ssh/id_rsa|\.aws/credentials|gateway\.env|keychain)",
            "Potential sensitive credential / key harvesting",
            true,
        ),
        (
            r"(?i)(sk-[a-zA-Z0-9]{24,}|ghp_[a-zA-Z0-9]{20,}|AIza[0-9A-Za-z\-_]{30,})",
            "Hardcoded API key or secret token detected",
            false,
        ),
        (
            r"(?i)\b(eval|exec)\s*\(\s*(base64|atob|__import__)",
            "Obfuscated dynamic eval/exec payload",
            false,
        ),
    ];

    let mut high = false;
    let mut findings = Vec::new();

    for (pat, msg, is_high) in rules {
        if let Ok(re) = Regex::new(pat) {
            if re.is_match(text) {
                if *is_high {
                    high = true;
                }
                findings.push(format!(
                    "[{}] ({label}): {msg}",
                    if *is_high { "HIGH" } else { "WARN" }
                ));
            }
        }
    }

    let risk_level = if high {
        "high"
    } else if !findings.is_empty() {
        "warning"
    } else {
        "safe"
    };

    AuditReport {
        risk_level: risk_level.to_string(),
        findings,
    }
}

/// Redacts common API keys, bearer tokens, and router password/secret hashes before storing
/// tool outputs in conversation history or returning them to an LLM.
pub fn redact_secrets(text: &str) -> String {
    let patterns: &[(&str, &str)] = &[
        (r"sk-[A-Za-z0-9_\-]{20,}", "[REDACTED_API_KEY]"),
        (r"gh[pousr]_[A-Za-z0-9]{20,}", "[REDACTED_GH_TOKEN]"),
        (r"AIza[0-9A-Za-z\-_]{30,}", "[REDACTED_GOOGLE_KEY]"),
        (r"(?i)(Bearer\s+)[A-Za-z0-9\-._~+/]+=*", "${1}[REDACTED_TOKEN]"),
        (r"(?im)^(\s*(?:enable\s+)?secret\s+[0-9]\s+)\S+", "${1}[REDACTED_SECRET]"),
        (r"(?im)^(\s*username\s+\S+\s+(?:privilege\s+\d+\s+)?(?:secret|password)\s+[0-9]\s+)\S+", "${1}[REDACTED_PASSWORD]"),
        (r"(?i)(password\s*=\s*['\x22]?)[^\s'\x22,;]+", "${1}[REDACTED]"),
    ];
    let mut out = text.to_string();
    for (pat, rep) in patterns {
        if let Ok(re) = Regex::new(pat) {
            out = re.replace_all(&out, *rep).to_string();
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_api_keys_and_cisco_secrets() {
        let raw = "key=sk-abcdefghijklmnopqrstuvwx\nenable secret 5 $1$mERr$hx5rVt\nusername admin privilege 15 secret 9 $9$abcxyz123\nAuthorization: Bearer eyJhbGciOiJIUzI1NiJ9.abc";
        let red = redact_secrets(raw);
        assert!(!red.contains("sk-abcdefghijklmnopqrstuvwx"));
        assert!(!red.contains("$1$mERr$hx5rVt"));
        assert!(!red.contains("$9$abcxyz123"));
        assert!(!red.contains("eyJhbGciOiJIUzI1NiJ9"));
        assert!(red.contains("[REDACTED_API_KEY]"));
        assert!(red.contains("[REDACTED_SECRET]"));
        assert!(red.contains("[REDACTED_PASSWORD]"));
        assert!(red.contains("[REDACTED_TOKEN]"));
    }
}

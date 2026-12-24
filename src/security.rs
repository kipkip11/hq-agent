use regex::Regex;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditReport {
    pub risk_level: String, // "safe" | "warning" | "high"
    pub findings: Vec<String>,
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

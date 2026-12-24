mod acp;
mod config;
mod mcp;
mod providers;
mod storage;
mod tools;

use crate::acp::AcpServer;
use crate::config::HqAgentConfig;
use crate::storage::Storage;
use serde_json::json;

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();

    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("hq-agent {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if args.iter().any(|a| a == "--init-config") {
        let cfg = HqAgentConfig::load_or_create();
        println!(
            "{}",
            json!({
                "ok": true,
                "config_path": config::config_path().display().to_string(),
                "active_provider_id": cfg.active_provider_id,
                "active_model": cfg.active_model,
                "providers": cfg.providers.len(),
            })
        );
        return;
    }

    if args.iter().any(|a| a == "--check") {
        let cfg = HqAgentConfig::load_or_create();
        let db = config::db_path();
        let db_ok = Storage::open(&db).is_ok();
        let resolved = cfg.resolve_provider_and_model(None);
        println!(
            "{}",
            json!({
                "ok": db_ok,
                "name": "hq-agent",
                "version": env!("CARGO_PKG_VERSION"),
                "os": std::env::consts::OS,
                "arch": std::env::consts::ARCH,
                "config_path": config::config_path().display().to_string(),
                "db_path": db.display().to_string(),
                "providers_count": cfg.providers.len(),
                "active_provider": resolved.as_ref().map(|(p, _)| p.id.clone()),
                "active_model": resolved.as_ref().map(|(_, m)| m.clone()),
                "mcp_servers_count": cfg.mcp_servers.len(),
            })
        );
        return;
    }

    if args.iter().any(|a| a == "--list-models") {
        let cfg = HqAgentConfig::load_or_create();
        let client = match providers::build_http_client() {
            Ok(c) => c,
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        };
        let mut out = Vec::new();
        for p in &cfg.providers {
            if !p.enabled {
                continue;
            }
            let models = providers::fetch_models(&client, p)
                .await
                .unwrap_or_else(|_| p.models.clone());
            out.push(json!({
                "provider_id": p.id,
                "provider_name": p.name,
                "models": models,
            }));
        }
        println!("{}", serde_json::to_string_pretty(&out).unwrap_or_default());
        return;
    }

    // Default mode (and `--acp`): run ACP v1 JSON-RPC 2.0 stdio server
    let _ = HqAgentConfig::load_or_create();
    let db_path = config::db_path();
    let storage = match Storage::open(&db_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("hq-agent failed opening sqlite db at {}: {e}", db_path.display());
            std::process::exit(1);
        }
    };

    let (server, stdout_rx) = match AcpServer::new(storage) {
        Ok(pair) => pair,
        Err(e) => {
            eprintln!("hq-agent failed initializing ACP server: {e}");
            std::process::exit(1);
        }
    };

    server.run_stdio(stdout_rx).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ProviderConfig, ProviderKind};
    use std::collections::HashMap;
    use tempfile_like::TempFileGuard;

    mod tempfile_like {
        use std::path::PathBuf;
        use uuid::Uuid;

        pub struct TempFileGuard(pub PathBuf);
        impl TempFileGuard {
            pub fn new(suffix: &str) -> Self {
                let p = std::env::temp_dir().join(format!("hq_agent_test_{}_{}", Uuid::new_v4().simple(), suffix));
                Self(p)
            }
        }
        impl Drop for TempFileGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
                let _ = std::fs::remove_file(format!("{}-wal", self.0.display()));
                let _ = std::fs::remove_file(format!("{}-shm", self.0.display()));
            }
        }
    }

    #[test]
    fn test_storage_sessions_messages_and_memory() {
        let tmp = TempFileGuard::new("db.sqlite");
        let st = Storage::open(&tmp.0).expect("open db");
        let rec = st
            .upsert_session("hq_s1", "Test Session", "/tmp", Some("p1::m1"))
            .expect("upsert");
        assert_eq!(rec.session_id, "hq_s1");
        assert_eq!(rec.title, "Test Session");

        st.append_message("hq_s1", "user", "hello rust", None, None, None, None)
            .expect("append user");
        st.append_message("hq_s1", "assistant", "hi there", Some("thinking"), None, None, None)
            .expect("append assistant");

        let msgs = st.get_messages("hq_s1", 50).expect("get msgs");
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0].role, "user");
        assert_eq!(msgs[1].thought.as_deref(), Some("thinking"));

        st.memory_write("deploy.url", "https://update.hoangquoc.click")
            .expect("mem write");
        let mems = st.memory_read(Some("deploy")).expect("mem read");
        assert_eq!(mems.len(), 1);
        assert_eq!(mems[0].1, "https://update.hoangquoc.click");
    }

    #[test]
    fn test_config_provider_resolution() {
        let cfg = HqAgentConfig {
            active_provider_id: "p2".to_string(),
            active_model: "p2::deepseek-chat".to_string(),
            providers: vec![
                ProviderConfig {
                    id: "p1".to_string(),
                    name: "Custom Proxy".to_string(),
                    kind: ProviderKind::OpenaiCompat,
                    base_url: "https://toke.hoangquoc.click/v1".to_string(),
                    api_key: "sk-test".to_string(),
                    default_model: "claude-sonnet-4".to_string(),
                    models: vec!["claude-sonnet-4".to_string(), "gpt-4.1".to_string()],
                    headers: HashMap::new(),
                    enabled: true,
                },
                ProviderConfig {
                    id: "p2".to_string(),
                    name: "DeepSeek".to_string(),
                    kind: ProviderKind::OpenaiCompat,
                    base_url: "https://api.deepseek.com/v1".to_string(),
                    api_key: "sk-ds".to_string(),
                    default_model: "deepseek-chat".to_string(),
                    models: vec!["deepseek-chat".to_string()],
                    headers: HashMap::new(),
                    enabled: true,
                },
            ],
            ..HqAgentConfig::default()
        };

        let (p, m) = cfg
            .resolve_provider_and_model(Some("p1::gpt-4.1"))
            .expect("resolve composite");
        assert_eq!(p.id, "p1");
        assert_eq!(m, "gpt-4.1");

        let (p2, m2) = cfg.resolve_provider_and_model(None).expect("resolve default");
        assert_eq!(p2.id, "p2");
        assert_eq!(m2, "deepseek-chat");
    }
}

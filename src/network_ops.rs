use crate::config::state_dir;
use crate::py_worker;
use crate::security;
use crate::tools::truncate_chars;
use chrono::Utc;
use serde_json::{json, Value};
use std::fs;
use std::net::{Ipv4Addr, ToSocketAddrs};
use std::path::PathBuf;
use std::time::Instant;
use tokio::net::TcpStream;
use tokio::time::{timeout, Duration};

fn backups_dir() -> PathBuf {
    let d = state_dir().join("net_backups");
    let _ = fs::create_dir_all(&d);
    d
}

fn sanitize_host(host: &str) -> String {
    host.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' })
        .collect()
}

fn is_dangerous_net_command(cmd: &str) -> bool {
    let low = cmd.to_lowercase();
    const DANGER: &[&str] = &[
        "write erase",
        "erase startup-config",
        "erase nvram",
        "system reset-configuration",
        "factory-reset",
        "format flash",
        "delete flash",
        "reload",
        "reboot",
        "shutdown -h",
        "poweroff",
        "init 0",
        "rm -rf",
        "execute factoryreset",
        "request system zeroize",
    ];
    DANGER.iter().any(|p| low.contains(p))
}

fn default_backup_cmd(device_type: &str) -> &'static str {
    let d = device_type.to_lowercase();
    if d.contains("mikrotik") || d.contains("routeros") {
        "/export terse"
    } else if d.contains("juniper") || d.contains("junos") {
        "show configuration | display set"
    } else if d.contains("huawei") || d.contains("vrp") || d.contains("hp_comware") {
        "display current-configuration"
    } else if d.contains("fortinet") || d.contains("fortigate") {
        "show full-configuration"
    } else if d.contains("linux") || d.contains("openwrt") {
        "uci show 2>/dev/null || (ip a; echo '---'; ip route)"
    } else {
        "show running-config"
    }
}

fn compute_ipv4_subnet(cidr: &str) -> Result<String, String> {
    let (ip_str, prefix_str) = cidr
        .trim()
        .split_once('/')
        .ok_or("Provide CIDR notation, e.g. '192.168.10.0/24'.")?;
    let ip: Ipv4Addr = ip_str
        .trim()
        .parse()
        .map_err(|_| format!("Invalid IPv4 address: '{ip_str}'"))?;
    let prefix: u32 = prefix_str
        .trim()
        .parse()
        .map_err(|_| format!("Invalid prefix length: '{prefix_str}'"))?;
    if prefix > 32 {
        return Err("IPv4 prefix must be 0..=32.".to_string());
    }
    let ip_u = u32::from(ip);
    let mask_u = if prefix == 0 { 0u32 } else { !0u32 << (32 - prefix) };
    let net_u = ip_u & mask_u;
    let bcast_u = net_u | !mask_u;
    let total_addrs = 1u64 << (32 - prefix);
    let (first_host, last_host, usable) = match prefix {
        32 => (Ipv4Addr::from(net_u), Ipv4Addr::from(net_u), 1u64),
        31 => (Ipv4Addr::from(net_u), Ipv4Addr::from(bcast_u), 2u64),
        _ => (
            Ipv4Addr::from(net_u + 1),
            Ipv4Addr::from(bcast_u - 1),
            total_addrs.saturating_sub(2),
        ),
    };
    let wildcard = Ipv4Addr::from(!mask_u);
    Ok(format!(
        "CIDR: {ip}/{prefix}\n- Network:   {}\n- Netmask:   {}\n- Wildcard:  {wildcard}\n- Broadcast: {}\n- First IP:  {first_host}\n- Last IP:   {last_host}\n- Usable:    {usable} (total {total_addrs})",
        Ipv4Addr::from(net_u),
        Ipv4Addr::from(mask_u),
        Ipv4Addr::from(bcast_u),
    ))
}

fn resolve_secret(args: &Value, direct_key: &str, env_key: &str) -> String {
    if let Some(var_name) = args.get(env_key).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(val) = std::env::var(var_name) {
            if !val.is_empty() {
                return val;
            }
        }
    }
    args.get(direct_key)
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn write_backup_file(host: &str, device_type: &str, content: &str) -> Result<PathBuf, String> {
    let dir = backups_dir().join(sanitize_host(host));
    fs::create_dir_all(&dir).map_err(|e| format!("Failed creating backup dir: {e}"))?;
    let stamp = Utc::now().format("%Y%m%d_%H%M%S");
    let path = dir.join(format!("{}_{stamp}.cfg", sanitize_host(device_type)));
    fs::write(&path, content.as_bytes()).map_err(|e| format!("Failed writing backup: {e}"))?;
    Ok(path)
}

/// Hybrid Network & Router Automation Tool (`network_ops`):
/// - Pure Rust (instant, 0 deps): TCP probe, IPv4 CIDR calculator, REST API (MikroTik v7/UniFi/OpenWrt/Proxmox), backup manager.
/// - On-demand Python (`netmiko` / `pyserial`, 0 MB idle RAM): multi-vendor SSH/Serial automation (Cisco, MikroTik, Juniper, Huawei, FortiGate, Aruba, OpenWrt, Linux).
/// Safety-first: ssh_apply requires confirm_apply=true, auto-backs up running-config first, blocks factory-reset/erase/reload unless explicitly forced, and redacts secrets.
pub async fn exec_network_ops(
    args: &Value,
    cwd: &str,
    http: &reqwest::Client,
) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("probe")
        .trim()
        .to_lowercase();

    match action.as_str() {
        "subnet_calc" | "cidr" => {
            let cidr = args
                .get("cidr")
                .or_else(|| args.get("host"))
                .and_then(|v| v.as_str())
                .ok_or("Missing 'cidr' (e.g. '192.168.1.0/24').")?;
            compute_ipv4_subnet(cidr)
        }
        "probe" => {
            let host = args
                .get("host")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Missing 'host' (IP or hostname).")?;
            let ports: Vec<u16> = args
                .get("ports")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_u64().and_then(|n| u16::try_from(n).ok()))
                        .collect()
                })
                .filter(|v: &Vec<u16>| !v.is_empty())
                .unwrap_or_else(|| vec![22, 23, 80, 443, 8291, 8728, 8729, 830]);
            let timeout_ms = args.get("timeout_ms").and_then(|v| v.as_u64()).unwrap_or(1500).clamp(200, 10_000);

            let mut out = format!("# Network Probe: `{host}`\n");
            let mut open_count = 0;
            for port in ports.into_iter().take(24) {
                let target = format!("{host}:{port}");
                let Ok(mut addrs) = target.to_socket_addrs() else {
                    out.push_str(&format!("- Port `{port}`: DNS resolution failed\n"));
                    continue;
                };
                let Some(sock) = addrs.next() else {
                    out.push_str(&format!("- Port `{port}`: no address resolved\n"));
                    continue;
                };
                let t0 = Instant::now();
                match timeout(Duration::from_millis(timeout_ms), TcpStream::connect(sock)).await {
                    Ok(Ok(_)) => {
                        open_count += 1;
                        let svc = match port {
                            22 => "SSH",
                            23 => "Telnet",
                            80 => "HTTP",
                            161 => "SNMP",
                            443 => "HTTPS",
                            830 => "NETCONF",
                            8291 => "MikroTik Winbox",
                            8728 => "MikroTik API",
                            8729 => "MikroTik API-SSL",
                            _ => "TCP",
                        };
                        out.push_str(&format!("- Port `{port}` ({svc}): **OPEN** ({} ms)\n", t0.elapsed().as_millis()));
                    }
                    Ok(Err(e)) => out.push_str(&format!("- Port `{port}`: closed ({e})\n")),
                    Err(_) => out.push_str(&format!("- Port `{port}`: timeout ({timeout_ms}ms)\n")),
                }
            }
            out.push_str(&format!("\nSummary: {open_count} open port(s)."));
            Ok(out)
        }
        "backup_list" => {
            let root = backups_dir();
            let filter_host = args.get("host").and_then(|v| v.as_str()).map(sanitize_host);
            let mut lines = vec![format!("# Network Config Backups (`{}`)", root.display())];
            if let Ok(rd) = fs::read_dir(&root) {
                for host_entry in rd.flatten() {
                    let hname = host_entry.file_name().to_string_lossy().to_string();
                    if let Some(ref f) = filter_host {
                        if !f.is_empty() && !hname.contains(f) {
                            continue;
                        }
                    }
                    if let Ok(files) = fs::read_dir(host_entry.path()) {
                        let mut flist: Vec<_> = files.flatten().collect();
                        flist.sort_by_key(|e| e.file_name());
                        for fe in flist.into_iter().rev().take(10) {
                            let sz = fe.metadata().map(|m| m.len()).unwrap_or(0);
                            lines.push(format!("- `{hname}/{}` ({sz} bytes)", fe.file_name().to_string_lossy()));
                        }
                    }
                }
            }
            Ok(lines.join("\n"))
        }
        "rest_api" => {
            let url = args
                .get("url")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
                .ok_or("Missing valid http(s) 'url' for network_ops(rest_api).")?;
            let method = args
                .get("method")
                .and_then(|v| v.as_str())
                .unwrap_or("GET")
                .trim()
                .to_uppercase();
            let insecure = args.get("insecure_tls").and_then(|v| v.as_bool()).unwrap_or(false);
            let client = if insecure {
                reqwest::Client::builder()
                    .danger_accept_invalid_certs(true)
                    .timeout(Duration::from_secs(20))
                    .build()
                    .map_err(|e| e.to_string())?
            } else {
                http.clone()
            };
            let mut req = match method.as_str() {
                "GET" => client.get(url),
                "POST" => client.post(url),
                "PUT" => client.put(url),
                "PATCH" => client.patch(url),
                "DELETE" => client.delete(url),
                _ => return Err(format!("Unsupported HTTP method '{method}'.")),
            };
            let tok = resolve_secret(args, "token", "token_env");
            if !tok.is_empty() {
                req = req.bearer_auth(tok);
            } else {
                let user = args.get("username").and_then(|v| v.as_str()).unwrap_or("");
                let pass = resolve_secret(args, "password", "password_env");
                if !user.is_empty() {
                    req = req.basic_auth(user, Some(pass));
                }
            }
            if let Some(body) = args.get("body") {
                req = req.json(body);
            }
            let resp = timeout(Duration::from_secs(25), req.send())
                .await
                .map_err(|_| "REST API request timed out")?
                .map_err(|e| format!("REST API request failed: {e}"))?;
            let status = resp.status().as_u16();
            let text = resp.text().await.unwrap_or_default();
            Ok(format!(
                "REST {method} {url} -> HTTP {status}\n{}",
                security::redact_secrets(&truncate_chars(&text, 12_000))
            ))
        }
        "serial_list" => {
            let py = concat!(
                "import serial.tools.list_ports as lp, json\n",
                "ports = [{'device': p.device, 'description': p.description, 'hwid': p.hwid} for p in lp.comports()]\n",
                "print(json.dumps(ports, ensure_ascii=False, indent=2))\n"
            );
            let out = py_worker::run_python_snippet(py, cwd, 45, &["pyserial".to_string()]).await?;
            Ok(truncate_chars(&out, 8_000))
        }
        "serial_cmd" => {
            let port = args
                .get("port")
                .and_then(|v| v.as_str())
                .ok_or("Missing serial 'port' (e.g. '/dev/tty.usbserial-0001' or 'COM3').")?;
            let baud = args.get("baud").and_then(|v| v.as_u64()).unwrap_or(9600);
            let cmds: Vec<String> = args
                .get("commands")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            if cmds.iter().any(|c| is_dangerous_net_command(c))
                && !args.get("allow_dangerous").and_then(|v| v.as_bool()).unwrap_or(false)
            {
                return Err("Blocked potentially destructive router command over Serial (requires allow_dangerous=true).".to_string());
            }
            let py = format!(
                concat!(
                    "import serial, time, json\n",
                    "cmds = json.loads({cmds})\n",
                    "with serial.Serial({port}, baudrate={baud}, timeout=2) as ser:\n",
                    "    ser.write(b'\\r\\n'); time.sleep(0.5)\n",
                    "    buf = [ser.read(ser.in_waiting or 1).decode('utf-8', 'ignore')]\n",
                    "    for c in cmds:\n",
                    "        ser.write((c + '\\r\\n').encode('utf-8')); time.sleep(0.8)\n",
                    "        buf.append(ser.read(max(4096, ser.in_waiting)).decode('utf-8', 'ignore'))\n",
                    "    print(''.join(buf))\n"
                ),
                port = serde_json::to_string(port).unwrap_or_default(),
                baud = baud,
                cmds = serde_json::to_string(&serde_json::to_string(&cmds).unwrap_or_else(|_| "[]".to_string())).unwrap_or_else(|_| "\"[]\"".to_string()),
            );
            let out = py_worker::run_python_snippet(&py, cwd, 60, &["pyserial".to_string()]).await?;
            Ok(security::redact_secrets(&truncate_chars(&out, 16_000)))
        }
        "ssh_show" | "ssh_backup" | "ssh_apply" => {
            let host = args
                .get("host")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or("Missing 'host' (router/switch/server IP or hostname).")?;
            let device_type = args
                .get("device_type")
                .and_then(|v| v.as_str())
                .unwrap_or("cisco_ios")
                .trim();
            let username = args
                .get("username")
                .and_then(|v| v.as_str())
                .unwrap_or("admin")
                .trim();
            let port = args.get("port").and_then(|v| v.as_u64()).unwrap_or(22);
            let key_file = args.get("key_file").and_then(|v| v.as_str()).unwrap_or("").trim();
            let password = resolve_secret(args, "password", "password_env");
            let secret = resolve_secret(args, "secret", "secret_env");
            if password.is_empty() && key_file.is_empty() {
                return Err("Missing SSH credentials: provide 'password_env' (recommended), 'password', or 'key_file'.".to_string());
            }

            let cmds: Vec<String> = args
                .get("commands")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let dry_run = args.get("dry_run").and_then(|v| v.as_bool()).unwrap_or(false);
            let confirm_apply = args.get("confirm_apply").and_then(|v| v.as_bool()).unwrap_or(false);
            let allow_dangerous = args.get("allow_dangerous").and_then(|v| v.as_bool()).unwrap_or(false);
            let backup_cmd = args
                .get("backup_command")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| default_backup_cmd(device_type));

            if action == "ssh_apply" {
                if cmds.is_empty() {
                    return Err("Missing 'commands' array for ssh_apply.".to_string());
                }
                if cmds.iter().any(|c| is_dangerous_net_command(c)) && !allow_dangerous {
                    return Err("SAFETY BLOCK: Detected destructive/lockout network command (erase/reload/reset/shutdown). Refusing without explicit allow_dangerous=true.".to_string());
                }
                if !dry_run && !confirm_apply {
                    return Ok(format!(
                        "DRY-RUN SAFETY GATE for `{host}` ({device_type}):\nPlanned commands:\n{}\n\nTo execute: re-call with `confirm_apply: true` (HQ will auto-backup `{backup_cmd}` BEFORE applying).",
                        cmds.iter().map(|c| format!("  - {c}")).collect::<Vec<_>>().join("\n")
                    ));
                }
            } else if action == "ssh_show" && cmds.is_empty() {
                return Err("Missing 'commands' array for ssh_show (e.g. ['show ip interface brief']).".to_string());
            }

            // Pass secrets strictly via env vars on subprocess (never echoed or interpolated into Python source!)
            let conn_cfg = json!({
                "action": action,
                "device_type": device_type,
                "host": host,
                "port": port,
                "username": username,
                "key_file": key_file,
                "commands": cmds,
                "backup_cmd": backup_cmd,
                "dry_run": dry_run,
            });
            let conn_cfg_py = serde_json::to_string(&conn_cfg.to_string()).unwrap_or_else(|_| "\"{}\"".to_string());
            // Use temporary secure env assignment inside python via os.environ; pass credentials carefully
            let py_code = format!(
                concat!(
                    "import json, os, difflib\n",
                    "from netmiko import ConnectHandler\n",
                    "cfg = json.loads({conn_cfg_py})\n",
                    "params = {{\n",
                    "    'device_type': cfg['device_type'],\n",
                    "    'host': cfg['host'],\n",
                    "    'port': int(cfg['port']),\n",
                    "    'username': cfg['username'],\n",
                    "    'conn_timeout': 20,\n",
                    "    'banner_timeout': 20,\n",
                    "    'auth_timeout': 20,\n",
                    "}}\n",
                    "pw = os.environ.get('HQ_NET_PASSWORD', '')\n",
                    "sec = os.environ.get('HQ_NET_SECRET', '')\n",
                    "if cfg['key_file']:\n",
                    "    params['use_keys'] = True\n",
                    "    params['key_file'] = os.path.expanduser(cfg['key_file'])\n",
                    "if pw: params['password'] = pw\n",
                    "if sec: params['secret'] = sec\n",
                    "with ConnectHandler(**params) as conn:\n",
                    "    if sec and cfg['device_type'].startswith('cisco'):\n",
                    "        try: conn.enable()\n",
                    "        except Exception: pass\n",
                    "    act = cfg['action']\n",
                    "    if act == 'ssh_show':\n",
                    "        res = {{}}\n",
                    "        for c in cfg['commands']:\n",
                    "            res[c] = conn.send_command(c, read_timeout=30)\n",
                    "        print(json.dumps({{'mode':'show','outputs':res}}, ensure_ascii=False))\n",
                    "    elif act == 'ssh_backup':\n",
                    "        b = conn.send_command(cfg['backup_cmd'], read_timeout=60)\n",
                    "        print(json.dumps({{'mode':'backup','backup':b}}, ensure_ascii=False))\n",
                    "    elif act == 'ssh_apply':\n",
                    "        pre = conn.send_command(cfg['backup_cmd'], read_timeout=60)\n",
                    "        if cfg['dry_run']:\n",
                    "            print(json.dumps({{'mode':'dry_run','backup':pre,'planned':cfg['commands']}}, ensure_ascii=False))\n",
                    "        else:\n",
                    "            out = conn.send_config_set(cfg['commands'], read_timeout=60)\n",
                    "            post = conn.send_command(cfg['backup_cmd'], read_timeout=60)\n",
                    "            diff = '\\n'.join(list(difflib.unified_diff(pre.splitlines(), post.splitlines(), fromfile='before', tofile='after', lineterm=''))[:200])\n",
                    "            print(json.dumps({{'mode':'apply','backup':pre,'post_backup':post,'apply_output':out,'diff':diff}}, ensure_ascii=False))\n"
                ),
                conn_cfg_py = conn_cfg_py,
            );

            let envs = vec![
                ("HQ_NET_PASSWORD", password),
                ("HQ_NET_SECRET", secret),
            ];
            let raw = py_worker::run_python_snippet_with_env(&py_code, cwd, 150, &["netmiko".to_string()], &envs).await?;
            // Parse trailing JSON output line and persist backup cleanly
            let json_line = raw
                .lines()
                .rev()
                .find(|l| l.trim_start().starts_with('{'))
                .unwrap_or("");
            if let Ok(v) = serde_json::from_str::<Value>(json_line) {
                let mode = v.get("mode").and_then(|x| x.as_str()).unwrap_or("");
                if mode == "backup" {
                    let body = v.get("backup").and_then(|x| x.as_str()).unwrap_or("");
                    let bp = write_backup_file(host, device_type, body)?;
                    return Ok(format!(
                        "Saved backup for `{host}` ({device_type}, {} bytes) -> {}",
                        body.len(),
                        bp.display()
                    ));
                }
                if mode == "apply" {
                    let pre = v.get("backup").and_then(|x| x.as_str()).unwrap_or("");
                    let bp = write_backup_file(host, device_type, pre)?;
                    let diff = v.get("diff").and_then(|x| x.as_str()).unwrap_or("(no diff)");
                    let apply_out = v.get("apply_output").and_then(|x| x.as_str()).unwrap_or("");
                    return Ok(security::redact_secrets(&format!(
                        "# Applied config to `{host}` ({device_type})\n- Pre-change backup: `{}`\n\n## Apply Output\n```\n{}\n```\n\n## Config Diff (Before → After)\n```diff\n{}\n```",
                        bp.display(),
                        truncate_chars(apply_out, 5000),
                        truncate_chars(diff, 6000),
                    )));
                }
                if mode == "dry_run" {
                    let pre = v.get("backup").and_then(|x| x.as_str()).unwrap_or("");
                    let bp = write_backup_file(host, device_type, pre)?;
                    return Ok(format!(
                        "DRY-RUN OK for `{host}` ({device_type})\n- Backup saved: `{}`\n- Planned commands: {:?}",
                        bp.display(),
                        cmds
                    ));
                }
                if mode == "show" {
                    let mut out = format!("# SSH Show `{host}` ({device_type})\n");
                    if let Some(map) = v.get("outputs").and_then(|x| x.as_object()) {
                        for (c, res) in map {
                            out.push_str(&format!("\n## `{c}`\n```\n{}\n```\n", truncate_chars(res.as_str().unwrap_or(""), 5000)));
                        }
                    }
                    return Ok(security::redact_secrets(&out));
                }
            }
            Ok(security::redact_secrets(&truncate_chars(&raw, 12_000)))
        }
        _ => Err(format!(
            "Unsupported network_ops action '{action}'. Use: probe, subnet_calc, rest_api, backup_list, serial_list, serial_cmd, ssh_show, ssh_backup, ssh_apply."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipv4_subnet_calculator_is_exact() {
        let out = compute_ipv4_subnet("192.168.10.45/24").expect("cidr");
        assert!(out.contains("Network:   192.168.10.0"));
        assert!(out.contains("Broadcast: 192.168.10.255"));
        assert!(out.contains("Usable:    254"));
    }

    #[test]
    fn blocks_dangerous_router_commands() {
        assert!(is_dangerous_net_command("write erase"));
        assert!(is_dangerous_net_command("/system reset-configuration no-defaults=yes"));
        assert!(is_dangerous_net_command("reload in 1"));
        assert!(!is_dangerous_net_command("interface vlan 10"));
        assert!(!is_dangerous_net_command("show ip interface brief"));
    }

    #[test]
    fn backup_cmd_matches_vendor() {
        assert_eq!(default_backup_cmd("mikrotik_routeros"), "/export terse");
        assert_eq!(default_backup_cmd("huawei_vrp"), "display current-configuration");
        assert_eq!(default_backup_cmd("cisco_ios"), "show running-config");
    }
}

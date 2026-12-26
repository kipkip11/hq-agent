use crate::config::state_dir;
use crate::tools::truncate_chars;
use chrono::Utc;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Instant;
use tokio::process::Command;
use tokio::time::{timeout, Duration};

/// Cross-platform & multi-language project verification recipe,
/// ported in pure Rust from Hermes Agent `agent/verify/recipes.py` and extended for
/// Flutter, iOS (Swift/Xcode), Android (Gradle/ADB), .NET/C#, and CMake/C++.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyRecipe {
    pub name: String,
    pub kind: String,
    pub bootstrap: Vec<String>,
    pub build: Vec<String>,
    pub lint: Vec<String>,
    pub test: Vec<String>,
    pub start: Option<String>,
    pub port: Option<u16>,
    pub evidence: Vec<String>,
}

fn resolve_dir(cwd: &str, raw: Option<&str>) -> PathBuf {
    let t = raw.unwrap_or("").trim();
    if t.is_empty() || t == "." {
        return PathBuf::from(cwd);
    }
    if let Some(rest) = t.strip_prefix("~/") {
        return dirs::home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(rest);
    }
    let p = PathBuf::from(t);
    if p.is_absolute() {
        p
    } else {
        PathBuf::from(cwd).join(p)
    }
}

fn read_text(root: &Path, rel: &str) -> Option<String> {
    fs::read_to_string(root.join(rel)).ok()
}

fn has_file_with_ext(root: &Path, exts: &[&str]) -> Option<String> {
    let rd = fs::read_dir(root).ok()?;
    for entry in rd.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let low = name.to_lowercase();
        if exts.iter().any(|e| low.ends_with(e)) {
            return Some(name);
        }
    }
    None
}

fn detect_lockfile_manager(root: &Path) -> Option<&'static str> {
    const MAP: &[(&str, &str)] = &[
        ("pnpm-lock.yaml", "pnpm"),
        ("bun.lock", "bun"),
        ("bun.lockb", "bun"),
        ("yarn.lock", "yarn"),
        ("package-lock.json", "npm"),
        ("uv.lock", "uv"),
        ("poetry.lock", "poetry"),
        ("Pipfile.lock", "pipenv"),
    ];
    for (file, mgr) in MAP {
        if root.join(file).exists() {
            return Some(*mgr);
        }
    }
    None
}

fn infer_port(cmd: &str) -> Option<u16> {
    let re1 = Regex::new(r"(?:--port|-p)\s+(\d{2,5})").ok()?;
    if let Some(c) = re1.captures(cmd) {
        return c[1].parse::<u16>().ok().filter(|p| *p > 0);
    }
    let re2 = Regex::new(r"\bPORT=(\d{2,5})\b").ok()?;
    if let Some(c) = re2.captures(cmd) {
        return c[1].parse::<u16>().ok().filter(|p| *p > 0);
    }
    None
}

fn script_runner(mgr: Option<&str>, script: &str) -> String {
    match mgr {
        Some("pnpm") => format!("pnpm {script}"),
        Some("bun") => format!("bun run {script}"),
        Some("yarn") => format!("yarn {script}"),
        _ => format!("npm run {script}"),
    }
}

fn detect_flutter_recipe(root: &Path) -> Option<VerifyRecipe> {
    let pubspec = read_text(root, "pubspec.yaml")?;
    if !pubspec.contains("flutter:") && !pubspec.contains("sdk: flutter") && !root.join("lib").is_dir() {
        // Pure Dart package
        let mut test = Vec::new();
        if root.join("test").is_dir() {
            test.push("dart test".to_string());
        }
        return Some(VerifyRecipe {
            name: "Dart package".to_string(),
            kind: "dart".to_string(),
            bootstrap: vec!["dart pub get".to_string()],
            build: vec!["dart analyze".to_string()],
            lint: vec!["dart analyze".to_string()],
            test,
            start: None,
            port: None,
            evidence: vec!["Detected pubspec.yaml (pure Dart)".to_string()],
        });
    }

    let mut evidence = vec!["Detected pubspec.yaml (Flutter)".to_string()];
    let mut platforms = Vec::new();
    for p in ["ios", "android", "macos", "windows", "linux", "web"] {
        if root.join(p).is_dir() {
            platforms.push(p);
        }
    }
    if !platforms.is_empty() {
        evidence.push(format!("Platforms: {}", platforms.join(", ")));
    }
    let mut build = Vec::new();
    if cfg!(target_os = "macos") && root.join("macos").is_dir() {
        build.push("flutter build macos --debug".to_string());
    } else if root.join("web").is_dir() {
        build.push("flutter build web --no-pub".to_string());
    } else if root.join("android").is_dir() {
        build.push("flutter build apk --debug".to_string());
    }
    let mut test = Vec::new();
    if root.join("test").is_dir() {
        test.push("flutter test".to_string());
    }
    Some(VerifyRecipe {
        name: "Flutter app".to_string(),
        kind: "flutter".to_string(),
        bootstrap: vec!["flutter pub get".to_string()],
        build,
        lint: vec!["flutter analyze --no-fatal-infos".to_string()],
        test,
        start: Some("flutter run".to_string()),
        port: None,
        evidence,
    })
}

fn detect_node_recipe(root: &Path) -> Option<VerifyRecipe> {
    let raw = read_text(root, "package.json")?;
    let pkg: Value = serde_json::from_str(&raw).ok()?;
    let scripts = pkg.get("scripts").and_then(|v| v.as_object());
    let has_script = |k: &str| {
        scripts
            .and_then(|m| m.get(k))
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false)
    };
    let has_dep = |names: &[&str]| {
        for sec in ["dependencies", "devDependencies"] {
            if let Some(obj) = pkg.get(sec).and_then(|v| v.as_object()) {
                if names.iter().any(|n| obj.contains_key(*n)) {
                    return true;
                }
            }
        }
        false
    };

    let mgr = detect_lockfile_manager(root);
    let (kind, name, default_port) = if has_dep(&["next"]) {
        ("nextjs", "Next.js", Some(3000))
    } else if has_dep(&["@sveltejs/kit"]) {
        ("sveltekit", "SvelteKit", Some(5173))
    } else if has_dep(&["astro"]) {
        ("astro", "Astro", Some(4321))
    } else if has_dep(&["@remix-run/dev", "@remix-run/react"]) {
        ("remix", "Remix", Some(3000))
    } else if has_dep(&["react-scripts"]) {
        ("cra", "Create React App", Some(3000))
    } else if has_dep(&["vite"]) {
        ("vite", "Vite", Some(5173))
    } else if has_dep(&["nuxt"]) {
        ("nuxt", "Nuxt", Some(3000))
    } else {
        ("node", "Node.js app", None)
    };

    let bootstrap = vec![match mgr {
        Some("pnpm") => "pnpm install",
        Some("bun") => "bun install",
        Some("yarn") => "yarn install",
        _ => "npm install",
    }
    .to_string()];

    let mut build = Vec::new();
    for s in ["typecheck", "build"] {
        if has_script(s) {
            build.push(script_runner(mgr, s));
        }
    }
    let mut lint = Vec::new();
    for s in ["lint", "check"] {
        if has_script(s) {
            lint.push(script_runner(mgr, s));
        }
    }
    let mut test = Vec::new();
    if has_script("test") {
        // Avoid watch-mode hangs in non-interactive runs
        let t_cmd = scripts
            .and_then(|m| m.get("test"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !t_cmd.contains("echo \"Error: no test specified\"") {
            test.push(script_runner(mgr, "test"));
        }
    }
    let start_key = ["dev", "start"].into_iter().find(|k| has_script(k));
    let start = start_key.map(|k| script_runner(mgr, k));
    let port = start_key
        .and_then(|k| scripts.and_then(|m| m.get(k)).and_then(|v| v.as_str()))
        .and_then(infer_port)
        .or(default_port);

    let mut evidence = vec!["Detected package.json".to_string()];
    if let Some(m) = mgr {
        evidence.push(format!("Package manager: {m}"));
    }
    Some(VerifyRecipe {
        name: name.to_string(),
        kind: kind.to_string(),
        bootstrap,
        build,
        lint,
        test,
        start,
        port,
        evidence,
    })
}

fn detect_python_recipe(root: &Path) -> Option<VerifyRecipe> {
    let pyproject = read_text(root, "pyproject.toml");
    let reqs = read_text(root, "requirements.txt");
    let manage_py = root.join("manage.py").exists();
    if pyproject.is_none() && reqs.is_none() && !manage_py && !root.join("setup.py").exists() {
        return None;
    }
    let combined = format!(
        "{}\n{}",
        pyproject.as_deref().unwrap_or(""),
        reqs.as_deref().unwrap_or("")
    )
    .to_lowercase();
    let mgr = detect_lockfile_manager(root);
    let install = match mgr {
        Some("uv") => "uv sync",
        Some("poetry") => "poetry install",
        Some("pipenv") => "pipenv install",
        _ if pyproject.is_some() && reqs.is_none() => "pip install -e .",
        _ => "pip install -r requirements.txt",
    };

    let py_bin = if root.join(".venv/bin/python").is_file() {
        ".venv/bin/python"
    } else if root.join(".venv/Scripts/python.exe").is_file() {
        ".venv\\Scripts\\python.exe"
    } else if cfg!(windows) {
        "python"
    } else {
        "python3"
    };

    let mut test = Vec::new();
    if manage_py || combined.contains("django") {
        test.push(format!("{py_bin} manage.py test"));
        return Some(VerifyRecipe {
            name: "Django app".to_string(),
            kind: "django".to_string(),
            bootstrap: vec![install.to_string()],
            build: vec![format!("{py_bin} manage.py check")],
            lint: Vec::new(),
            test,
            start: Some(format!("{py_bin} manage.py runserver 0.0.0.0:8000")),
            port: Some(8000),
            evidence: vec!["Detected Django project".to_string()],
        });
    }

    if root.join("tests").is_dir() || combined.contains("pytest") {
        test.push(format!("{py_bin} -m pytest -q"));
    } else {
        test.push(format!("{py_bin} -m unittest discover"));
    }
    let lint = if combined.contains("ruff") {
        vec!["ruff check .".to_string()]
    } else {
        Vec::new()
    };
    let (kind, name, start, port) = if combined.contains("fastapi") || combined.contains("uvicorn") {
        let entry = if root.join("app.py").exists() { "app:app" } else { "main:app" };
        ("fastapi", "FastAPI app", Some(format!("uvicorn {entry} --host 0.0.0.0 --port 8000")), Some(8000))
    } else if combined.contains("flask") {
        ("flask", "Flask app", Some("flask run --host 0.0.0.0 --port 5000".to_string()), Some(5000))
    } else {
        ("python", "Python project", None, None)
    };
    Some(VerifyRecipe {
        name: name.to_string(),
        kind: kind.to_string(),
        bootstrap: vec![install.to_string()],
        build: vec![format!("{py_bin} -m compileall -q .")],
        lint,
        test,
        start,
        port,
        evidence: vec!["Detected Python manifest".to_string()],
    })
}

fn detect_apple_recipe(root: &Path) -> Option<VerifyRecipe> {
    if root.join("Package.swift").exists() {
        return Some(VerifyRecipe {
            name: "Swift Package (iOS/macOS)".to_string(),
            kind: "swift".to_string(),
            bootstrap: vec!["swift package resolve".to_string()],
            build: vec!["swift build".to_string()],
            lint: Vec::new(),
            test: vec!["swift test".to_string()],
            start: None,
            port: None,
            evidence: vec!["Detected Package.swift".to_string()],
        });
    }
    if let Some(ws) = has_file_with_ext(root, &[".xcworkspace", ".xcodeproj"]) {
        let flag = if ws.ends_with(".xcworkspace") { "-workspace" } else { "-project" };
        return Some(VerifyRecipe {
            name: format!("Xcode project ({ws})"),
            kind: "xcode".to_string(),
            bootstrap: Vec::new(),
            build: vec![format!("xcodebuild {flag} \"{ws}\" -list")],
            lint: Vec::new(),
            test: Vec::new(),
            start: None,
            port: None,
            evidence: vec![format!("Detected {ws}")],
        });
    }
    None
}

pub fn detect_recipe(root: &Path) -> Option<VerifyRecipe> {
    if let Some(r) = detect_flutter_recipe(root) {
        return Some(r);
    }
    if let Some(r) = detect_node_recipe(root) {
        return Some(r);
    }
    if let Some(r) = detect_python_recipe(root) {
        return Some(r);
    }
    if root.join("Cargo.toml").exists() {
        return Some(VerifyRecipe {
            name: "Rust (Cargo) project".to_string(),
            kind: "rust".to_string(),
            bootstrap: Vec::new(),
            build: vec!["cargo check".to_string()],
            lint: vec!["cargo check --all-targets".to_string()],
            test: vec!["cargo test -- --test-threads=1".to_string()],
            start: root.join("src/main.rs").exists().then(|| "cargo run".to_string()),
            port: None,
            evidence: vec!["Detected Cargo.toml".to_string()],
        });
    }
    if root.join("go.mod").exists() {
        return Some(VerifyRecipe {
            name: "Go project".to_string(),
            kind: "go".to_string(),
            bootstrap: vec!["go mod download".to_string()],
            build: vec!["go build ./...".to_string()],
            lint: vec!["go vet ./...".to_string()],
            test: vec!["go test ./...".to_string()],
            start: root.join("main.go").exists().then(|| "go run .".to_string()),
            port: None,
            evidence: vec!["Detected go.mod".to_string()],
        });
    }
    if let Some(r) = detect_apple_recipe(root) {
        return Some(r);
    }
    if root.join("build.gradle").exists() || root.join("build.gradle.kts").exists() {
        let g = if root.join("gradlew").exists() && !cfg!(windows) {
            "./gradlew"
        } else if root.join("gradlew.bat").exists() && cfg!(windows) {
            "gradlew.bat"
        } else {
            "gradle"
        };
        let is_android = root.join("app/src/main/AndroidManifest.xml").exists()
            || read_text(root, "build.gradle").map(|s| s.contains("com.android")).unwrap_or(false)
            || read_text(root, "build.gradle.kts").map(|s| s.contains("com.android")).unwrap_or(false);
        return Some(VerifyRecipe {
            name: if is_android { "Android Gradle app" } else { "Gradle (Java/Kotlin) project" }.to_string(),
            kind: if is_android { "android" } else { "gradle" }.to_string(),
            bootstrap: Vec::new(),
            build: vec![format!("{g} {}", if is_android { "assembleDebug" } else { "build -x test" })],
            lint: Vec::new(),
            test: vec![format!("{g} {}", if is_android { "testDebugUnitTest" } else { "test" })],
            start: None,
            port: None,
            evidence: vec!["Detected Gradle build file".to_string()],
        });
    }
    if root.join("pom.xml").exists() {
        return Some(VerifyRecipe {
            name: "Maven (Java) project".to_string(),
            kind: "maven".to_string(),
            bootstrap: Vec::new(),
            build: vec!["mvn -q compile".to_string()],
            lint: Vec::new(),
            test: vec!["mvn -q test".to_string()],
            start: None,
            port: None,
            evidence: vec!["Detected pom.xml".to_string()],
        });
    }
    if let Some(cs) = has_file_with_ext(root, &[".sln", ".csproj"]) {
        return Some(VerifyRecipe {
            name: format!(".NET / C# project ({cs})"),
            kind: "dotnet".to_string(),
            bootstrap: vec!["dotnet restore".to_string()],
            build: vec!["dotnet build --no-restore".to_string()],
            lint: Vec::new(),
            test: vec!["dotnet test --no-build".to_string()],
            start: None,
            port: None,
            evidence: vec![format!("Detected {cs}")],
        });
    }
    if root.join("CMakeLists.txt").exists() {
        return Some(VerifyRecipe {
            name: "C/C++ CMake project".to_string(),
            kind: "cmake".to_string(),
            bootstrap: Vec::new(),
            build: vec!["cmake -B build && cmake --build build".to_string()],
            lint: Vec::new(),
            test: vec!["ctest --test-dir build --output-on-failure".to_string()],
            start: None,
            port: None,
            evidence: vec!["Detected CMakeLists.txt".to_string()],
        });
    }
    for cf in ["docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"] {
        if root.join(cf).exists() {
            return Some(VerifyRecipe {
                name: "Docker Compose project".to_string(),
                kind: "compose".to_string(),
                bootstrap: Vec::new(),
                build: vec!["docker compose config -q".to_string()],
                lint: Vec::new(),
                test: Vec::new(),
                start: Some("docker compose up -d".to_string()),
                port: None,
                evidence: vec![format!("Detected {cf}")],
            });
        }
    }
    None
}

async fn run_shell_cmd(cmd_str: &str, cwd: &Path, timeout_secs: u64) -> (i32, String, u128) {
    let t0 = Instant::now();
    #[cfg(windows)]
    let mut cmd = {
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mut c = Command::new("cmd.exe");
        c.args(["/d", "/c", cmd_str]);
        c.creation_flags(CREATE_NO_WINDOW);
        c
    };
    #[cfg(not(windows))]
    let mut cmd = {
        let mut c = Command::new("/bin/sh");
        c.args(["-lc", cmd_str]);
        c
    };

    cmd.current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let res = timeout(Duration::from_secs(timeout_secs.clamp(5, 600)), cmd.output()).await;
    let ms = t0.elapsed().as_millis();
    match res {
        Ok(Ok(out)) => {
            let code = out.status.code().unwrap_or(-1);
            let mut txt = String::from_utf8_lossy(&out.stdout).to_string();
            let err = String::from_utf8_lossy(&out.stderr);
            if !err.trim().is_empty() {
                if !txt.is_empty() {
                    txt.push('\n');
                }
                txt.push_str("[stderr]\n");
                txt.push_str(&err);
            }
            (code, truncate_chars(txt.trim(), 6000), ms)
        }
        Ok(Err(e)) => (-1, format!("Spawn failed: {e}"), ms),
        Err(_) => (-124, format!("Command timed out after {timeout_secs}s"), ms),
    }
}

async fn probe_tool_version(bin: &str, args: &[&str]) -> Option<String> {
    let out = timeout(
        Duration::from_secs(6),
        Command::new(bin)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout)
        .lines()
        .chain(String::from_utf8_lossy(&out.stderr).lines())
        .find(|l| !l.trim().is_empty())?
        .trim()
        .to_string();
    Some(truncate_chars(&line, 90))
}

/// Multi-Platform & Multi-Language Project Verification + Mobile/OS Device Suite.
pub async fn exec_verify_project(args: &Value, cwd: &str) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("detect")
        .trim()
        .to_lowercase();
    let root = resolve_dir(cwd, args.get("path").and_then(|v| v.as_str()));

    match action.as_str() {
        "detect" => {
            if !root.is_dir() {
                return Err(format!("Directory not found: {}", root.display()));
            }
            match detect_recipe(&root) {
                Some(r) => Ok(format!(
                    "# Verification Recipe: {} (`{}`)\n- Path: `{}`\n- Evidence: {}\n- Bootstrap: `{}`\n- Build: `{}`\n- Lint/Analyze: `{}`\n- Test: `{}`\n- Start: `{}` (port: {})",
                    r.name,
                    r.kind,
                    root.display(),
                    r.evidence.join("; "),
                    r.bootstrap.join(" && "),
                    r.build.join(" && "),
                    r.lint.join(" && "),
                    r.test.join(" && "),
                    r.start.as_deref().unwrap_or("(none)"),
                    r.port.map(|p| p.to_string()).unwrap_or_else(|| "-".to_string()),
                )),
                None => Ok(format!(
                    "No known build/test manifest detected in '{}'. Supported: Flutter/Dart, Node/Next/Vite/SvelteKit/Astro, Python/Django/FastAPI/Flask, Rust, Go, Swift/Xcode, Android/Gradle, Maven, .NET/C#, CMake, Docker Compose.",
                    root.display()
                )),
            }
        }
        "run" => {
            if !root.is_dir() {
                return Err(format!("Directory not found: {}", root.display()));
            }
            let phase = args
                .get("phase")
                .and_then(|v| v.as_str())
                .unwrap_or("all")
                .trim()
                .to_lowercase();
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(|v| v.as_u64())
                .unwrap_or(180);
            let custom_cmd = args
                .get("command")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty());

            let commands: Vec<String> = if let Some(c) = custom_cmd {
                vec![c.to_string()]
            } else {
                let recipe = detect_recipe(&root).ok_or_else(|| {
                    format!(
                        "Could not auto-detect project recipe in '{}'. Pass explicit 'command' or check directory.",
                        root.display()
                    )
                })?;
                let mut list = Vec::new();
                match phase.as_str() {
                    "bootstrap" | "install" => list.extend(recipe.bootstrap),
                    "build" => list.extend(recipe.build),
                    "lint" | "analyze" => list.extend(recipe.lint),
                    "test" => list.extend(recipe.test),
                    _ => {
                        list.extend(recipe.lint);
                        list.extend(recipe.build);
                        list.extend(recipe.test);
                    }
                }
                if list.is_empty() {
                    return Ok(format!(
                        "VERIFICATION_SKIPPED: '{}' ({}) has no automated commands for phase='{phase}'.",
                        recipe.name, recipe.kind
                    ));
                }
                list.dedup();
                list
            };

            let mut report = format!(
                "# Verification Run (`{phase}`) — `{}`\n",
                root.display()
            );
            let mut all_ok = true;
            for cmd_str in &commands {
                let (code, output, ms) = run_shell_cmd(cmd_str, &root, timeout_secs).await;
                let ok = code == 0;
                if !ok {
                    all_ok = false;
                }
                report.push_str(&format!(
                    "\n## {} `{cmd_str}` (exit={code}, {ms}ms)\n```\n{}\n```\n",
                    if ok { "PASS" } else { "FAIL" },
                    output
                ));
                if !ok {
                    if let Some(ctx) = crate::edit_engine::extract_error_context(&output, &root) {
                        report.push_str(&ctx);
                    }
                }
                if !ok && args.get("stop_on_fail").and_then(|v| v.as_bool()).unwrap_or(true) {
                    break;
                }
            }
            report.push_str(&format!(
                "\n**VERDICT: {}**",
                if all_ok { "VERIFICATION_PASS" } else { "VERIFICATION_FAIL" }
            ));
            Ok(truncate_chars(&report, 20_000))
        }
        "devices" | "toolchains" => {
            let mut lines = vec![format!(
                "# Cross-Platform Toolchains & Devices ({}/{})",
                std::env::consts::OS,
                std::env::consts::ARCH
            )];
            let probes: &[(&str, &[&str])] = &[
                ("node", &["-v"]),
                ("npm", &["-v"]),
                ("python3", &["--version"]),
                ("cargo", &["--version"]),
                ("go", &["version"]),
                ("flutter", &["--version"]),
                ("dart", &["--version"]),
                ("dotnet", &["--version"]),
                ("cmake", &["--version"]),
                ("docker", &["--version"]),
                ("ssh", &["-V"]),
                ("adb", &["version"]),
                ("xcodebuild", &["-version"]),
            ];
            for (bin, a) in probes {
                if let Some(v) = probe_tool_version(bin, a).await {
                    lines.push(format!("- `{bin}`: {v}"));
                }
            }
            // Check connected Android devices & iOS simulators
            if let Ok(out) = timeout(
                Duration::from_secs(8),
                Command::new("adb").args(["devices", "-l"]).output(),
            )
            .await
            {
                if let Ok(o) = out {
                    if o.status.success() {
                        let txt = String::from_utf8_lossy(&o.stdout);
                        lines.push(format!("\n## Android Devices (adb)\n```\n{}\n```", txt.trim()));
                    }
                }
            }
            #[cfg(target_os = "macos")]
            if let Ok(out) = timeout(
                Duration::from_secs(8),
                Command::new("xcrun")
                    .args(["simctl", "list", "devices", "booted"])
                    .output(),
            )
            .await
            {
                if let Ok(o) = out {
                    if o.status.success() {
                        let txt = String::from_utf8_lossy(&o.stdout);
                        lines.push(format!("\n## iOS Simulators (booted)\n```\n{}\n```", txt.trim()));
                    }
                }
            }
            Ok(lines.join("\n"))
        }
        "mobile_screenshot" => {
            let platform = args
                .get("platform")
                .and_then(|v| v.as_str())
                .unwrap_or("ios")
                .trim()
                .to_lowercase();
            let out_dir = state_dir().join("reports").join("mobile_qa");
            let _ = fs::create_dir_all(&out_dir);
            let stamp = Utc::now().format("%Y%m%d_%H%M%S");
            let out_png = out_dir.join(format!("{platform}_{stamp}.png"));
            if platform == "android" {
                let mut cmd = Command::new("adb");
                if let Some(serial) = args.get("device").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty()) {
                    cmd.args(["-s", serial.trim()]);
                }
                let out = timeout(
                    Duration::from_secs(15),
                    cmd.args(["exec-out", "screencap", "-p"]).output(),
                )
                .await
                .map_err(|_| "adb screencap timed out")?
                .map_err(|e| format!("Failed running adb: {e}"))?;
                if !out.status.success() || out.stdout.len() < 100 {
                    return Err(format!(
                        "adb screencap failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
                fs::write(&out_png, &out.stdout)
                    .map_err(|e| format!("Failed saving Android screenshot: {e}"))?;
            } else {
                let sim = args
                    .get("device")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("booted");
                let out = timeout(
                    Duration::from_secs(15),
                    Command::new("xcrun")
                        .args(["simctl", "io", sim, "screenshot", &out_png.display().to_string()])
                        .output(),
                )
                .await
                .map_err(|_| "xcrun simctl screenshot timed out")?
                .map_err(|e| format!("Failed running xcrun simctl: {e}"))?;
                if !out.status.success() || !out_png.is_file() {
                    return Err(format!(
                        "iOS Simulator screenshot failed: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
            }
            let sz = fs::metadata(&out_png).map(|m| m.len()).unwrap_or(0);
            Ok(format!(
                "Captured {platform} screenshot ({sz} bytes) -> {}\n[HQ_VISION_IMAGE:{}]",
                out_png.display(),
                out_png.display()
            ))
        }
        _ => Err(format!(
            "Unsupported verify_project action '{action}'. Use: detect, run, devices, mobile_screenshot."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn detects_rust_nextjs_flutter_and_android_recipes() {
        let tmp = std::env::temp_dir().join(format!("hq_verify_test_{}", uuid::Uuid::new_v4().simple()));
        let web = tmp.join("web");
        fs::create_dir_all(&web).unwrap();
        fs::write(web.join("pnpm-lock.yaml"), "").unwrap();
        fs::write(
            web.join("package.json"),
            json!({"dependencies":{"next":"15.0.0"},"scripts":{"dev":"next dev -p 3001","build":"next build","lint":"next lint","test":"vitest run"}}).to_string(),
        )
        .unwrap();
        let rw = detect_recipe(&web).expect("nextjs");
        assert_eq!(rw.kind, "nextjs");
        assert_eq!(rw.port, Some(3001));
        assert!(rw.build.iter().any(|c| c.contains("pnpm build")));

        let fl = tmp.join("flutter_app");
        fs::create_dir_all(fl.join("lib")).unwrap();
        fs::create_dir_all(fl.join("test")).unwrap();
        fs::write(fl.join("pubspec.yaml"), "name: demo\ndependencies:\n  flutter:\n    sdk: flutter\n").unwrap();
        let rf = detect_recipe(&fl).expect("flutter");
        assert_eq!(rf.kind, "flutter");
        assert!(rf.lint.iter().any(|c| c.contains("flutter analyze")));
        assert!(rf.test.iter().any(|c| c.contains("flutter test")));

        let ad = tmp.join("android_app");
        fs::create_dir_all(ad.join("app/src/main")).unwrap();
        fs::write(ad.join("app/src/main/AndroidManifest.xml"), "<manifest/>").unwrap();
        fs::write(ad.join("build.gradle.kts"), "plugins { id(\"com.android.application\") }").unwrap();
        let ra = detect_recipe(&ad).expect("android");
        assert_eq!(ra.kind, "android");

        let rs = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let rr = detect_recipe(&rs).expect("rust");
        assert_eq!(rr.kind, "rust");

        let _ = fs::remove_dir_all(&tmp);
    }
}

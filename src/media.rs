use crate::config::{state_dir, HqAgentConfig};
use crate::py_worker;
use crate::tools::truncate_chars;
use base64::Engine;
use chrono::Utc;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;
use tokio::time::Duration;

pub async fn exec_media_generate(args: &Value, http: &reqwest::Client) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("generate_image")
        .trim()
        .to_lowercase();

    let media_dir = state_dir().join("media");
    let _ = fs::create_dir_all(&media_dir);
    let cfg = HqAgentConfig::load_or_create();

    match action.as_str() {
        "generate_image" => {
            let prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'prompt' for generate_image.")?
                .trim();
            let size = args
                .get("size")
                .and_then(|v| v.as_str())
                .unwrap_or("1024x1024");
            let provider = args
                .get("provider")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&cfg.media.image_provider)
                .trim()
                .to_lowercase();

            let out_path: PathBuf = media_dir.join(format!("img_{}.png", Utc::now().format("%Y%m%d_%H%M%S")));

            if provider == "fal" {
                let fal_key = cfg.media.fal_api_key.trim();
                if fal_key.is_empty() {
                    return Err("Chưa cấu hình fal_api_key trong Cài đặt HQ Agent (Media).".to_string());
                }
                let model = args
                    .get("model")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| {
                        if cfg.media.image_model.trim().is_empty() {
                            "fal-ai/flux/schnell"
                        } else {
                            &cfg.media.image_model
                        }
                    });
                let url = format!("https://fal.run/{model}");
                let resp = http
                    .post(&url)
                    .header("Authorization", format!("Key {fal_key}"))
                    .json(&json!({ "prompt": prompt }))
                    .timeout(Duration::from_secs(90))
                    .send()
                    .await
                    .map_err(|e| format!("fal.ai request failed: {e}"))?;
                let st = resp.status();
                let body: Value = resp.json().await.map_err(|e| format!("fal.ai JSON error: {e}"))?;
                if !st.is_success() {
                    return Err(format!("fal.ai HTTP {st}: {}", truncate_chars(&body.to_string(), 300)));
                }
                let img_url = body
                    .pointer("/images/0/url")
                    .and_then(|v| v.as_str())
                    .ok_or("fal.ai response missing images[0].url")?;
                let bytes = http
                    .get(img_url)
                    .timeout(Duration::from_secs(45))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?
                    .bytes()
                    .await
                    .map_err(|e| e.to_string())?;
                fs::write(&out_path, &bytes).map_err(|e| e.to_string())?;
                return Ok(format!(
                    "Generated image via fal.ai ({model}) -> {}\n[HQ_VISION_IMAGE:{}]",
                    out_path.display(),
                    out_path.display()
                ));
            }

            // Default: OpenAI-compatible `/v1/images/generations` (works with custom proxies & OpenAI)
            let (base_url, api_key) = if !cfg.media.image_base_url.trim().is_empty() {
                (
                    cfg.media.image_base_url.trim().trim_end_matches('/').to_string(),
                    cfg.media.image_api_key.trim().to_string(),
                )
            } else if let Some(p) = cfg.active_provider() {
                (p.base_url.trim_end_matches('/').to_string(), p.api_key)
            } else {
                return Err("No image API endpoint configured.".to_string());
            };
            let model = args
                .get("model")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    if cfg.media.image_model.trim().is_empty() {
                        "gpt-image-1"
                    } else {
                        &cfg.media.image_model
                    }
                });
            let url = if base_url.ends_with("/images/generations") {
                base_url
            } else {
                format!("{base_url}/images/generations")
            };
            let mut req = http.post(&url).json(&json!({
                "model": model,
                "prompt": prompt,
                "size": size,
                "n": 1
            }));
            if !api_key.is_empty() {
                req = req.bearer_auth(&api_key);
            }
            let resp = req
                .timeout(Duration::from_secs(90))
                .send()
                .await
                .map_err(|e| format!("Image API request failed: {e}"))?;
            let st = resp.status();
            let text_body = resp.text().await.unwrap_or_default();
            if !st.is_success() {
                return Err(format!("Image API HTTP {st}: {}", truncate_chars(&text_body, 320)));
            }
            let val: Value = serde_json::from_str(&text_body).map_err(|e| e.to_string())?;
            if let Some(b64) = val.pointer("/data/0/b64_json").and_then(|v| v.as_str()) {
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| e.to_string())?;
                fs::write(&out_path, &bytes).map_err(|e| e.to_string())?;
            } else if let Some(img_url) = val.pointer("/data/0/url").and_then(|v| v.as_str()) {
                let bytes = http
                    .get(img_url)
                    .timeout(Duration::from_secs(45))
                    .send()
                    .await
                    .map_err(|e| e.to_string())?
                    .bytes()
                    .await
                    .map_err(|e| e.to_string())?;
                fs::write(&out_path, &bytes).map_err(|e| e.to_string())?;
            } else {
                return Err("Image API response contained neither b64_json nor url.".to_string());
            }
            Ok(format!(
                "Generated image ({model}) -> {}\n[HQ_VISION_IMAGE:{}]",
                out_path.display(),
                out_path.display()
            ))
        }
        "tts" => {
            let text = args
                .get("text")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'text' for TTS.")?
                .trim();
            let voice = args
                .get("voice")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| {
                    if cfg.media.tts_voice.trim().is_empty() {
                        "vi-VN-HoaiMyNeural"
                    } else {
                        &cfg.media.tts_voice
                    }
                });
            let out_path = args
                .get("output_path")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| media_dir.join(format!("tts_{}.mp3", Utc::now().format("%Y%m%d_%H%M%S"))));

            // Use on-demand Gateway .venv Python `edge_tts` (free Neural voices, 0 MB idle RAM)
            let py_code = format!(
                concat!(
                    "import asyncio, edge_tts\n",
                    "async def main():\n",
                    "    comm = edge_tts.Communicate({text}, {voice})\n",
                    "    await comm.save({out})\n",
                    "    print('TTS_SAVED:', {out})\n",
                    "asyncio.run(main())\n"
                ),
                text = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string()),
                voice = serde_json::to_string(voice).unwrap_or_else(|_| "\"vi-VN-HoaiMyNeural\"".to_string()),
                out = serde_json::to_string(&out_path.display().to_string()).unwrap_or_else(|_| "\"out.mp3\"".to_string()),
            );
            let res = py_worker::run_python_snippet(&py_code, &media_dir.display().to_string(), 45, &[]).await?;
            if !out_path.is_file() {
                return Err(format!("TTS finished but file was not created:\n{res}"));
            }
            let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            Ok(format!(
                "Generated TTS audio ({voice}, {sz} bytes) -> {}",
                out_path.display()
            ))
        }
        "image_info" => {
            let path = args
                .get("path")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'path' for image_info.")?;
            let py_code = format!(
                "from PIL import Image\n\
                 im = Image.open({p})\n\
                 print(f'format={{im.format}} size={{im.size}} mode={{im.mode}}')\n",
                p = serde_json::to_string(path).unwrap_or_else(|_| "\"\"".to_string())
            );
            py_worker::run_python_snippet(&py_code, &media_dir.display().to_string(), 20, &[]).await
        }
        _ => Err(format!(
            "Unsupported media_generate action '{action}'. Use: generate_image, tts, image_info."
        )),
    }
}

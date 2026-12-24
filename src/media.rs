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

            // Use on-demand Gateway .venv Python `edge_tts` with automatic retry on transient 0-byte responses
            let py_code = format!(
                concat!(
                    "import asyncio, os, edge_tts\n",
                    "async def main():\n",
                    "    last_err = None\n",
                    "    for attempt in range(3):\n",
                    "        try:\n",
                    "            if os.path.exists({out}):\n",
                    "                os.remove({out})\n",
                    "            comm = edge_tts.Communicate({text}, {voice})\n",
                    "            await comm.save({out})\n",
                    "            if os.path.isfile({out}) and os.path.getsize({out}) > 128:\n",
                    "                print('TTS_SAVED:', {out}, os.path.getsize({out}))\n",
                    "                return\n",
                    "            last_err = f'empty audio (attempt {{attempt+1}})'\n",
                    "        except Exception as e:\n",
                    "            last_err = str(e)\n",
                    "        await asyncio.sleep(0.7 * (attempt + 1))\n",
                    "    raise RuntimeError(f'edge_tts failed after 3 attempts: {{last_err}}')\n",
                    "asyncio.run(main())\n"
                ),
                text = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".to_string()),
                voice = serde_json::to_string(voice).unwrap_or_else(|_| "\"vi-VN-HoaiMyNeural\"".to_string()),
                out = serde_json::to_string(&out_path.display().to_string()).unwrap_or_else(|_| "\"out.mp3\"".to_string()),
            );
            let edge_res = py_worker::run_python_snippet(&py_code, &media_dir.display().to_string(), 60, &[]).await;
            let mut sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            if edge_res.is_ok() && sz > 128 {
                return Ok(format!(
                    "Generated TTS audio ({voice}, {sz} bytes) -> {}",
                    out_path.display()
                ));
            }

            // Offline OS fallback (macOS `say` + `afconvert`, or Windows SAPI) so TTS never silently returns 0 bytes
            let _ = fs::remove_file(&out_path);
            #[cfg(target_os = "macos")]
            {
                let tmp_aiff = out_path.with_extension("aiff");
                let say_ok = tokio::process::Command::new("say")
                    .args(["-o", &tmp_aiff.display().to_string(), text])
                    .status()
                    .await
                    .map(|s| s.success())
                    .unwrap_or(false);
                if say_ok && tmp_aiff.is_file() {
                    let conv_ok = tokio::process::Command::new("afconvert")
                        .args([
                            "-f",
                            "m4af",
                            "-d",
                            "aac",
                            &tmp_aiff.display().to_string(),
                            &out_path.display().to_string(),
                        ])
                        .status()
                        .await
                        .map(|s| s.success())
                        .unwrap_or(false);
                    let _ = fs::remove_file(&tmp_aiff);
                    sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
                    if conv_ok && sz > 128 {
                        return Ok(format!(
                            "Generated TTS audio via macOS offline fallback ({sz} bytes; edge_tts transient error) -> {}",
                            out_path.display()
                        ));
                    }
                }
            }
            #[cfg(target_os = "windows")]
            {
                let ps = format!(
                    "Add-Type -AssemblyName System.Speech; \
                     $s = New-Object System.Speech.Synthesis.SpeechSynthesizer; \
                     $s.SetOutputToWaveFile('{}'); \
                     $s.Speak('{}'); \
                     $s.Dispose();",
                    out_path.display().to_string().replace('\'', "''"),
                    text.replace('\'', "''")
                );
                let win_ok = tokio::process::Command::new("powershell")
                    .args(["-NoProfile", "-Command", &ps])
                    .status()
                    .await
                    .map(|s| s.success())
                    .unwrap_or(false);
                sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
                if win_ok && sz > 128 {
                    return Ok(format!(
                        "Generated TTS audio via Windows SAPI offline fallback ({sz} bytes; edge_tts transient error) -> {}",
                        out_path.display()
                    ));
                }
            }

            Err(format!(
                "TTS failed to produce non-empty audio (0 bytes). edge_tts detail: {}",
                edge_res.err().unwrap_or_else(|| "empty output".to_string())
            ))
        }
        "generate_video" => {
            let prompt = args
                .get("prompt")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'prompt' for generate_video.")?
                .trim();
            let fal_key = cfg.media.fal_api_key.trim();
            if fal_key.is_empty() {
                return Err(
                    "Chưa cấu hình fal_api_key trong Cài đặt HQ Agent (Media) để tạo video."
                        .to_string(),
                );
            }
            let model = args
                .get("model")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or("fal-ai/wan/v2.1/text-to-video");
            let out_path = args
                .get("output_path")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    media_dir.join(format!("vid_{}.mp4", Utc::now().format("%Y%m%d_%H%M%S")))
                });

            let submit_url = format!("https://queue.fal.run/{model}");
            let mut payload = json!({ "prompt": prompt });
            if let Some(img) = args.get("image_url").and_then(|v| v.as_str()) {
                if !img.trim().is_empty() {
                    payload["image_url"] = json!(img.trim());
                }
            }
            let resp = http
                .post(&submit_url)
                .header("Authorization", format!("Key {fal_key}"))
                .json(&payload)
                .timeout(Duration::from_secs(60))
                .send()
                .await
                .map_err(|e| format!("fal.ai video submit failed: {e}"))?;
            let st = resp.status();
            let body: Value = resp
                .json()
                .await
                .map_err(|e| format!("fal.ai video JSON error: {e}"))?;
            if !st.is_success() {
                return Err(format!(
                    "fal.ai video HTTP {st}: {}",
                    truncate_chars(&body.to_string(), 300)
                ));
            }

            let final_body = if let Some(status_url) = body.get("status_url").and_then(|v| v.as_str()) {
                let response_url = body
                    .get("response_url")
                    .and_then(|v| v.as_str())
                    .unwrap_or(status_url)
                    .to_string();
                let mut completed = false;
                for _ in 0..45 {
                    tokio::time::sleep(Duration::from_secs(4)).await;
                    let poll = http
                        .get(status_url)
                        .header("Authorization", format!("Key {fal_key}"))
                        .timeout(Duration::from_secs(20))
                        .send()
                        .await
                        .map_err(|e| format!("fal.ai poll failed: {e}"))?
                        .json::<Value>()
                        .await
                        .unwrap_or(Value::Null);
                    match poll.get("status").and_then(|v| v.as_str()).unwrap_or("") {
                        "COMPLETED" => {
                            completed = true;
                            break;
                        }
                        "FAILED" | "CANCELLED" => {
                            return Err(format!("fal.ai video job failed: {poll}"));
                        }
                        _ => {}
                    }
                }
                if !completed {
                    return Err("fal.ai video generation timed out after 180s.".to_string());
                }
                http.get(&response_url)
                    .header("Authorization", format!("Key {fal_key}"))
                    .timeout(Duration::from_secs(30))
                    .send()
                    .await
                    .map_err(|e| format!("fal.ai fetch result failed: {e}"))?
                    .json::<Value>()
                    .await
                    .map_err(|e| format!("fal.ai result JSON error: {e}"))?
            } else {
                body
            };

            let vid_url = final_body
                .pointer("/video/url")
                .or_else(|| final_body.pointer("/data/video/url"))
                .or_else(|| final_body.pointer("/videos/0/url"))
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    format!(
                        "fal.ai video response missing video.url: {}",
                        truncate_chars(&final_body.to_string(), 280)
                    )
                })?;

            let bytes = http
                .get(vid_url)
                .timeout(Duration::from_secs(120))
                .send()
                .await
                .map_err(|e| format!("Download video failed: {e}"))?
                .bytes()
                .await
                .map_err(|e| format!("Read video bytes failed: {e}"))?;
            fs::write(&out_path, &bytes).map_err(|e| format!("Save video failed: {e}"))?;
            Ok(format!(
                "Generated video via fal.ai ({model}, {} bytes) -> {}",
                bytes.len(),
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
            "Unsupported media_generate action '{action}'. Use: generate_image, generate_video, tts, image_info."
        )),
    }
}

//! Deep Visual & Runtime UI Audit Engine (v6.5.0 — pure Rust + on-demand PIL pixel diff):
//! Inspired by `vercel-labs/agent-browser` (56.9k★ Rust), `ChromeDevTools/chrome-devtools-mcp` (64.8k★),
//! `microsoft/playwright-mcp` (41.5k★), and `argos-ci/argos`.
//!
//! Capabilities:
//! - Exact offending element culprits (`culprits.oversized_svgs`, `culprits.overflow_elements`,
//!   `culprits.broken_images`, `culprits.low_contrast`, `culprits.unlabeled_buttons`).
//! - Compact Accessibility Tree formatter from CDP `Accessibility.getFullAXTree`.
//! - Semantic Before/After metric diff + optional on-demand PIL pixel diff overlay PNG.
//! - Responsive matrix specs (desktop 1440x900, tablet 768x1024, mobile 390x844).
//! - Deterministic `UI_PASS` / `UI_FAIL` verdict usable by BOTH Vision and text-only models.

use crate::config::state_dir;
use crate::py_worker;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UiBaseline {
    pub id: String,
    pub url: String,
    pub viewport: String,
    pub captured_at: String,
    pub doc_status: Option<u64>,
    pub console_errors: usize,
    pub page_exceptions: usize,
    pub failed_requests: usize,
    pub metrics: Value,
    pub screenshot_path: Option<String>,
}

pub fn baselines_dir() -> PathBuf {
    state_dir().join("ui_baselines")
}

pub fn sanitize_id(raw: &str) -> String {
    let s: String = raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .take(48)
        .collect();
    if s.is_empty() {
        "default".to_string()
    } else {
        s
    }
}

pub fn save_baseline(baseline: &UiBaseline) -> Result<PathBuf, String> {
    let dir = baselines_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed creating baselines dir: {e}"))?;
    let path = dir.join(format!("{}.json", sanitize_id(&baseline.id)));
    let body = serde_json::to_string_pretty(baseline).map_err(|e| e.to_string())?;
    fs::write(&path, body).map_err(|e| format!("Failed saving baseline: {e}"))?;
    Ok(path)
}

pub fn load_baseline(id: &str) -> Result<UiBaseline, String> {
    let path = baselines_dir().join(format!("{}.json", sanitize_id(id)));
    let body = fs::read_to_string(&path)
        .map_err(|e| format!("Baseline '{}' not found at {}: {e}", id, path.display()))?;
    serde_json::from_str(&body).map_err(|e| format!("Malformed baseline JSON: {e}"))
}

/// Comprehensive JS runtime probe returning DOM/CSS metrics AND exact offending element culprits
/// (selector, size, computed styles) so even small/text-only LLMs know the exact CSS line to fix.
pub const DEEP_DOM_PROBE_JS: &str = r#"(() => {
    const cssPath = (el) => {
        if (!el || el.nodeType !== 1) return '';
        if (el.id) return '#' + el.id;
        const parts = [];
        let cur = el;
        for (let depth = 0; depth < 3 && cur && cur.nodeType === 1; depth++) {
            let p = cur.tagName.toLowerCase();
            if (cur.id) { parts.unshift('#' + cur.id); break; }
            const cls = (typeof cur.className === 'string' ? cur.className : '')
                .trim().split(/\s+/).filter(Boolean).slice(0, 2);
            if (cls.length) p += '.' + cls.join('.');
            parts.unshift(p);
            cur = cur.parentElement;
        }
        return parts.join(' > ');
    };
    const parseRgb = (str) => {
        const m = String(str || '').match(/rgba?\((\d+),\s*(\d+),\s*(\d+)(?:,\s*([\d.]+))?\)/);
        if (!m) return null;
        return { r: +m[1], g: +m[2], b: +m[3], a: m[4] === undefined ? 1 : +m[4] };
    };
    const lum = ({r, g, b}) => {
        const ch = [r, g, b].map(v => {
            const s = v / 255;
            return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
        });
        return 0.2126 * ch[0] + 0.7152 * ch[1] + 0.0722 * ch[2];
    };
    const contrastRatio = (c1, c2) => {
        const l1 = lum(c1), l2 = lum(c2);
        return (Math.max(l1, l2) + 0.05) / (Math.min(l1, l2) + 0.05);
    };
    const effectiveBg = (el) => {
        let cur = el;
        while (cur && cur.nodeType === 1) {
            const bg = parseRgb(getComputedStyle(cur).backgroundColor);
            if (bg && bg.a >= 0.85) return bg;
            cur = cur.parentElement;
        }
        return { r: 255, g: 255, b: 255, a: 1 };
    };

    const body = document.body;
    const bodyText = body ? (body.innerText || '').replace(/\s+/g, ' ').trim() : '';
    const allEls = Array.from(document.querySelectorAll('div,section,article,main,header,nav,h1,h2,h3,p,a,button,li,table,img,canvas,svg'));
    let visibleEls = 0;
    for (const el of allEls) {
        const st = getComputedStyle(el);
        if (st.display === 'none' || st.visibility === 'hidden' || parseFloat(st.opacity) === 0) continue;
        const r = el.getBoundingClientRect();
        if (r.width > 1 && r.height > 1) visibleEls++;
    }

    const imgs = Array.from(document.querySelectorAll('img'));
    const brokenImagesList = [];
    for (const img of imgs) {
        if (img.complete && img.naturalWidth === 0 && brokenImagesList.length < 5) {
            brokenImagesList.push({ selector: cssPath(img), src: (img.getAttribute('src') || '').slice(0, 120) });
        }
    }

    const oversizedSvgsList = [];
    for (const svg of Array.from(document.querySelectorAll('svg'))) {
        const r = svg.getBoundingClientRect();
        const prims = svg.querySelectorAll('path,circle,rect,polyline,line,polygon').length;
        if (r.width >= 250 && r.height >= 250 && !svg.hasAttribute('data-chart') && prims <= 12) {
            const st = getComputedStyle(svg);
            oversizedSvgsList.push({
                selector: cssPath(svg),
                width: Math.round(r.width),
                height: Math.round(r.height),
                display: st.display,
                hint: 'Add explicit width/height CSS rule (e.g. width: 20px; height: 20px; flex-shrink: 0)'
            });
        }
    }

    const clientW = document.documentElement.clientWidth;
    const scrollW = document.documentElement.scrollWidth;
    const overflowList = [];
    if (scrollW > clientW + 2) {
        for (const el of Array.from(document.querySelectorAll('*'))) {
            const st = getComputedStyle(el);
            if (st.display === 'none' || st.visibility === 'hidden') continue;
            const r = el.getBoundingClientRect();
            if (r.right > clientW + 4 && r.width > 40) {
                overflowList.push({
                    selector: cssPath(el),
                    right: Math.round(r.right),
                    width: Math.round(r.width),
                    client_width: clientW,
                    overflow_px: Math.round(r.right - clientW)
                });
                if (overflowList.length >= 6) break;
            }
        }
    }

    const lowContrastList = [];
    const textEls = Array.from(document.querySelectorAll('h1,h2,h3,p,a,button,span,label,li'));
    for (const el of textEls) {
        if (lowContrastList.length >= 5) break;
        const ownText = Array.from(el.childNodes).filter(n => n.nodeType === 3).map(n => n.textContent.trim()).join('');
        if (ownText.length < 3) continue;
        const r = el.getBoundingClientRect();
        if (r.width < 8 || r.height < 8) continue;
        const st = getComputedStyle(el);
        if (st.display === 'none' || st.visibility === 'hidden' || parseFloat(st.opacity) < 0.2) continue;
        const fg = parseRgb(st.color);
        if (!fg) continue;
        const bg = effectiveBg(el);
        const ratio = contrastRatio(fg, bg);
        const fsPx = parseFloat(st.fontSize) || 14;
        const minReq = fsPx >= 18 ? 3.0 : 4.5;
        if (ratio < minReq) {
            lowContrastList.push({
                selector: cssPath(el),
                text: ownText.slice(0, 40),
                ratio: Math.round(ratio * 100) / 100,
                required: minReq,
                color: st.color,
                bg: `rgb(${bg.r}, ${bg.g}, ${bg.b})`
            });
        }
    }

    const unlabeledBtns = [];
    for (const btn of Array.from(document.querySelectorAll('button, [role="button"]'))) {
        if (unlabeledBtns.length >= 5) break;
        const r = btn.getBoundingClientRect();
        if (r.width < 1 || r.height < 1) continue;
        const label = ((btn.innerText || '') + ' ' + (btn.getAttribute('aria-label') || '') + ' ' + (btn.getAttribute('title') || '')).trim();
        if (!label) unlabeledBtns.push(cssPath(btn));
    }

    let cssRulesCount = 0;
    for (const sheet of Array.from(document.styleSheets)) {
        try { cssRulesCount += sheet.cssRules ? sheet.cssRules.length : 0; } catch (_) {}
    }

    let blockingOverlays = 0;
    for (const el of Array.from(document.querySelectorAll('*'))) {
        const st = getComputedStyle(el);
        if (st.position === 'fixed' && st.display !== 'none' && st.visibility !== 'hidden' && parseFloat(st.opacity) > 0.7) {
            const r = el.getBoundingClientRect();
            if (r.width >= window.innerWidth * 0.9 && r.height >= window.innerHeight * 0.9 && parseInt(st.zIndex || '0', 10) >= 100) {
                blockingOverlays++;
            }
        }
    }

    const bst = body ? getComputedStyle(body) : null;
    return JSON.stringify({
        title: document.title || '',
        url: location.href || '',
        ready_state: document.readyState || '',
        body_text_len: bodyText.length,
        top_text_preview: bodyText.slice(0, 400),
        visible_elements: visibleEls,
        stylesheets_loaded: document.styleSheets.length,
        css_rules_count: cssRulesCount,
        broken_images: brokenImagesList.length,
        oversized_svgs: oversizedSvgsList.length,
        total_images: imgs.length,
        overflow_x: scrollW > clientW + 2,
        scroll_width: scrollW,
        client_width: clientW,
        root_height: Math.round(body ? body.getBoundingClientRect().height : 0),
        body_bg: bst ? bst.backgroundColor : '',
        body_color: bst ? bst.color : '',
        blocking_overlays: blockingOverlays,
        low_contrast_count: lowContrastList.length,
        unlabeled_buttons_count: unlabeledBtns.length,
        culprits: {
            oversized_svgs: oversizedSvgsList.slice(0, 5),
            overflow_elements: overflowList,
            broken_images: brokenImagesList,
            low_contrast: lowContrastList,
            unlabeled_buttons: unlabeledBtns
        }
    });
})()"#;

/// Actionable click JS modeled after `vercel-labs/agent-browser`:
/// Fails loudly (instead of lying "CLICKED") when element is hidden, disabled, outside viewport,
/// or covered by another element (e.g. a modal backdrop or giant unstyled SVG!).
pub fn build_actionable_click_js(selector: &str) -> String {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(() => {{
            const el = document.querySelector({sel_json});
            if (!el) return JSON.stringify({{ ok: false, error: 'NOT_FOUND', selector: {sel_json} }});
            if (el.disabled || el.getAttribute('aria-disabled') === 'true') {{
                return JSON.stringify({{ ok: false, error: 'DISABLED', selector: {sel_json} }});
            }}
            el.scrollIntoView({{ block: 'center', inline: 'center' }});
            const st = getComputedStyle(el);
            if (st.display === 'none' || st.visibility === 'hidden' || parseFloat(st.opacity) < 0.05) {{
                return JSON.stringify({{ ok: false, error: 'HIDDEN', selector: {sel_json} }});
            }}
            if (st.pointerEvents === 'none') {{
                return JSON.stringify({{ ok: false, error: 'POINTER_EVENTS_NONE', selector: {sel_json} }});
            }}
            const r = el.getBoundingClientRect();
            if (r.width < 1 || r.height < 1) {{
                return JSON.stringify({{ ok: false, error: 'ZERO_SIZE', selector: {sel_json} }});
            }}
            const cx = Math.min(Math.max(r.left + r.width / 2, 1), window.innerWidth - 2);
            const cy = Math.min(Math.max(r.top + r.height / 2, 1), window.innerHeight - 2);
            const topEl = document.elementFromPoint(cx, cy);
            if (topEl && topEl !== el && !el.contains(topEl) && !topEl.contains(el)) {{
                const blocker = (topEl.tagName || '').toLowerCase() +
                    (topEl.id ? '#' + topEl.id : '') +
                    (typeof topEl.className === 'string' && topEl.className.trim() ? '.' + topEl.className.trim().split(/\s+/).slice(0,2).join('.') : '');
                return JSON.stringify({{ ok: false, error: 'COVERED_BY', blocker, selector: {sel_json} }});
            }}
            el.click();
            return JSON.stringify({{ ok: true, tag: el.tagName, text: (el.innerText || '').trim().slice(0, 60) }});
        }})()"#
    )
}

/// Inspect computed box-model and key style properties for a target CSS selector.
pub fn build_inspect_styles_js(selector: &str) -> String {
    let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".to_string());
    format!(
        r#"(() => {{
            const els = Array.from(document.querySelectorAll({sel_json})).slice(0, 5);
            if (!els.length) return JSON.stringify({{ count: 0, selector: {sel_json}, elements: [] }});
            const keys = ['display','position','width','height','maxWidth','maxHeight','margin','padding','overflow','overflowX','fontSize','fontFamily','fontWeight','color','backgroundColor','zIndex','opacity','visibility','flex','gridTemplateColumns'];
            const out = els.map((el, i) => {{
                const r = el.getBoundingClientRect();
                const st = getComputedStyle(el);
                const computed = {{}};
                for (const k of keys) computed[k] = st[k];
                return {{
                    idx: i + 1,
                    tag: el.tagName.toLowerCase(),
                    id: el.id || '',
                    class_name: typeof el.className === 'string' ? el.className.slice(0, 100) : '',
                    rect: {{ x: Math.round(r.x), y: Math.round(r.y), width: Math.round(r.width), height: Math.round(r.height) }},
                    computed
                }};
            }});
            return JSON.stringify({{ count: els.length, selector: {sel_json}, elements: out }});
        }})()"#
    )
}

/// Format CDP `Accessibility.getFullAXTree` nodes into a compact, token-efficient semantic tree.
pub fn format_ax_tree(nodes: &[Value], max_lines: usize) -> String {
    let mut lines: Vec<String> = Vec::new();
    let interesting = |role: &str| {
        matches!(
            role,
            "heading"
                | "link"
                | "button"
                | "textbox"
                | "searchbox"
                | "combobox"
                | "checkbox"
                | "radio"
                | "switch"
                | "tab"
                | "dialog"
                | "navigation"
                | "main"
                | "banner"
                | "alert"
                | "img"
                | "listitem"
        )
    };
    let mut ref_idx = 1usize;
    for node in nodes {
        if node.get("ignored").and_then(|v| v.as_bool()).unwrap_or(false) {
            continue;
        }
        let role = node
            .pointer("/role/value")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !interesting(role) {
            continue;
        }
        let name = node
            .pointer("/name/value")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .replace('\n', " ");
        let name_trim = name.trim();
        let name_short: String = name_trim.chars().take(72).collect();
        let mut attrs: Vec<String> = Vec::new();
        if let Some(props) = node.get("properties").and_then(|v| v.as_array()) {
            for p in props {
                let pname = p.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if pname == "level" {
                    if let Some(lv) = p.pointer("/value/value").and_then(|v| v.as_u64()) {
                        attrs.push(format!("level={lv}"));
                    }
                } else if pname == "disabled"
                    && p.pointer("/value/value").and_then(|v| v.as_bool()).unwrap_or(false)
                {
                    attrs.push("disabled".to_string());
                }
            }
        }
        let interactive = matches!(
            role,
            "link" | "button" | "textbox" | "searchbox" | "combobox" | "checkbox" | "radio" | "switch" | "tab"
        );
        if interactive {
            attrs.push(format!("ref=a{ref_idx}"));
            ref_idx += 1;
        }
        let attr_s = if attrs.is_empty() {
            String::new()
        } else {
            format!(" [{}]", attrs.join(", "))
        };
        if name_short.is_empty() && matches!(role, "listitem" | "main" | "navigation" | "banner") {
            continue;
        }
        lines.push(format!("- {role} \"{name_short}\"{attr_s}"));
        if lines.len() >= max_lines {
            lines.push(format!("... (truncated at {max_lines} nodes)"));
            break;
        }
    }
    if lines.is_empty() {
        "(empty accessibility tree)".to_string()
    } else {
        lines.join("\n")
    }
}

/// Compare a baseline snapshot against a fresh audit snapshot (before -> after delta).
pub fn compute_metric_diff(before: &UiBaseline, after_metrics: &Value, after_console: usize, after_exc: usize, after_net: usize) -> Value {
    let g_i64 = |v: &Value, k: &str| v.get(k).and_then(|x| x.as_i64()).unwrap_or(0);
    let g_bool = |v: &Value, k: &str| v.get(k).and_then(|x| x.as_bool()).unwrap_or(false);

    let b_m = &before.metrics;
    let delta_i = |k: &str| {
        let bv = g_i64(b_m, k);
        let av = g_i64(after_metrics, k);
        json!({ "before": bv, "after": av, "delta": av - bv })
    };

    json!({
        "console_errors": { "before": before.console_errors, "after": after_console, "delta": (after_console as i64) - (before.console_errors as i64) },
        "page_exceptions": { "before": before.page_exceptions, "after": after_exc, "delta": (after_exc as i64) - (before.page_exceptions as i64) },
        "failed_requests": { "before": before.failed_requests, "after": after_net, "delta": (after_net as i64) - (before.failed_requests as i64) },
        "body_text_len": delta_i("body_text_len"),
        "visible_elements": delta_i("visible_elements"),
        "css_rules_count": delta_i("css_rules_count"),
        "oversized_svgs": delta_i("oversized_svgs"),
        "broken_images": delta_i("broken_images"),
        "root_height": delta_i("root_height"),
        "overflow_x": { "before": g_bool(b_m, "overflow_x"), "after": g_bool(after_metrics, "overflow_x") },
        "low_contrast_count": delta_i("low_contrast_count"),
    })
}

/// Optional on-demand PIL pixel diff between two PNG screenshots (0 MB idle RAM, zero new Rust crates).
/// Returns `(diff_pct, diff_png_path)` when Python + PIL are available.
pub async fn compute_pixel_diff_png(before_png: &Path, after_png: &Path, out_png: &Path) -> Option<(f64, PathBuf)> {
    if !before_png.is_file() || !after_png.is_file() {
        return None;
    }
    let script = format!(
        concat!(
            "import json\n",
            "from PIL import Image, ImageChops\n",
            "a = Image.open({a}).convert('RGB')\n",
            "b = Image.open({b}).convert('RGB')\n",
            "if a.size != b.size:\n",
            "    b = b.resize(a.size)\n",
            "diff = ImageChops.difference(a, b)\n",
            "px = list(diff.getdata())\n",
            "changed = sum(1 for r,g,bl in px if r+g+bl > 24)\n",
            "pct = round(100.0 * changed / max(1, len(px)), 2)\n",
            "overlay = b.copy()\n",
            "ov = overlay.load()\n",
            "df = diff.load()\n",
            "w, h = overlay.size\n",
            "for y in range(0, h, 1):\n",
            "    for x in range(0, w, 1):\n",
            "        r,g,bl = df[x,y]\n",
            "        if r+g+bl > 24:\n",
            "            ov[x,y] = (239, 68, 68)\n",
            "overlay.save({out})\n",
            "print(json.dumps({{'diff_pct': pct}}))\n"
        ),
        a = serde_json::to_string(&before_png.display().to_string()).ok()?,
        b = serde_json::to_string(&after_png.display().to_string()).ok()?,
        out = serde_json::to_string(&out_png.display().to_string()).ok()?,
    );
    let out = py_worker::run_python_snippet(&script, ".", 20, &[]).await.ok()?;
    for line in out.lines().rev() {
        if let Ok(v) = serde_json::from_str::<Value>(line.trim()) {
            if let Some(pct) = v.get("diff_pct").and_then(|x| x.as_f64()) {
                return Some((pct, out_png.to_path_buf()));
            }
        }
    }
    None
}

/// Returns viewport presets for responsive matrix auditing.
pub fn viewport_spec(preset: &str) -> Vec<(&'static str, u64, u64, f64, bool)> {
    match preset.trim().to_lowercase().as_str() {
        "mobile" => vec![("mobile", 390, 844, 2.0, true)],
        "tablet" => vec![("tablet", 768, 1024, 2.0, true)],
        "matrix" | "all" | "responsive" => vec![
            ("desktop", 1440, 900, 1.0, false),
            ("tablet", 768, 1024, 2.0, true),
            ("mobile", 390, 844, 2.0, true),
        ],
        _ => vec![("desktop", 1440, 900, 1.0, false)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_ax_tree_keeps_semantic_refs_and_skips_noise() {
        let nodes = vec![
            json!({ "role": { "value": "generic" }, "name": { "value": "ignored wrapper" } }),
            json!({ "role": { "value": "heading" }, "name": { "value": "Global News" }, "properties": [{ "name": "level", "value": { "value": 1 } }] }),
            json!({ "role": { "value": "button" }, "name": { "value": "Tìm kiếm" } }),
            json!({ "role": { "value": "textbox" }, "name": { "value": "Nhập từ khóa" }, "properties": [{ "name": "disabled", "value": { "value": true } }] }),
        ];
        let out = format_ax_tree(&nodes, 50);
        assert!(!out.contains("ignored wrapper"));
        assert!(out.contains("heading \"Global News\" [level=1]"));
        assert!(out.contains("button \"Tìm kiếm\" [ref=a1]"));
        assert!(out.contains("textbox \"Nhập từ khóa\" [disabled, ref=a2]"));
    }

    #[test]
    fn compute_metric_diff_reports_exact_deltas() {
        let before = UiBaseline {
            id: "b1".to_string(),
            url: "http://127.0.0.1:8090/".to_string(),
            viewport: "1440x900".to_string(),
            captured_at: "2026-12-26T00:00:00Z".to_string(),
            doc_status: Some(200),
            console_errors: 2,
            page_exceptions: 1,
            failed_requests: 1,
            metrics: json!({
                "oversized_svgs": 5,
                "overflow_x": true,
                "css_rules_count": 27,
                "root_height": 29349,
            }),
            screenshot_path: None,
        };
        let after = json!({
            "oversized_svgs": 0,
            "overflow_x": false,
            "css_rules_count": 120,
            "root_height": 2400,
        });
        let diff = compute_metric_diff(&before, &after, 0, 0, 0);
        assert_eq!(diff["oversized_svgs"]["delta"], -5);
        assert_eq!(diff["console_errors"]["delta"], -2);
        assert_eq!(diff["overflow_x"]["before"], true);
        assert_eq!(diff["overflow_x"]["after"], false);
        assert_eq!(diff["css_rules_count"]["delta"], 93);
    }

    #[test]
    fn viewport_spec_returns_matrix_of_three() {
        let m = viewport_spec("matrix");
        assert_eq!(m.len(), 3);
        assert_eq!(m[0].0, "desktop");
        assert_eq!(m[1].0, "tablet");
        assert_eq!(m[2].0, "mobile");
    }
}

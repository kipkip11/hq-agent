use crate::browser::BrowserManager;
use crate::config::{state_dir, HqAgentConfig};
use crate::design_studio;
use crate::office_cli;
use crate::py_worker;
use chrono::Utc;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

fn reports_dir() -> PathBuf {
    let d = state_dir().join("reports");
    let _ = fs::create_dir_all(&d);
    d
}

fn resolve_out_path(args: &Value, cwd: &str, prefix: &str, ext: &str) -> PathBuf {
    if let Some(raw) = args.get("output_path").and_then(|v| v.as_str()) {
        let t = raw.trim();
        if !t.is_empty() {
            let p = if let Some(rest) = t.strip_prefix("~/") {
                dirs::home_dir()
                    .unwrap_or_else(|| PathBuf::from("."))
                    .join(rest)
            } else if Path::new(t).is_absolute() {
                PathBuf::from(t)
            } else {
                PathBuf::from(cwd).join(t)
            };
            if let Some(parent) = p.parent() {
                let _ = fs::create_dir_all(parent);
            }
            return p;
        }
    }
    reports_dir().join(format!(
        "{prefix}_{}.{ext}",
        Utc::now().format("%Y%m%d_%H%M%S")
    ))
}

fn py_json_arg(val: &Value) -> String {
    serde_json::to_string(&val.to_string()).unwrap_or_else(|_| "\"null\"".to_string())
}

fn py_str_arg(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".to_string())
}

async fn append_office_qa(
    summary: String,
    out_path: &Path,
    cwd: &str,
    auto_preview: bool,
    http: &reqwest::Client,
    browser: &BrowserManager,
) -> String {
    let mut out = summary;
    if let Some(qa) = office_cli::quick_validate_if_available(out_path, cwd).await {
        out.push_str("\n\n");
        out.push_str(&qa);
    }
    if auto_preview && office_cli::find_officecli_binary().is_some() {
        let prev = office_cli::exec_office_studio(
            &json!({
                "action": "preview",
                "path": out_path.display().to_string(),
            }),
            cwd,
            http,
            browser,
        )
        .await;
        match prev {
            Ok(p) => {
                out.push_str("\n\n");
                out.push_str(&p);
            }
            Err(e) => {
                out.push_str(&format!("\n\nPreview skipped: {e}"));
            }
        }
    }
    out
}

async fn render_executive_html(
    title: &str,
    subtitle: &str,
    author: &str,
    markdown: &str,
    kpis: &Value,
    out_html: &Path,
    cwd: &str,
    theme: &design_studio::OfficeTheme,
) -> Result<(), String> {
    let py = format!(
        concat!(
            "import json, html, base64, os, re\n",
            "from markdown_it import MarkdownIt\n",
            "title = {title}\n",
            "subtitle = {subtitle}\n",
            "author = {author}\n",
            "md_src = {md}\n",
            "kpis = json.loads({kpis})\n",
            "out_path = {out}\n",
            "primary = '#' + {primary}\n",
            "secondary = '#' + {secondary}\n",
            "bg_light = '#' + {bg_light}\n",
            "text_dark = '#' + {text_dark}\n",
            "muted = '#' + {muted}\n",
            "border = '#' + {border}\n",
            "md = MarkdownIt('commonmark', {{'html': True, 'linkify': True, 'typographer': True}}).enable('table')\n",
            "def repl_mermaid(m):\n",
            "    return '<div class=\"mermaid\">' + html.escape(m.group(1).strip()) + '</div>'\n",
            "md_proc = re.sub(r'```mermaid\\s*\\n(.*?)```', repl_mermaid, md_src, flags=re.S)\n",
            "def repl_img(m):\n",
            "    alt, src = m.group(1), m.group(2).strip()\n",
            "    if os.path.isfile(src):\n",
            "        ext = os.path.splitext(src)[1].lower().lstrip('.') or 'png'\n",
            "        mime = 'image/jpeg' if ext in ('jpg','jpeg') else f'image/{{ext}}'\n",
            "        b64 = base64.b64encode(open(src,'rb').read()).decode()\n",
            "        return f'<figure><img src=\"data:{{mime}};base64,{{b64}}\" alt=\"{{html.escape(alt)}}\" /><figcaption>{{html.escape(alt)}}</figcaption></figure>'\n",
            "    return m.group(0)\n",
            "md_proc = re.sub(r'!\\[([^\\]]*)\\]\\(([^)]+)\\)', repl_img, md_proc)\n",
            "body_html = md.render(md_proc)\n",
            "kpi_html = ''\n",
            "if isinstance(kpis, list) and kpis:\n",
            "    cards = []\n",
            "    for k in kpis:\n",
            "        if isinstance(k, dict):\n",
            "            lbl = html.escape(str(k.get('label', '')))\n",
            "            val = html.escape(str(k.get('value', '')))\n",
            "            delta = html.escape(str(k.get('delta', '')))\n",
            "            cards.append(f'<div class=\"kpi-card\"><div class=\"kpi-lbl\">{{lbl}}</div><div class=\"kpi-val\">{{val}}</div>' + (f'<div class=\"kpi-delta\">{{delta}}</div>' if delta else '') + '</div>')\n",
            "    kpi_html = '<section class=\"kpi-grid\">' + ''.join(cards) + '</section>'\n",
            "doc = f'''<!doctype html><html lang=\"vi\"><head><meta charset=\"utf-8\" />\n",
            "<meta name=\"viewport\" content=\"width=device-width,initial-scale=1\" />\n",
            "<title>{{html.escape(title)}}</title>\n",
            "<style>\n",
            "@page {{ size: A4; margin: 18mm 16mm 18mm 16mm; }}\n",
            "body {{ font-family: 'Be Vietnam Pro', -apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Segoe UI', Roboto, Arial, sans-serif; color: {{text_dark}}; background: #ffffff; margin: 0; padding: 32px; line-height: 1.65; font-size: 14px; }}\n",
            ".container {{ max-width: 920px; margin: 0 auto; }}\n",
            "header.hero {{ border-bottom: 3px solid {{primary}}; padding-bottom: 18px; margin-bottom: 24px; }}\n",
            ".badge {{ display: inline-block; background: {{bg_light}}; color: {{primary}}; border: 1px solid {{border}}; font-weight: 700; font-size: 11px; letter-spacing: .06em; text-transform: uppercase; padding: 4px 10px; border-radius: 999px; margin-bottom: 10px; }}\n",
            "h1.doc-title {{ margin: 0 0 6px 0; font-size: 28px; line-height: 1.25; color: {{text_dark}}; }}\n",
            ".subtitle {{ margin: 0 0 10px 0; font-size: 15px; color: {{muted}}; }}\n",
            ".meta {{ font-size: 12px; color: {{muted}}; }}\n",
            ".kpi-grid {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(170px, 1fr)); gap: 12px; margin: 18px 0 26px 0; }}\n",
            ".kpi-card {{ background: {{bg_light}}; border: 1px solid {{border}}; border-top: 3px solid {{primary}}; border-radius: 10px; padding: 14px 16px; }}\n",
            ".kpi-lbl {{ font-size: 11px; text-transform: uppercase; letter-spacing: .04em; color: {{muted}}; font-weight: 600; }}\n",
            ".kpi-val {{ font-size: 22px; font-weight: 800; color: {{text_dark}}; margin-top: 4px; font-variant-numeric: tabular-nums; }}\n",
            ".kpi-delta {{ font-size: 12px; color: {{secondary}}; margin-top: 2px; font-weight: 600; }}\n",
            "h2 {{ color: {{primary}}; border-bottom: 1px solid {{border}}; padding-bottom: 6px; margin-top: 28px; font-size: 19px; page-break-after: avoid; }}\n",
            "h3 {{ color: {{text_dark}}; margin-top: 20px; font-size: 15.5px; page-break-after: avoid; }}\n",
            "table {{ width: 100%; border-collapse: collapse; margin: 14px 0 18px 0; font-size: 13px; }}\n",
            "th {{ background: {{primary}}; color: #ffffff; text-align: left; font-weight: 700; padding: 9px 11px; border: 1px solid {{primary}}; }}\n",
            "td {{ padding: 8px 11px; border: 1px solid {{border}}; vertical-align: top; }}\n",
            "tr:nth-child(even) td {{ background: {{bg_light}}; }}\n",
            "code {{ background: {{bg_light}}; padding: 2px 5px; border-radius: 4px; font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 12.5px; }}\n",
            "pre {{ background: #0f172a; color: #e2e8f0; padding: 14px 16px; border-radius: 10px; overflow-x: auto; font-size: 12.5px; line-height: 1.5; }}\n",
            "pre code {{ background: transparent; color: inherit; padding: 0; }}\n",
            "blockquote {{ border-left: 4px solid {{primary}}; margin: 14px 0; padding: 10px 14px; background: {{bg_light}}; color: {{text_dark}}; border-radius: 0 8px 8px 0; }}\n",
            "figure {{ margin: 18px 0; text-align: center; page-break-inside: avoid; }}\n",
            "figure img {{ max-width: 100%; border-radius: 10px; border: 1px solid {{border}}; }}\n",
            "figcaption {{ font-size: 12px; color: {{muted}}; margin-top: 6px; }}\n",
            ".mermaid {{ background: {{bg_light}}; border: 1px solid {{border}}; border-radius: 10px; padding: 14px; margin: 16px 0; text-align: center; }}\n",
            "footer {{ margin-top: 36px; padding-top: 12px; border-top: 1px solid {{border}}; font-size: 11.5px; color: {{muted}}; display: flex; justify-content: space-between; }}\n",
            "@media print {{ body {{ padding: 0; }} .container {{ max-width: 100%; }} }}\n",
            "</style></head><body><div class=\"container\">\n",
            "<header class=\"hero\"><span class=\"badge\">HQ Agent Executive Report</span>\n",
            "<h1 class=\"doc-title\">{{html.escape(title)}}</h1>\n",
            "{{f'<p class=\"subtitle\">{{html.escape(subtitle)}}</p>' if subtitle else ''}}\n",
            "<div class=\"meta\">Người lập: {{html.escape(author)}} · Ngày lập: {date}</div></header>\n",
            "{{kpi_html}}\n",
            "<main>{{body_html}}</main>\n",
            "<footer><span>Generated by HQ Agent Report Studio</span><span>{date}</span></footer>\n",
            "</div></body></html>'''\n",
            "open(out_path, 'w', encoding='utf-8').write(doc)\n",
            "print('HTML_OK', len(doc))\n"
        ),
        title = py_str_arg(title),
        subtitle = py_str_arg(subtitle),
        author = py_str_arg(author),
        md = py_str_arg(markdown),
        kpis = py_json_arg(kpis),
        out = py_str_arg(&out_html.display().to_string()),
        primary = py_str_arg(&theme.primary),
        secondary = py_str_arg(&theme.secondary),
        bg_light = py_str_arg(&theme.bg_light),
        text_dark = py_str_arg(&theme.text_dark),
        muted = py_str_arg(&theme.muted),
        border = py_str_arg(&theme.border),
        date = Utc::now().format("%Y-%m-%d %H:%M UTC"),
    );
    py_worker::run_python_snippet(&py, cwd, 45, &[]).await?;
    Ok(())
}

/// Executive Multi-Format Report & Chart Studio:
/// - HTML & A4 Unicode PDF (Chrome CDP)
/// - Styled Word (.docx) with cover, KPI cards, inline markdown formatting, styled tables, headers/footers & page numbers
/// - Formula-driven Excel (.xlsx) with live formulas, number formats, freeze panes, auto-filter, native charts & print setup
/// - 16:9 Widescreen PowerPoint (.pptx) with 8 curated layouts, design_studio theme palette, tables/charts & speaker notes
/// - Vietnamese-safe high-DPI Chart PNG (matplotlib)
/// Automatically runs `officecli validate` + `view issues` when OfficeCLI is installed, and optional `auto_preview=true`.
pub async fn exec_report_generator(
    args: &Value,
    cwd: &str,
    http: &reqwest::Client,
    browser: &BrowserManager,
) -> Result<String, String> {
    let format = args
        .get("format")
        .or_else(|| args.get("action"))
        .and_then(|v| v.as_str())
        .unwrap_or("html")
        .trim()
        .to_lowercase();
    let title = args
        .get("title")
        .and_then(|v| v.as_str())
        .unwrap_or("Executive Report");
    let subtitle = args.get("subtitle").and_then(|v| v.as_str()).unwrap_or("");
    let author = args
        .get("author")
        .and_then(|v| v.as_str())
        .unwrap_or("HQ Agent");
    let content = args
        .get("content")
        .or_else(|| args.get("markdown"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let kpis = args.get("kpis").cloned().unwrap_or(Value::Array(Vec::new()));
    let theme_id = args
        .get("theme")
        .or_else(|| args.get("style"))
        .and_then(|v| v.as_str())
        .unwrap_or("corporate-executive");
    let theme = design_studio::resolve_office_theme(theme_id);
    let auto_preview = args
        .get("auto_preview")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let theme_json = json!({
        "id": theme.id,
        "primary": theme.primary,
        "secondary": theme.secondary,
        "accent": theme.accent,
        "bg_light": theme.bg_light,
        "surface": theme.surface,
        "text_dark": theme.text_dark,
        "muted": theme.muted,
        "border": theme.border,
        "cover_bg": theme.cover_bg,
        "font_body": theme.font_body,
        "font_heading": theme.font_heading,
    });

    match format.as_str() {
        "html" => {
            let out_path = resolve_out_path(args, cwd, "report", "html");
            render_executive_html(title, subtitle, author, content, &kpis, &out_path, cwd, &theme)
                .await?;
            let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            Ok(format!(
                "Generated Executive HTML report ({sz} bytes, theme={}) -> {}",
                theme.id,
                out_path.display()
            ))
        }
        "pdf" => {
            let out_pdf = resolve_out_path(args, cwd, "report", "pdf");
            let tmp_html = out_pdf.with_extension("tmp.html");
            render_executive_html(title, subtitle, author, content, &kpis, &tmp_html, cwd, &theme)
                .await?;
            let cfg = HqAgentConfig::load_or_create();
            let res = browser
                .print_html_to_pdf(
                    http,
                    &cfg.browser.cdp_url,
                    cfg.browser.cdp_port,
                    &tmp_html,
                    &out_pdf,
                )
                .await;
            let _ = fs::remove_file(&tmp_html);
            let bytes = res?;
            Ok(format!(
                "Generated Executive PDF report ({bytes} bytes, A4 Unicode, theme={}) -> {}",
                theme.id,
                out_pdf.display()
            ))
        }
        "docx" | "word" => {
            let out_path = resolve_out_path(args, cwd, "report", "docx");
            let py = format!(
                concat!(
                    "import json, os, re\n",
                    "from docx import Document\n",
                    "from docx.shared import Inches, Pt, Cm, RGBColor\n",
                    "from docx.enum.text import WD_ALIGN_PARAGRAPH\n",
                    "from docx.enum.table import WD_TABLE_ALIGNMENT, WD_ALIGN_VERTICAL\n",
                    "from docx.oxml import OxmlElement, parse_xml\n",
                    "from docx.oxml.ns import qn, nsdecls\n",
                    "T = json.loads({theme})\n",
                    "def rgb(h): h=h.lstrip('#'); return RGBColor(int(h[0:2],16), int(h[2:4],16), int(h[4:6],16))\n",
                    "def insert_tcpr(tcPr, el, order):\n",
                    "    tag = el.tag.split('}}')[-1]\n",
                    "    idx = order.index(tag) if tag in order else len(order)\n",
                    "    for old in list(tcPr):\n",
                    "        if old.tag == el.tag: tcPr.remove(old)\n",
                    "    for pos, child in enumerate(list(tcPr)):\n",
                    "        ctag = child.tag.split('}}')[-1]\n",
                    "        if ctag in order and order.index(ctag) > idx:\n",
                    "            tcPr.insert(pos, el); return\n",
                    "    tcPr.append(el)\n",
                    "TCPR_ORDER = ['tcW','gridSpan','vMerge','tcBorders','shd','noWrap','tcMar','textDirection','tcFitText','vAlign']\n",
                    "PPR_ORDER = ['pStyle','keepNext','keepLines','pageBreakBefore','widowControl','numPr','pBdr','shd','tabs','spacing','ind','jc','outlineLvl','rPr']\n",
                    "def insert_ppr(pPr, el):\n",
                    "    insert_tcpr(pPr, el, PPR_ORDER)\n",
                    "def set_cell_bg(cell, hex_c):\n",
                    "    shd = parse_xml(f'<w:shd {{nsdecls(\"w\")}} w:val=\"clear\" w:color=\"auto\" w:fill=\"{{hex_c}}\"/>')\n",
                    "    insert_tcpr(cell._tc.get_or_add_tcPr(), shd, TCPR_ORDER)\n",
                    "def set_cell_margins(cell, top=90, bottom=90, left=130, right=130):\n",
                    "    tcPr = cell._tc.get_or_add_tcPr()\n",
                    "    tcMar = OxmlElement('w:tcMar')\n",
                    "    for k, v in (('top',top),('left',left),('bottom',bottom),('right',right)):\n",
                    "        el = OxmlElement(f'w:{{k}}'); el.set(qn('w:w'), str(v)); el.set(qn('w:type'), 'dxa'); tcMar.append(el)\n",
                    "    insert_tcpr(tcPr, tcMar, TCPR_ORDER)\n",
                    "def set_cell_borders(cell, color='CBD5E1', sz='4', top=None, bottom=None, left=None, right=None):\n",
                    "    tcPr = cell._tc.get_or_add_tcPr()\n",
                    "    tcBorders = OxmlElement('w:tcBorders')\n",
                    "    for side, cfg in (('top', top), ('left', left), ('bottom', bottom), ('right', right)):\n",
                    "        b = OxmlElement(f'w:{{side}}')\n",
                    "        if cfg is None:\n",
                    "            b.set(qn('w:val'), 'single'); b.set(qn('w:sz'), sz); b.set(qn('w:space'), '0'); b.set(qn('w:color'), color)\n",
                    "        elif cfg == 'none':\n",
                    "            b.set(qn('w:val'), 'none')\n",
                    "        else:\n",
                    "            c, s = cfg; b.set(qn('w:val'), 'single'); b.set(qn('w:sz'), str(s)); b.set(qn('w:space'), '0'); b.set(qn('w:color'), c)\n",
                    "        tcBorders.append(b)\n",
                    "    insert_tcpr(tcPr, tcBorders, TCPR_ORDER)\n",
                    "def add_p_border_bottom(p, color, sz='18'):\n",
                    "    pPr = p._p.get_or_add_pPr()\n",
                    "    pBdr = parse_xml(f'<w:pBdr {{nsdecls(\"w\")}}><w:bottom w:val=\"single\" w:sz=\"{{sz}}\" w:space=\"6\" w:color=\"{{color}}\"/></w:pBdr>')\n",
                    "    insert_ppr(pPr, pBdr)\n",
                    "def add_field(run, field_name):\n",
                    "    fld1 = parse_xml(f'<w:fldChar {{nsdecls(\"w\")}} w:fldCharType=\"begin\"/>')\n",
                    "    instr = parse_xml(f'<w:instrText {{nsdecls(\"w\")}} xml:space=\"preserve\"> {{field_name}} </w:instrText>')\n",
                    "    fld2 = parse_xml(f'<w:fldChar {{nsdecls(\"w\")}} w:fldCharType=\"end\"/>')\n",
                    "    run._r.append(fld1); run._r.append(instr); run._r.append(fld2)\n",
                    "TOKEN_RE = re.compile(r'(\\*\\*[^*]+\\*\\*|\\*[^*]+\\*|`[^`]+`|\\[[^\\]]+\\]\\([^)]+\\))')\n",
                    "def add_inline_md(p, text, base_size=10.5, base_color=None, font_name=None):\n",
                    "    bc = base_color or rgb(T['text_dark'])\n",
                    "    fn = font_name or T['font_body']\n",
                    "    pos = 0\n",
                    "    for m in TOKEN_RE.finditer(text):\n",
                    "        if m.start() > pos:\n",
                    "            r = p.add_run(text[pos:m.start()]); r.font.name = fn; r.font.size = Pt(base_size); r.font.color.rgb = bc\n",
                    "        tok = m.group(0)\n",
                    "        if tok.startswith('**') and tok.endswith('**'):\n",
                    "            r = p.add_run(tok[2:-2]); r.bold = True; r.font.name = fn; r.font.size = Pt(base_size); r.font.color.rgb = bc\n",
                    "        elif tok.startswith('*') and tok.endswith('*'):\n",
                    "            r = p.add_run(tok[1:-1]); r.italic = True; r.font.name = fn; r.font.size = Pt(base_size); r.font.color.rgb = bc\n",
                    "        elif tok.startswith('`') and tok.endswith('`'):\n",
                    "            r = p.add_run(tok[1:-1]); r.font.name = 'Courier New'; r.font.size = Pt(max(8.5, base_size - 1)); r.font.color.rgb = rgb(T['primary'])\n",
                    "        else:\n",
                    "            lm = re.match(r'^\\[([^\\]]+)\\]\\(([^)]+)\\)$', tok)\n",
                    "            label = lm.group(1) if lm else tok\n",
                    "            r = p.add_run(label); r.underline = True; r.font.name = fn; r.font.size = Pt(base_size); r.font.color.rgb = rgb(T['primary'])\n",
                    "        pos = m.end()\n",
                    "    if pos < len(text):\n",
                    "        r = p.add_run(text[pos:]); r.font.name = fn; r.font.size = Pt(base_size); r.font.color.rgb = bc\n",
                    "def set_col_widths(tbl, widths_cm):\n",
                    "    tbl.autofit = False\n",
                    "    tblPr = tbl._tbl.tblPr\n",
                    "    TBLPR_ORDER = ['tblStyle','tblpPr','tblOverlap','bidiVisual','tblStyleRowBandSize','tblStyleColBandSize','tblW','jc','tblCellSpacing','tblInd','tblBorders','shd','tblLayout','tblCellMar','tblLook']\n",
                    "    total_dxa = int(sum(w * 567 for w in widths_cm))\n",
                    "    insert_tcpr(tblPr, parse_xml(f'<w:tblW {{nsdecls(\"w\")}} w:w=\"{{total_dxa}}\" w:type=\"dxa\"/>'), TBLPR_ORDER)\n",
                    "    insert_tcpr(tblPr, parse_xml(f'<w:tblLayout {{nsdecls(\"w\")}} w:type=\"fixed\"/>'), TBLPR_ORDER)\n",
                    "    tblGrid = tbl._tbl.find(qn('w:tblGrid'))\n",
                    "    if tblGrid is not None: tbl._tbl.remove(tblGrid)\n",
                    "    grid = OxmlElement('w:tblGrid')\n",
                    "    for w in widths_cm:\n",
                    "        gc = OxmlElement('w:gridCol'); gc.set(qn('w:w'), str(int(w * 567))); grid.append(gc)\n",
                    "    tbl._tbl.insert(1, grid)\n",
                    "    for row in tbl.rows:\n",
                    "        for idx, w in enumerate(widths_cm):\n",
                    "            if idx < len(row.cells):\n",
                    "                c = row.cells[idx]; c.width = Cm(w)\n",
                    "                tcPr = c._tc.get_or_add_tcPr()\n",
                    "                insert_tcpr(tcPr, parse_xml(f'<w:tcW {{nsdecls(\"w\")}} w:w=\"{{int(w*567)}}\" w:type=\"dxa\"/>'), TCPR_ORDER)\n",
                    "doc = Document()\n",
                    "author_v = {author}\n",
                    "sec = doc.sections[0]\n",
                    "sec.page_width = Cm(21.0); sec.page_height = Cm(29.7)\n",
                    "sec.top_margin = Cm(2.0); sec.bottom_margin = Cm(1.9); sec.left_margin = Cm(2.0); sec.right_margin = Cm(2.0)\n",
                    "sec.different_first_page_header_footer = True\n",
                    "normal = doc.styles['Normal']; normal.font.name = T['font_body']; normal.font.size = Pt(10.5); normal.font.color.rgb = rgb(T['text_dark'])\n",
                    "normal.paragraph_format.line_spacing = 1.28; normal.paragraph_format.space_after = Pt(6)\n",
                    "# Configure running header & footer (page 2+)\n",
                    "hdr_p = sec.header.paragraphs[0]; hdr_p.alignment = WD_ALIGN_PARAGRAPH.RIGHT\n",
                    "hr = hdr_p.add_run({title}); hr.font.name = T['font_body']; hr.font.size = Pt(8.5); hr.font.color.rgb = rgb(T['muted'])\n",
                    "add_p_border_bottom(hdr_p, T['border'], '4')\n",
                    "ftr_p = sec.footer.paragraphs[0]; ftr_p.alignment = WD_ALIGN_PARAGRAPH.CENTER\n",
                    "fr1 = ftr_p.add_run(f'{{author_v}}  ·  Trang '); fr1.font.name = T['font_body']; fr1.font.size = Pt(8.5); fr1.font.color.rgb = rgb(T['muted'])\n",
                    "frp = ftr_p.add_run(); frp.font.name = T['font_body']; frp.font.size = Pt(8.5); frp.font.color.rgb = rgb(T['muted']); add_field(frp, 'PAGE')\n",
                    "fr2 = ftr_p.add_run(' / '); fr2.font.name = T['font_body']; fr2.font.size = Pt(8.5); fr2.font.color.rgb = rgb(T['muted'])\n",
                    "frn = ftr_p.add_run(); frn.font.name = T['font_body']; frn.font.size = Pt(8.5); frn.font.color.rgb = rgb(T['muted']); add_field(frn, 'NUMPAGES')\n",
                    "# Hero Header Block\n",
                    "badge_p = doc.add_paragraph(); badge_p.paragraph_format.space_after = Pt(4)\n",
                    "br = badge_p.add_run('BÁO CÁO ĐIỀU HÀNH'); br.bold = True; br.font.name = T['font_body']; br.font.size = Pt(8.5); br.font.color.rgb = rgb(T['primary'])\n",
                    "tp = doc.add_paragraph(); tp.paragraph_format.space_before = Pt(0); tp.paragraph_format.space_after = Pt(6)\n",
                    "tr_run = tp.add_run({title}); tr_run.bold = True; tr_run.font.name = T['font_heading']; tr_run.font.size = Pt(24); tr_run.font.color.rgb = rgb(T['text_dark'])\n",
                    "sub = {subtitle}\n",
                    "if sub:\n",
                    "    sp = doc.add_paragraph(); sp.paragraph_format.space_after = Pt(8)\n",
                    "    sr = sp.add_run(sub); sr.font.name = T['font_body']; sr.font.size = Pt(12); sr.font.color.rgb = rgb(T['muted'])\n",
                    "mp = doc.add_paragraph(); mp.paragraph_format.space_after = Pt(14)\n",
                    "mr = mp.add_run('Người lập: ' + {author} + '   ·   Ngày lập: {date}'); mr.font.name = T['font_body']; mr.font.size = Pt(9.5); mr.font.color.rgb = rgb(T['muted'])\n",
                    "add_p_border_bottom(mp, T['primary'], '18')\n",
                    "# KPI Cards\n",
                    "kpis = json.loads({kpis})\n",
                    "if isinstance(kpis, list) and kpis:\n",
                    "    kp_items = [k for k in kpis if isinstance(k, dict)][:5]\n",
                    "    if kp_items:\n",
                    "        kt = doc.add_table(rows=1, cols=len(kp_items)); kt.alignment = WD_TABLE_ALIGNMENT.CENTER\n",
                    "        w_each = 17.0 / len(kp_items)\n",
                    "        for i, k in enumerate(kp_items):\n",
                    "            c = kt.cell(0, i); set_cell_bg(c, T['bg_light']); set_cell_margins(c, 130, 130, 140, 140)\n",
                    "            set_cell_borders(c, T['border'], '4', top=(T['primary'], 18))\n",
                    "            cp = c.paragraphs[0]; cp.paragraph_format.space_after = Pt(2)\n",
                    "            r_lbl = cp.add_run(str(k.get('label', '')).upper()); r_lbl.bold = True; r_lbl.font.name = T['font_body']; r_lbl.font.size = Pt(7.5); r_lbl.font.color.rgb = rgb(T['muted'])\n",
                    "            vp = c.add_paragraph(); vp.paragraph_format.space_before = Pt(2); vp.paragraph_format.space_after = Pt(1)\n",
                    "            r_val = vp.add_run(str(k.get('value', ''))); r_val.bold = True; r_val.font.name = T['font_heading']; r_val.font.size = Pt(16); r_val.font.color.rgb = rgb(T['text_dark'])\n",
                    "            dl = str(k.get('delta', '')).strip()\n",
                    "            if dl:\n",
                    "                dp = c.add_paragraph(); dp.paragraph_format.space_after = Pt(0)\n",
                    "                r_dl = dp.add_run(dl); r_dl.bold = True; r_dl.font.name = T['font_body']; r_dl.font.size = Pt(8.5); r_dl.font.color.rgb = rgb(T['secondary'])\n",
                    "        set_col_widths(kt, [w_each] * len(kp_items))\n",
                    "        sp_after = doc.add_paragraph(); sp_after.paragraph_format.space_after = Pt(6)\n",
                    "def add_styled_heading(text, level):\n",
                    "    p = doc.add_heading(level=level)\n",
                    "    p.paragraph_format.keep_with_next = True\n",
                    "    sizes = {{1: 15.5, 2: 13.0, 3: 11.5}}\n",
                    "    p.paragraph_format.space_before = Pt(14 if level == 1 else 10)\n",
                    "    p.paragraph_format.space_after = Pt(5)\n",
                    "    r = p.add_run(text); r.bold = True; r.font.name = T['font_heading']; r.font.size = Pt(sizes.get(level, 11.5))\n",
                    "    r.font.color.rgb = rgb(T['primary'] if level == 1 else T['text_dark'])\n",
                    "    if level == 1: add_p_border_bottom(p, T['border'], '6')\n",
                    "lines = {md}.splitlines()\n",
                    "i = 0\n",
                    "while i < len(lines):\n",
                    "    ln = lines[i].rstrip()\n",
                    "    s = ln.strip()\n",
                    "    if not s: i += 1; continue\n",
                    "    if s.startswith('```'):\n",
                    "        code_lines = []\n",
                    "        i += 1\n",
                    "        while i < len(lines) and not lines[i].strip().startswith('```'):\n",
                    "            code_lines.append(lines[i]); i += 1\n",
                    "        i += 1\n",
                    "        ct = doc.add_table(rows=1, cols=1); cc = ct.cell(0, 0)\n",
                    "        set_cell_bg(cc, 'F1F5F9'); set_cell_margins(cc, 100, 100, 140, 140); set_cell_borders(cc, T['border'], '4')\n",
                    "        cp = cc.paragraphs[0]; cp.paragraph_format.space_after = Pt(0); cp.paragraph_format.line_spacing = 1.15\n",
                    "        cr = cp.add_run('\\n'.join(code_lines)); cr.font.name = 'Courier New'; cr.font.size = Pt(8.5); cr.font.color.rgb = rgb('0F172A')\n",
                    "        set_col_widths(ct, [17.0])\n",
                    "        doc.add_paragraph().paragraph_format.space_after = Pt(3)\n",
                    "        continue\n",
                    "    if s in ('---', '***', '___'):\n",
                    "        hp = doc.add_paragraph(); hp.paragraph_format.space_after = Pt(6); add_p_border_bottom(hp, T['border'], '6')\n",
                    "    elif s.startswith('### '): add_styled_heading(s[4:].strip(), 3)\n",
                    "    elif s.startswith('## '): add_styled_heading(s[3:].strip(), 2)\n",
                    "    elif s.startswith('# '): add_styled_heading(s[2:].strip(), 1)\n",
                    "    elif s.startswith('> '):\n",
                    "        q_lines = []\n",
                    "        while i < len(lines) and lines[i].strip().startswith('> '):\n",
                    "            q_lines.append(lines[i].strip()[2:].strip()); i += 1\n",
                    "        qt = doc.add_table(rows=1, cols=1); qc = qt.cell(0, 0)\n",
                    "        set_cell_bg(qc, T['bg_light']); set_cell_margins(qc, 110, 110, 160, 140)\n",
                    "        set_cell_borders(qc, T['border'], '4', top='none', bottom='none', right='none', left=(T['primary'], 24))\n",
                    "        qp = qc.paragraphs[0]; qp.paragraph_format.space_after = Pt(0)\n",
                    "        add_inline_md(qp, ' '.join(q_lines), base_size=10.0, base_color=rgb(T['text_dark']))\n",
                    "        set_col_widths(qt, [17.0])\n",
                    "        doc.add_paragraph().paragraph_format.space_after = Pt(3)\n",
                    "        continue\n",
                    "    elif s.startswith('|') and i + 1 < len(lines) and '---' in lines[i+1]:\n",
                    "        trows = []\n",
                    "        while i < len(lines) and lines[i].strip().startswith('|'):\n",
                    "            row = [c.strip() for c in lines[i].strip().strip('|').split('|')]\n",
                    "            if not all(set(c) <= set('-: ') for c in row): trows.append(row)\n",
                    "            i += 1\n",
                    "        if trows:\n",
                    "            cols = max(len(r) for r in trows)\n",
                    "            norm = [r + [''] * (cols - len(r)) for r in trows]\n",
                    "            tbl = doc.add_table(rows=len(norm), cols=cols); tbl.alignment = WD_TABLE_ALIGNMENT.CENTER\n",
                    "            # Estimate proportional widths from content length\n",
                    "            weights = [max(6, min(32, max(len(r[ci]) for r in norm[:12]))) for ci in range(cols)]\n",
                    "            w_sum = float(sum(weights)) or 1.0\n",
                    "            widths = [round(17.0 * w / w_sum, 2) for w in weights]\n",
                    "            for ri, r in enumerate(norm):\n",
                    "                tr_el = tbl.rows[ri]._tr.get_or_add_trPr()\n",
                    "                tr_el.append(OxmlElement('w:cantSplit'))\n",
                    "                if ri == 0: tr_el.append(OxmlElement('w:tblHeader'))\n",
                    "                for ci, val in enumerate(r):\n",
                    "                    cell = tbl.cell(ri, ci); cell.vertical_alignment = WD_ALIGN_VERTICAL.CENTER\n",
                    "                    set_cell_margins(cell, 85, 85, 110, 110)\n",
                    "                    if ri == 0:\n",
                    "                        set_cell_bg(cell, T['primary']); set_cell_borders(cell, T['primary'], '4')\n",
                    "                        p = cell.paragraphs[0]; p.paragraph_format.space_after = Pt(0)\n",
                    "                        run = p.add_run(re.sub(r'\\*\\*|\\*|`', '', val)); run.bold = True; run.font.name = T['font_body']; run.font.size = Pt(9.5); run.font.color.rgb = RGBColor(255,255,255)\n",
                    "                    else:\n",
                    "                        if ri % 2 == 0: set_cell_bg(cell, T['bg_light'])\n",
                    "                        set_cell_borders(cell, T['border'], '4')\n",
                    "                        p = cell.paragraphs[0]; p.paragraph_format.space_after = Pt(0)\n",
                    "                        add_inline_md(p, val, base_size=9.5)\n",
                    "            set_col_widths(tbl, widths)\n",
                    "            doc.add_paragraph().paragraph_format.space_after = Pt(4)\n",
                    "        continue\n",
                    "    elif re.match(r'^!\\[.*\\]\\((.+)\\)$', s):\n",
                    "        m = re.match(r'^!\\[([^\\]]*)\\]\\((.+)\\)$', s)\n",
                    "        cap, img_p = m.group(1).strip(), m.group(2).strip()\n",
                    "        if os.path.isfile(img_p):\n",
                    "            ip = doc.add_paragraph(); ip.alignment = WD_ALIGN_PARAGRAPH.CENTER; ip.paragraph_format.keep_with_next = bool(cap)\n",
                    "            ip.add_run().add_picture(img_p, width=Inches(6.2))\n",
                    "            if cap:\n",
                    "                cp = doc.add_paragraph(); cp.alignment = WD_ALIGN_PARAGRAPH.CENTER; cp.paragraph_format.space_after = Pt(8)\n",
                    "                cr = cp.add_run(cap); cr.italic = True; cr.font.name = T['font_body']; cr.font.size = Pt(8.5); cr.font.color.rgb = rgb(T['muted'])\n",
                    "    elif s.startswith('- ') or s.startswith('* '):\n",
                    "        bp = doc.add_paragraph(style='List Bullet'); bp.paragraph_format.space_after = Pt(3)\n",
                    "        add_inline_md(bp, s[2:].strip(), base_size=10.2)\n",
                    "    elif re.match(r'^\\d+\\.\\s+', s):\n",
                    "        txt_item = re.sub(r'^\\d+\\.\\s+', '', s)\n",
                    "        np = doc.add_paragraph(style='List Number'); np.paragraph_format.space_after = Pt(3)\n",
                    "        add_inline_md(np, txt_item, base_size=10.2)\n",
                    "    else:\n",
                    "        pp = doc.add_paragraph(); pp.paragraph_format.space_after = Pt(5.5)\n",
                    "        add_inline_md(pp, s, base_size=10.2)\n",
                    "    i += 1\n",
                    "doc.save({out})\n",
                    "print('DOCX_OK', os.path.getsize({out}))\n"
                ),
                title = py_str_arg(title),
                subtitle = py_str_arg(subtitle),
                author = py_str_arg(author),
                md = py_str_arg(content),
                kpis = py_json_arg(&kpis),
                theme = py_json_arg(&theme_json),
                out = py_str_arg(&out_path.display().to_string()),
                date = Utc::now().format("%d/%m/%Y"),
            );
            py_worker::run_python_snippet(&py, cwd, 90, &["python-docx".to_string()]).await?;
            let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            let msg = format!(
                "Generated Executive Word DOCX report ({sz} bytes, theme={}, styled cover/KPIs/tables/headers) -> {}",
                theme.id,
                out_path.display()
            );
            Ok(append_office_qa(msg, &out_path, cwd, auto_preview, http, browser).await)
        }
        "xlsx" | "excel" => {
            let out_path = resolve_out_path(args, cwd, "report", "xlsx");
            let sheets = args
                .get("sheets")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            let py = format!(
                concat!(
                    "import json, os, re\n",
                    "from openpyxl import Workbook\n",
                    "from openpyxl.styles import Font, PatternFill, Alignment, Border, Side\n",
                    "from openpyxl.utils import get_column_letter\n",
                    "from openpyxl.chart import BarChart, LineChart, PieChart, Reference\n",
                    "T = json.loads({theme})\n",
                    "thin = Side(style='thin', color=T['border'])\n",
                    "med_pri = Side(style='medium', color=T['primary'])\n",
                    "cell_border = Border(left=thin, right=thin, top=thin, bottom=thin)\n",
                    "hdr_border = Border(left=thin, right=thin, top=med_pri, bottom=med_pri)\n",
                    "total_border = Border(left=thin, right=thin, top=thin, bottom=med_pri)\n",
                    "wb = Workbook()\n",
                    "sheets = json.loads({sheets})\n",
                    "kpis = json.loads({kpis})\n",
                    "if not sheets:\n",
                    "    sheets = [{{'name': 'Summary', 'columns': ['Hạng mục', 'Nội dung'], 'rows': [[{title}, {md}]]}}]\n",
                    "def fmt_for_kind(kind):\n",
                    "    k = str(kind or '').lower()\n",
                    "    if k in ('currency_vnd','vnd'): return '#,##0 \"₫\"'\n",
                    "    if k in ('currency','usd'): return '$#,##0.00'\n",
                    "    if k in ('percent','pct','%'): return '0.0%'\n",
                    "    if k in ('int','integer'): return '#,##0'\n",
                    "    if k in ('float','decimal','num'): return '#,##0.00'\n",
                    "    return str(kind) if kind else None\n",
                    "# Optional KPI executive header sheet when kpis provided\n",
                    "first_used = False\n",
                    "if isinstance(kpis, list) and kpis:\n",
                    "    ws = wb.active; first_used = True; ws.title = 'Tong_Quan'\n",
                    "    ws.views.sheetView[0].showGridLines = False\n",
                    "    ws.merge_cells('B2:F2'); tcell = ws['B2']; tcell.value = {title}\n",
                    "    tcell.font = Font(name=T['font_heading'], size=18, bold=True, color=T['text_dark'])\n",
                    "    ws.merge_cells('B3:F3'); sc = ws['B3']; sc.value = {subtitle} or ('Người lập: ' + {author} + ' · Ngày: {date}')\n",
                    "    sc.font = Font(name=T['font_body'], size=10, color=T['muted'])\n",
                    "    ws.row_dimensions[2].height = 30; ws.row_dimensions[3].height = 18\n",
                    "    col_i = 2\n",
                    "    for k in [x for x in kpis if isinstance(x, dict)][:5]:\n",
                    "        lc = ws.cell(row=5, column=col_i, value=str(k.get('label','')).upper())\n",
                    "        lc.font = Font(name=T['font_body'], size=8.5, bold=True, color=T['muted'])\n",
                    "        lc.fill = PatternFill('solid', fgColor=T['bg_light']); lc.alignment = Alignment(horizontal='center', vertical='center')\n",
                    "        lc.border = Border(top=med_pri, left=thin, right=thin)\n",
                    "        vc = ws.cell(row=6, column=col_i, value=k.get('value',''))\n",
                    "        vc.font = Font(name=T['font_heading'], size=15, bold=True, color=T['primary'])\n",
                    "        vc.fill = PatternFill('solid', fgColor=T['bg_light']); vc.alignment = Alignment(horizontal='center', vertical='center')\n",
                    "        vc.border = Border(left=thin, right=thin)\n",
                    "        dc = ws.cell(row=7, column=col_i, value=str(k.get('delta','')))\n",
                    "        dc.font = Font(name=T['font_body'], size=9, bold=True, color=T['secondary'])\n",
                    "        dc.fill = PatternFill('solid', fgColor=T['bg_light']); dc.alignment = Alignment(horizontal='center', vertical='center')\n",
                    "        dc.border = Border(bottom=thin, left=thin, right=thin)\n",
                    "        ws.column_dimensions[get_column_letter(col_i)].width = 22\n",
                    "        col_i += 1\n",
                    "    ws.row_dimensions[5].height = 18; ws.row_dimensions[6].height = 28; ws.row_dimensions[7].height = 18\n",
                    "    ws.column_dimensions['A'].width = 3\n",
                    "for idx, sh in enumerate(sheets):\n",
                    "    ws = wb.active if (not first_used and idx == 0) else wb.create_sheet()\n",
                    "    first_used = True\n",
                    "    ws.title = re.sub(r'[\\\\/?*\\[\\]:]', '_', str(sh.get('name', f'Sheet{{idx+1}}')))[:31]\n",
                    "    ws.page_setup.orientation = ws.ORIENTATION_LANDSCAPE\n",
                    "    ws.page_setup.fitToWidth = 1; ws.page_setup.fitToHeight = 0\n",
                    "    ws.sheet_properties.pageSetUpPr.fitToPage = True\n",
                    "    cols = sh.get('columns') or []\n",
                    "    rows = sh.get('rows') or []\n",
                    "    num_fmts = sh.get('number_formats') or {{}}\n",
                    "    sh_title = sh.get('title') or ''\n",
                    "    start_row = 1\n",
                    "    if sh_title:\n",
                    "        end_col = max(2, len(cols))\n",
                    "        ws.merge_cells(start_row=1, start_column=1, end_row=1, end_column=end_col)\n",
                    "        tc = ws.cell(row=1, column=1, value=str(sh_title))\n",
                    "        tc.font = Font(name=T['font_heading'], size=14, bold=True, color=T['text_dark'])\n",
                    "        tc.alignment = Alignment(vertical='center')\n",
                    "        ws.row_dimensions[1].height = 26\n",
                    "        start_row = 3\n",
                    "    hdr_row = start_row\n",
                    "    if cols:\n",
                    "        for ci, c in enumerate(cols, 1):\n",
                    "            cell = ws.cell(row=hdr_row, column=ci, value=str(c))\n",
                    "            cell.font = Font(name=T['font_body'], bold=True, size=10, color='FFFFFF')\n",
                    "            cell.fill = PatternFill('solid', fgColor=T['primary'])\n",
                    "            cell.alignment = Alignment(horizontal='center', vertical='center', wrap_text=True)\n",
                    "            cell.border = hdr_border\n",
                    "        ws.row_dimensions[hdr_row].height = 26\n",
                    "        ws.freeze_panes = ws.cell(row=hdr_row + 1, column=1)\n",
                    "    data_start = hdr_row + 1 if cols else hdr_row\n",
                    "    numeric_cols = set()\n",
                    "    for ri, r in enumerate(rows):\n",
                    "        cur_r = data_start + ri\n",
                    "        vals = [r.get(c, '') for c in cols] if (isinstance(r, dict) and cols) else (list(r) if isinstance(r, list) else [r])\n",
                    "        for ci, raw_v in enumerate(vals, 1):\n",
                    "            val = raw_v.get('formula') if isinstance(raw_v, dict) and 'formula' in raw_v else raw_v\n",
                    "            if isinstance(val, dict): val = str(val)\n",
                    "            cell = ws.cell(row=cur_r, column=ci, value=val)\n",
                    "            is_formula = isinstance(val, str) and val.startswith('=')\n",
                    "            is_num = isinstance(val, (int, float)) and not isinstance(val, bool)\n",
                    "            if is_num or is_formula: numeric_cols.add(ci)\n",
                    "            cell.font = Font(name=T['font_body'], size=10, color='000000' if is_formula else ('1D4ED8' if is_num else T['text_dark']))\n",
                    "            if ri % 2 == 1: cell.fill = PatternFill('solid', fgColor=T['bg_light'])\n",
                    "            cell.border = cell_border\n",
                    "            cell.alignment = Alignment(horizontal='right' if (is_num or is_formula) else 'left', vertical='center', wrap_text=not (is_num or is_formula))\n",
                    "            cname = str(cols[ci-1]) if cols and ci-1 < len(cols) else ''\n",
                    "            nf = fmt_for_kind(num_fmts.get(cname) or num_fmts.get(str(ci-1)) or (raw_v.get('format') if isinstance(raw_v, dict) else None))\n",
                    "            if nf: cell.number_format = nf\n",
                    "            elif is_num and isinstance(val, float): cell.number_format = '#,##0.00'\n",
                    "            elif is_num: cell.number_format = '#,##0'\n",
                    "    data_end = data_start + len(rows) - 1\n",
                    "    # Auto live SUM total row when enabled (default True if numeric cols exist and >=2 rows)\n",
                    "    if sh.get('auto_totals', True) and len(rows) >= 2 and cols and numeric_cols:\n",
                    "        tr = data_end + 1\n",
                    "        for ci in range(1, len(cols) + 1):\n",
                    "            cell = ws.cell(row=tr, column=ci)\n",
                    "            cell.fill = PatternFill('solid', fgColor=T['bg_light']); cell.border = total_border\n",
                    "            cell.font = Font(name=T['font_body'], size=10, bold=True, color=T['text_dark'])\n",
                    "            if ci == 1 and ci not in numeric_cols:\n",
                    "                cell.value = 'Tổng cộng'\n",
                    "                cell.alignment = Alignment(horizontal='left', vertical='center')\n",
                    "            elif ci in numeric_cols:\n",
                    "                cl = get_column_letter(ci)\n",
                    "                cname = str(cols[ci-1])\n",
                    "                nf = fmt_for_kind(num_fmts.get(cname))\n",
                    "                fn = 'AVERAGE' if (nf and '%' in nf) else 'SUM'\n",
                    "                cell.value = f'={{fn}}({{cl}}{{data_start}}:{{cl}}{{data_end}})'\n",
                    "                cell.alignment = Alignment(horizontal='right', vertical='center')\n",
                    "                cell.number_format = nf or '#,##0.##'\n",
                    "        ws.row_dimensions[tr].height = 22\n",
                    "    # Explicit extra formulas\n",
                    "    for fm in (sh.get('formulas') or []):\n",
                    "        if isinstance(fm, dict) and fm.get('cell') and fm.get('formula'):\n",
                    "            fc = ws[str(fm['cell'])]; fc.value = str(fm['formula'])\n",
                    "            if fm.get('format'): fc.number_format = fmt_for_kind(fm['format'])\n",
                    "            if fm.get('bold', False): fc.font = Font(name=T['font_body'], size=10, bold=True, color=T['text_dark'])\n",
                    "    if cols and rows:\n",
                    "        last_col = get_column_letter(len(cols))\n",
                    "        ws.auto_filter.ref = f'A{{hdr_row}}:{{last_col}}{{data_end}}'\n",
                    "    for ci in range(1, max(1, len(cols)) + 1):\n",
                    "        cl = get_column_letter(ci)\n",
                    "        max_len = max((len(str(ws.cell(row=r_i, column=ci).value or '')) for r_i in range(hdr_row, max(hdr_row, data_end) + 1)), default=8)\n",
                    "        ws.column_dimensions[cl].width = min(46, max(13, max_len + 4))\n",
                    "    # Optional native Excel charts\n",
                    "    for ch_idx, ch in enumerate(sh.get('charts') or []):\n",
                    "        if not isinstance(ch, dict) or not rows: continue\n",
                    "        ctype = str(ch.get('type', 'bar')).lower()\n",
                    "        chart = LineChart() if ctype == 'line' else (PieChart() if ctype == 'pie' else BarChart())\n",
                    "        chart.title = str(ch.get('title', sh.get('name', 'Chart')))\n",
                    "        chart.style = 10\n",
                    "        cat_col = int(ch.get('cat_col', 1))\n",
                    "        val_cols = ch.get('val_cols') or sorted(numeric_cols)[:3]\n",
                    "        if not val_cols: continue\n",
                    "        cats = Reference(ws, min_col=cat_col, min_row=data_start, max_row=data_end)\n",
                    "        if ctype == 'pie':\n",
                    "            vc0 = int(val_cols[0])\n",
                    "            data_ref = Reference(ws, min_col=vc0, min_row=hdr_row, max_row=data_end)\n",
                    "            chart.add_data(data_ref, titles_from_data=True)\n",
                    "            chart.set_categories(cats)\n",
                    "        else:\n",
                    "            for vc in val_cols:\n",
                    "                data_ref = Reference(ws, min_col=int(vc), min_row=hdr_row, max_row=data_end)\n",
                    "                chart.add_data(data_ref, titles_from_data=True)\n",
                    "            chart.set_categories(cats)\n",
                    "            chart.y_axis.title = str(ch.get('ylabel', '')) or None\n",
                    "        chart.width = 16; chart.height = 9.5\n",
                    "        anchor = str(ch.get('anchor') or f'A{{data_end + 4 + ch_idx * 19}}')\n",
                    "        ws.add_chart(chart, anchor)\n",
                    "wb.save({out})\n",
                    "print('XLSX_OK', os.path.getsize({out}))\n"
                ),
                sheets = py_json_arg(&sheets),
                kpis = py_json_arg(&kpis),
                theme = py_json_arg(&theme_json),
                title = py_str_arg(title),
                subtitle = py_str_arg(subtitle),
                author = py_str_arg(author),
                md = py_str_arg(content),
                out = py_str_arg(&out_path.display().to_string()),
                date = Utc::now().format("%d/%m/%Y"),
            );
            py_worker::run_python_snippet(&py, cwd, 90, &["openpyxl".to_string()]).await?;
            let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            let msg = format!(
                "Generated Executive Excel XLSX workbook ({sz} bytes, theme={}, live formulas + formatting + charts) -> {}",
                theme.id,
                out_path.display()
            );
            Ok(append_office_qa(msg, &out_path, cwd, auto_preview, http, browser).await)
        }
        "pptx" | "slides" => {
            let out_path = resolve_out_path(args, cwd, "deck", "pptx");
            let slides = args
                .get("slides")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            let py = format!(
                concat!(
                    "import json, os\n",
                    "from pptx import Presentation\n",
                    "from pptx.util import Inches, Pt\n",
                    "from pptx.dml.color import RGBColor\n",
                    "from pptx.enum.text import PP_ALIGN, MSO_ANCHOR\n",
                    "from pptx.enum.shapes import MSO_SHAPE\n",
                    "T = json.loads({theme})\n",
                    "def rgb(h): h=h.lstrip('#'); return RGBColor(int(h[0:2],16), int(h[2:4],16), int(h[4:6],16))\n",
                    "prs = Presentation()\n",
                    "prs.slide_width = Inches(13.333); prs.slide_height = Inches(7.5)\n",
                    "BLANK = prs.slide_layouts[6]\n",
                    "def set_bg(slide, hex_c):\n",
                    "    fill = slide.background.fill; fill.solid(); fill.fore_color.rgb = rgb(hex_c)\n",
                    "def add_rect(slide, x, y, w, h, fill_hex, border_hex=None, rounded=False):\n",
                    "    shp_type = MSO_SHAPE.ROUNDED_RECTANGLE if rounded else MSO_SHAPE.RECTANGLE\n",
                    "    s = slide.shapes.add_shape(shp_type, Inches(x), Inches(y), Inches(w), Inches(h))\n",
                    "    s.fill.solid(); s.fill.fore_color.rgb = rgb(fill_hex)\n",
                    "    if border_hex:\n",
                    "        s.line.color.rgb = rgb(border_hex); s.line.width = Pt(1)\n",
                    "    else:\n",
                    "        s.line.fill.background()\n",
                    "    if rounded: s.adjustments[0] = 0.06\n",
                    "    return s\n",
                    "def add_txt(slide, x, y, w, h, text, size=16, bold=False, italic=False, color=None, font=None, align=PP_ALIGN.LEFT, valign=MSO_ANCHOR.TOP):\n",
                    "    tb = slide.shapes.add_textbox(Inches(x), Inches(y), Inches(w), Inches(h))\n",
                    "    tf = tb.text_frame; tf.word_wrap = True; tf.vertical_anchor = valign\n",
                    "    tf.margin_left = Inches(0.04); tf.margin_right = Inches(0.04); tf.margin_top = Inches(0.02); tf.margin_bottom = Inches(0.02)\n",
                    "    p = tf.paragraphs[0]; p.alignment = align\n",
                    "    r = p.add_run(); r.text = str(text)\n",
                    "    r.font.name = font or T['font_body']; r.font.size = Pt(size); r.font.bold = bold; r.font.italic = italic\n",
                    "    r.font.color.rgb = rgb(color or T['text_dark'])\n",
                    "    return tb\n",
                    "def add_bullets(slide, x, y, w, h, bullets, size=15, color=None):\n",
                    "    tb = slide.shapes.add_textbox(Inches(x), Inches(y), Inches(w), Inches(h))\n",
                    "    tf = tb.text_frame; tf.word_wrap = True\n",
                    "    for idx, b in enumerate(bullets[:8]):\n",
                    "        p = tf.paragraphs[0] if idx == 0 else tf.add_paragraph()\n",
                    "        p.space_after = Pt(10); p.line_spacing = 1.25\n",
                    "        r_dot = p.add_run(); r_dot.text = '▪  '; r_dot.font.name = T['font_body']; r_dot.font.size = Pt(size); r_dot.font.bold = True; r_dot.font.color.rgb = rgb(T['primary'])\n",
                    "        r = p.add_run(); r.text = str(b); r.font.name = T['font_body']; r.font.size = Pt(size); r.font.color.rgb = rgb(color or T['text_dark'])\n",
                    "def add_chrome(slide, title_text, slide_num, total_slides, eyebrow=''):\n",
                    "    set_bg(slide, T['surface'])\n",
                    "    add_rect(slide, 0, 0, 13.333, 0.08, T['primary'])\n",
                    "    if eyebrow:\n",
                    "        add_txt(slide, 0.7, 0.34, 10.5, 0.3, eyebrow.upper(), size=10, bold=True, color=T['primary'])\n",
                    "    add_txt(slide, 0.7, 0.62 if eyebrow else 0.42, 11.9, 0.72, title_text, size=26, bold=True, color=T['text_dark'], font=T['font_heading'])\n",
                    "    add_rect(slide, 0.7, 1.38, 11.933, 0.02, T['border'])\n",
                    "    add_rect(slide, 0.7, 6.95, 11.933, 0.015, T['border'])\n",
                    "    add_txt(slide, 0.7, 7.03, 9.5, 0.3, {title} + '   ·   ' + {author}, size=9.5, color=T['muted'])\n",
                    "    add_txt(slide, 11.4, 7.03, 1.233, 0.3, f'{{slide_num}} / {{total_slides}}', size=9.5, bold=True, color=T['muted'], align=PP_ALIGN.RIGHT)\n",
                    "def add_notes(slide, text):\n",
                    "    nt = str(text or '').strip()\n",
                    "    if nt:\n",
                    "        ns = slide.notes_slide; ns.notes_text_frame.text = nt\n",
                    "# Build Cover Slide\n",
                    "slides = json.loads({slides})\n",
                    "kpis = json.loads({kpis})\n",
                    "if not slides and {md}:\n",
                    "    cur_t, cur_b = 'Tổng quan', []\n",
                    "    for ln in {md}.splitlines():\n",
                    "        if ln.startswith('## '):\n",
                    "            if cur_b: slides.append({{'title': cur_t, 'bullets': cur_b}})\n",
                    "            cur_t, cur_b = ln[3:].strip(), []\n",
                    "        elif ln.strip() and not ln.startswith('# '): cur_b.append(ln.strip().lstrip('-* ').strip())\n",
                    "    if cur_b: slides.append({{'title': cur_t, 'bullets': cur_b}})\n",
                    "if not slides and isinstance(kpis, list) and kpis:\n",
                    "    slides.append({{'layout': 'kpi_cards', 'title': 'Chỉ số KPI nổi bật', 'kpis': kpis}})\n",
                    "total_slides = 1 + len(slides)\n",
                    "s0 = prs.slides.add_slide(BLANK); set_bg(s0, T['cover_bg'])\n",
                    "add_rect(s0, 0, 0, 0.22, 7.5, T['primary'])\n",
                    "add_rect(s0, 0.9, 1.75, 1.2, 0.08, T['accent'])\n",
                    "add_txt(s0, 0.9, 2.05, 10.8, 1.9, {title}, size=44, bold=True, color='FFFFFF', font=T['font_heading'], valign=MSO_ANCHOR.BOTTOM)\n",
                    "add_txt(s0, 0.9, 4.15, 9.6, 1.0, {subtitle} or 'Báo cáo trình bày điều hành', size=20, color='CBD5E1')\n",
                    "add_txt(s0, 0.9, 6.2, 10.0, 0.45, 'Người lập: ' + {author} + '   ·   {date}', size=13, color='94A3B8')\n",
                    "for s_idx, sl in enumerate(slides, 2):\n",
                    "    if not isinstance(sl, dict): continue\n",
                    "    layout = str(sl.get('layout', '')).strip().lower()\n",
                    "    stitle = str(sl.get('title', ''))\n",
                    "    eyebrow = str(sl.get('eyebrow', ''))\n",
                    "    bullets = sl.get('bullets') or []\n",
                    "    img = str(sl.get('image_path', '')).strip()\n",
                    "    sl_kpis = sl.get('kpis') or []\n",
                    "    tbl_data = sl.get('table') or None\n",
                    "    left_col = sl.get('left') or None\n",
                    "    right_col = sl.get('right') or None\n",
                    "    if not layout:\n",
                    "        if sl_kpis: layout = 'kpi_cards'\n",
                    "        elif tbl_data: layout = 'table'\n",
                    "        elif left_col and right_col: layout = 'two_column'\n",
                    "        elif img and os.path.isfile(img): layout = 'content_image'\n",
                    "        else: layout = 'content'\n",
                    "    slide = prs.slides.add_slide(BLANK)\n",
                    "    if layout == 'section':\n",
                    "        set_bg(slide, T['primary'])\n",
                    "        add_rect(slide, 0.9, 2.55, 1.0, 0.08, T['accent'])\n",
                    "        if eyebrow: add_txt(slide, 0.9, 2.0, 9.0, 0.45, eyebrow.upper(), size=13, bold=True, color='E2E8F0')\n",
                    "        add_txt(slide, 0.9, 2.85, 11.2, 1.8, stitle, size=38, bold=True, color='FFFFFF', font=T['font_heading'])\n",
                    "        if sl.get('subtitle'): add_txt(slide, 0.9, 4.75, 9.5, 0.9, str(sl['subtitle']), size=18, color='E2E8F0')\n",
                    "    elif layout == 'closing':\n",
                    "        set_bg(slide, T['cover_bg'])\n",
                    "        add_rect(slide, 0, 0, 13.333, 0.12, T['accent'])\n",
                    "        add_txt(slide, 1.0, 2.2, 11.333, 1.4, stitle or 'Cảm ơn & Thảo luận', size=42, bold=True, color='FFFFFF', font=T['font_heading'], align=PP_ALIGN.CENTER)\n",
                    "        if bullets:\n",
                    "            add_txt(slide, 2.0, 3.8, 9.333, 1.5, '  ·  '.join(str(b) for b in bullets[:4]), size=18, color='CBD5E1', align=PP_ALIGN.CENTER)\n",
                    "        add_txt(slide, 1.0, 6.2, 11.333, 0.45, {author} + '   ·   {date}', size=12, color='94A3B8', align=PP_ALIGN.CENTER)\n",
                    "    elif layout == 'kpi_cards':\n",
                    "        add_chrome(slide, stitle, s_idx, total_slides, eyebrow or 'Tổng quan chỉ số')\n",
                    "        cards = [k for k in (sl_kpis or kpis) if isinstance(k, dict)][:4]\n",
                    "        if cards:\n",
                    "            gap = 0.35; total_w = 11.933; cw = (total_w - gap * (len(cards) - 1)) / len(cards)\n",
                    "            for ci, k in enumerate(cards):\n",
                    "                cx = 0.7 + ci * (cw + gap)\n",
                    "                add_rect(slide, cx, 1.85, cw, 2.15, T['bg_light'], T['border'], rounded=True)\n",
                    "                add_rect(slide, cx, 1.85, cw, 0.1, T['primary'] if ci % 2 == 0 else T['accent'])\n",
                    "                add_txt(slide, cx + 0.25, 2.12, cw - 0.5, 0.38, str(k.get('label','')).upper(), size=11, bold=True, color=T['muted'])\n",
                    "                add_txt(slide, cx + 0.25, 2.58, cw - 0.5, 0.72, str(k.get('value','')), size=32, bold=True, color=T['text_dark'], font=T['font_heading'])\n",
                    "                if k.get('delta'):\n",
                    "                    add_txt(slide, cx + 0.25, 3.38, cw - 0.5, 0.38, str(k.get('delta','')), size=13, bold=True, color=T['secondary'])\n",
                    "        if bullets:\n",
                    "            add_rect(slide, 0.7, 4.4, 11.933, 2.15, T['bg_light'], T['border'], rounded=True)\n",
                    "            add_bullets(slide, 1.0, 4.65, 11.3, 1.75, bullets, size=14.5)\n",
                    "    elif layout == 'two_column':\n",
                    "        add_chrome(slide, stitle, s_idx, total_slides, eyebrow)\n",
                    "        l = left_col if isinstance(left_col, dict) else {{'title': 'Cột 1', 'bullets': bullets[:len(bullets)//2]}}\n",
                    "        r = right_col if isinstance(right_col, dict) else {{'title': 'Cột 2', 'bullets': bullets[len(bullets)//2:]}}\n",
                    "        for ci, col in enumerate((l, r)):\n",
                    "            cx = 0.7 + ci * 6.166\n",
                    "            add_rect(slide, cx, 1.8, 5.766, 4.8, T['bg_light'], T['border'], rounded=True)\n",
                    "            add_rect(slide, cx, 1.8, 5.766, 0.1, T['primary'] if ci == 0 else T['secondary'])\n",
                    "            add_txt(slide, cx + 0.3, 2.08, 5.166, 0.5, str(col.get('title','')), size=18, bold=True, color=T['primary'] if ci == 0 else T['secondary'])\n",
                    "            add_bullets(slide, cx + 0.3, 2.7, 5.166, 3.65, col.get('bullets') or [], size=14.5)\n",
                    "    elif layout == 'table' and isinstance(tbl_data, dict):\n",
                    "        add_chrome(slide, stitle, s_idx, total_slides, eyebrow)\n",
                    "        cols = tbl_data.get('columns') or []\n",
                    "        rows = tbl_data.get('rows') or []\n",
                    "        if cols:\n",
                    "            rn = min(len(rows), 10) + 1; cn = len(cols)\n",
                    "            t_shape = slide.shapes.add_table(rn, cn, Inches(0.7), Inches(1.8), Inches(11.933), Inches(min(4.8, 0.58 * rn)))\n",
                    "            tbl = t_shape.table\n",
                    "            for ci, htxt in enumerate(cols):\n",
                    "                cell = tbl.cell(0, ci); cell.fill.solid(); cell.fill.fore_color.rgb = rgb(T['primary'])\n",
                    "                p = cell.text_frame.paragraphs[0]; p.text = str(htxt); p.font.name = T['font_body']; p.font.size = Pt(12); p.font.bold = True; p.font.color.rgb = RGBColor(255,255,255)\n",
                    "            for ri, row in enumerate(rows[:10], 1):\n",
                    "                for ci in range(cn):\n",
                    "                    val = row[ci] if isinstance(row, list) and ci < len(row) else (row.get(cols[ci], '') if isinstance(row, dict) else '')\n",
                    "                    cell = tbl.cell(ri, ci); cell.fill.solid(); cell.fill.fore_color.rgb = rgb(T['bg_light'] if ri % 2 == 0 else T['surface'])\n",
                    "                    p = cell.text_frame.paragraphs[0]; p.text = str(val); p.font.name = T['font_body']; p.font.size = Pt(11.5); p.font.color.rgb = rgb(T['text_dark'])\n",
                    "    elif layout in ('content_image', 'chart') and img and os.path.isfile(img):\n",
                    "        add_chrome(slide, stitle, s_idx, total_slides, eyebrow)\n",
                    "        if bullets:\n",
                    "            add_rect(slide, 0.7, 1.8, 4.9, 4.8, T['bg_light'], T['border'], rounded=True)\n",
                    "            add_bullets(slide, 0.98, 2.1, 4.35, 4.2, bullets, size=14.5)\n",
                    "            add_rect(slide, 5.95, 1.8, 6.68, 4.8, T['surface'], T['border'], rounded=True)\n",
                    "            slide.shapes.add_picture(img, Inches(6.15), Inches(2.0), width=Inches(6.28))\n",
                    "        else:\n",
                    "            slide.shapes.add_picture(img, Inches(1.2), Inches(1.75), height=Inches(4.9))\n",
                    "    else:\n",
                    "        add_chrome(slide, stitle, s_idx, total_slides, eyebrow)\n",
                    "        add_rect(slide, 0.7, 1.8, 11.933, 4.8, T['bg_light'], T['border'], rounded=True)\n",
                    "        add_bullets(slide, 1.05, 2.15, 11.2, 4.15, bullets, size=16)\n",
                    "    add_notes(slide, sl.get('notes', ''))\n",
                    "prs.save({out})\n",
                    "print('PPTX_OK', len(prs.slides), os.path.getsize({out}))\n"
                ),
                title = py_str_arg(title),
                subtitle = py_str_arg(subtitle),
                author = py_str_arg(author),
                md = py_str_arg(content),
                slides = py_json_arg(&slides),
                kpis = py_json_arg(&kpis),
                theme = py_json_arg(&theme_json),
                out = py_str_arg(&out_path.display().to_string()),
                date = Utc::now().format("%d/%m/%Y"),
            );
            py_worker::run_python_snippet(&py, cwd, 90, &["python-pptx".to_string()]).await?;
            let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            let msg = format!(
                "Generated Executive 16:9 PowerPoint PPTX ({sz} bytes, theme={}, multi-layout + speaker notes) -> {}",
                theme.id,
                out_path.display()
            );
            Ok(append_office_qa(msg, &out_path, cwd, auto_preview, http, browser).await)
        }
        "chart" => {
            let out_path = resolve_out_path(args, cwd, "chart", "png");
            let chart_type = args
                .get("chart_type")
                .and_then(|v| v.as_str())
                .unwrap_or("bar")
                .to_lowercase();
            let labels = args
                .get("labels")
                .cloned()
                .unwrap_or(Value::Array(Vec::new()));
            let values = args
                .get("values")
                .cloned()
                .unwrap_or(Value::Array(Vec::new()));
            let series = args
                .get("series")
                .cloned()
                .unwrap_or(Value::Array(Vec::new()));
            let ylabel = args.get("ylabel").and_then(|v| v.as_str()).unwrap_or("");

            let py = format!(
                concat!(
                    "import json, os\n",
                    "import matplotlib\n",
                    "matplotlib.use('Agg')\n",
                    "import matplotlib.pyplot as plt\n",
                    "from matplotlib import font_manager\n",
                    "import numpy as np\n",
                    "T = json.loads({theme})\n",
                    "# Pick best installed font with full Vietnamese diacritic support\n",
                    "avail = {{f.name for f in font_manager.fontManager.ttflist}}\n",
                    "for cand in ['Be Vietnam Pro', 'Inter', 'Arial', 'Helvetica Neue', 'Helvetica', 'Noto Sans', 'DejaVu Sans']:\n",
                    "    if cand in avail:\n",
                    "        plt.rcParams['font.family'] = cand; break\n",
                    "plt.rcParams['axes.unicode_minus'] = False\n",
                    "labels = json.loads({labels})\n",
                    "values = json.loads({values})\n",
                    "series = json.loads({series})\n",
                    "ctype = {ctype}\n",
                    "fig, ax = plt.subplots(figsize=(9.2, 5.2), dpi=180)\n",
                    "fig.patch.set_facecolor('#FFFFFF')\n",
                    "ax.set_facecolor('#FFFFFF')\n",
                    "palette = ['#' + T['primary'], '#' + T['secondary'], '#' + T['accent'], '#10B981', '#8B5CF6', '#EF4444', '#14B8A6', '#64748B']\n",
                    "def fmt_v(v):\n",
                    "    try:\n",
                    "        fv = float(v)\n",
                    "        return f'{{fv:,.0f}}' if abs(fv) >= 100 or fv.is_integer() else f'{{fv:,.2f}}'\n",
                    "    except Exception: return str(v)\n",
                    "if isinstance(series, list) and series:\n",
                    "    x = np.arange(len(labels))\n",
                    "    if ctype == 'line':\n",
                    "        for i, s in enumerate(series):\n",
                    "            ax.plot(x, s.get('values', []), marker='o', linewidth=2.4, color=palette[i % len(palette)], label=s.get('name', f'S{{i+1}}'))\n",
                    "    else:\n",
                    "        w = 0.8 / max(1, len(series))\n",
                    "        for i, s in enumerate(series):\n",
                    "            bars = ax.bar(x + (i - (len(series)-1)/2)*w, s.get('values', []), w*0.92, color=palette[i % len(palette)], label=s.get('name', f'S{{i+1}}'))\n",
                    "            for b in bars:\n",
                    "                ax.text(b.get_x()+b.get_width()/2, b.get_height(), fmt_v(b.get_height()), ha='center', va='bottom', fontsize=8, color='#'+T['text_dark'])\n",
                    "    ax.set_xticks(x); ax.set_xticklabels(labels)\n",
                    "    ax.legend(frameon=False, ncol=min(4, len(series)), loc='upper center', bbox_to_anchor=(0.5, -0.14))\n",
                    "    ax.grid(axis='y', linestyle='--', alpha=0.35, color='#'+T['border'])\n",
                    "elif ctype == 'line':\n",
                    "    ax.plot(labels, values, marker='o', markersize=7, linewidth=2.6, color=palette[0])\n",
                    "    ax.fill_between(range(len(labels)), values, alpha=0.08, color=palette[0])\n",
                    "    for i, v in enumerate(values):\n",
                    "        ax.annotate(fmt_v(v), (i, v), textcoords='offset points', xytext=(0, 8), ha='center', fontsize=8.5, fontweight='bold', color='#'+T['text_dark'])\n",
                    "    ax.grid(True, linestyle='--', alpha=0.35, color='#'+T['border'])\n",
                    "elif ctype == 'pie':\n",
                    "    wedges, texts, autotexts = ax.pie(values, labels=labels, autopct='%1.1f%%', colors=palette[:len(values)], startangle=120, wedgeprops=dict(edgecolor='white', linewidth=2))\n",
                    "    for at in autotexts: at.set_color('white'); at.set_fontweight('bold'); at.set_fontsize(9)\n",
                    "elif ctype == 'horizontal_bar':\n",
                    "    bars = ax.barh(labels, values, color=[palette[i % len(palette)] for i in range(len(values))])\n",
                    "    for b in bars:\n",
                    "        ax.text(b.get_width(), b.get_y()+b.get_height()/2, '  '+fmt_v(b.get_width()), va='center', fontsize=8.5, fontweight='bold', color='#'+T['text_dark'])\n",
                    "    ax.grid(axis='x', linestyle='--', alpha=0.35, color='#'+T['border'])\n",
                    "else:\n",
                    "    bars = ax.bar(labels, values, color=[palette[i % len(palette)] for i in range(len(values))], width=0.62)\n",
                    "    for b in bars:\n",
                    "        ax.text(b.get_x()+b.get_width()/2, b.get_height(), fmt_v(b.get_height()), ha='center', va='bottom', fontsize=8.5, fontweight='bold', color='#'+T['text_dark'])\n",
                    "    ax.grid(axis='y', linestyle='--', alpha=0.35, color='#'+T['border'])\n",
                    "ax.spines['top'].set_visible(False); ax.spines['right'].set_visible(False)\n",
                    "ax.spines['left'].set_color('#'+T['border']); ax.spines['bottom'].set_color('#'+T['border'])\n",
                    "if {subtitle}:\n",
                    "    fig.text(0.065, 0.945, {title}, fontsize=14.5, fontweight='bold', color='#'+T['text_dark'], va='top')\n",
                    "    fig.text(0.065, 0.895, {subtitle}, fontsize=9.8, color='#'+T['muted'], va='top')\n",
                    "else:\n",
                    "    ax.set_title({title}, fontsize=14, fontweight='bold', color='#'+T['text_dark'], pad=16, loc='left')\n",
                    "if {ylabel}: ax.set_ylabel({ylabel}, color='#'+T['muted'], fontsize=10)\n",
                    "if ctype not in ('pie', 'horizontal_bar') and len(labels) > 6:\n",
                    "    plt.xticks(rotation=25, ha='right')\n",
                    "fig.text(0.985, 0.015, 'Nguồn: ' + {author}, ha='right', fontsize=8, color='#'+T['muted'])\n",
                    "plt.tight_layout(rect=[0.01, 0.035, 0.99, 0.86 if {subtitle} else 0.97])\n",
                    "plt.savefig({out}, dpi=180, facecolor='#FFFFFF')\n",
                    "plt.close(fig)\n",
                    "print('CHART_OK', os.path.getsize({out}))\n"
                ),
                labels = py_json_arg(&labels),
                values = py_json_arg(&values),
                series = py_json_arg(&series),
                theme = py_json_arg(&theme_json),
                ctype = py_str_arg(&chart_type),
                title = py_str_arg(title),
                subtitle = py_str_arg(subtitle),
                author = py_str_arg(author),
                ylabel = py_str_arg(ylabel),
                out = py_str_arg(&out_path.display().to_string()),
            );
            py_worker::run_python_snippet(&py, cwd, 90, &["matplotlib".to_string()]).await?;
            let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            Ok(format!(
                "Generated {chart_type} chart ({sz} bytes, theme={}, Vietnamese-safe font) -> {}\n[HQ_VISION_IMAGE:{}]",
                theme.id,
                out_path.display(),
                out_path.display()
            ))
        }
        _ => Err(format!(
            "Unsupported report_generator format '{format}'. Use: html, pdf, docx, xlsx, pptx, chart."
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers;
    use std::time::Instant;

    #[tokio::test]
    #[ignore = "Live integration smoke test generating DOCX/XLSX/PPTX/PNG and running OfficeCLI + Chrome CDP previews"]
    async fn smoke_generate_and_validate_office_suite_vi() {
        let out_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/office_qa");
        let _ = fs::remove_dir_all(&out_dir);
        fs::create_dir_all(&out_dir).expect("mkdir office_qa");

        let http = providers::build_http_client().expect("http");
        let browser = BrowserManager::new();

        // 1. Chart PNG (Vietnamese labels + multi-series)
        let chart_path = out_dir.join("doanh_thu_q4.png");
        let t0 = Instant::now();
        let chart_out = exec_report_generator(
            &json!({
                "format": "chart",
                "chart_type": "bar",
                "theme": "corporate-executive",
                "title": "Doanh thu theo Quý năm 2026 (Tỷ VNĐ)",
                "subtitle": "So sánh thực tế và kế hoạch mục tiêu",
                "author": "HQ Agent QA",
                "labels": ["Quý 1", "Quý 2", "Quý 3", "Quý 4"],
                "series": [
                    {"name": "Thực tế", "values": [12.4, 15.8, 18.2, 24.6]},
                    {"name": "Kế hoạch", "values": [11.5, 14.0, 17.5, 22.0]}
                ],
                "ylabel": "Tỷ VNĐ",
                "output_path": chart_path.display().to_string()
            }),
            ".",
            &http,
            &browser,
        )
        .await
        .expect("chart");
        let chart_ms = t0.elapsed().as_millis();
        assert!(chart_path.is_file());
        println!("CHART ({chart_ms}ms): {chart_out}");

        // 2. Word DOCX (styled cover, KPIs, bold/italic/code, callout, table, chart)
        let docx_path = out_dir.join("bao_cao_q4.docx");
        let t1 = Instant::now();
        let docx_out = exec_report_generator(
            &json!({
                "format": "docx",
                "theme": "corporate-executive",
                "title": "Báo cáo Kinh doanh Quý 4/2026",
                "subtitle": "Phân tích kết quả doanh thu, hiệu quả chi phí và kế hoạch 2027",
                "author": "Phòng Phân tích HQ",
                "kpis": [
                    {"label": "Doanh thu Q4", "value": "24,6 tỷ ₫", "delta": "+35,2% YoY"},
                    {"label": "Biên lợi nhuận", "value": "28,4%", "delta": "+2,1 pts"},
                    {"label": "Khách hàng mới", "value": "1.482", "delta": "+18,7% QoQ"},
                    {"label": "NPS", "value": "68", "delta": "Tốt"}
                ],
                "content": format!(
                    "# 1. Tóm tắt điều hành\n\
                     Trong **Quý 4/2026**, toàn hệ thống đạt **24,6 tỷ VNĐ**, vượt *11,8%* so với kế hoạch đề ra.\n\n\
                     > Điểm nhấn: Kênh B2B Enterprise đóng góp 58% tổng doanh thu mới với tỷ lệ giữ chân đạt `96,4%`.\n\n\
                     # 2. Chi tiết theo khu vực\n\
                     | Khu vực | Doanh thu (Tỷ ₫) | Kế hoạch (Tỷ ₫) | Hoàn thành |\n\
                     | --- | --- | --- | --- |\n\
                     | Miền Bắc | 9,8 | 8,5 | 115,3% |\n\
                     | Miền Trung | 4,2 | 4,0 | 105,0% |\n\
                     | Miền Nam | 10,6 | 9,5 | 111,6% |\n\n\
                     # 3. Biểu đồ tăng trưởng\n\
                     ![So sánh doanh thu thực tế và kế hoạch 2026]({})\n\n\
                     # 4. Khuyến nghị hành động\n\
                     - **Ngắn hạn:** Tập trung mở rộng đội ngũ Enterprise tại Miền Nam.\n\
                     - **Trung hạn:** Tự động hóa quy trình báo cáo và onboarding khách hàng.\n\
                     - **Dài hạn:** Chuẩn hóa dữ liệu CRM phục vụ dự báo bằng AI.\n",
                    chart_path.display()
                ),
                "output_path": docx_path.display().to_string()
            }),
            ".",
            &http,
            &browser,
        )
        .await
        .expect("docx");
        println!("DOCX ({}ms): {docx_out}", t1.elapsed().as_millis());
        assert!(docx_path.is_file());

        // 3. Excel XLSX (KPI sheet + live formulas + number formats + native bar chart)
        let xlsx_path = out_dir.join("tai_chinh_q4.xlsx");
        let t2 = Instant::now();
        let xlsx_out = exec_report_generator(
            &json!({
                "format": "xlsx",
                "theme": "stripe-fintech",
                "title": "Tổng hợp Doanh thu & Chi phí 2026",
                "author": "Phòng Tài chính HQ",
                "kpis": [
                    {"label": "Tổng doanh thu", "value": "71,0 tỷ ₫", "delta": "+22,4%"},
                    {"label": "Lợi nhuận gộp", "value": "20,2 tỷ ₫", "delta": "28,4%"},
                    {"label": "Đạt kế hoạch", "value": "109,2%", "delta": "Vượt KPI"}
                ],
                "sheets": [{
                    "name": "Doanh_Thu_2026",
                    "title": "Bảng tổng hợp Doanh thu theo Quý (Tỷ VNĐ)",
                    "columns": ["Quý", "Thực tế", "Kế hoạch", "Tỷ lệ đạt", "Chênh lệch"],
                    "rows": [
                        ["Quý 1", 12.4, 11.5, {"formula": "=B4/C4", "format": "percent"}, {"formula": "=B4-C4", "format": "float"}],
                        ["Quý 2", 15.8, 14.0, {"formula": "=B5/C5", "format": "percent"}, {"formula": "=B5-C5", "format": "float"}],
                        ["Quý 3", 18.2, 17.5, {"formula": "=B6/C6", "format": "percent"}, {"formula": "=B6-C6", "format": "float"}],
                        ["Quý 4", 24.6, 22.0, {"formula": "=B7/C7", "format": "percent"}, {"formula": "=B7-C7", "format": "float"}]
                    ],
                    "number_formats": {
                        "Thực tế": "float",
                        "Kế hoạch": "float",
                        "Tỷ lệ đạt": "percent",
                        "Chênh lệch": "float"
                    },
                    "auto_totals": true,
                    "charts": [{
                        "type": "bar",
                        "title": "Thực tế vs Kế hoạch 2026",
                        "cat_col": 1,
                        "val_cols": [2, 3],
                        "ylabel": "Tỷ VNĐ"
                    }]
                }],
                "output_path": xlsx_path.display().to_string()
            }),
            ".",
            &http,
            &browser,
        )
        .await
        .expect("xlsx");
        println!("XLSX ({}ms): {xlsx_out}", t2.elapsed().as_millis());
        assert!(xlsx_path.is_file());

        // 4. PowerPoint PPTX (16:9, 6 distinct layouts + speaker notes + chart)
        let pptx_path = out_dir.join("thuyet_trinh_q4.pptx");
        let t3 = Instant::now();
        let pptx_out = exec_report_generator(
            &json!({
                "format": "pptx",
                "theme": "corporate-executive",
                "title": "Tổng kết Kinh doanh 2026",
                "subtitle": "Kết quả nổi bật & Chiến lược tăng trưởng 2027",
                "author": "HQ Leadership",
                "kpis": [
                    {"label": "Doanh thu Q4", "value": "24,6 tỷ", "delta": "+35,2% YoY"},
                    {"label": "Biên LNG", "value": "28,4%", "delta": "+2,1 pts"},
                    {"label": "KH mới", "value": "1.482", "delta": "+18,7% QoQ"},
                    {"label": "Retention", "value": "96,4%", "delta": "Ổn định"}
                ],
                "slides": [
                    {
                        "layout": "kpi_cards",
                        "eyebrow": "Tóm tắt điều hành",
                        "title": "Chỉ số tăng trưởng nổi bật Quý 4/2026",
                        "bullets": [
                            "Doanh thu cả năm đạt 71,0 tỷ VNĐ — vượt 9,2% mục tiêu hội đồng.",
                            "Chi phí thu hút khách hàng (CAC) giảm 14% nhờ tự động hóa bán hàng."
                        ],
                        "notes": "Nhấn mạnh tốc độ tăng trưởng Q4 cao nhất trong 3 năm gần đây."
                    },
                    {
                        "layout": "chart",
                        "eyebrow": "Phân tích xu hướng",
                        "title": "Doanh thu thực tế vượt kế hoạch cả 4 quý",
                        "bullets": [
                            "Tăng trưởng liên tục từ 12,4 tỷ (Q1) lên 24,6 tỷ (Q4).",
                            "Miền Nam và Miền Bắc chiếm 83% tổng doanh thu.",
                            "Động lực chính đến từ hợp đồng doanh nghiệp dài hạn."
                        ],
                        "image_path": chart_path.display().to_string(),
                        "notes": "Chuyển sang phân tích cơ cấu vùng miền ở slide tiếp theo."
                    },
                    {
                        "layout": "two_column",
                        "eyebrow": "Đánh giá chiến lược",
                        "title": "Điểm mạnh cốt lõi & Rủi ro cần kiểm soát",
                        "left": {
                            "title": "Cơ hội & Lợi thế",
                            "bullets": [
                                "Tỷ lệ giữ chân khách hàng B2B đạt 96,4%.",
                                "Hệ thống AI Agent giảm 60% thời gian lập báo cáo."
                            ]
                        },
                        "right": {
                            "title": "Thách thức & Rủi ro",
                            "bullets": [
                                "Áp lực cạnh tranh giá tại thị trường miền Trung.",
                                "Cần nâng cao năng lực triển khai khách hàng lớn."
                            ]
                        },
                        "notes": "Đề xuất phương án giảm rủi ro triển khai bằng chuẩn hóa quy trình."
                    },
                    {
                        "layout": "table",
                        "eyebrow": "Số liệu chi tiết",
                        "title": "Kết quả theo khu vực địa lý (Q4/2026)",
                        "table": {
                            "columns": ["Khu vực", "Thực tế (Tỷ ₫)", "Kế hoạch (Tỷ ₫)", "Hoàn thành"],
                            "rows": [
                                ["Miền Bắc", "9,8", "8,5", "115,3%"],
                                ["Miền Trung", "4,2", "4,0", "105,0%"],
                                ["Miền Nam", "10,6", "9,5", "111,6%"]
                            ]
                        },
                        "notes": "Miền Bắc đạt tỷ lệ hoàn thành kế hoạch cao nhất."
                    },
                    {
                        "layout": "closing",
                        "title": "Cảm ơn & Thảo luận",
                        "bullets": ["Liên hệ: HQ Strategy Team", "Kế hoạch Q1/2027 sẵn sàng"],
                        "notes": "Mở phần hỏi đáp."
                    }
                ],
                "output_path": pptx_path.display().to_string()
            }),
            ".",
            &http,
            &browser,
        )
        .await
        .expect("pptx");
        println!("PPTX ({}ms): {pptx_out}", t3.elapsed().as_millis());
        // 4b. Visual QA preview of PPTX & DOCX via OfficeCLI + Chrome CDP (when Chrome CDP available)
        if office_cli::find_officecli_binary().is_some() {
            for doc_p in [&docx_path, &xlsx_path, &pptx_path] {
                let _ = office_cli::exec_office_studio(
                    &json!({"action": "preview", "path": doc_p.display().to_string()}),
                    ".",
                    &http,
                    &browser,
                )
                .await
                .map(|m| println!("PREVIEW {}: {}", doc_p.file_name().unwrap().to_string_lossy(), m));
            }
        }
        assert!(pptx_path.is_file());
    }
}

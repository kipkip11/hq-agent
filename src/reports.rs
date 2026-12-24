use crate::browser::BrowserManager;
use crate::config::{state_dir, HqAgentConfig};
use crate::py_worker;
use chrono::Utc;
use serde_json::Value;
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
                dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(rest)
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

async fn render_executive_html(
    title: &str,
    subtitle: &str,
    author: &str,
    markdown: &str,
    kpis: &Value,
    out_html: &Path,
    cwd: &str,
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
            "md = MarkdownIt('commonmark', {{'html': True, 'linkify': True, 'typographer': True}}).enable('table')\n",
            "# Convert ```mermaid blocks to <div class='mermaid'>\n",
            "def repl_mermaid(m):\n",
            "    return '<div class=\"mermaid\">' + html.escape(m.group(1).strip()) + '</div>'\n",
            "md_proc = re.sub(r'```mermaid\\s*\\n(.*?)```', repl_mermaid, md_src, flags=re.S)\n",
            "# Inline local image paths as base64 data URIs so HTML & PDF are 100% self-contained\n",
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
            "body {{ font-family: -apple-system, BlinkMacSystemFont, 'SF Pro Text', 'Segoe UI', Roboto, 'Noto Sans', Arial, sans-serif; color: #0f172a; background: #ffffff; margin: 0; padding: 32px; line-height: 1.65; font-size: 14px; }}\n",
            ".container {{ max-width: 920px; margin: 0 auto; }}\n",
            "header.hero {{ border-bottom: 2px solid #2563eb; padding-bottom: 18px; margin-bottom: 24px; }}\n",
            ".badge {{ display: inline-block; background: #eff6ff; color: #1d4ed8; font-weight: 700; font-size: 11px; letter-spacing: .06em; text-transform: uppercase; padding: 4px 10px; border-radius: 999px; margin-bottom: 10px; }}\n",
            "h1.doc-title {{ margin: 0 0 6px 0; font-size: 28px; line-height: 1.25; color: #0f172a; }}\n",
            ".subtitle {{ margin: 0 0 10px 0; font-size: 15px; color: #475569; }}\n",
            ".meta {{ font-size: 12px; color: #64748b; }}\n",
            ".kpi-grid {{ display: grid; grid-template-columns: repeat(auto-fit, minmax(170px, 1fr)); gap: 12px; margin: 18px 0 26px 0; }}\n",
            ".kpi-card {{ background: #f8fafc; border: 1px solid #e2e8f0; border-radius: 12px; padding: 14px 16px; }}\n",
            ".kpi-lbl {{ font-size: 11px; text-transform: uppercase; letter-spacing: .04em; color: #64748b; font-weight: 600; }}\n",
            ".kpi-val {{ font-size: 22px; font-weight: 800; color: #0f172a; margin-top: 4px; }}\n",
            ".kpi-delta {{ font-size: 12px; color: #2563eb; margin-top: 2px; font-weight: 600; }}\n",
            "h2 {{ color: #1e293b; border-bottom: 1px solid #e2e8f0; padding-bottom: 6px; margin-top: 28px; font-size: 19px; page-break-after: avoid; }}\n",
            "h3 {{ color: #334155; margin-top: 20px; font-size: 15.5px; page-break-after: avoid; }}\n",
            "table {{ width: 100%; border-collapse: collapse; margin: 14px 0 18px 0; font-size: 13px; }}\n",
            "th {{ background: #f1f5f9; color: #0f172a; text-align: left; font-weight: 700; padding: 9px 11px; border: 1px solid #cbd5e1; }}\n",
            "td {{ padding: 8px 11px; border: 1px solid #e2e8f0; vertical-align: top; }}\n",
            "tr:nth-child(even) td {{ background: #f8fafc; }}\n",
            "code {{ background: #f1f5f9; padding: 2px 5px; border-radius: 4px; font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; font-size: 12.5px; }}\n",
            "pre {{ background: #0f172a; color: #e2e8f0; padding: 14px 16px; border-radius: 10px; overflow-x: auto; font-size: 12.5px; line-height: 1.5; }}\n",
            "pre code {{ background: transparent; color: inherit; padding: 0; }}\n",
            "blockquote {{ border-left: 4px solid #2563eb; margin: 14px 0; padding: 8px 14px; background: #f8fafc; color: #334155; border-radius: 0 8px 8px 0; }}\n",
            "figure {{ margin: 18px 0; text-align: center; page-break-inside: avoid; }}\n",
            "figure img {{ max-width: 100%; border-radius: 10px; border: 1px solid #e2e8f0; }}\n",
            "figcaption {{ font-size: 12px; color: #64748b; margin-top: 6px; }}\n",
            ".mermaid {{ background: #f8fafc; border: 1px solid #e2e8f0; border-radius: 10px; padding: 14px; margin: 16px 0; text-align: center; }}\n",
            "footer {{ margin-top: 36px; padding-top: 12px; border-top: 1px solid #e2e8f0; font-size: 11.5px; color: #94a3b8; display: flex; justify-content: space-between; }}\n",
            "@media print {{ body {{ padding: 0; }} .container {{ max-width: 100%; }} }}\n",
            "</style></head><body><div class=\"container\">\n",
            "<header class=\"hero\"><span class=\"badge\">HQ Agent Executive Report</span>\n",
            "<h1 class=\"doc-title\">{{html.escape(title)}}</h1>\n",
            "{{f'<p class=\"subtitle\">{{html.escape(subtitle)}}</p>' if subtitle else ''}}\n",
            "<div class=\"meta\">Người lập: {{html.escape(author)}} · Ngày lập: {date}</div></header>\n",
            "{{kpi_html}}\n",
            "<main>{{body_html}}</main>\n",
            "<footer><span>Generated by HQ Agent v4.0 Report Studio</span><span>{date}</span></footer>\n",
            "</div></body></html>'''\n",
            "open(out_path, 'w', encoding='utf-8').write(doc)\n",
            "print('HTML_OK', len(doc))\n"
        ),
        title = serde_json::to_string(title).unwrap_or_default(),
        subtitle = serde_json::to_string(subtitle).unwrap_or_default(),
        author = serde_json::to_string(author).unwrap_or_default(),
        md = serde_json::to_string(markdown).unwrap_or_default(),
        kpis = serde_json::to_string(&kpis.to_string()).unwrap_or_else(|_| "\"[]\"".to_string()),
        out = serde_json::to_string(&out_html.display().to_string()).unwrap_or_default(),
        date = Utc::now().format("%Y-%m-%d %H:%M UTC"),
    );
    py_worker::run_python_snippet(&py, cwd, 45, &[]).await?;
    Ok(())
}

/// Executive Multi-Format Report & Chart Studio (HTML, PDF via Chrome CDP, DOCX, XLSX, PPTX, Chart PNG).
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
        .unwrap_or("HQ Agent v4.0");
    let content = args
        .get("content")
        .or_else(|| args.get("markdown"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let kpis = args.get("kpis").cloned().unwrap_or(Value::Array(Vec::new()));

    match format.as_str() {
        "html" => {
            let out_path = resolve_out_path(args, cwd, "report", "html");
            render_executive_html(title, subtitle, author, content, &kpis, &out_path, cwd).await?;
            let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            Ok(format!(
                "Generated Executive HTML report ({sz} bytes) -> {}",
                out_path.display()
            ))
        }
        "pdf" => {
            let out_pdf = resolve_out_path(args, cwd, "report", "pdf");
            let tmp_html = out_pdf.with_extension("tmp.html");
            render_executive_html(title, subtitle, author, content, &kpis, &tmp_html, cwd).await?;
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
                "Generated Executive PDF report ({bytes} bytes, A4 Unicode) -> {}",
                out_pdf.display()
            ))
        }
        "docx" | "word" => {
            let out_path = resolve_out_path(args, cwd, "report", "docx");
            let py = format!(
                concat!(
                    "import json, os, re\n",
                    "from docx import Document\n",
                    "from docx.shared import Inches, Pt\n",
                    "doc = Document()\n",
                    "doc.add_heading({title}, level=0)\n",
                    "sub = {subtitle}\n",
                    "if sub: doc.add_paragraph(sub)\n",
                    "doc.add_paragraph(f'Author: {{{author}}} · Generated: {date}')\n",
                    "kpis = json.loads({kpis})\n",
                    "if isinstance(kpis, list) and kpis:\n",
                    "    tbl = doc.add_table(rows=2, cols=len(kpis))\n",
                    "    tbl.style = 'Table Grid'\n",
                    "    for i, k in enumerate(kpis):\n",
                    "        if isinstance(k, dict):\n",
                    "            tbl.cell(0, i).text = str(k.get('label', ''))\n",
                    "            tbl.cell(1, i).text = str(k.get('value', ''))\n",
                    "lines = {md}.splitlines()\n",
                    "i = 0\n",
                    "while i < len(lines):\n",
                    "    ln = lines[i].rstrip()\n",
                    "    s = ln.strip()\n",
                    "    if not s:\n",
                    "        i += 1; continue\n",
                    "    if s.startswith('### '): doc.add_heading(s[4:].strip(), level=3)\n",
                    "    elif s.startswith('## '): doc.add_heading(s[3:].strip(), level=2)\n",
                    "    elif s.startswith('# '): doc.add_heading(s[2:].strip(), level=1)\n",
                    "    elif s.startswith('|') and i + 1 < len(lines) and '---' in lines[i+1]:\n",
                    "        trows = []\n",
                    "        while i < len(lines) and lines[i].strip().startswith('|'):\n",
                    "            row = [c.strip() for c in lines[i].strip().strip('|').split('|')]\n",
                    "            if not all(set(c) <= set('-: ') for c in row): trows.append(row)\n",
                    "            i += 1\n",
                    "        if trows:\n",
                    "            cols = max(len(r) for r in trows)\n",
                    "            tbl = doc.add_table(rows=len(trows), cols=cols)\n",
                    "            tbl.style = 'Table Grid'\n",
                    "            for ri, r in enumerate(trows):\n",
                    "                for ci, val in enumerate(r): tbl.cell(ri, ci).text = val\n",
                    "        continue\n",
                    "    elif re.match(r'^!\\[.*\\]\\((.+)\\)$', s):\n",
                    "        m = re.match(r'^!\\[.*\\]\\((.+)\\)$', s)\n",
                    "        img_p = m.group(1).strip()\n",
                    "        if os.path.isfile(img_p): doc.add_picture(img_p, width=Inches(5.8))\n",
                    "    elif s.startswith('- ') or s.startswith('* '):\n",
                    "        doc.add_paragraph(s[2:].strip(), style='List Bullet')\n",
                    "    else:\n",
                    "        doc.add_paragraph(s)\n",
                    "    i += 1\n",
                    "doc.save({out})\n",
                    "print('DOCX_OK', os.path.getsize({out}))\n"
                ),
                title = serde_json::to_string(title).unwrap_or_default(),
                subtitle = serde_json::to_string(subtitle).unwrap_or_default(),
                author = serde_json::to_string(author).unwrap_or_default(),
                md = serde_json::to_string(content).unwrap_or_default(),
                kpis = serde_json::to_string(&kpis.to_string()).unwrap_or_else(|_| "\"[]\"".to_string()),
                out = serde_json::to_string(&out_path.display().to_string()).unwrap_or_default(),
                date = Utc::now().format("%Y-%m-%d"),
            );
            py_worker::run_python_snippet(&py, cwd, 90, &["python-docx".to_string()]).await?;
            let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            Ok(format!(
                "Generated Word DOCX report ({sz} bytes) -> {}",
                out_path.display()
            ))
        }
        "xlsx" | "excel" => {
            let out_path = resolve_out_path(args, cwd, "report", "xlsx");
            let sheets = args
                .get("sheets")
                .cloned()
                .unwrap_or_else(|| Value::Array(Vec::new()));
            let py = format!(
                concat!(
                    "import json, os\n",
                    "from openpyxl import Workbook\n",
                    "from openpyxl.styles import Font, PatternFill\n",
                    "wb = Workbook()\n",
                    "sheets = json.loads({sheets})\n",
                    "if not sheets:\n",
                    "    sheets = [{{'name': 'Summary', 'columns': ['Title', 'Content'], 'rows': [[{title}, {md}]]}}]\n",
                    "for idx, sh in enumerate(sheets):\n",
                    "    ws = wb.active if idx == 0 else wb.create_sheet()\n",
                    "    ws.title = str(sh.get('name', f'Sheet{{idx+1}}'))[:31]\n",
                    "    cols = sh.get('columns') or []\n",
                    "    rows = sh.get('rows') or []\n",
                    "    if cols:\n",
                    "        ws.append(cols)\n",
                    "        for cell in ws[1]:\n",
                    "            cell.font = Font(bold=True, color='FFFFFF')\n",
                    "            cell.fill = PatternFill('solid', fgColor='1D4ED8')\n",
                    "    for r in rows:\n",
                    "        if isinstance(r, dict) and cols:\n",
                    "            ws.append([r.get(c, '') for c in cols])\n",
                    "        elif isinstance(r, list):\n",
                    "            ws.append(r)\n",
                    "    for col in ws.columns:\n",
                    "        max_len = max((len(str(c.value or '')) for c in col), default=8)\n",
                    "        ws.column_dimensions[col[0].column_letter].width = min(48, max(12, max_len + 3))\n",
                    "wb.save({out})\n",
                    "print('XLSX_OK', os.path.getsize({out}))\n"
                ),
                sheets = serde_json::to_string(&sheets.to_string()).unwrap_or_else(|_| "\"[]\"".to_string()),
                title = serde_json::to_string(title).unwrap_or_default(),
                md = serde_json::to_string(content).unwrap_or_default(),
                out = serde_json::to_string(&out_path.display().to_string()).unwrap_or_default(),
            );
            py_worker::run_python_snippet(&py, cwd, 90, &["openpyxl".to_string()]).await?;
            let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            Ok(format!(
                "Generated Excel XLSX workbook ({sz} bytes) -> {}",
                out_path.display()
            ))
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
                    "from pptx.util import Inches\n",
                    "prs = Presentation()\n",
                    "s0 = prs.slides.add_slide(prs.slide_layouts[0])\n",
                    "s0.shapes.title.text = {title}\n",
                    "if len(s0.placeholders) > 1: s0.placeholders[1].text = {subtitle} or f'Generated by {{{author}}}'\n",
                    "slides = json.loads({slides})\n",
                    "if not slides and {md}:\n",
                    "    # Auto-split Markdown by ## headings\n",
                    "    cur_t, cur_b = 'Overview', []\n",
                    "    for ln in {md}.splitlines():\n",
                    "        if ln.startswith('## '):\n",
                    "            if cur_b: slides.append({{'title': cur_t, 'bullets': cur_b}})\n",
                    "            cur_t, cur_b = ln[3:].strip(), []\n",
                    "        elif ln.strip(): cur_b.append(ln.strip().lstrip('-* ').strip())\n",
                    "    if cur_b: slides.append({{'title': cur_t, 'bullets': cur_b}})\n",
                    "for sl in slides:\n",
                    "    slide = prs.slides.add_slide(prs.slide_layouts[1])\n",
                    "    slide.shapes.title.text = str(sl.get('title', ''))\n",
                    "    tf = slide.placeholders[1].text_frame\n",
                    "    tf.clear()\n",
                    "    for idx, b in enumerate((sl.get('bullets') or [])[:8]):\n",
                    "        p = tf.paragraphs[0] if idx == 0 else tf.add_paragraph()\n",
                    "        p.text = str(b)\n",
                    "    img = str(sl.get('image_path', '')).strip()\n",
                    "    if img and os.path.isfile(img):\n",
                    "        slide.shapes.add_picture(img, Inches(5.2), Inches(1.8), width=Inches(4.4))\n",
                    "prs.save({out})\n",
                    "print('PPTX_OK', os.path.getsize({out}))\n"
                ),
                title = serde_json::to_string(title).unwrap_or_default(),
                subtitle = serde_json::to_string(subtitle).unwrap_or_default(),
                author = serde_json::to_string(author).unwrap_or_default(),
                md = serde_json::to_string(content).unwrap_or_default(),
                slides = serde_json::to_string(&slides.to_string()).unwrap_or_else(|_| "\"[]\"".to_string()),
                out = serde_json::to_string(&out_path.display().to_string()).unwrap_or_default(),
            );
            py_worker::run_python_snippet(&py, cwd, 90, &["python-pptx".to_string()]).await?;
            let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            Ok(format!(
                "Generated PowerPoint PPTX presentation ({sz} bytes) -> {}",
                out_path.display()
            ))
        }
        "chart" => {
            let out_path = resolve_out_path(args, cwd, "chart", "png");
            let chart_type = args
                .get("chart_type")
                .and_then(|v| v.as_str())
                .unwrap_or("bar")
                .to_lowercase();
            let labels = args.get("labels").cloned().unwrap_or(Value::Array(Vec::new()));
            let values = args.get("values").cloned().unwrap_or(Value::Array(Vec::new()));
            let ylabel = args.get("ylabel").and_then(|v| v.as_str()).unwrap_or("");

            let py = format!(
                concat!(
                    "import json, os\n",
                    "import matplotlib\n",
                    "matplotlib.use('Agg')\n",
                    "import matplotlib.pyplot as plt\n",
                    "labels = json.loads({labels})\n",
                    "values = json.loads({values})\n",
                    "ctype = {ctype}\n",
                    "fig, ax = plt.subplots(figsize=(8.5, 4.8), dpi=160)\n",
                    "colors = ['#2563eb','#0ea5e9','#10b981','#f59e0b','#8b5cf6','#ef4444','#14b8a6','#64748b']\n",
                    "if ctype == 'line':\n",
                    "    ax.plot(labels, values, marker='o', linewidth=2.4, color='#2563eb')\n",
                    "    ax.grid(True, linestyle='--', alpha=0.35)\n",
                    "elif ctype == 'pie':\n",
                    "    ax.pie(values, labels=labels, autopct='%1.1f%%', colors=colors[:len(values)], startangle=120)\n",
                    "elif ctype == 'horizontal_bar':\n",
                    "    ax.barh(labels, values, color=colors[:len(values)])\n",
                    "    ax.grid(axis='x', linestyle='--', alpha=0.35)\n",
                    "else:\n",
                    "    ax.bar(labels, values, color=[colors[i % len(colors)] for i in range(len(values))])\n",
                    "    ax.grid(axis='y', linestyle='--', alpha=0.35)\n",
                    "ax.set_title({title}, fontsize=13, fontweight='bold', pad=12)\n",
                    "if {ylabel}: ax.set_ylabel({ylabel})\n",
                    "if ctype not in ('pie', 'horizontal_bar') and len(labels) > 6:\n",
                    "    plt.xticks(rotation=25, ha='right')\n",
                    "plt.tight_layout()\n",
                    "plt.savefig({out}, dpi=160)\n",
                    "plt.close(fig)\n",
                    "print('CHART_OK', os.path.getsize({out}))\n"
                ),
                labels = serde_json::to_string(&labels.to_string()).unwrap_or_else(|_| "\"[]\"".to_string()),
                values = serde_json::to_string(&values.to_string()).unwrap_or_else(|_| "\"[]\"".to_string()),
                ctype = serde_json::to_string(&chart_type).unwrap_or_default(),
                title = serde_json::to_string(title).unwrap_or_default(),
                ylabel = serde_json::to_string(ylabel).unwrap_or_default(),
                out = serde_json::to_string(&out_path.display().to_string()).unwrap_or_default(),
            );
            py_worker::run_python_snippet(&py, cwd, 90, &["matplotlib".to_string()]).await?;
            let sz = fs::metadata(&out_path).map(|m| m.len()).unwrap_or(0);
            Ok(format!(
                "Generated {chart_type} chart ({sz} bytes) -> {}\n[HQ_VISION_IMAGE:{}]",
                out_path.display(),
                out_path.display()
            ))
        }
        _ => Err(format!(
            "Unsupported report_generator format '{format}'. Use: html, pdf, docx, xlsx, pptx, chart."
        )),
    }
}

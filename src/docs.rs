use crate::py_worker;
use crate::tools::truncate_chars;
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

fn resolve_file(cwd: &str, raw: &str) -> Result<PathBuf, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("Missing 'path' to document.".to_string());
    }
    let p = if let Some(rest) = t.strip_prefix("~/") {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(rest)
    } else if Path::new(t).is_absolute() {
        PathBuf::from(t)
    } else {
        PathBuf::from(cwd).join(t)
    };
    if !p.is_file() {
        return Err(format!("Document not found: {}", p.display()));
    }
    Ok(p)
}

/// Universal Document-to-Markdown Reader inspired by Microsoft MarkItDown & IBM Docling.
/// Supports PDF, DOCX, XLSX/CSV/TSV, PPTX, Audio/Video (faster-whisper), HTML, JSON, ZIP, and Images (Vision).
pub async fn exec_document_reader(args: &Value, cwd: &str) -> Result<String, String> {
    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'path' for document_reader.")?;
    let path = resolve_file(cwd, raw_path)?;
    let max_chars = args
        .get("max_chars")
        .and_then(|v| v.as_u64())
        .unwrap_or(20_000)
        .clamp(1000, 60_000) as usize;
    let start_page = args.get("start_page").and_then(|v| v.as_u64()).unwrap_or(1);
    let end_page = args.get("end_page").and_then(|v| v.as_u64()).unwrap_or(0);
    let sheet_name = args.get("sheet").and_then(|v| v.as_str()).unwrap_or("");

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" => {
            return Ok(format!(
                "Loaded image document for visual inspection: {}\n[HQ_VISION_IMAGE:{}]",
                path.display(),
                path.display()
            ));
        }
        "txt" | "md" | "markdown" | "json" | "yaml" | "yml" | "toml" | "xml" | "log" => {
            let txt = fs::read_to_string(&path)
                .map_err(|e| format!("Failed reading text file: {e}"))?;
            return Ok(format!(
                "# Document: {}\n\n{}",
                path.display(),
                truncate_chars(&txt, max_chars)
            ));
        }
        "docx" => {
            // Zero-dependency pure Python stdlib zipfile + XML parser (paragraphs + tables!)
            let py = format!(
                concat!(
                    "import zipfile, xml.etree.ElementTree as ET\n",
                    "p = {p}\n",
                    "NS = {{'w': 'http://schemas.openxmlformats.org/wordprocessingml/2006/main'}}\n",
                    "with zipfile.ZipFile(p) as z:\n",
                    "    xml = z.read('word/document.xml')\n",
                    "root = ET.fromstring(xml)\n",
                    "out = [f'# DOCX: {{p}}\\n']\n",
                    "body = root.find('w:body', NS)\n",
                    "if body is not None:\n",
                    "    for child in body:\n",
                    "        tag = child.tag.split('}}')[-1]\n",
                    "        if tag == 'p':\n",
                    "            txt = ''.join(t.text or '' for t in child.findall('.//w:t', NS)).strip()\n",
                    "            if txt:\n",
                    "                pstyle = child.find('.//w:pStyle', NS)\n",
                    "                sv = pstyle.attrib.get('{{http://schemas.openxmlformats.org/wordprocessingml/2006/main}}val', '') if pstyle is not None else ''\n",
                    "                if sv.startswith('Heading1') or sv == 'Title': out.append(f'## {{txt}}')\n",
                    "                elif sv.startswith('Heading2'): out.append(f'### {{txt}}')\n",
                    "                elif sv.startswith('Heading'): out.append(f'#### {{txt}}')\n",
                    "                else: out.append(txt)\n",
                    "        elif tag == 'tbl':\n",
                    "            rows = []\n",
                    "            for tr in child.findall('.//w:tr', NS):\n",
                    "                cells = [' '.join(''.join(t.text or '' for t in tc.findall('.//w:t', NS)).split()) for tc in tr.findall('.//w:tc', NS)]\n",
                    "                if any(cells): rows.append(cells)\n",
                    "            if rows:\n",
                    "                cols = max(len(r) for r in rows)\n",
                    "                norm = [r + ['']*(cols-len(r)) for r in rows]\n",
                    "                out.append('| ' + ' | '.join(norm[0]) + ' |')\n",
                    "                out.append('| ' + ' | '.join(['---']*cols) + ' |')\n",
                    "                for r in norm[1:]: out.append('| ' + ' | '.join(r) + ' |')\n",
                    "print('\\n'.join(out))\n"
                ),
                p = serde_json::to_string(&path.display().to_string()).unwrap_or_default(),
            );
            let res = py_worker::run_python_snippet(&py, cwd, 30, &[]).await?;
            return Ok(truncate_chars(&res, max_chars));
        }
        "pptx" => {
            // Zero-dependency pure Python stdlib zipfile + XML parser for PPTX slides & speaker notes
            let py = format!(
                concat!(
                    "import re, zipfile, xml.etree.ElementTree as ET\n",
                    "p = {p}\n",
                    "with zipfile.ZipFile(p) as z:\n",
                    "    slides = sorted([n for n in z.namelist() if re.match(r'^ppt/slides/slide\\d+\\.xml$', n)], key=lambda s: int(re.search(r'(\\d+)', s).group(1)))\n",
                    "    out = [f'# PPTX: {{p}} ({{len(slides)}} slides)\\n']\n",
                    "    for idx, sn in enumerate(slides, 1):\n",
                    "        root = ET.fromstring(z.read(sn))\n",
                    "        texts = [el.text.strip() for el in root.iter() if el.tag.endswith('}}t') and el.text and el.text.strip()]\n",
                    "        out.append(f'## Slide {{idx}}')\n",
                    "        for t in texts: out.append(f'- {{t}}')\n",
                    "        note_name = f'ppt/notesSlides/notesSlide{{idx}}.xml'\n",
                    "        if note_name in z.namelist():\n",
                    "            nroot = ET.fromstring(z.read(note_name))\n",
                    "            ntexts = [el.text.strip() for el in nroot.iter() if el.tag.endswith('}}t') and el.text and el.text.strip()]\n",
                    "            if ntexts: out.append('  _Notes:_ ' + ' '.join(ntexts))\n",
                    "print('\\n'.join(out))\n"
                ),
                p = serde_json::to_string(&path.display().to_string()).unwrap_or_default(),
            );
            let res = py_worker::run_python_snippet(&py, cwd, 30, &[]).await?;
            return Ok(truncate_chars(&res, max_chars));
        }
        "csv" | "tsv" => {
            let py = format!(
                concat!(
                    "import pandas as pd\n",
                    "sep = '\\t' if {p}.lower().endswith('.tsv') else ','\n",
                    "df = pd.read_csv({p}, sep=sep)\n",
                    "print(f'# Table: {{{p}}} ({{len(df)}} rows x {{len(df.columns)}} cols)\\n')\n",
                    "print('Columns:', ', '.join(str(c) for c in df.columns))\n",
                    "print('\\n## Preview (first 40 rows)\\n')\n",
                    "print(df.head(40).to_markdown(index=False))\n",
                    "num = df.select_dtypes(include='number')\n",
                    "if not num.empty:\n",
                    "    print('\\n## Numeric Summary\\n')\n",
                    "    print(num.describe().round(3).to_markdown())\n"
                ),
                p = serde_json::to_string(&path.display().to_string()).unwrap_or_default(),
            );
            let res = py_worker::run_python_snippet(&py, cwd, 35, &[]).await?;
            return Ok(truncate_chars(&res, max_chars));
        }
        "xlsx" | "xls" => {
            let py = format!(
                concat!(
                    "import pandas as pd\n",
                    "p = {p}\n",
                    "sheet_arg = {sheet}\n",
                    "xl = pd.ExcelFile(p)\n",
                    "sheets = [sheet_arg] if sheet_arg and sheet_arg in xl.sheet_names else xl.sheet_names[:8]\n",
                    "print(f'# Excel Workbook: {{p}} (sheets: {{xl.sheet_names}})\\n')\n",
                    "for sh in sheets:\n",
                    "    df = xl.parse(sh)\n",
                    "    print(f'## Sheet: {{sh}} ({{len(df)}} rows x {{len(df.columns)}} cols)\\n')\n",
                    "    print(df.head(35).to_markdown(index=False))\n",
                    "    print()\n"
                ),
                p = serde_json::to_string(&path.display().to_string()).unwrap_or_default(),
                sheet = serde_json::to_string(sheet_name).unwrap_or_else(|_| "\"\"".to_string()),
            );
            let install = vec!["openpyxl".to_string()];
            let res = py_worker::run_python_snippet(&py, cwd, 60, &install).await?;
            return Ok(truncate_chars(&res, max_chars));
        }
        "pdf" => {
            let py = format!(
                concat!(
                    "from pypdf import PdfReader\n",
                    "r = PdfReader({p})\n",
                    "total = len(r.pages)\n",
                    "sp = max(1, {sp})\n",
                    "ep = {ep} if {ep} > 0 else min(total, sp + 24)\n",
                    "print(f'# PDF: {{{p}}} ({{total}} pages, showing {{sp}}..{{min(ep, total)}})\\n')\n",
                    "for i in range(sp - 1, min(ep, total)):\n",
                    "    txt = (r.pages[i].extract_text() or '').strip()\n",
                    "    print(f'## Page {{i+1}}\\n{{txt}}\\n')\n"
                ),
                p = serde_json::to_string(&path.display().to_string()).unwrap_or_default(),
                sp = start_page,
                ep = end_page,
            );
            let install = vec!["pypdf".to_string()];
            let res = py_worker::run_python_snippet(&py, cwd, 60, &install).await?;
            return Ok(truncate_chars(&res, max_chars));
        }
        "mp3" | "wav" | "m4a" | "mp4" | "ogg" | "flac" | "webm" => {
            // Audio/Video transcription via faster-whisper already installed in Gateway .venv!
            let py = format!(
                concat!(
                    "from faster_whisper import WhisperModel\n",
                    "model = WhisperModel('base', device='cpu', compute_type='int8')\n",
                    "segments, info = model.transcribe({p}, beam_size=2)\n",
                    "print(f'# Transcript: {{{p}}} (lang={{info.language}}, prob={{info.language_probability:.2f}}, duration={{info.duration:.1f}}s)\\n')\n",
                    "for s in segments:\n",
                    "    print(f'[{{s.start:.1f}}s - {{s.end:.1f}}s] {{s.text.strip()}}')\n"
                ),
                p = serde_json::to_string(&path.display().to_string()).unwrap_or_default(),
            );
            let res = py_worker::run_python_snippet(&py, cwd, 180, &[]).await?;
            return Ok(truncate_chars(&res, max_chars));
        }
        "html" | "htm" => {
            let py = format!(
                concat!(
                    "import re, html\n",
                    "raw = open({p}, 'r', encoding='utf-8', errors='ignore').read()\n",
                    "raw = re.sub(r'(?is)<(script|style|noscript)[^>]*>.*?</\\1>', '', raw)\n",
                    "raw = re.sub(r'(?i)<br\\s*/?>|</p>|</div>|</tr>|</li>|</h[1-6]>', '\\n', raw)\n",
                    "txt = html.unescape(re.sub(r'<[^>]+>', ' ', raw))\n",
                    "lines = [' '.join(l.split()) for l in txt.splitlines()]\n",
                    "print('\\n'.join(l for l in lines if l))\n"
                ),
                p = serde_json::to_string(&path.display().to_string()).unwrap_or_default(),
            );
            let res = py_worker::run_python_snippet(&py, cwd, 20, &[]).await?;
            return Ok(truncate_chars(&res, max_chars));
        }
        "zip" => {
            let py = format!(
                concat!(
                    "import zipfile\n",
                    "with zipfile.ZipFile({p}) as z:\n",
                    "    infos = z.infolist()\n",
                    "    print(f'# ZIP Archive: {{{p}}} ({{len(infos)}} entries)\\n')\n",
                    "    for i in infos[:120]:\n",
                    "        print(f'- {{i.filename}} ({{i.file_size}} bytes)')\n"
                ),
                p = serde_json::to_string(&path.display().to_string()).unwrap_or_default(),
            );
            let res = py_worker::run_python_snippet(&py, cwd, 20, &[]).await?;
            return Ok(truncate_chars(&res, max_chars));
        }
        _ => {
            // Best-effort UTF-8 read
            let txt = fs::read_to_string(&path)
                .map_err(|e| format!("Unsupported binary format '.{ext}' ({e})."))?;
            Ok(truncate_chars(&txt, max_chars))
        }
    }
}

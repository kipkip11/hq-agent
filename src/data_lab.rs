use crate::py_worker;
use crate::tools::truncate_chars;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn resolve_data_path(cwd: &str, raw: &str) -> Result<PathBuf, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("Missing 'path' to dataset file.".to_string());
    }
    let p = if let Some(rest) = t.strip_prefix("~/") {
        dirs::home_dir().unwrap_or_else(|| PathBuf::from(".")).join(rest)
    } else if Path::new(t).is_absolute() {
        PathBuf::from(t)
    } else {
        PathBuf::from(cwd).join(t)
    };
    if !p.is_file() {
        return Err(format!("Dataset file not found: {}", p.display()));
    }
    Ok(p)
}

/// Data Science & Business Analytics Lab powered by Gateway's already-installed
/// pandas, numpy, scipy, and scikit-learn (on-demand -> 0 MB idle RAM).
pub async fn exec_data_analyzer(args: &Value, cwd: &str) -> Result<String, String> {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("profile")
        .trim()
        .to_lowercase();
    let raw_path = args
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or("Missing 'path' for data_analyzer.")?;
    let path = resolve_data_path(cwd, raw_path)?;
    let path_json = serde_json::to_string(&path.display().to_string()).unwrap_or_default();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    let install: Vec<String> = if ext == "xlsx" || ext == "xls" {
        vec!["openpyxl".to_string()]
    } else {
        Vec::new()
    };

    let loader = concat!(
        "import os, json, sqlite3\n",
        "import numpy as np\n",
        "import pandas as pd\n",
        "def load_df(p):\n",
        "    low = p.lower()\n",
        "    if low.endswith('.tsv'): return pd.read_csv(p, sep='\\t')\n",
        "    if low.endswith('.csv'): return pd.read_csv(p)\n",
        "    if low.endswith('.xlsx') or low.endswith('.xls'): return pd.read_excel(p)\n",
        "    if low.endswith('.json'): return pd.read_json(p)\n",
        "    if low.endswith('.db') or low.endswith('.sqlite') or low.endswith('.sqlite3'):\n",
        "        con = sqlite3.connect(p)\n",
        "        tbls = [r[0] for r in con.execute(\"SELECT name FROM sqlite_master WHERE type='table'\").fetchall()]\n",
        "        df = pd.read_sql_query(f'SELECT * FROM \"{tbls[0]}\" LIMIT 5000', con) if tbls else pd.DataFrame()\n",
        "        con.close()\n",
        "        return df\n",
        "    raise ValueError(f'Unsupported dataset extension: {p}')\n"
    );

    let py = match action.as_str() {
        "profile" => format!(
            concat!(
                "{loader}\n",
                "p = {p}\n",
                "df = load_df(p)\n",
                "print(f'# Dataset Profile: {{p}}')\n",
                "print(f'- **Rows**: {{len(df)}} | **Columns**: {{len(df.columns)}}')\n",
                "print('\\n## Schema & Missing Values')\n",
                "schema = pd.DataFrame({{'column': df.columns, 'dtype': [str(t) for t in df.dtypes], 'non_null': df.notnull().sum().values, 'missing_pct': (df.isnull().mean()*100).round(2).values, 'unique': df.nunique().values}})\n",
                "print(schema.to_markdown(index=False))\n",
                "num = df.select_dtypes(include='number')\n",
                "if not num.empty:\n",
                "    print('\\n## Numeric Statistics')\n",
                "    print(num.describe().round(3).to_markdown())\n",
                "    if len(num.columns) >= 2:\n",
                "        print('\\n## Correlation Matrix')\n",
                "        print(num.corr().round(3).to_markdown())\n"
            ),
            loader = loader,
            p = path_json
        ),
        "query" => {
            let sql = args
                .get("sql")
                .and_then(|v| v.as_str())
                .ok_or("Missing 'sql' query for data_analyzer(query).")?;
            let low_sql = sql.trim().to_lowercase();
            if !low_sql.starts_with("select") && !low_sql.starts_with("with") && !low_sql.starts_with("pragma") {
                return Err("data_analyzer(query) allows read-only SELECT / WITH / PRAGMA queries only.".to_string());
            }
            let sql_json = serde_json::to_string(sql).unwrap_or_default();
            format!(
                concat!(
                    "{loader}\n",
                    "p = {p}\n",
                    "low = p.lower()\n",
                    "if low.endswith('.db') or low.endswith('.sqlite') or low.endswith('.sqlite3'):\n",
                    "    con = sqlite3.connect(f'file:{{p}}?mode=ro', uri=True)\n",
                    "else:\n",
                    "    df = load_df(p)\n",
                    "    con = sqlite3.connect(':memory:')\n",
                    "    df.to_sql('data', con, index=False)\n",
                    "res = pd.read_sql_query({sql}, con)\n",
                    "con.close()\n",
                    "print(f'Query returned {{len(res)}} row(s):\\n')\n",
                    "print(res.head(60).to_markdown(index=False))\n"
                ),
                loader = loader,
                p = path_json,
                sql = sql_json
            )
        }
        "anomaly" => {
            let col = args.get("column").and_then(|v| v.as_str()).unwrap_or("");
            let z_thresh = args.get("z_threshold").and_then(|v| v.as_f64()).unwrap_or(2.5);
            let col_json = serde_json::to_string(col).unwrap_or_else(|_| "\"\"".to_string());
            format!(
                concat!(
                    "{loader}\n",
                    "p = {p}\n",
                    "df = load_df(p)\n",
                    "col = {col}\n",
                    "cols = [col] if col and col in df.columns else list(df.select_dtypes(include='number').columns[:6])\n",
                    "print(f'# Anomaly Detection (|z| > {z}): {{p}}')\n",
                    "for c in cols:\n",
                    "    s = pd.to_numeric(df[c], errors='coerce').dropna()\n",
                    "    if len(s) < 4 or s.std() == 0: continue\n",
                    "    z = ((s - s.mean()) / s.std()).abs()\n",
                    "    q1, q3 = s.quantile(0.25), s.quantile(0.75)\n",
                    "    iqr = q3 - q1\n",
                    "    mask = (z > {z}) | (s < q1 - 1.5*iqr) | (s > q3 + 1.5*iqr)\n",
                    "    hits = df.loc[s[mask].index]\n",
                    "    print(f'\\n## Column `{{c}}`: {{len(hits)}} anomaly row(s) (mean={{s.mean():.3f}}, std={{s.std():.3f}})')\n",
                    "    if not hits.empty:\n",
                    "        print(hits.head(15).to_markdown(index=True))\n"
                ),
                loader = loader,
                p = path_json,
                col = col_json,
                z = z_thresh
            )
        }
        "forecast" => {
            let col = args
                .get("column")
                .and_then(|v| v.as_str())
                .ok_or("Missing numeric 'column' for data_analyzer(forecast).")?;
            let horizon = args.get("horizon").and_then(|v| v.as_u64()).unwrap_or(5).clamp(1, 30);
            let col_json = serde_json::to_string(col).unwrap_or_default();
            format!(
                concat!(
                    "{loader}\n",
                    "from sklearn.linear_model import LinearRegression\n",
                    "col_name = {col}\n",
                    "df = load_df({p})\n",
                    "s = pd.to_numeric(df[col_name], errors='coerce').dropna().reset_index(drop=True)\n",
                    "if len(s) < 3: raise ValueError('Need at least 3 numeric rows to forecast.')\n",
                    "X = np.arange(len(s)).reshape(-1, 1)\n",
                    "y = s.values\n",
                    "m = LinearRegression().fit(X, y)\n",
                    "r2 = m.score(X, y)\n",
                    "fut_X = np.arange(len(s), len(s) + {h}).reshape(-1, 1)\n",
                    "preds = m.predict(fut_X)\n",
                    "print(f'# Trend Forecast for `{{col_name}}` (n={{len(s)}}, slope={{m.coef_[0]:.4f}}/step, R2={{r2:.4f}})\\n')\n",
                    "out = pd.DataFrame({{'step': list(range(len(s)+1, len(s)+1+{h})), 'predicted': np.round(preds, 3)}})\n",
                    "print(out.to_markdown(index=False))\n"
                ),
                loader = loader,
                p = path_json,
                col = col_json,
                h = horizon
            )
        }
        _ => {
            return Err(format!(
                "Unsupported data_analyzer action '{action}'. Use: profile, query, anomaly, forecast."
            ))
        }
    };

    let res = py_worker::run_python_snippet(&py, cwd, 60, &install).await?;
    Ok(truncate_chars(&res, 20_000))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::fs;

    #[tokio::test]
    #[ignore = "Live Python data stack integration test (requires pandas/numpy/sklearn/tabulate in Gateway .venv)"]
    async fn data_analyzer_all_actions_have_valid_python_indent() {
        // Gracefully skip on minimal CI runners without Gateway .venv (pandas/sklearn/tabulate)
        let probe = py_worker::run_python_snippet(
            "import pandas, numpy, sklearn, tabulate; print('DEPS_OK')",
            ".",
            15,
            &[],
        )
        .await
        .unwrap_or_default();
        if !probe.contains("DEPS_OK") {
            return;
        }
        let dir = std::env::temp_dir().join(format!("hq_datalab_test_{}", uuid::Uuid::new_v4().simple()));
        fs::create_dir_all(&dir).expect("mkdir");
        let csv = dir.join("sample.csv");
        fs::write(
            &csv,
            "q,region,rev,cost\nQ1,A,4.0,2.5\nQ2,A,5.0,2.8\nQ3,A,6.0,15.0\nQ4,A,7.0,3.2\nQ1,B,3.0,2.0\nQ2,B,3.5,2.2\n",
        )
        .expect("write csv");
        let p = csv.display().to_string();

        let prof = exec_data_analyzer(&json!({"action": "profile", "path": p}), ".").await.expect("profile");
        assert!(prof.contains("exit code: 0"), "profile failed: {prof}");
        assert!(prof.contains("Numeric Statistics"), "missing stats: {prof}");

        let qry = exec_data_analyzer(&json!({"action": "query", "path": p, "sql": "SELECT region, SUM(rev) AS total FROM data GROUP BY region"}), ".").await.expect("query");
        assert!(qry.contains("exit code: 0"), "query failed: {qry}");

        let anom = exec_data_analyzer(&json!({"action": "anomaly", "path": p, "column": "cost", "z_threshold": 1.8}), ".").await.expect("anomaly");
        assert!(anom.contains("exit code: 0"), "anomaly failed: {anom}");
        assert!(anom.contains("15"), "should flag cost=15 anomaly: {anom}");

        let fc = exec_data_analyzer(&json!({"action": "forecast", "path": p, "column": "rev", "horizon": 2}), ".").await.expect("forecast");
        assert!(fc.contains("exit code: 0"), "forecast failed: {fc}");
        assert!(fc.contains("Trend Forecast"), "missing forecast heading: {fc}");

        let _ = fs::remove_dir_all(&dir);
    }
}

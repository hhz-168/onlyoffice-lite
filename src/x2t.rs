use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::process::Command;

use crate::config::Config;
use crate::util::{canvas_format, doc_type_for, iso_from_secs, xml_escape};

const MAX_RESULT_BYTES: usize = 512 * 1024 * 1024;

fn xml_prop(name: &str, value: &str) -> String {
    format!("<{name}>{}</{name}>", xml_escape(value))
}

fn params_xml(
    key: &str,
    file_from: &Path,
    file_to: &Path,
    title: &str,
    format_to: i64,
    from_changes: bool,
    cfg: &Config,
) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<TaskQueueDataConvert xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\">",
    );
    xml.push_str(&xml_prop("m_sKey", key));
    xml.push_str(&xml_prop("m_sFileFrom", &file_from.to_string_lossy()));
    xml.push_str(&xml_prop("m_sFileTo", &file_to.to_string_lossy()));
    xml.push_str(&xml_prop("m_sTitle", title));
    xml.push_str(&xml_prop("m_nFormatTo", &format_to.to_string()));
    xml.push_str(&xml_prop("m_bFromChanges", if from_changes { "true" } else { "false" }));
    xml.push_str(&xml_prop("m_sFontDir", &cfg.font_dir.to_string_lossy()));
    xml.push_str(&xml_prop("m_sThemeDir", &cfg.theme_dir.to_string_lossy()));
    xml.push_str(&xml_prop("m_bIsNoBase64", "false"));
    xml.push_str("</TaskQueueDataConvert>");
    xml
}

async fn run_x2t(
    cfg: &Config,
    params_path: &Path,
    extra_env: &[(&str, String)],
) -> Result<(), String> {
    let mut cmd = Command::new(&cfg.x2t_bin);
    cmd.arg(params_path)
        .current_dir(&cfg.x2t_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let ld_path = match std::env::var("LD_LIBRARY_PATH") {
        Ok(existing) if !existing.is_empty() => {
            format!("{}:{}", cfg.x2t_dir.to_string_lossy(), existing)
        }
        _ => cfg.x2t_dir.to_string_lossy().to_string(),
    };
    cmd.env("LD_LIBRARY_PATH", ld_path);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    let started = std::time::Instant::now();
    let child = cmd.spawn().map_err(|e| format!("spawn x2t: {e}"))?;
    let output = match tokio::time::timeout(cfg.x2t_timeout, child.wait_with_output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return Err(format!("wait x2t: {e}")),
        Err(_) => {
            return Err(format!(
                "x2t timed out after {}s",
                cfg.x2t_timeout.as_secs()
            ))
        }
    };
    if !output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = |s: &str| -> String {
            let chars: Vec<char> = s.chars().collect();
            let start = chars.len().saturating_sub(1200);
            chars[start..].iter().collect()
        };
        return Err(format!(
            "x2t failed ({}) in {}ms\nstdout: {}\nstderr: {}",
            output.status,
            started.elapsed().as_millis(),
            tail(&stdout),
            tail(&stderr)
        ));
    }
    Ok(())
}

/// Collect files produced by x2t under `result_dir`, keyed by forward-slash relative path.
fn collect_result(result_dir: &Path) -> Result<HashMap<String, Vec<u8>>, String> {
    let mut out = HashMap::new();
    let mut stack: Vec<(PathBuf, String)> = vec![(result_dir.to_path_buf(), String::new())];
    let mut total = 0usize;
    while let Some((dir, prefix)) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| format!("read result dir {}: {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("read result entry: {e}"))?;
            let name = entry.file_name();
            let name_str = name.to_string_lossy().to_string();
            if name_str.is_empty() || name_str == "." || name_str == ".." || name_str.starts_with('.') {
                continue;
            }
            let rel = if prefix.is_empty() {
                name_str.clone()
            } else {
                format!("{}/{}", prefix, name_str)
            };
            let path = entry.path();
            let ft = entry.file_type().map_err(|e| format!("file type: {e}"))?;
            if ft.is_dir() {
                stack.push((path, rel));
            } else if ft.is_file() {
                let meta = std::fs::metadata(&path).map_err(|e| format!("metadata: {e}"))?;
                total = total.saturating_add(meta.len() as usize);
                if total > MAX_RESULT_BYTES {
                    return Err("x2t output exceeds size limit".to_string());
                }
                let data = std::fs::read(&path)
                    .map_err(|e| format!("read result file {rel}: {e}"))?;
                out.insert(rel, data);
            }
        }
    }
    Ok(out)
}

/// Convert an uploaded/downloaded office document into the editor canvas (`Editor.bin`)
/// plus any extracted media/embedded resources.
pub async fn convert_to_canvas(
    cfg: &Config,
    doc_id: &str,
    ext: &str,
    title: &str,
    source: &[u8],
) -> Result<HashMap<String, Vec<u8>>, String> {
    let doc_type = doc_type_for(ext).ok_or_else(|| format!("unsupported document type: {ext}"))?;
    let canvas_code =
        canvas_format(doc_type).ok_or_else(|| format!("no canvas format for {doc_type}"))?;
    let safe_ext: String = ext
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let safe_ext = if safe_ext.is_empty() { "bin".to_string() } else { safe_ext };

    let tmp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let root = tmp.path();
    let source_dir = root.join("source");
    let result_dir = root.join("result");
    std::fs::create_dir_all(&source_dir).map_err(|e| format!("mkdir source: {e}"))?;
    std::fs::create_dir_all(&result_dir).map_err(|e| format!("mkdir result: {e}"))?;

    let origin = source_dir.join(format!("origin.{safe_ext}"));
    std::fs::write(&origin, source).map_err(|e| format!("write origin: {e}"))?;
    let editor_bin = result_dir.join("Editor.bin");
    let params = params_xml(doc_id, &origin, &editor_bin, title, canvas_code, false, cfg);
    let params_path = root.join("params.xml");
    std::fs::write(&params_path, params.as_bytes()).map_err(|e| format!("write params.xml: {e}"))?;

    run_x2t(cfg, &params_path, &[]).await?;

    let files = collect_result(&result_dir)?;
    if !files.contains_key("Editor.bin") {
        return Err("x2t produced no Editor.bin".to_string());
    }
    Ok(files)
}

/// Reassemble the editor canvas + in-memory change deltas back into the original office format.
#[allow(clippy::too_many_arguments)]
pub async fn save_from_changes(
    cfg: &Config,
    doc_id: &str,
    ext: &str,
    title: &str,
    files: &HashMap<String, Arc<Vec<u8>>>,
    changes: &[Value],
    author_id: &str,
    author_name: &str,
    modified_ms: i64,
) -> Result<Vec<u8>, String> {
    let format_to = crate::util::office_format_code(ext)
        .ok_or_else(|| format!("unsupported save format: {ext}"))?;
    let safe_ext: String = ext
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    let safe_ext = if safe_ext.is_empty() { "bin".to_string() } else { safe_ext };

    let tmp = tempfile::tempdir().map_err(|e| format!("tempdir: {e}"))?;
    let root = tmp.path();
    let source_dir = root.join("source");
    let result_dir = root.join("result");
    let changes_dir = source_dir.join("changes");
    std::fs::create_dir_all(&changes_dir).map_err(|e| format!("mkdir changes: {e}"))?;
    std::fs::create_dir_all(&result_dir).map_err(|e| format!("mkdir result: {e}"))?;

    // Copy Editor.bin and extracted resources (media etc.) next to it.
    let mut editor_bin_sha = [0u8; 32];
    let mut have_editor = false;
    for (rel, data) in files {
        let clean_rel = rel.trim_start_matches('/');
        if clean_rel.is_empty()
            || clean_rel.split('/').any(|seg| seg.is_empty() || seg == "." || seg == ".." || seg == "\\")
            || clean_rel.contains('\\')
        {
            continue;
        }
        let dest = source_dir.join(clean_rel);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
        }
        std::fs::write(&dest, data.as_slice()).map_err(|e| format!("write {clean_rel}: {e}"))?;
        if clean_rel == "Editor.bin" {
            have_editor = true;
            let digest = Sha256::digest(data.as_slice());
            editor_bin_sha.copy_from_slice(&digest);
        }
    }
    if !have_editor {
        return Err("session has no Editor.bin to save".to_string());
    }

    // changes/changes0.json = JSON array of raw change elements (exactly what x2t expects).
    let changes_json = serde_json::to_string(changes).map_err(|e| format!("serialize changes: {e}"))?;
    std::fs::write(changes_dir.join("changes0.json"), changes_json.as_bytes())
        .map_err(|e| format!("write changes0.json: {e}"))?;

    let created = iso_from_secs(modified_ms.div_euclid(1000));
    let history = serde_json::json!({
        "serverVersion": "4.1.2",
        "changes": [{
            "documentSha256": hex::encode(editor_bin_sha),
            "created": created,
            "user": { "id": author_id, "name": author_name }
        }]
    });
    std::fs::write(
        result_dir.join("changesHistory.json"),
        serde_json::to_string(&history).unwrap_or_else(|_| "{}".into()).as_bytes(),
    )
    .map_err(|e| format!("write changesHistory.json: {e}"))?;

    let out_file = result_dir.join(format!("output.{safe_ext}"));
    let editor_bin_path = source_dir.join("Editor.bin");
    let params = params_xml(doc_id, &editor_bin_path, &out_file, title, format_to, true, cfg);
    let params_path = root.join("params.xml");
    std::fs::write(&params_path, params.as_bytes()).map_err(|e| format!("write params.xml: {e}"))?;

    let modified = iso_from_secs(modified_ms.div_euclid(1000));
    let extra_env = vec![
        ("LAST_MODIFIED_BY", author_name.to_string()),
        ("MODIFIED", modified),
    ];
    run_x2t(cfg, &params_path, &extra_env).await?;

    let bytes = std::fs::read(&out_file)
        .map_err(|e| format!("x2t produced no output {}: {e}", out_file.display()))?;
    if bytes.is_empty() {
        return Err("x2t output is empty".to_string());
    }
    Ok(bytes)
}

/// Compute a data URL for a tiny test image (kept for unit tests / health diagnostics).
#[allow(dead_code)]
pub fn red_png_1x1() -> &'static [u8] {
    &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8,
        0xCF, 0xC0, 0xF0, 0x1F, 0x00, 0x05, 0x00, 0x01, 0xFF, 0x89, 0x99, 0x3D, 0x1D, 0x00, 0x00,
        0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ]
}

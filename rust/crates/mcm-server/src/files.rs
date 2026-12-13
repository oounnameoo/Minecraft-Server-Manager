use crate::auth::User;
use crate::error::ApiError;
use crate::progress::{ProgressHub, TaskProgress, run_python_script_with_progress};
use crate::servers::{ServerStore, check_server_perm};
use axum::{
    Extension, Json,
    body::Body,
    extract::{Multipart, Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::stream;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Component, Path as StdPath, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
pub struct FileEntry {
    pub name: String,
    pub path: String,
    pub is_dir: bool,
    pub is_directory: bool,
    pub size: u64,
    pub size_bytes: u64,
    pub modified_at: String,
}

#[derive(Debug, Deserialize)]
pub struct PathQuery {
    #[serde(default)]
    pub path: String,
}

pub fn safe_resolve(root: &StdPath, rel: &str) -> Result<PathBuf, ApiError> {
    let mut resolved = root.to_path_buf();
    let trimmed = rel.trim_start_matches('/');
    for comp in StdPath::new(trimmed).components() {
        match comp {
            Component::Normal(p) => resolved.push(p),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ApiError::bad_request("invalid file path"));
            }
        }
    }
    ensure_within_root(root, &resolved)?;
    Ok(resolved)
}

/// Reject paths that leave `root` through a symlink. The deepest existing
/// ancestor is canonicalized so targets that do not exist yet (new uploads,
/// new folders) are still checked.
fn ensure_within_root(root: &StdPath, resolved: &StdPath) -> Result<(), ApiError> {
    let Ok(canon_root) = root.canonicalize() else {
        // Root not created yet: nothing on disk can be a symlink inside it.
        return Ok(());
    };
    let mut probe = resolved;
    loop {
        if let Ok(canon) = probe.canonicalize() {
            if canon.starts_with(&canon_root) {
                return Ok(());
            }
            return Err(ApiError::bad_request("path escapes the server directory"));
        }
        if probe
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink())
        {
            // Dangling link: its target cannot be verified, so refuse it.
            return Err(ApiError::bad_request("path escapes the server directory"));
        }
        match probe.parent() {
            Some(parent) if parent.starts_with(root) => probe = parent,
            _ => return Ok(()),
        }
    }
}

pub async fn handle_list_files(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Query(q): Query<PathQuery>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "files.read")?;
    let _ = store.get(&id)?;
    let root = store.server_dir(&id);
    std::fs::create_dir_all(&root).ok();
    let target = safe_resolve(&root, &q.path)?;
    let mut entries = Vec::new();
    let rd = std::fs::read_dir(&target).map_err(|_| ApiError::not_found("directory not found"))?;
    for entry in rd.flatten() {
        let meta = entry.metadata().ok();
        let name = entry.file_name().to_string_lossy().to_string();
        let rel_path = if q.path.trim_matches('/').is_empty() {
            name.clone()
        } else {
            format!("{}/{}", q.path.trim_matches('/'), name)
        };
        let modified_at = meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .map(|t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339())
            .unwrap_or_default();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        entries.push(FileEntry {
            name,
            path: rel_path,
            is_dir,
            is_directory: is_dir,
            size,
            size_bytes: size,
            modified_at,
        });
    }
    entries.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then(a.name.cmp(&b.name)));
    Ok(Json(
        serde_json::json!({ "entries": entries, "path": q.path }),
    ))
}

pub async fn handle_read_file(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Query(q): Query<PathQuery>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "files.read")?;
    let _ = store.get(&id)?;
    let target = safe_resolve(&store.server_dir(&id), &q.path)?;
    let content = tokio::fs::read_to_string(&target)
        .await
        .map_err(|_| ApiError::not_found("file not found or not UTF-8"))?;
    Ok(Json(
        serde_json::json!({ "path": q.path, "content": content }),
    ))
}

#[derive(Deserialize)]
pub struct WriteFileReq {
    pub path: String,
    pub content: String,
}

pub async fn handle_write_file(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<WriteFileReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "files.write")?;
    let _ = store.get(&id)?;
    let target = safe_resolve(&store.server_dir(&id), &req.path)?;
    if let Some(parent) = target.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    tokio::fs::write(&target, req.content.as_bytes())
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct MkdirReq {
    pub path: String,
}

pub async fn handle_mkdir(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<MkdirReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "files.write")?;
    let _ = store.get(&id)?;
    let target = safe_resolve(&store.server_dir(&id), &req.path)?;
    tokio::fs::create_dir_all(&target)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "ok": true }))))
}

#[derive(Deserialize)]
pub struct RenameReq {
    pub from: String,
    pub to: String,
}

pub async fn handle_rename_file(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<RenameReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "files.write")?;
    let _ = store.get(&id)?;
    let root = store.server_dir(&id);
    let src = safe_resolve(&root, &req.from)?;
    let dst = safe_resolve(&root, &req.to)?;
    tokio::fs::rename(&src, &dst)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn handle_delete_file(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Query(q): Query<PathQuery>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "files.delete")?;
    let _ = store.get(&id)?;
    let root = store.server_dir(&id);
    let target = safe_resolve(&root, &q.path)?;
    if target == root {
        return Err(ApiError::bad_request("cannot delete server root"));
    }
    let meta = tokio::fs::metadata(&target)
        .await
        .map_err(|_| ApiError::not_found("file not found"))?;
    if meta.is_dir() {
        tokio::fs::remove_dir_all(&target)
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
    } else {
        tokio::fs::remove_file(&target)
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn handle_download_file(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Query(q): Query<PathQuery>,
) -> Result<Response, ApiError> {
    check_server_perm(&user, &id, "files.read")?;
    let _ = store.get(&id)?;
    let root = store.server_dir(&id);
    let canonical_root = std::fs::canonicalize(&root)
        .map_err(|_| ApiError::not_found("server directory not found"))?;
    let target = safe_resolve(&root, &q.path)?;
    let canonical_target = std::fs::canonicalize(&target)
        .map_err(|_| ApiError::not_found("file not found"))?;
    if !canonical_target.starts_with(&canonical_root) {
        return Err(ApiError::bad_request("invalid file path"));
    }
    let meta = tokio::fs::metadata(&canonical_target)
        .await
        .map_err(|_| ApiError::not_found("file not found"))?;
    if !meta.is_file() {
        return Err(ApiError::bad_request(
            "cannot download a directory directly; use download as zip",
        ));
    }
    let size = meta.len();
    let file = tokio::fs::File::open(&canonical_target)
        .await
        .map_err(|_| ApiError::not_found("file not found"))?;
    let fname = canonical_target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("download")
        .to_string();
    let content_type = mime_guess::from_path(&fname)
        .first_or_octet_stream()
        .essence_str()
        .to_string();

    let body_stream = stream::unfold(
        (file, vec![0u8; 64 * 1024]),
        |(mut file, mut buf)| async move {
            match file.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => Some((Ok::<Vec<u8>, std::io::Error>(buf[..n].to_vec()), (file, buf))),
                Err(err) => Some((Err(err), (file, buf))),
            }
        },
    );

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .header(header::CONTENT_LENGTH, size.to_string())
        .header(header::CACHE_CONTROL, "no-store")
        .header(
            header::CONTENT_DISPOSITION,
            build_content_disposition(&fname),
        )
        .body(Body::from_stream(body_stream))
        .map_err(|e| ApiError::internal(format!("build download response: {e}")))
}

struct TempZipGuard(PathBuf);

impl Drop for TempZipGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[derive(Debug, Deserialize)]
pub struct DownloadZipReq {
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    #[serde(default)]
    pub name: String,
}

fn sanitize_header_filename(raw: &str) -> String {
    let base = StdPath::new(raw.trim())
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let cleaned: String = base
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '"' | '\\' | '/' => '-',
            _ => c,
        })
        .collect();
    cleaned.trim().to_string()
}

fn sanitize_slug(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    s.trim_matches('-').to_string()
}

fn common_archive_base(root: &StdPath, items: &[PathBuf]) -> PathBuf {
    if items.iter().any(|p| p == root) {
        return root.to_path_buf();
    }
    let mut parents = items.iter().map(|p| {
        p.parent()
            .filter(|parent| parent.starts_with(root))
            .unwrap_or(root)
            .to_path_buf()
    });
    let Some(mut common) = parents.next() else {
        return root.to_path_buf();
    };
    for parent in parents {
        while !parent.starts_with(&common) {
            if common == root || !common.pop() {
                return root.to_path_buf();
            }
        }
    }
    if common.starts_with(root) {
        common
    } else {
        root.to_path_buf()
    }
}

fn resolve_zip_download_name(
    requested_name: &str,
    server_name: &str,
    server_id: &str,
    root: &StdPath,
    base: &StdPath,
    items: &[PathBuf],
) -> String {
    let custom = sanitize_header_filename(requested_name);
    if !custom.is_empty() && custom != "." && custom != ".." {
        return if custom.to_ascii_lowercase().ends_with(".zip") {
            custom
        } else {
            format!("{custom}.zip")
        };
    }

    let server_fallback = || {
        let slug = sanitize_slug(server_name);
        if slug.is_empty() {
            format!("server-{server_id}-files.zip")
        } else {
            format!("{slug}-files.zip")
        }
    };

    if items.len() == 1 {
        let single = &items[0];
        if single == root {
            return server_fallback();
        }
        let item_name = single
            .file_name()
            .and_then(|n| n.to_str())
            .map(sanitize_header_filename)
            .unwrap_or_default();
        if !item_name.is_empty() {
            return format!("{item_name}.zip");
        }
    }

    if base != root
        && let Some(dir_name) = base
            .file_name()
            .and_then(|n| n.to_str())
            .map(sanitize_header_filename)
        && !dir_name.is_empty()
    {
        return format!("{dir_name}-files.zip");
    }

    server_fallback()
}

fn build_content_disposition(filename: &str) -> String {
    let ascii_fallback: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                match c {
                    '"' | '\\' | '/' => '-',
                    _ => c,
                }
            } else {
                '_'
            }
        })
        .collect();
    let ascii_fallback = ascii_fallback.trim();
    let safe_ascii = if ascii_fallback.is_empty() || ascii_fallback == ".zip" {
        "files.zip"
    } else {
        ascii_fallback
    };
    if safe_ascii == filename {
        format!("attachment; filename=\"{safe_ascii}\"")
    } else {
        let encoded = urlencoding::encode(filename);
        format!("attachment; filename=\"{safe_ascii}\"; filename*=UTF-8''{encoded}")
    }
}

const STREAMING_ZIP_SCRIPT: &str = r#"
import json, os, sys, time, zipfile
out = sys.argv[1]
real_root = os.path.realpath(sys.argv[2])
base = os.path.realpath(sys.argv[3])
items = sys.argv[4:]

def within_root(path):
    rp = os.path.realpath(path)
    return rp == real_root or rp.startswith(real_root + os.sep)

def emit(stage, pct, bytes_done, bytes_total, cur, tot, msg):
    print("MCM_PROGRESS:" + json.dumps({
        "stage": stage,
        "percent": round(pct, 1),
        "bytes_done": bytes_done,
        "bytes_total": bytes_total,
        "current": cur,
        "total": tot,
        "message": msg,
    }), flush=True)

seen = set()
entries = []
empty_dirs = []
total_bytes = 0

for item in items:
    if os.path.islink(item) and not within_root(item):
        continue
    if os.path.isdir(item):
        for dirpath, dirnames, filenames in os.walk(item, followlinks=False):
            dirnames.sort()
            filenames.sort()
            dirnames[:] = [
                d for d in dirnames
                if not os.path.islink(os.path.join(dirpath, d))
            ]
            if not dirnames and not filenames:
                rel_dir = os.path.relpath(dirpath, base).replace(os.sep, '/')
                if rel_dir != '.':
                    entry = rel_dir.rstrip('/') + '/'
                    if entry not in seen:
                        empty_dirs.append(entry)
                        seen.add(entry)
            for fn in filenames:
                full = os.path.join(dirpath, fn)
                if os.path.islink(full) and not within_root(full):
                    continue
                if not os.path.isfile(full):
                    continue
                rel = os.path.relpath(full, base).replace(os.sep, '/')
                if rel not in seen:
                    try:
                        sz = os.path.getsize(full)
                    except OSError:
                        sz = 0
                    entries.append((full, rel, sz))
                    total_bytes += sz
                    seen.add(rel)
    elif os.path.isfile(item):
        rel = os.path.relpath(item, base).replace(os.sep, '/')
        if rel not in seen:
            try:
                sz = os.path.getsize(item)
            except OSError:
                sz = 0
            entries.append((item, rel, sz))
            total_bytes += sz
            seen.add(rel)

total_files = len(entries)
emit("compressing", 5.0, 0, total_bytes, 0, total_files, f"Compressing {total_files} file(s)...")

bytes_done = 0
last_emit = time.monotonic()
last_pct = 5

with zipfile.ZipFile(out, 'w', zipfile.ZIP_DEFLATED, allowZip64=True) as zf:
    for entry in empty_dirs:
        zf.writestr(entry, b'')
    for idx, (full, rel, sz) in enumerate(entries, start=1):
        zinfo = zipfile.ZipInfo.from_file(full, rel)
        zinfo.compress_type = zipfile.ZIP_DEFLATED
        with open(full, 'rb') as src, zf.open(zinfo, 'w') as dst:
            while True:
                chunk = src.read(262144)
                if not chunk:
                    break
                dst.write(chunk)
                bytes_done += len(chunk)
                now = time.monotonic()
                pct = 5.0 + (min(bytes_done, total_bytes) / total_bytes * 93.0) if total_bytes > 0 else (5.0 + (idx / max(total_files, 1) * 93.0))
                pct_int = int(pct)
                if pct_int != last_pct or (now - last_emit) >= 0.15:
                    last_emit = now
                    last_pct = pct_int
                    emit("compressing", min(pct, 98.0), min(bytes_done, total_bytes), total_bytes, idx, total_files, rel)
        now = time.monotonic()
        pct = 5.0 + (min(bytes_done, total_bytes) / total_bytes * 93.0) if total_bytes > 0 else (5.0 + (idx / max(total_files, 1) * 93.0))
        if int(pct) != last_pct or (now - last_emit) >= 0.15 or idx == total_files:
            last_emit = now
            last_pct = int(pct)
            emit("compressing", min(pct, 98.0), min(bytes_done, total_bytes), total_bytes, idx, total_files, rel)
"#;

#[cfg(test)]
fn create_zip_archive(
    out_zip: &StdPath,
    canonical_root: &StdPath,
    base_dir: &StdPath,
    items: &[PathBuf],
) -> Result<(), ApiError> {
    let mut cmd = std::process::Command::new("python3");
    cmd.arg("-c")
        .arg(STREAMING_ZIP_SCRIPT)
        .arg(out_zip)
        .arg(canonical_root)
        .arg(base_dir);
    for p in items {
        cmd.arg(p);
    }
    let output = cmd
        .output()
        .map_err(|e| ApiError::internal(format!("zip creation failed: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(ApiError::internal(format!(
            "zip creation failed: {}",
            stderr.trim()
        )));
    }
    Ok(())
}

pub async fn handle_download_zip(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<DownloadZipReq>,
) -> Result<Response, ApiError> {
    check_server_perm(&user, &id, "files.read")?;
    let srv = store.get(&id)?;
    let raw_paths = if let Some(paths) = req.paths {
        if paths.is_empty() {
            return Err(ApiError::bad_request("paths must not be empty"));
        }
        paths
    } else if let Some(path) = req.path {
        vec![path]
    } else {
        return Err(ApiError::bad_request("path or paths is required"));
    };

    let root = store.server_dir(&id);
    let canonical_root = std::fs::canonicalize(&root)
        .map_err(|_| ApiError::not_found("server directory not found"))?;

    let mut resolved_items = Vec::with_capacity(raw_paths.len());
    for rel in &raw_paths {
        let candidate = safe_resolve(&root, rel)?;
        let canonical = std::fs::canonicalize(&candidate)
            .map_err(|_| ApiError::not_found(format!("file or folder not found: {rel}")))?;
        if !canonical.starts_with(&canonical_root) {
            return Err(ApiError::bad_request("invalid file path"));
        }
        resolved_items.push(canonical);
    }

    let base_dir = common_archive_base(&canonical_root, &resolved_items);
    let download_name = resolve_zip_download_name(
        &req.name,
        &srv.name,
        &id,
        &canonical_root,
        &base_dir,
        &resolved_items,
    );

    let mut init = TaskProgress::new(&id, "download_zip", "scanning");
    init.stage_title = Some("Preparing zip download".to_string());
    init.stage_index = Some(1);
    init.stage_total = Some(2);
    init.message = Some(download_name.clone());
    let task_guard = store.progress.begin_task(&id, init);

    let tmp_guard = TempZipGuard(std::env::temp_dir().join(format!("mcm_files_{}.zip", Uuid::new_v4())));
    let mut py_args: Vec<std::ffi::OsString> = Vec::with_capacity(3 + resolved_items.len());
    py_args.push(tmp_guard.0.as_os_str().to_os_string());
    py_args.push(canonical_root.as_os_str().to_os_string());
    py_args.push(base_dir.as_os_str().to_os_string());
    for p in &resolved_items {
        py_args.push(p.as_os_str().to_os_string());
    }

    let sid = id.clone();
    if let Err(err) = run_python_script_with_progress(
        STREAMING_ZIP_SCRIPT,
        py_args,
        Some(task_guard.cancel_token()),
        |ev| {
            let mut p = TaskProgress::new(&sid, "download_zip", "compressing");
            p.stage_title = Some("Compressing files for download".to_string());
            p.stage_index = Some(1);
            p.stage_total = Some(2);
            // Map compression 0..100 into overall 0..75%
            p.percent = (ev.percent.clamp(0.0, 100.0) * 0.75).min(75.0);
            p.bytes_done = ev.bytes_done;
            p.bytes_total = ev.bytes_total;
            p.current = ev.current;
            p.total = ev.total;
            p.message = ev.message;
            task_guard.update_throttled(p);
        },
    )
    .await
    {
        task_guard.fail(err.message.clone());
        return Err(err);
    }

    let file = tokio::fs::File::open(&tmp_guard.0)
        .await
        .map_err(|e| ApiError::internal(format!("open zip archive: {e}")))?;
    let size = file
        .metadata()
        .await
        .map_err(|e| ApiError::internal(format!("stat zip archive: {e}")))?
        .len();

    {
        let mut p = TaskProgress::new(&id, "download_zip", "downloading");
        p.stage_title = Some(format!("Downloading {download_name}"));
        p.stage_index = Some(2);
        p.stage_total = Some(2);
        p.percent = 75.0;
        p.bytes_done = Some(0);
        p.bytes_total = Some(size);
        p.message = Some(download_name.clone());
        task_guard.update(p);
    }

    let dl_name_stream = download_name.clone();
    let sid_stream = id.clone();
    let body_stream = stream::unfold(
        (file, tmp_guard, vec![0u8; 64 * 1024], 0u64, Some(task_guard)),
        move |(mut file, guard, mut buf, mut sent, mut tg)| {
            let dl_name = dl_name_stream.clone();
            let sid_c = sid_stream.clone();
            async move {
                match file.read(&mut buf).await {
                    Ok(0) => {
                        if let Some(g) = tg.take() {
                            g.complete("Download Ready", dl_name);
                        }
                        None
                    }
                    Ok(n) => {
                        sent = sent.saturating_add(n as u64);
                        if let Some(ref g) = tg {
                            let pct = if size > 0 {
                                75.0 + ((sent.min(size) as f64 / size as f64) * 24.0)
                            } else {
                                95.0
                            };
                            let mut p = TaskProgress::new(&sid_c, "download_zip", "downloading");
                            p.stage_title = Some(format!("Downloading {dl_name}"));
                            p.stage_index = Some(2);
                            p.stage_total = Some(2);
                            p.percent = pct.min(99.0);
                            p.bytes_done = Some(sent.min(size));
                            p.bytes_total = Some(size);
                            p.message = Some(dl_name);
                            g.update_throttled(p);
                        }
                        Some((Ok::<Vec<u8>, std::io::Error>(buf[..n].to_vec()), (file, guard, buf, sent, tg)))
                    }
                    Err(err) => {
                        if let Some(g) = tg.take() {
                            g.fail(format!("Download interrupted: {err}"));
                        }
                        Some((Err(err), (file, guard, buf, sent, tg)))
                    }
                }
            }
        },
    );

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(header::CONTENT_LENGTH, size.to_string())
        .header(header::CACHE_CONTROL, "no-store")
        .header(
            header::CONTENT_DISPOSITION,
            build_content_disposition(&download_name),
        )
        .body(Body::from_stream(body_stream))
        .map_err(|e| ApiError::internal(format!("build zip response: {e}")))
}

pub async fn handle_upload_file(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Query(q): Query<PathQuery>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "files.write")?;
    let _ = store.get(&id)?;
    let dir = safe_resolve(&store.server_dir(&id), &q.path)?;
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(e.to_string()))?
    {
        let Some(fname) = field.file_name().map(String::from) else {
            continue;
        };
        let safe_name = StdPath::new(&fname)
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| ApiError::bad_request("invalid filename"))?;
        let dest = dir.join(safe_name);
        let bytes = field
            .bytes()
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
        tokio::fs::write(&dest, &bytes)
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
    }
    Ok((StatusCode::CREATED, Json(serde_json::json!({ "ok": true }))))
}

fn build_file_entry(root: &StdPath, target: &StdPath) -> Result<FileEntry, ApiError> {
    let meta = std::fs::metadata(target).map_err(|e| ApiError::internal(e.to_string()))?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_string();
    let rel = target
        .strip_prefix(root)
        .unwrap_or(target)
        .to_string_lossy()
        .replace('\\', "/");
    let modified_at = meta
        .modified()
        .ok()
        .map(|t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339())
        .unwrap_or_default();
    let is_dir = meta.is_dir();
    let size = meta.len();
    Ok(FileEntry {
        name,
        path: rel,
        is_dir,
        is_directory: is_dir,
        size,
        size_bytes: size,
        modified_at,
    })
}

fn measure_path_bytes(path: &StdPath) -> u64 {
    let Ok(meta) = std::fs::metadata(path) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if meta.is_dir() {
        let mut total = 0u64;
        if let Ok(rd) = std::fs::read_dir(path) {
            for entry in rd.flatten() {
                total = total.saturating_add(measure_path_bytes(&entry.path()));
            }
        }
        return total;
    }
    0
}

#[cfg(test)]
fn copy_recursive(src: &StdPath, dst: &StdPath) -> std::io::Result<()> {
    let meta = std::fs::metadata(src)?;
    if meta.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive(&entry.path(), &dst.join(entry.file_name()))?;
        }
    } else {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn copy_recursive_with_progress(
    root: &StdPath,
    src: &StdPath,
    dst: &StdPath,
    bytes_done: &mut u64,
    bytes_total: u64,
    cancel: &AtomicBool,
    hub: &ProgressHub,
    server_id: &str,
    task_id: &str,
    last_emit: &mut Instant,
    last_pct: &mut i32,
) -> std::io::Result<()> {
    if cancel.load(Ordering::SeqCst) {
        return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
    }
    let meta = std::fs::metadata(src)?;
    if meta.is_dir() {
        std::fs::create_dir_all(dst)?;
        for entry in std::fs::read_dir(src)? {
            let entry = entry?;
            copy_recursive_with_progress(
                root,
                &entry.path(),
                &dst.join(entry.file_name()),
                bytes_done,
                bytes_total,
                cancel,
                hub,
                server_id,
                task_id,
                last_emit,
                last_pct,
            )?;
        }
    } else {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut reader = std::fs::File::open(src)?;
        let mut writer = std::fs::File::create(dst)?;
        let rel = src
            .strip_prefix(root)
            .unwrap_or(src)
            .to_string_lossy()
            .replace('\\', "/");
        let mut buf = vec![0u8; 256 * 1024];
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(std::io::Error::new(std::io::ErrorKind::Interrupted, "cancelled"));
            }
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
            *bytes_done = bytes_done.saturating_add(n as u64);
            let pct = if bytes_total > 0 {
                ((*bytes_done).min(bytes_total) as f64 / bytes_total as f64) * 98.0
            } else {
                50.0
            };
            let pct_i = pct.round() as i32;
            if pct_i != *last_pct || last_emit.elapsed() >= Duration::from_millis(120) {
                *last_pct = pct_i;
                *last_emit = Instant::now();
                let mut p = TaskProgress::new(server_id, "file_copy", "copying");
                p.stage_title = Some("Copying files".to_string());
                p.percent = pct.min(98.0);
                p.bytes_done = Some((*bytes_done).min(bytes_total));
                p.bytes_total = Some(bytes_total);
                p.message = Some(rel.clone());
                hub.update_task(server_id, task_id, p, true);
            }
        }
        writer.flush()?;
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
pub struct FromUrlReq {
    pub url: String,
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub name: String,
}

pub async fn handle_download_from_url(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<FromUrlReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "files.write")?;
    let _ = store.get(&id)?;
    let url = req.url.trim();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(ApiError::bad_request(
            "url must start with http:// or https://",
        ));
    }
    let root = store.server_dir(&id);
    let dir = safe_resolve(&root, &req.dir)?;
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let raw_name = if !req.name.trim().is_empty() {
        req.name.trim().to_string()
    } else {
        let from_url = url
            .split('?')
            .next()
            .unwrap_or(url)
            .rsplit('/')
            .next()
            .unwrap_or("download");
        if from_url.is_empty() {
            "download".to_string()
        } else {
            urlencoding::decode(from_url)
                .map(|c| c.into_owned())
                .unwrap_or_else(|_| from_url.to_string())
        }
    };
    let safe_name = StdPath::new(&raw_name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| ApiError::bad_request("invalid filename"))?
        .to_string();

    let mut init = TaskProgress::new(&id, "download_url", "downloading");
    init.stage_title = Some(format!("Downloading {safe_name}"));
    init.message = Some(url.to_string());
    let task_guard = store.progress.begin_task(&id, init);

    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(300))
        .build()
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut resp = match client.get(url).send().await {
        Ok(r) => r,
        Err(e) => {
            task_guard.fail(format!("download failed: {e}"));
            return Err(ApiError::bad_request(format!("download failed: {e}")));
        }
    };
    if !resp.status().is_success() {
        let msg = format!("remote server returned HTTP {}", resp.status());
        task_guard.fail(msg.clone());
        return Err(ApiError::bad_request(msg));
    }

    let total_bytes = resp.content_length().unwrap_or(0);
    let dest = dir.join(&safe_name);
    let mut file = tokio::fs::File::create(&dest)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let mut loaded: u64 = 0;

    while let Some(chunk) = match resp.chunk().await {
        Ok(c) => c,
        Err(e) => {
            drop(file);
            let _ = tokio::fs::remove_file(&dest).await;
            let msg = format!("failed reading response body: {e}");
            task_guard.fail(msg.clone());
            return Err(ApiError::bad_request(msg));
        }
    } {
        if task_guard.is_cancelled() {
            drop(file);
            let _ = tokio::fs::remove_file(&dest).await;
            task_guard.fail("Download cancelled.");
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "cancelled",
                "Download cancelled by user",
            ));
        }
        if let Err(e) = file.write_all(&chunk).await {
            drop(file);
            let _ = tokio::fs::remove_file(&dest).await;
            task_guard.fail(e.to_string());
            return Err(ApiError::internal(e.to_string()));
        }
        loaded = loaded.saturating_add(chunk.len() as u64);
        let pct = if total_bytes > 0 {
            ((loaded.min(total_bytes) as f64 / total_bytes as f64) * 99.0).min(99.0)
        } else {
            0.0
        };
        let mut p = TaskProgress::new(&id, "download_url", "downloading");
        p.stage_title = Some(format!("Downloading {safe_name}"));
        p.percent = pct;
        p.bytes_done = Some(loaded);
        if total_bytes > 0 {
            p.bytes_total = Some(total_bytes);
        }
        p.message = Some(safe_name.clone());
        task_guard.update_throttled(p);
    }
    file.flush()
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    drop(file);

    let entry = build_file_entry(&root, &dest)?;
    task_guard.complete("Download Complete", safe_name);
    Ok((StatusCode::CREATED, Json(entry)))
}

#[derive(Debug, Deserialize)]
pub struct CopyMoveReq {
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub sources: Option<Vec<String>>,
    pub destination: String,
}

fn collect_sources(req: &CopyMoveReq) -> Result<(Vec<String>, bool), ApiError> {
    if let Some(srcs) = &req.sources {
        if srcs.is_empty() {
            return Err(ApiError::bad_request("sources must not be empty"));
        }
        return Ok((srcs.clone(), false));
    }
    if let Some(src) = &req.source {
        return Ok((vec![src.clone()], true));
    }
    Err(ApiError::bad_request("source or sources is required"))
}

pub async fn handle_copy_files(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<CopyMoveReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "files.write")?;
    let _ = store.get(&id)?;
    let root = store.server_dir(&id);
    let (sources, single) = collect_sources(&req)?;
    let dest_base = safe_resolve(&root, &req.destination)?;
    let dest_is_dir = dest_base.is_dir() || !single;
    if dest_is_dir {
        tokio::fs::create_dir_all(&dest_base)
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
    }

    let mut pairs = Vec::with_capacity(sources.len());
    for s in sources {
        let src = safe_resolve(&root, &s)?;
        if !src.exists() {
            return Err(ApiError::not_found(format!("source not found: {s}")));
        }
        let target = if dest_is_dir {
            let fname = src
                .file_name()
                .ok_or_else(|| ApiError::bad_request("invalid source path"))?;
            dest_base.join(fname)
        } else {
            dest_base.clone()
        };
        if target.starts_with(&src) && src.is_dir() {
            return Err(ApiError::bad_request("cannot copy a directory into itself"));
        }
        pairs.push((src, target));
    }

    let mut init = TaskProgress::new(&id, "file_copy", "scanning");
    init.stage_title = Some("Copying files".to_string());
    init.message = Some(format!("Scanning {} item(s)...", pairs.len()));
    let task_guard = store.progress.begin_task(&id, init);

    let root_c = root.clone();
    let pairs_c = pairs.clone();
    let cancel = task_guard.cancel_token();
    let hub = task_guard.hub();
    let sid = id.clone();
    let tid = task_guard.task_id().to_string();

    let copy_res = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let total_bytes: u64 = pairs_c.iter().map(|(s, _)| measure_path_bytes(s)).sum();
        let mut bytes_done = 0u64;
        let mut last_emit = Instant::now();
        let mut last_pct = -1i32;
        for (src, target) in pairs_c {
            copy_recursive_with_progress(
                &root_c,
                &src,
                &target,
                &mut bytes_done,
                total_bytes,
                &cancel,
                &hub,
                &sid,
                &tid,
                &mut last_emit,
                &mut last_pct,
            )?;
        }
        Ok(())
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;

    if let Err(err) = copy_res {
        if task_guard.is_cancelled() || err.kind() == std::io::ErrorKind::Interrupted {
            task_guard.fail("Copy cancelled.");
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "cancelled",
                "Copy cancelled by user",
            ));
        }
        task_guard.fail(err.to_string());
        return Err(ApiError::internal(err.to_string()));
    }

    let mut entries = Vec::with_capacity(pairs.len());
    for (_, target) in pairs {
        entries.push(build_file_entry(&root, &target)?);
    }

    task_guard.complete("Copy Complete", format!("Copied {} item(s)", entries.len()));

    if single {
        let entry = entries.first().cloned();
        Ok(Json(
            serde_json::json!({ "entry": entry, "entries": entries }),
        ))
    } else {
        let count = entries.len();
        Ok(Json(
            serde_json::json!({ "entries": entries, "count": count }),
        ))
    }
}

pub async fn handle_move_files(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<CopyMoveReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "files.write")?;
    let _ = store.get(&id)?;
    let root = store.server_dir(&id);
    let (sources, single) = collect_sources(&req)?;
    let dest_base = safe_resolve(&root, &req.destination)?;
    let dest_is_dir = dest_base.is_dir() || !single;
    if dest_is_dir {
        tokio::fs::create_dir_all(&dest_base)
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
    }

    let mut entries = Vec::new();
    for s in sources {
        let src = safe_resolve(&root, &s)?;
        if !src.exists() {
            return Err(ApiError::not_found(format!("source not found: {s}")));
        }
        let target = if dest_is_dir {
            let fname = src
                .file_name()
                .ok_or_else(|| ApiError::bad_request("invalid source path"))?;
            dest_base.join(fname)
        } else {
            dest_base.clone()
        };
        if target.starts_with(&src) && src.is_dir() {
            return Err(ApiError::bad_request("cannot move a directory into itself"));
        }
        if let Some(parent) = target.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| ApiError::internal(e.to_string()))?;
        }
        tokio::fs::rename(&src, &target)
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
        entries.push(build_file_entry(&root, &target)?);
    }

    if single {
        let entry = entries.first().cloned();
        Ok(Json(
            serde_json::json!({ "entry": entry, "entries": entries }),
        ))
    } else {
        let count = entries.len();
        Ok(Json(
            serde_json::json!({ "entries": entries, "count": count }),
        ))
    }
}

#[derive(Debug, Deserialize)]
pub struct ArchiveReq {
    #[serde(default)]
    pub source: Option<String>,
    #[serde(default)]
    pub sources: Option<Vec<String>>,
    #[serde(default)]
    pub dir: String,
    #[serde(default)]
    pub name: String,
}

pub async fn handle_archive_files(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<ArchiveReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "files.write")?;
    let _ = store.get(&id)?;
    let root = store.server_dir(&id);
    let srcs: Vec<String> = if let Some(s) = req.sources.clone() {
        s
    } else if let Some(s) = req.source.clone() {
        vec![s]
    } else {
        return Err(ApiError::bad_request("source or sources is required"));
    };
    if srcs.is_empty() {
        return Err(ApiError::bad_request("sources must not be empty"));
    }

    let mut resolved_srcs = Vec::with_capacity(srcs.len());
    for s in &srcs {
        let p = safe_resolve(&root, s)?;
        if !p.exists() {
            return Err(ApiError::not_found(format!("source not found: {s}")));
        }
        resolved_srcs.push(p);
    }

    let out_dir = safe_resolve(&root, &req.dir)?;
    tokio::fs::create_dir_all(&out_dir)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;
    let raw_name = if !req.name.trim().is_empty() {
        req.name.trim().to_string()
    } else if resolved_srcs.len() == 1 {
        let base = resolved_srcs[0]
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("archive");
        format!("{base}.zip")
    } else {
        "archive.zip".to_string()
    };
    let safe_name = StdPath::new(&raw_name)
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| ApiError::bad_request("invalid archive name"))?
        .to_string();
    let archive_path = out_dir.join(&safe_name);
    let canonical_root = std::fs::canonicalize(&root).unwrap_or_else(|_| root.clone());

    let mut init = TaskProgress::new(&id, "archive", "scanning");
    init.stage_title = Some(format!("Compressing {safe_name}"));
    init.stage_index = Some(1);
    init.stage_total = Some(2);
    init.message = Some(format!("Scanning {} item(s)...", resolved_srcs.len()));
    let task_guard = store.progress.begin_task(&id, init);

    let mut py_args: Vec<std::ffi::OsString> = Vec::with_capacity(3 + resolved_srcs.len());
    py_args.push(archive_path.as_os_str().to_os_string());
    py_args.push(canonical_root.as_os_str().to_os_string());
    py_args.push(canonical_root.as_os_str().to_os_string());
    for p in &resolved_srcs {
        py_args.push(p.as_os_str().to_os_string());
    }

    let sid = id.clone();
    let label_name = safe_name.clone();
    if let Err(err) = run_python_script_with_progress(
        STREAMING_ZIP_SCRIPT,
        py_args,
        Some(task_guard.cancel_token()),
        |ev| {
            let mut p = TaskProgress::new(&sid, "archive", "compressing");
            p.stage_title = Some(format!("Compressing {label_name}"));
            p.stage_index = Some(2);
            p.stage_total = Some(2);
            p.percent = ev.percent;
            p.bytes_done = ev.bytes_done;
            p.bytes_total = ev.bytes_total;
            p.current = ev.current;
            p.total = ev.total;
            p.message = ev.message;
            task_guard.update_throttled(p);
        },
    )
    .await
    {
        let _ = tokio::fs::remove_file(&archive_path).await;
        task_guard.fail(err.message.clone());
        return Err(err);
    }

    let entry = build_file_entry(&root, &archive_path)?;
    task_guard.complete("Compression Complete", safe_name);
    Ok((StatusCode::CREATED, Json(entry)))
}

#[derive(Debug, Deserialize)]
pub struct UnzipReq {
    pub archive: String,
    #[serde(default)]
    pub dest: String,
}

pub async fn handle_unzip_file(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<UnzipReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "files.write")?;
    let _ = store.get(&id)?;
    let root = store.server_dir(&id);
    let archive_path = safe_resolve(&root, &req.archive)?;
    if !archive_path.is_file() {
        return Err(ApiError::not_found("archive not found"));
    }
    let dest_dir = safe_resolve(&root, &req.dest)?;
    tokio::fs::create_dir_all(&dest_dir)
        .await
        .map_err(|e| ApiError::internal(e.to_string()))?;

    let archive_label = archive_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("archive.zip")
        .to_string();

    let mut init = TaskProgress::new(&id, "unzip", "extracting");
    init.stage_title = Some(format!("Extracting {archive_label}"));
    init.message = Some("Reading archive contents...".to_string());
    let task_guard = store.progress.begin_task(&id, init);

    let script = r#"
import json, os, sys, time, zipfile
arch = sys.argv[1]
dest = os.path.realpath(sys.argv[2])

def emit(pct, bytes_done, bytes_total, cur, tot, msg):
    print("MCM_PROGRESS:" + json.dumps({
        "stage": "extracting",
        "percent": round(pct, 1),
        "bytes_done": bytes_done,
        "bytes_total": bytes_total,
        "current": cur,
        "total": tot,
        "message": msg,
    }), flush=True)

count = 0
with zipfile.ZipFile(arch, 'r') as zf:
    infos = zf.infolist()
    file_infos = [i for i in infos if not i.is_dir()]
    total_files = len(file_infos)
    total_bytes = sum(max(i.file_size, 0) for i in file_infos)
    bytes_done = 0
    last_emit = time.monotonic()
    last_pct = 0
    emit(2.0, 0, total_bytes, 0, total_files, f"Extracting {total_files} file(s)...")
    for info in infos:
        target = os.path.realpath(os.path.join(dest, info.filename))
        if not (target == dest or target.startswith(dest + os.sep)):
            raise ValueError('unsafe path in archive')
        if info.is_dir():
            os.makedirs(target, exist_ok=True)
        else:
            os.makedirs(os.path.dirname(target), exist_ok=True)
            with zf.open(info) as src, open(target, 'wb') as dst:
                while True:
                    chunk = src.read(262144)
                    if not chunk:
                        break
                    dst.write(chunk)
                    bytes_done += len(chunk)
                    now = time.monotonic()
                    pct = (min(bytes_done, total_bytes) / total_bytes * 98.0) if total_bytes > 0 else ((count + 1) / max(total_files, 1) * 98.0)
                    if int(pct) != last_pct or (now - last_emit) >= 0.15:
                        last_emit = now
                        last_pct = int(pct)
                        emit(min(pct, 99.0), min(bytes_done, total_bytes), total_bytes, count, total_files, info.filename)
            count += 1
            now = time.monotonic()
            pct = (min(bytes_done, total_bytes) / total_bytes * 98.0) if total_bytes > 0 else (count / max(total_files, 1) * 98.0)
            if int(pct) != last_pct or (now - last_emit) >= 0.15 or count == total_files:
                last_emit = now
                last_pct = int(pct)
                emit(min(pct, 99.0), min(bytes_done, total_bytes), total_bytes, count, total_files, info.filename)
print(count)
"#;

    let sid = id.clone();
    let lbl = archive_label.clone();
    let stdout = match run_python_script_with_progress(
        script,
        [archive_path.as_os_str(), dest_dir.as_os_str()],
        Some(task_guard.cancel_token()),
        |ev| {
            let mut p = TaskProgress::new(&sid, "unzip", "extracting");
            p.stage_title = Some(format!("Extracting {lbl}"));
            p.percent = ev.percent;
            p.bytes_done = ev.bytes_done;
            p.bytes_total = ev.bytes_total;
            p.current = ev.current;
            p.total = ev.total;
            p.message = ev.message;
            task_guard.update_throttled(p);
        },
    )
    .await
    {
        Ok(out) => out,
        Err(err) => {
            task_guard.fail(err.message.clone());
            if err.code == "cancelled" {
                return Err(err);
            }
            return Err(ApiError::bad_request(format!("unzip failed: {}", err.message)));
        }
    };

    let count = stdout
        .lines()
        .last()
        .and_then(|line| line.trim().parse::<usize>().ok())
        .unwrap_or(0);
    task_guard.complete("Extraction Complete", format!("Extracted {count} file(s)"));
    Ok(Json(serde_json::json!({ "ok": true, "count": count })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_resolve_blocks_parent_traversal_and_resolves_relative_paths() {
        let root = StdPath::new("/tmp/mcm-server-root");
        assert_eq!(
            safe_resolve(root, "/plugins/config.yml").unwrap(),
            root.join("plugins").join("config.yml")
        );
        assert_eq!(safe_resolve(root, "./world").unwrap(), root.join("world"));
        assert!(safe_resolve(root, "../etc/passwd").is_err());
        assert!(safe_resolve(root, "plugins/../../secret").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn safe_resolve_blocks_symlinks_that_leave_the_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("server");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(root.join("plugins")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), "x").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("escape")).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("missing"), root.join("dangling")).unwrap();
        std::os::unix::fs::symlink(root.join("plugins"), root.join("inner")).unwrap();

        assert!(safe_resolve(&root, "escape/secret.txt").is_err());
        assert!(safe_resolve(&root, "escape/new-file.txt").is_err());
        assert!(safe_resolve(&root, "dangling").is_err());
        assert!(safe_resolve(&root, "inner/config.yml").is_ok());
        assert!(safe_resolve(&root, "plugins/not-yet-created/a.yml").is_ok());
    }

    #[test]
    fn copy_recursive_copies_nested_directories_and_files() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src_dir");
        let dst = tmp.path().join("dst_dir");
        std::fs::create_dir_all(src.join("nested")).unwrap();
        std::fs::write(src.join("a.txt"), "hello").unwrap();
        std::fs::write(src.join("nested").join("b.txt"), "world").unwrap();

        copy_recursive(&src, &dst).unwrap();

        assert_eq!(std::fs::read_to_string(dst.join("a.txt")).unwrap(), "hello");
        assert_eq!(
            std::fs::read_to_string(dst.join("nested").join("b.txt")).unwrap(),
            "world"
        );
    }

    #[test]
    fn zip_base_and_download_names_cover_single_multi_and_root() {
        let root = StdPath::new("/srv/mc");
        let file = root.join("plugins/Essentials/config.yml");
        let dir = root.join("plugins/Essentials");
        let sibling = root.join("plugins/LuckPerms.jar");
        let top = root.join("server.properties");

        let single_file_base = common_archive_base(root, std::slice::from_ref(&file));
        assert_eq!(single_file_base, root.join("plugins/Essentials"));
        assert_eq!(
            resolve_zip_download_name("", "My Server", "s1", root, &single_file_base, &[file]),
            "config.yml.zip"
        );

        let single_dir_base = common_archive_base(root, std::slice::from_ref(&dir));
        assert_eq!(single_dir_base, root.join("plugins"));
        assert_eq!(
            resolve_zip_download_name("", "My Server", "s1", root, &single_dir_base, std::slice::from_ref(&dir)),
            "Essentials.zip"
        );

        let multi_same_base = common_archive_base(root, &[dir.clone(), sibling.clone()]);
        assert_eq!(multi_same_base, root.join("plugins"));
        assert_eq!(
            resolve_zip_download_name("", "My Server", "s1", root, &multi_same_base, &[dir, sibling.clone()]),
            "plugins-files.zip"
        );

        let multi_mixed_base = common_archive_base(root, &[top.clone(), sibling.clone()]);
        assert_eq!(multi_mixed_base, root);
        assert_eq!(
            resolve_zip_download_name("", "My Server", "s1", root, &multi_mixed_base, &[top, sibling]),
            "My-Server-files.zip"
        );

        assert_eq!(
            resolve_zip_download_name("", "My Server", "s1", root, root, &[root.to_path_buf()]),
            "My-Server-files.zip"
        );
        assert_eq!(
            resolve_zip_download_name("custom-bundle", "My Server", "s1", root, root, &[root.to_path_buf()]),
            "custom-bundle.zip"
        );
        assert_eq!(
            build_content_disposition("config.yml.zip"),
            "attachment; filename=\"config.yml.zip\""
        );
        let utf8_cd = build_content_disposition("世界.zip");
        assert!(utf8_cd.starts_with("attachment; filename=\"__.zip\"; filename*=UTF-8''"));
        assert!(utf8_cd.is_ascii());
    }

    #[test]
    fn create_zip_archive_preserves_empty_dirs_deduplicates_and_skips_outside_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("server");
        let outside = tmp.path().join("secret.txt");
        std::fs::write(&outside, "top-secret").unwrap();

        std::fs::create_dir_all(root.join("plugins/empty")).unwrap();
        std::fs::write(root.join("plugins/config.yml"), "pvp: true\n").unwrap();
        std::fs::write(root.join("server.properties"), "server-port=25565\n").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, root.join("plugins/escape.txt")).unwrap();

        let canonical_root = std::fs::canonicalize(&root).unwrap();
        let out_zip = tmp.path().join("out.zip");
        let items = vec![
            canonical_root.join("plugins"),
            canonical_root.join("plugins/config.yml"),
            canonical_root.join("server.properties"),
        ];
        let base = common_archive_base(&canonical_root, &items);
        assert_eq!(base, canonical_root);

        create_zip_archive(&out_zip, &canonical_root, &base, &items).unwrap();

        let py = r#"
import json, sys, zipfile
with zipfile.ZipFile(sys.argv[1], 'r') as zf:
    print(json.dumps(sorted(zf.namelist())))
"#;
        let out = std::process::Command::new("python3")
            .arg("-c")
            .arg(py)
            .arg(&out_zip)
            .output()
            .unwrap();
        assert!(out.status.success());
        let names: Vec<String> = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(
            names,
            vec![
                "plugins/config.yml".to_string(),
                "plugins/empty/".to_string(),
                "server.properties".to_string(),
            ]
        );
    }
}

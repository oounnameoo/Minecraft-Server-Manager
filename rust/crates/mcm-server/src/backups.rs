use crate::auth::User;
use crate::error::ApiError;
use crate::progress::{BackupProgress, ProgressHub};
use crate::servers::{ServerStore, check_server_perm};
use axum::{
    Extension, Json,
    body::Body,
    extract::{Multipart, Path, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{self, BufWriter, Read};
use std::path::{Path as StdPath, PathBuf};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use tar::{Archive, Builder, Header};
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize)]
pub struct Backup {
    pub id: String,
    pub server_id: String,
    pub name: String,
    pub size_bytes: i64,
    pub location: String,
    pub status: String,
    pub protected: bool,
    pub deleted_at: String,
    pub created_at: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateBackupReq {
    #[serde(default)]
    pub name: String,
}

fn backup_dir(store: &ServerStore, server_id: &str) -> PathBuf {
    PathBuf::from(&store.cfg.backup_dir).join(server_id)
}

fn resolve_backup_path(location: &str) -> PathBuf {
    PathBuf::from(location.strip_prefix("local:").unwrap_or(location))
}

fn format_local_location(location: String) -> String {
    if location.starts_with("local:") || location.starts_with("s3:") {
        location
    } else {
        format!("local:{location}")
    }
}

pub async fn handle_list_backups(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "backups.read")?;
    let _ = store.get(&id)?;
    let conn = store.db.lock().unwrap();
    let mut stmt = conn.prepare(
        "SELECT id, COALESCE(server_id,''), COALESCE(name,''), COALESCE(size_bytes,0),
                COALESCE(location,''), COALESCE(status,'completed'), COALESCE(protected,0),
                COALESCE(deleted_at,''), COALESCE(created_at,'')
         FROM backups WHERE server_id = ?1 ORDER BY created_at DESC",
    )?;
    let rows = stmt.query_map(params![id], |r| {
        let raw_loc: String = r.get(4)?;
        Ok(Backup {
            id: r.get(0)?,
            server_id: r.get(1)?,
            name: r.get(2)?,
            size_bytes: r.get(3)?,
            location: format_local_location(raw_loc),
            status: r.get(5)?,
            protected: r.get::<_, i64>(6)? != 0,
            deleted_at: r.get(7)?,
            created_at: r.get(8)?,
        })
    })?;
    let mut backups = Vec::new();
    let mut trash = Vec::new();
    for r in rows {
        let b = r?;
        if b.deleted_at.is_empty() {
            backups.push(b);
        } else {
            trash.push(b);
        }
    }
    Ok(Json(serde_json::json!({
        "backups": backups,
        "trash": trash,
        "policy": {
            "keep_count": 10,
            "max_age_days": 30,
            "trash_retention_days": 7
        }
    })))
}

#[allow(clippy::too_many_arguments)]
fn collect_backup_entries(
    root: &StdPath,
    dir: &StdPath,
    entries: &mut Vec<(PathBuf, String, bool, u64)>,
    total_bytes: &mut u64,
    cancel: &AtomicBool,
    hub: &ProgressHub,
    backup_id: &str,
    server_id: &str,
    last_emit: &mut Instant,
) -> anyhow::Result<()> {
    if cancel.load(Ordering::SeqCst) {
        anyhow::bail!("cancelled");
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    let mut items: Vec<_> = rd.flatten().collect();
    items.sort_by_key(|e| e.file_name());
    for entry in items {
        if cancel.load(Ordering::SeqCst) {
            anyhow::bail!("cancelled");
        }
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        if rel.is_empty() {
            continue;
        }
        if meta.is_dir() {
            entries.push((path.clone(), rel, true, 0));
            collect_backup_entries(
                root,
                &path,
                entries,
                total_bytes,
                cancel,
                hub,
                backup_id,
                server_id,
                last_emit,
            )?;
        } else if meta.is_file() {
            let len = meta.len();
            *total_bytes = total_bytes.saturating_add(len);
            entries.push((path, rel, false, len));
            if entries.len().is_multiple_of(200) && last_emit.elapsed() >= Duration::from_millis(120) {
                *last_emit = Instant::now();
                let mut p = BackupProgress::new(
                    backup_id,
                    server_id,
                    "backup",
                    "scanning",
                    2,
                    format!("Scanning server files ({} found)...", entries.len()),
                );
                p.bytes_done = Some(0);
                p.bytes_total = Some(*total_bytes);
                hub.update_backup(server_id, backup_id, p, true);
            }
        }
    }
    Ok(())
}

/// Reads exactly `remaining` bytes from an underlying file (padding with zeros if a live file
/// shrank while being archived) while reporting live byte progress and honoring cancellation.
struct FixedSizeProgressReader<'a, F: FnMut(u64)> {
    file: File,
    remaining: u64,
    cancel: &'a AtomicBool,
    on_bytes: F,
}

impl<F: FnMut(u64)> Read for FixedSizeProgressReader<'_, F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        if self.remaining == 0 {
            return Ok(0);
        }
        let max_read = (buf.len() as u64).min(self.remaining) as usize;
        let n = self.file.read(&mut buf[..max_read])?;
        if n == 0 {
            // File shrank while server was running; zero-pad remaining header bytes so tar stays valid.
            buf[..max_read].fill(0);
            self.remaining -= max_read as u64;
            (self.on_bytes)(max_read as u64);
            return Ok(max_read);
        }
        self.remaining -= n as u64;
        (self.on_bytes)(n as u64);
        Ok(n)
    }
}

struct RestoreProgressReader {
    file: File,
    bytes_done: u64,
    bytes_total: u64,
    current_label: Arc<Mutex<String>>,
    cancel: Arc<AtomicBool>,
    hub: ProgressHub,
    backup_id: String,
    server_id: String,
    last_emit: Instant,
    last_pct: u32,
}

impl Read for RestoreProgressReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = self.file.read(buf)?;
        if n > 0 {
            self.bytes_done = self.bytes_done.saturating_add(n as u64);
            let pct = if self.bytes_total > 0 {
                (2.0 + ((self.bytes_done.min(self.bytes_total) as f64 / self.bytes_total as f64) * 95.0))
                    .round() as u32
            } else {
                50
            }
            .clamp(2, 98);
            if pct != self.last_pct || self.last_emit.elapsed() >= Duration::from_millis(120) {
                self.last_pct = pct;
                self.last_emit = Instant::now();
                let label = self
                    .current_label
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| "Extracting backup archive...".to_string());
                let mut p = BackupProgress::new(
                    &self.backup_id,
                    &self.server_id,
                    "restore",
                    "extracting",
                    pct,
                    label,
                );
                p.bytes_done = Some(self.bytes_done.min(self.bytes_total));
                p.bytes_total = Some(self.bytes_total);
                self.hub.update_backup(&self.server_id, &self.backup_id, p, true);
            }
        }
        Ok(n)
    }
}

pub async fn handle_create_backup(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    body: Option<Json<CreateBackupReq>>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "backups.create")?;
    let _ = store.get(&id)?;
    let backup_id = Uuid::new_v4().to_string();
    let now = Utc::now();
    let label = body
        .map(|b| b.name.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("backup-{}", now.format("%Y%m%d-%H%M%S")));
    let filename = format!("{backup_id}.tar.gz");

    let src_dir = store.server_dir(&id);
    let dst_dir = backup_dir(&store, &id);
    std::fs::create_dir_all(&dst_dir).map_err(|e| ApiError::internal(e.to_string()))?;
    let dst_path = dst_dir.join(&filename);
    let location = dst_path.to_string_lossy().to_string();

    let guard = store.progress.begin_backup(
        &id,
        BackupProgress::new(
            &backup_id,
            &id,
            "backup",
            "scanning",
            0,
            "Scanning server files...",
        ),
    );
    let cancel = guard.cancel_token();
    let hub = guard.hub();
    let bid_c = backup_id.clone();
    let sid_c = id.clone();
    let archive_path = dst_path.clone();

    let archive_res = tokio::task::spawn_blocking(move || -> anyhow::Result<(i64, u64)> {
        let mut entries = Vec::new();
        let mut total_bytes: u64 = 0;
        let mut last_emit = Instant::now();

        if src_dir.exists() {
            collect_backup_entries(
                &src_dir,
                &src_dir,
                &mut entries,
                &mut total_bytes,
                &cancel,
                &hub,
                &bid_c,
                &sid_c,
                &mut last_emit,
            )?;
        }

        let mut scan_done = BackupProgress::new(
            &bid_c,
            &sid_c,
            "backup",
            "compressing",
            5,
            format!("Compressing {} items...", entries.len()),
        );
        scan_done.bytes_done = Some(0);
        scan_done.bytes_total = Some(total_bytes);
        hub.update_backup(&sid_c, &bid_c, scan_done, true);

        let tar_gz = File::create(&archive_path)?;
        let writer = BufWriter::with_capacity(256 * 1024, tar_gz);
        let enc = GzEncoder::new(writer, Compression::fast());
        let mut tar = Builder::new(enc);

        let mut bytes_done: u64 = 0;
        let mut last_pct: u32 = 5;
        last_emit = Instant::now();
        let total_files = entries.len().max(1);

        for (idx, (full_path, rel_path, is_dir, _)) in entries.into_iter().enumerate() {
            if cancel.load(Ordering::SeqCst) {
                anyhow::bail!("cancelled");
            }
            if is_dir {
                let _ = tar.append_dir(&rel_path, &full_path);
                continue;
            }
            let Ok(file) = File::open(&full_path) else {
                continue;
            };
            let Ok(meta) = file.metadata() else {
                continue;
            };
            let file_len = meta.len();
            let mut header = Header::new_gnu();
            header.set_metadata(&meta);
            header.set_size(file_len);
            header.set_cksum();

            let rel_for_cb = rel_path.clone();
            let mut reader = FixedSizeProgressReader {
                file,
                remaining: file_len,
                cancel: &cancel,
                on_bytes: |delta| {
                    bytes_done = bytes_done.saturating_add(delta);
                    let pct = if total_bytes > 0 {
                        (5.0 + ((bytes_done.min(total_bytes) as f64 / total_bytes as f64) * 92.0))
                            .round() as u32
                    } else {
                        (5.0 + (((idx + 1) as f64 / total_files as f64) * 92.0)).round() as u32
                    }
                    .clamp(5, 97);
                    if pct != last_pct || last_emit.elapsed() >= Duration::from_millis(120) {
                        last_pct = pct;
                        last_emit = Instant::now();
                        let mut p = BackupProgress::new(
                            &bid_c,
                            &sid_c,
                            "backup",
                            "compressing",
                            pct,
                            format!("Compressing {rel_for_cb}"),
                        );
                        p.bytes_done = Some(bytes_done.min(total_bytes));
                        p.bytes_total = Some(total_bytes);
                        hub.update_backup(&sid_c, &bid_c, p, true);
                    }
                },
            };

            if let Err(err) = tar.append_data(&mut header, &rel_path, &mut reader) {
                if cancel.load(Ordering::SeqCst) || err.kind() == io::ErrorKind::Interrupted {
                    anyhow::bail!("cancelled");
                }
                return Err(err.into());
            }
        }

        let mut saving = BackupProgress::new(
            &bid_c,
            &sid_c,
            "backup",
            "saving",
            98,
            "Finalizing compressed archive...",
        );
        saving.bytes_done = Some(total_bytes);
        saving.bytes_total = Some(total_bytes);
        hub.update_backup(&sid_c, &bid_c, saving, true);

        let enc = tar.into_inner()?;
        let mut writer = enc.finish()?;
        io::Write::flush(&mut writer)?;
        drop(writer);

        let meta = std::fs::metadata(&archive_path)?;
        Ok((meta.len() as i64, total_bytes))
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;

    let (size_bytes, total_bytes) = match archive_res {
        Ok(vals) => vals,
        Err(e) => {
            let _ = tokio::fs::remove_file(&dst_path).await;
            let msg = e.to_string();
            if msg == "cancelled" || guard.is_cancelled() {
                guard.fail("Backup cancelled.");
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "cancelled",
                    "Backup cancelled by user",
                ));
            }
            guard.fail(format!("Backup failed: {msg}"));
            return Err(ApiError::internal(format!("create backup archive: {msg}")));
        }
    };

    let created_at = now.to_rfc3339();
    {
        let conn = store.db.lock().unwrap();
        conn.execute(
            "INSERT INTO backups (id, server_id, name, size_bytes, location, status, created_at, protected, deleted_at)
             VALUES (?1, ?2, ?3, ?4, ?5, 'completed', ?6, 0, '')",
            params![backup_id, id, label, size_bytes, location, created_at],
        )?;
    }

    guard.complete("Backup created.", Some(total_bytes), Some(total_bytes));

    Ok((
        StatusCode::CREATED,
        Json(Backup {
            id: backup_id,
            server_id: id,
            name: label,
            size_bytes,
            location,
            status: "completed".to_string(),
            protected: false,
            deleted_at: String::new(),
            created_at,
        }),
    ))
}

pub async fn handle_restore_backup(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path((id, backup_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "backups.restore")?;
    let _ = store.get(&id)?;
    let location: String = {
        let conn = store.db.lock().unwrap();
        conn.query_row(
            "SELECT location FROM backups WHERE id = ?1 AND server_id = ?2",
            params![backup_id, id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| ApiError::not_found("backup not found"))?
    };

    let archive_path = resolve_backup_path(&location);
    let dest_dir = store.server_dir(&id);

    let guard = store.progress.begin_backup(
        &id,
        BackupProgress::new(
            &backup_id,
            &id,
            "restore",
            "extracting",
            0,
            "Preparing world restoration...",
        ),
    );
    let cancel = guard.cancel_token();
    let hub = guard.hub();
    let bid_c = backup_id.clone();
    let sid_c = id.clone();

    let restore_res = tokio::task::spawn_blocking(move || -> anyhow::Result<u64> {
        let tar_gz = File::open(&archive_path)?;
        let archive_size = tar_gz.metadata()?.len();
        let current_label = Arc::new(Mutex::new("Extracting backup archive...".to_string()));
        let reader = RestoreProgressReader {
            file: tar_gz,
            bytes_done: 0,
            bytes_total: archive_size,
            current_label: current_label.clone(),
            cancel: cancel.clone(),
            hub: hub.clone(),
            backup_id: bid_c.clone(),
            server_id: sid_c.clone(),
            last_emit: Instant::now(),
            last_pct: 0,
        };
        let dec = GzDecoder::new(reader);
        let mut archive = Archive::new(dec);
        std::fs::create_dir_all(&dest_dir)?;

        for entry_res in archive.entries()? {
            if cancel.load(Ordering::SeqCst) {
                anyhow::bail!("cancelled");
            }
            let mut entry = entry_res?;
            if let Ok(path) = entry.path() {
                let rel = path.to_string_lossy().to_string();
                if let Ok(mut lbl) = current_label.lock() {
                    *lbl = format!("Extracting {rel}");
                }
            }
            if let Err(err) = entry.unpack_in(&dest_dir) {
                if cancel.load(Ordering::SeqCst) || err.kind() == io::ErrorKind::Interrupted {
                    anyhow::bail!("cancelled");
                }
                return Err(err.into());
            }
        }
        Ok(archive_size)
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?;

    match restore_res {
        Ok(archive_size) => {
            guard.complete("Backup restored.", Some(archive_size), Some(archive_size));
            Ok(Json(serde_json::json!({ "ok": true })))
        }
        Err(e) => {
            let msg = e.to_string();
            if msg == "cancelled" || guard.is_cancelled() {
                guard.fail("Restore cancelled.");
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "cancelled",
                    "Restore cancelled by user",
                ));
            }
            guard.fail(format!("Restore failed: {msg}"));
            Err(ApiError::internal(format!("restore backup: {msg}")))
        }
    }
}

/// Look up which server a backup belongs to and check the user may act on it.
/// Backup ids are global, so a permission check alone would expose other servers' backups.
fn authorize_backup(
    store: &ServerStore,
    user: &User,
    backup_id: &str,
    perm: &str,
) -> Result<(), ApiError> {
    if !user.has_permission(perm) {
        return Err(ApiError::forbidden(format!("missing permission {perm}")));
    }
    let server_id: Option<String> = {
        let conn = store.db.lock().unwrap();
        conn.query_row(
            "SELECT COALESCE(server_id,'') FROM backups WHERE id = ?1",
            params![backup_id],
            |r| r.get(0),
        )
        .optional()?
    };
    let Some(server_id) = server_id else {
        return Err(ApiError::not_found("backup not found"));
    };
    check_server_perm(user, &server_id, perm)
}

pub async fn handle_delete_backup(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(backup_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    authorize_backup(&store, &user, &backup_id, "backups.delete")?;
    let protected: Option<bool> = {
        let conn = store.db.lock().unwrap();
        conn.query_row(
            "SELECT COALESCE(protected,0) FROM backups WHERE id = ?1",
            params![backup_id],
            |r| Ok(r.get::<_, i64>(0)? != 0),
        )
        .optional()?
    };
    let Some(protected) = protected else {
        return Err(ApiError::not_found("backup not found"));
    };
    if protected {
        return Err(ApiError::conflict("protected", "backup is protected"));
    }
    let deleted_at = Utc::now().to_rfc3339();
    let conn = store.db.lock().unwrap();
    conn.execute(
        "UPDATE backups SET deleted_at = ?1 WHERE id = ?2",
        params![deleted_at, backup_id],
    )?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct ProtectBackupReq {
    pub protected: bool,
}

pub async fn handle_protect_backup(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(backup_id): Path<String>,
    Json(req): Json<ProtectBackupReq>,
) -> Result<impl IntoResponse, ApiError> {
    authorize_backup(&store, &user, &backup_id, "backups.delete")?;
    let conn = store.db.lock().unwrap();
    let updated = conn.execute(
        "UPDATE backups SET protected = ?1 WHERE id = ?2",
        params![if req.protected { 1 } else { 0 }, backup_id],
    )?;
    if updated == 0 {
        return Err(ApiError::not_found("backup not found"));
    }
    Ok(Json(
        serde_json::json!({ "ok": true, "protected": req.protected }),
    ))
}

pub async fn handle_recover_backup(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(backup_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    authorize_backup(&store, &user, &backup_id, "backups.delete")?;
    let conn = store.db.lock().unwrap();
    let updated = conn.execute(
        "UPDATE backups SET deleted_at = '', protected = 1 WHERE id = ?1",
        params![backup_id],
    )?;
    if updated == 0 {
        return Err(ApiError::not_found("backup not found"));
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn handle_purge_backup(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(backup_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    authorize_backup(&store, &user, &backup_id, "backups.delete")?;
    let row: Option<(String, bool)> = {
        let conn = store.db.lock().unwrap();
        conn.query_row(
            "SELECT COALESCE(location,''), COALESCE(protected,0) FROM backups WHERE id = ?1",
            params![backup_id],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
        )
        .optional()?
    };
    let Some((location, protected)) = row else {
        return Err(ApiError::not_found("backup not found"));
    };
    if protected {
        return Err(ApiError::conflict("protected", "backup is protected"));
    }
    if !location.is_empty() {
        let _ = tokio::fs::remove_file(resolve_backup_path(&location)).await;
    }
    let conn = store.db.lock().unwrap();
    conn.execute("DELETE FROM backups WHERE id = ?1", params![backup_id])?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn handle_download_backup_by_id(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(backup_id): Path<String>,
) -> Result<Response, ApiError> {
    let row: Option<(String, String)> = {
        let conn = store.db.lock().unwrap();
        conn.query_row(
            "SELECT server_id, location FROM backups WHERE id = ?1",
            params![backup_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?
    };
    let Some((server_id, location)) = row else {
        return Err(ApiError::not_found("backup not found"));
    };
    check_server_perm(&user, &server_id, "backups.download")?;
    serve_backup_file(&location).await
}

pub async fn handle_download_backup(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path((id, backup_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    check_server_perm(&user, &id, "backups.download")?;
    let location: String = {
        let conn = store.db.lock().unwrap();
        conn.query_row(
            "SELECT location FROM backups WHERE id = ?1 AND server_id = ?2",
            params![backup_id, id],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| ApiError::not_found("backup not found"))?
    };
    serve_backup_file(&location).await
}

async fn serve_backup_file(location: &str) -> Result<Response, ApiError> {
    let path = resolve_backup_path(location);
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("backup.tar.gz")
        .to_string();
    let data = tokio::fs::read(&path)
        .await
        .map_err(|_| ApiError::not_found("backup file missing"))?;
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/gzip")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{fname}\""),
        )
        .body(Body::from(data))
        .unwrap())
}

pub async fn handle_upload_backup(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "backups.create")?;
    let _ = store.get(&id)?;
    let dst_dir = backup_dir(&store, &id);
    tokio::fs::create_dir_all(&dst_dir)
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
        let bytes = field
            .bytes()
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let backup_id = Uuid::new_v4().to_string();
        let dst_path = dst_dir.join(format!("{backup_id}.tar.gz"));
        tokio::fs::write(&dst_path, &bytes)
            .await
            .map_err(|e| ApiError::internal(e.to_string()))?;
        let size_bytes = bytes.len() as i64;
        let location = dst_path.to_string_lossy().to_string();
        let label = fname.strip_suffix(".tar.gz").unwrap_or(&fname).to_string();
        let created_at = Utc::now().to_rfc3339();
        {
            let conn = store.db.lock().unwrap();
            conn.execute(
                "INSERT INTO backups (id, server_id, name, size_bytes, location, status, created_at, protected, deleted_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'completed', ?6, 0, '')",
                params![backup_id, id, label, size_bytes, location, created_at],
            )?;
        }
        return Ok((
            StatusCode::CREATED,
            Json(Backup {
                id: backup_id,
                server_id: id,
                name: label,
                size_bytes,
                location: format_local_location(location),
                status: "completed".to_string(),
                protected: false,
                deleted_at: String::new(),
                created_at,
            }),
        ));
    }
    Err(ApiError::bad_request("missing backup file"))
}

pub async fn handle_empty_trash(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "backups.delete")?;
    let _ = store.get(&id)?;
    let rows: Vec<(String, String)> = {
        let conn = store.db.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, COALESCE(location,'') FROM backups WHERE server_id = ?1 AND COALESCE(deleted_at,'') != ''",
        )?;
        stmt.query_map(params![id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .flatten()
            .collect()
    };
    let purged = rows.len();
    for (bid, loc) in rows {
        if !loc.is_empty() {
            let _ = tokio::fs::remove_file(resolve_backup_path(&loc)).await;
        }
        let conn = store.db.lock().unwrap();
        let _ = conn.execute("DELETE FROM backups WHERE id = ?1", params![bid]);
    }
    Ok(Json(serde_json::json!({ "ok": true, "trashed": 0, "purged": purged })))
}

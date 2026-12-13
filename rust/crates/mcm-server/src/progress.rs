use crate::auth::User;
use crate::error::ApiError;
use crate::servers::{ServerStore, check_server_perm};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::{
        IntoResponse,
        sse::{Event, KeepAlive, Sse},
    },
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::process::Stdio;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::sync::broadcast;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize)]
pub struct TaskProgress {
    pub id: String,
    pub server_id: String,
    pub operation: String,
    pub stage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_index: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage_total: Option<u32>,
    pub percent: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_done: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub updated_at: String,
}

impl TaskProgress {
    pub fn new(server_id: impl Into<String>, operation: impl Into<String>, stage: impl Into<String>) -> Self {
        Self {
            id: Uuid::new_v4().to_string(),
            server_id: server_id.into(),
            operation: operation.into(),
            stage: stage.into(),
            stage_title: None,
            stage_index: None,
            stage_total: None,
            percent: 0.0,
            message: None,
            current: None,
            total: None,
            bytes_done: None,
            bytes_total: None,
            error: None,
            updated_at: Utc::now().to_rfc3339(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupProgress {
    pub id: String,
    pub server_id: String,
    pub operation: String,
    pub stage: String,
    pub percent: u32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_done: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub updated_at: String,
}

impl BackupProgress {
    pub fn new(
        id: impl Into<String>,
        server_id: impl Into<String>,
        operation: impl Into<String>,
        stage: impl Into<String>,
        percent: u32,
        message: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            server_id: server_id.into(),
            operation: operation.into(),
            stage: stage.into(),
            percent: percent.min(100),
            message: message.into(),
            bytes_done: None,
            bytes_total: None,
            error: None,
            updated_at: Utc::now().to_rfc3339(),
        }
    }
}

struct TaskChannel {
    active: bool,
    current: Option<TaskProgress>,
    cancel: Arc<AtomicBool>,
    tx: broadcast::Sender<TaskProgress>,
}

impl TaskChannel {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(64);
        Self {
            active: false,
            current: None,
            cancel: Arc::new(AtomicBool::new(false)),
            tx,
        }
    }
}

struct BackupChannel {
    active: bool,
    current: Option<BackupProgress>,
    cancel: Arc<AtomicBool>,
    tx: broadcast::Sender<BackupProgress>,
}

impl BackupChannel {
    fn new() -> Self {
        let (tx, _) = broadcast::channel(64);
        Self {
            active: false,
            current: None,
            cancel: Arc::new(AtomicBool::new(false)),
            tx,
        }
    }
}

#[derive(Clone, Default)]
pub struct ProgressHub {
    tasks: Arc<Mutex<HashMap<String, TaskChannel>>>,
    backups: Arc<Mutex<HashMap<String, BackupChannel>>>,
}

impl ProgressHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn begin_task(&self, server_id: &str, mut initial: TaskProgress) -> TaskGuard {
        let task_id = if initial.id.is_empty() {
            Uuid::new_v4().to_string()
        } else {
            initial.id.clone()
        };
        initial.id = task_id.clone();
        initial.server_id = server_id.to_string();
        initial.percent = initial.percent.clamp(0.0, 100.0);
        initial.updated_at = Utc::now().to_rfc3339();

        let cancel = Arc::new(AtomicBool::new(false));
        let operation = initial.operation.clone();

        if let Ok(mut map) = self.tasks.lock() {
            let entry = map
                .entry(server_id.to_string())
                .or_insert_with(TaskChannel::new);
            entry.active = true;
            entry.cancel = cancel.clone();
            entry.current = Some(initial.clone());
            let _ = entry.tx.send(initial.clone());
        }

        TaskGuard {
            hub: self.clone(),
            server_id: server_id.to_string(),
            id: task_id,
            operation,
            cancel,
            finished: false,
            last_emit: Mutex::new((Instant::now(), initial.stage, initial.percent as i32)),
        }
    }

    pub fn update_task(&self, server_id: &str, task_id: &str, mut progress: TaskProgress, active: bool) {
        progress.id = task_id.to_string();
        progress.server_id = server_id.to_string();
        progress.percent = progress.percent.clamp(0.0, 100.0);
        progress.updated_at = Utc::now().to_rfc3339();

        if let Ok(mut map) = self.tasks.lock() {
            let entry = map
                .entry(server_id.to_string())
                .or_insert_with(TaskChannel::new);
            if entry
                .current
                .as_ref()
                .is_some_and(|cur| cur.id != task_id && entry.active)
            {
                return;
            }
            entry.active = active;
            entry.current = Some(progress.clone());
            let _ = entry.tx.send(progress);
        }
    }

    pub fn get_task(&self, server_id: &str) -> (bool, Option<TaskProgress>) {
        if let Ok(map) = self.tasks.lock()
            && let Some(entry) = map.get(server_id)
        {
            return (entry.active, entry.current.clone());
        }
        (false, None)
    }

    pub fn subscribe_task(&self, server_id: &str) -> (Option<TaskProgress>, broadcast::Receiver<TaskProgress>) {
        let mut map = self.tasks.lock().unwrap();
        let entry = map
            .entry(server_id.to_string())
            .or_insert_with(TaskChannel::new);
        let initial = if entry.active {
            entry.current.clone()
        } else {
            None
        };
        (initial, entry.tx.subscribe())
    }

    pub fn cancel_task(&self, server_id: &str) -> bool {
        if let Ok(map) = self.tasks.lock()
            && let Some(entry) = map.get(server_id)
            && entry.active
        {
            entry.cancel.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }

    pub fn begin_backup(&self, server_id: &str, mut initial: BackupProgress) -> BackupGuard {
        let backup_id = if initial.id.is_empty() {
            Uuid::new_v4().to_string()
        } else {
            initial.id.clone()
        };
        initial.id = backup_id.clone();
        initial.server_id = server_id.to_string();
        initial.percent = initial.percent.min(100);
        initial.updated_at = Utc::now().to_rfc3339();

        let cancel = Arc::new(AtomicBool::new(false));
        let operation = initial.operation.clone();

        if let Ok(mut map) = self.backups.lock() {
            let entry = map
                .entry(server_id.to_string())
                .or_insert_with(BackupChannel::new);
            entry.active = true;
            entry.cancel = cancel.clone();
            entry.current = Some(initial.clone());
            let _ = entry.tx.send(initial.clone());
        }

        BackupGuard {
            hub: self.clone(),
            server_id: server_id.to_string(),
            id: backup_id,
            operation,
            cancel,
            finished: false,
        }
    }

    pub fn update_backup(
        &self,
        server_id: &str,
        backup_id: &str,
        mut progress: BackupProgress,
        active: bool,
    ) {
        progress.id = backup_id.to_string();
        progress.server_id = server_id.to_string();
        progress.percent = progress.percent.min(100);
        progress.updated_at = Utc::now().to_rfc3339();

        if let Ok(mut map) = self.backups.lock() {
            let entry = map
                .entry(server_id.to_string())
                .or_insert_with(BackupChannel::new);
            if entry
                .current
                .as_ref()
                .is_some_and(|cur| cur.id != backup_id && entry.active)
            {
                return;
            }
            entry.active = active;
            entry.current = Some(progress.clone());
            let _ = entry.tx.send(progress);
        }
    }

    pub fn get_backup(&self, server_id: &str) -> (bool, Option<BackupProgress>) {
        if let Ok(map) = self.backups.lock()
            && let Some(entry) = map.get(server_id)
        {
            return (entry.active, entry.current.clone());
        }
        (false, None)
    }

    pub fn subscribe_backup(
        &self,
        server_id: &str,
    ) -> (Option<BackupProgress>, broadcast::Receiver<BackupProgress>) {
        let mut map = self.backups.lock().unwrap();
        let entry = map
            .entry(server_id.to_string())
            .or_insert_with(BackupChannel::new);
        let initial = if entry.active {
            entry.current.clone()
        } else {
            None
        };
        (initial, entry.tx.subscribe())
    }

    pub fn cancel_backup(&self, server_id: &str) -> bool {
        if let Ok(map) = self.backups.lock()
            && let Some(entry) = map.get(server_id)
            && entry.active
        {
            entry.cancel.store(true, Ordering::SeqCst);
            return true;
        }
        false
    }
}

pub struct TaskGuard {
    hub: ProgressHub,
    server_id: String,
    id: String,
    operation: String,
    cancel: Arc<AtomicBool>,
    finished: bool,
    last_emit: Mutex<(Instant, String, i32)>,
}

impl TaskGuard {
    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub fn hub(&self) -> ProgressHub {
        self.hub.clone()
    }

    pub fn task_id(&self) -> &str {
        &self.id
    }

    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    pub fn update(&self, progress: TaskProgress) {
        if let Ok(mut guard) = self.last_emit.lock() {
            *guard = (Instant::now(), progress.stage.clone(), progress.percent.round() as i32);
        }
        self.hub.update_task(&self.server_id, &self.id, progress, true);
    }

    pub fn update_throttled(&self, progress: TaskProgress) {
        let pct_int = progress.percent.round() as i32;
        let should_emit = if let Ok(mut guard) = self.last_emit.lock() {
            let elapsed = guard.0.elapsed() >= Duration::from_millis(120);
            let stage_changed = guard.1 != progress.stage;
            let pct_changed = guard.2 != pct_int;
            if elapsed || stage_changed || pct_changed {
                *guard = (Instant::now(), progress.stage.clone(), pct_int);
                true
            } else {
                false
            }
        } else {
            true
        };
        if should_emit {
            self.hub.update_task(&self.server_id, &self.id, progress, true);
        }
    }

    pub fn complete(mut self, stage_title: impl Into<String>, message: impl Into<String>) {
        self.finished = true;
        let mut p = TaskProgress::new(&self.server_id, &self.operation, "completed");
        p.stage_title = Some(stage_title.into());
        p.percent = 100.0;
        p.message = Some(message.into());
        self.hub.update_task(&self.server_id, &self.id, p, false);
    }

    pub fn fail(mut self, error: impl Into<String>) {
        self.finished = true;
        let err_str = error.into();
        let mut p = TaskProgress::new(&self.server_id, &self.operation, "failed");
        p.stage_title = Some("Operation failed".to_string());
        p.percent = 0.0;
        p.message = Some(err_str.clone());
        p.error = Some(err_str);
        self.hub.update_task(&self.server_id, &self.id, p, false);
    }
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if !self.finished {
            let msg = if self.is_cancelled() {
                "Operation cancelled".to_string()
            } else {
                "Operation did not complete".to_string()
            };
            let mut p = TaskProgress::new(&self.server_id, &self.operation, "failed");
            p.stage_title = Some(msg.clone());
            p.message = Some(msg.clone());
            p.error = Some(msg);
            self.hub.update_task(&self.server_id, &self.id, p, false);
        }
    }
}

pub struct BackupGuard {
    hub: ProgressHub,
    server_id: String,
    id: String,
    operation: String,
    cancel: Arc<AtomicBool>,
    finished: bool,
}

impl BackupGuard {
    pub fn cancel_token(&self) -> Arc<AtomicBool> {
        self.cancel.clone()
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub fn hub(&self) -> ProgressHub {
        self.hub.clone()
    }

    #[cfg(test)]
    pub fn update(&self, progress: BackupProgress) {
        self.hub.update_backup(&self.server_id, &self.id, progress, true);
    }

    pub fn complete(mut self, message: impl Into<String>, bytes_done: Option<u64>, bytes_total: Option<u64>) {
        self.finished = true;
        let mut p = BackupProgress::new(&self.id, &self.server_id, &self.operation, "completed", 100, message);
        p.bytes_done = bytes_done;
        p.bytes_total = bytes_total;
        self.hub.update_backup(&self.server_id, &self.id, p, false);
    }

    pub fn fail(mut self, error: impl Into<String>) {
        self.finished = true;
        let err_str = error.into();
        let mut p = BackupProgress::new(&self.id, &self.server_id, &self.operation, "failed", 0, err_str.clone());
        p.error = Some(err_str);
        self.hub.update_backup(&self.server_id, &self.id, p, false);
    }
}

impl Drop for BackupGuard {
    fn drop(&mut self) {
        if !self.finished {
            let msg = if self.is_cancelled() {
                "Operation cancelled".to_string()
            } else {
                "Operation failed".to_string()
            };
            let mut p = BackupProgress::new(&self.id, &self.server_id, &self.operation, "failed", 0, msg.clone());
            p.error = Some(msg);
            self.hub.update_backup(&self.server_id, &self.id, p, false);
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub struct PythonProgressEvent {
    #[serde(default)]
    pub percent: f64,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub current: Option<u64>,
    #[serde(default)]
    pub total: Option<u64>,
    #[serde(default)]
    pub bytes_done: Option<u64>,
    #[serde(default)]
    pub bytes_total: Option<u64>,
}

/// Runs a Python 3 script unbuffered (`python3 -u -c ...`), streaming any stdout line
/// prefixed with `MCM_PROGRESS:` into `on_progress`, collecting remaining stdout lines,
/// and honoring cooperative cancellation via `cancel`.
pub async fn run_python_script_with_progress<I, S, F>(
    script: &str,
    args: I,
    cancel: Option<Arc<AtomicBool>>,
    mut on_progress: F,
) -> Result<String, ApiError>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
    F: FnMut(PythonProgressEvent),
{
    let mut cmd = tokio::process::Command::new("python3");
    cmd.arg("-u")
        .arg("-c")
        .arg(script)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = cmd
        .spawn()
        .map_err(|e| ApiError::internal(format!("spawn python3: {e}")))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ApiError::internal("capture python3 stdout"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| ApiError::internal("capture python3 stderr"))?;

    let stderr_task = tokio::spawn(async move {
        let mut buf = String::new();
        let _ = stderr.read_to_string(&mut buf).await;
        buf
    });

    let mut lines = BufReader::new(stdout).lines();
    let mut output_lines = Vec::new();

    loop {
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)) {
            let _ = child.kill().await;
            let _ = stderr_task.await;
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "cancelled",
                "Operation cancelled by user",
            ));
        }

        tokio::select! {
            next = lines.next_line() => {
                match next {
                    Ok(Some(line)) => {
                        if let Some(json_str) = line.strip_prefix("MCM_PROGRESS:") {
                            if let Ok(ev) = serde_json::from_str::<PythonProgressEvent>(json_str) {
                                on_progress(ev);
                            }
                        } else {
                            output_lines.push(line);
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        let _ = child.kill().await;
                        let _ = stderr_task.await;
                        return Err(ApiError::internal(format!("read python3 stdout: {e}")));
                    }
                }
            }
            _ = tokio::time::sleep(Duration::from_millis(150)) => {}
        }
    }

    let status = child
        .wait()
        .await
        .map_err(|e| ApiError::internal(format!("wait python3: {e}")))?;
    let stderr_str = stderr_task.await.unwrap_or_default();

    if cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "cancelled",
            "Operation cancelled by user",
        ));
    }

    if !status.success() {
        let msg = stderr_str.trim();
        return Err(ApiError::internal(if msg.is_empty() {
            format!("python3 exited with status {status}")
        } else {
            msg.to_string()
        }));
    }

    Ok(output_lines.join("\n"))
}

// --- HTTP / SSE Handlers ---

pub async fn handle_get_task_progress(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.view")?;
    let _ = store.get(&id)?;
    let (active, progress) = store.progress.get_task(&id);
    Ok(Json(serde_json::json!({
        "active": active,
        "progress": progress,
    })))
}

pub async fn handle_task_events(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>>, ApiError>
{
    check_server_perm(&user, &id, "servers.view")?;
    let _ = store.get(&id)?;

    let (initial, mut rx) = store.progress.subscribe_task(&id);
    let hub = store.progress.clone();
    let server_id = id.clone();
    let (tx, stream_rx) = tokio::sync::mpsc::channel::<Result<Event, std::convert::Infallible>>(64);

    tokio::spawn(async move {
        if let Some(snap) = initial
            && let Ok(payload) = serde_json::to_string(&snap)
            && tx.send(Ok(Event::default().data(payload))).await.is_err()
        {
            return;
        }
        loop {
            match rx.recv().await {
                Ok(prog) => {
                    if let Ok(payload) = serde_json::to_string(&prog)
                        && tx.send(Ok(Event::default().data(payload))).await.is_err()
                    {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if let (_, Some(latest)) = hub.get_task(&server_id)
                        && let Ok(payload) = serde_json::to_string(&latest)
                        && tx.send(Ok(Event::default().data(payload))).await.is_err()
                    {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });

    Ok(
        Sse::new(tokio_stream::wrappers::ReceiverStream::new(stream_rx))
            .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keepalive")),
    )
}

pub async fn handle_cancel_task(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let allowed = check_server_perm(&user, &id, "servers.rebuild").is_ok()
        || check_server_perm(&user, &id, "files.write").is_ok()
        || check_server_perm(&user, &id, "mods.manage").is_ok()
        || check_server_perm(&user, &id, "servers.copy").is_ok();
    if !allowed {
        return Err(ApiError::forbidden("missing permission to cancel task"));
    }
    let _ = store.get(&id)?;
    let cancelled = store.progress.cancel_task(&id);
    Ok(Json(serde_json::json!({
        "ok": true,
        "cancelled": cancelled,
    })))
}

pub async fn handle_get_backup_progress(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "backups.read")?;
    let _ = store.get(&id)?;
    let (active, progress) = store.progress.get_backup(&id);
    Ok(Json(serde_json::json!({
        "active": active,
        "progress": progress,
    })))
}

pub async fn handle_backup_events(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>>, ApiError>
{
    check_server_perm(&user, &id, "backups.read")?;
    let _ = store.get(&id)?;

    let (initial, mut rx) = store.progress.subscribe_backup(&id);
    let hub = store.progress.clone();
    let server_id = id.clone();
    let (tx, stream_rx) = tokio::sync::mpsc::channel::<Result<Event, std::convert::Infallible>>(64);

    tokio::spawn(async move {
        if let Some(snap) = initial
            && let Ok(payload) = serde_json::to_string(&snap)
            && tx.send(Ok(Event::default().data(payload))).await.is_err()
        {
            return;
        }
        loop {
            match rx.recv().await {
                Ok(prog) => {
                    if let Ok(payload) = serde_json::to_string(&prog)
                        && tx.send(Ok(Event::default().data(payload))).await.is_err()
                    {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if let (_, Some(latest)) = hub.get_backup(&server_id)
                        && let Ok(payload) = serde_json::to_string(&latest)
                        && tx.send(Ok(Event::default().data(payload))).await.is_err()
                    {
                        return;
                    }
                }
                Err(broadcast::error::RecvError::Closed) => return,
            }
        }
    });

    Ok(
        Sse::new(tokio_stream::wrappers::ReceiverStream::new(stream_rx))
            .keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keepalive")),
    )
}

pub async fn handle_cancel_backup(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let allowed = check_server_perm(&user, &id, "backups.create").is_ok()
        || check_server_perm(&user, &id, "backups.restore").is_ok();
    if !allowed {
        return Err(ApiError::forbidden("missing permission to cancel backup"));
    }
    let _ = store.get(&id)?;
    let cancelled = store.progress.cancel_backup(&id);
    Ok(Json(serde_json::json!({
        "ok": true,
        "cancelled": cancelled,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_guard_broadcasts_updates_and_clears_active_on_complete_or_drop() {
        let hub = ProgressHub::new();
        let (initial_none, mut rx) = hub.subscribe_task("srv-1");
        assert!(initial_none.is_none());

        let guard = hub.begin_task("srv-1", TaskProgress::new("srv-1", "archive", "scanning"));
        let (active, snap) = hub.get_task("srv-1");
        assert!(active);
        assert_eq!(snap.as_ref().unwrap().operation, "archive");
        assert_eq!(rx.try_recv().unwrap().stage, "scanning");

        let mut mid = TaskProgress::new("srv-1", "archive", "compressing");
        mid.percent = 54.0;
        mid.bytes_done = Some(540);
        mid.bytes_total = Some(1000);
        guard.update(mid);

        let ev = rx.try_recv().unwrap();
        assert_eq!(ev.stage, "compressing");
        assert_eq!(ev.percent, 54.0);
        assert_eq!(ev.bytes_done, Some(540));

        // Late subscriber receives current active snapshot immediately.
        let (late_snap, _) = hub.subscribe_task("srv-1");
        assert_eq!(late_snap.unwrap().percent, 54.0);

        guard.complete("Done", "Archive ready");
        let (active_after, done_snap) = hub.get_task("srv-1");
        assert!(!active_after);
        assert_eq!(done_snap.unwrap().stage, "completed");
        assert_eq!(rx.try_recv().unwrap().percent, 100.0);

        // Dropping an unfinished guard marks failed & clears active.
        let unfinished = hub.begin_task("srv-1", TaskProgress::new("srv-1", "unzip", "extracting"));
        assert!(hub.cancel_task("srv-1"));
        assert!(unfinished.is_cancelled());
        drop(unfinished);
        let (active_after_drop, fail_snap) = hub.get_task("srv-1");
        assert!(!active_after_drop);
        assert_eq!(fail_snap.unwrap().stage, "failed");
    }

    #[test]
    fn backup_guard_tracks_progress_and_cancel() {
        let hub = ProgressHub::new();
        let (_, mut rx) = hub.subscribe_backup("srv-b");
        let guard = hub.begin_backup(
            "srv-b",
            BackupProgress::new("b-1", "srv-b", "backup", "scanning", 0, "Scanning..."),
        );
        assert_eq!(rx.try_recv().unwrap().percent, 0);
        assert!(hub.get_backup("srv-b").0);

        let mut p = BackupProgress::new("b-1", "srv-b", "backup", "compressing", 42, "world/region/r.0.0.mca");
        p.bytes_done = Some(420);
        p.bytes_total = Some(1000);
        guard.update(p);
        let ev = rx.try_recv().unwrap();
        assert_eq!(ev.percent, 42);
        assert_eq!(ev.bytes_done, Some(420));

        guard.complete("Backup created", Some(1000), Some(1000));
        assert!(!hub.get_backup("srv-b").0);
        assert_eq!(rx.try_recv().unwrap().stage, "completed");
    }

    #[tokio::test]
    async fn python_progress_runner_streams_events_and_returns_stdout() {
        let script = r#"
import json
print("MCM_PROGRESS:" + json.dumps({"stage": "compressing", "percent": 50, "bytes_done": 50, "bytes_total": 100, "message": "a.txt"}))
print("MCM_PROGRESS:" + json.dumps({"stage": "compressing", "percent": 100, "bytes_done": 100, "bytes_total": 100, "message": "b.txt"}))
print("RESULT:ok")
"#;
        let mut seen = Vec::new();
        let out = run_python_script_with_progress(script, Vec::<&str>::new(), None, |ev| {
            seen.push((ev.percent as u32, ev.message.unwrap_or_default()));
        })
        .await
        .unwrap();

        assert_eq!(out.trim(), "RESULT:ok");
        assert_eq!(
            seen,
            vec![(50, "a.txt".to_string()), (100, "b.txt".to_string())]
        );
    }
}

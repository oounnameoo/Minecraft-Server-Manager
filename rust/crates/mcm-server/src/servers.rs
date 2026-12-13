use crate::auth::User;
use crate::error::ApiError;
use crate::jars::{JarProgressFn, JarProgressUpdate, download_server_jar_with_build};
use crate::ports::allocate_port;
use crate::progress::{TaskProgress, run_python_script_with_progress};
use crate::runtime::{NativeRuntime, StartOpts};
use axum::{
    Extension, Json,
    body::Body,
    extract::{
        Multipart, Path, Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{StatusCode, header},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
};
use chrono::Utc;
use mcm_core::config::Config;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::sync::broadcast;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Server {
    pub id: String,
    pub name: String,
    pub server_type: String,
    pub version: String,
    pub build: String,
    pub ram_mb: i64,
    pub cpu_limit: f64,
    pub memory_limit_mb: i64,
    pub host_port: u16,
    pub extra_ports: Vec<serde_json::Value>,
    pub container_id: String,
    pub state: String,
    pub created_at: String,
    pub updated_at: String,
    pub started_at: String,
    pub container_config: Option<serde_json::Value>,
    pub java_version: i64,
    pub auto_start: bool,
    pub start_command: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateServerInput {
    pub name: String,
    #[serde(alias = "software")]
    pub server_type: Option<String>,
    pub version: String,
    pub ram_mb: i64,
    #[serde(default)]
    pub cpu_limit: f64,
    #[serde(default)]
    pub memory_limit_mb: i64,
    #[serde(default, alias = "port")]
    pub host_port: Option<u16>,
    #[serde(default = "default_java_version")]
    pub java_version: i64,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default)]
    pub start_command: String,
    #[serde(default)]
    #[allow(dead_code)]
    pub jvm_flags: String,
    #[serde(default)]
    pub progress_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreateProgress {
    pub stage_index: u32,
    pub stage_total: u32,
    pub stage_title: String,
    pub detail: String,
    pub percent: Option<f64>,
    pub loaded_bytes: u64,
    pub total_bytes: u64,
    pub done: bool,
    pub error: Option<String>,
}

fn default_java_version() -> i64 {
    21
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateServerInput {
    pub name: Option<String>,
    pub ram_mb: Option<i64>,
    pub cpu_limit: Option<f64>,
    pub memory_limit_mb: Option<i64>,
    #[serde(alias = "port")]
    pub host_port: Option<u16>,
    pub extra_ports: Option<Vec<serde_json::Value>>,
    pub java_version: Option<i64>,
    pub auto_start: Option<bool>,
    pub start_command: Option<String>,
    pub version: Option<String>,
    pub build: Option<String>,
    pub server_type: Option<String>,
}

#[derive(Clone)]
pub struct ServerStore {
    pub db: Arc<Mutex<Connection>>,
    pub cfg: Arc<Config>,
    pub runtime: NativeRuntime,
    pub http: reqwest::Client,
    pub install_tx: broadcast::Sender<(String, String)>,
    pub create_progress: Arc<Mutex<HashMap<String, CreateProgress>>>,
    pub progress: crate::progress::ProgressHub,
}

impl ServerStore {
    pub fn new(db: Arc<Mutex<Connection>>, cfg: Arc<Config>, runtime: NativeRuntime) -> Self {
        let (install_tx, _) = broadcast::channel(128);
        Self {
            db,
            cfg,
            runtime,
            http: reqwest::Client::new(),
            install_tx,
            create_progress: Arc::new(Mutex::new(HashMap::new())),
            progress: crate::progress::ProgressHub::new(),
        }
    }

    pub fn set_create_progress(&self, progress_id: Option<&str>, progress: CreateProgress) {
        if let Some(pid) = progress_id
            && !pid.is_empty()
            && let Ok(mut map) = self.create_progress.lock()
        {
            if map.len() > 64 {
                map.retain(|_, v| !v.done && v.error.is_none());
            }
            map.insert(pid.to_string(), progress);
        }
    }

    pub fn server_dir(&self, id: &str) -> PathBuf {
        PathBuf::from(&self.cfg.data_dir).join("servers").join(id)
    }

    pub fn list(&self) -> Result<Vec<Server>, ApiError> {
        let conn = self.db.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, server_type, version, COALESCE(build,''), ram_mb, cpu_limit, memory_limit_mb,
                    host_port, COALESCE(extra_ports,'[]'), COALESCE(container_id,''), state, created_at,
                    updated_at, COALESCE(started_at,''), COALESCE(container_config,''),
                    COALESCE(java_version, 21), COALESCE(auto_start, 0), COALESCE(start_command, '')
             FROM servers ORDER BY created_at",
        )?;
        let rows = stmt.query_map([], row_to_server)?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn get(&self, id: &str) -> Result<Server, ApiError> {
        let conn = self.db.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, name, server_type, version, COALESCE(build,''), ram_mb, cpu_limit, memory_limit_mb,
                    host_port, COALESCE(extra_ports,'[]'), COALESCE(container_id,''), state, created_at,
                    updated_at, COALESCE(started_at,''), COALESCE(container_config,''),
                    COALESCE(java_version, 21), COALESCE(auto_start, 0), COALESCE(start_command, '')
             FROM servers WHERE id = ?1",
        )?;
        stmt.query_row(params![id], row_to_server)
            .optional()?
            .ok_or_else(|| ApiError::not_found("server not found"))
    }

    pub async fn create(&self, input: CreateServerInput) -> Result<Server, ApiError> {
        let name = input.name.trim().to_string();
        if name.is_empty() || input.version.trim().is_empty() || input.ram_mb <= 0 {
            return Err(ApiError::bad_request(
                "name, version, and ram_mb are required",
            ));
        }

        let server_type = input
            .server_type
            .unwrap_or_else(|| "paper".to_string())
            .trim()
            .to_lowercase();
        let host_port = allocate_port(&self.db, self.cfg.port_range, input.host_port)?;
        let cpu_limit = if input.cpu_limit > 0.0 {
            input.cpu_limit
        } else {
            self.cfg.default_cpu_limit
        };
        let memory_limit_mb = if input.memory_limit_mb > 0 {
            input.memory_limit_mb
        } else {
            self.cfg.default_memory_mb
        };

        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let dir = self.server_dir(&id);
        std::fs::create_dir_all(&dir).map_err(|e| ApiError::internal(e.to_string()))?;

        struct DirCleanup<'a>(&'a std::path::Path, bool);
        impl Drop for DirCleanup<'_> {
            fn drop(&mut self) {
                if !self.1 {
                    eprintln!(
                        "[create] aborted/dropped before completion, removing {:?}",
                        self.0
                    );
                    let _ = std::fs::remove_dir_all(self.0);
                }
            }
        }
        let mut cleanup = DirCleanup(&dir, false);
        let progress_id = input.progress_id.as_deref();
        let stage_total = if server_type == "custom" { 1 } else { 2 };
        self.set_create_progress(
            progress_id,
            CreateProgress {
                stage_index: 1,
                stage_total,
                stage_title: format!("Preparing {server_type} {}...", input.version),
                detail: String::new(),
                percent: None,
                loaded_bytes: 0,
                total_bytes: 0,
                done: false,
                error: None,
            },
        );
        eprintln!(
            "[create] starting id={} name={:?} type={} version={} ram_mb={} port={} java={}",
            id, name, server_type, input.version, input.ram_mb, host_port, input.java_version
        );

        // Download server jar (non-custom)
        let mut installed_build = String::new();
        if server_type != "custom" {
            let _ = self.install_tx.send((
                id.clone(),
                format!("Downloading {server_type} {}...", input.version),
            ));
            let progress_cb: Option<JarProgressFn> = progress_id.map(|pid| {
                let store = self.clone();
                let pid_owned = pid.to_string();
                Arc::new(move |u: JarProgressUpdate| {
                    store.set_create_progress(
                        Some(&pid_owned),
                        CreateProgress {
                            stage_index: 1,
                            stage_total,
                            stage_title: u.stage,
                            detail: u.detail,
                            percent: u.percent,
                            loaded_bytes: u.loaded_bytes,
                            total_bytes: u.total_bytes,
                            done: false,
                            error: None,
                        },
                    );
                }) as JarProgressFn
            });
            match download_server_jar_with_build(
                &self.http,
                &server_type,
                &input.version,
                None,
                &dir,
                progress_cb,
            )
            .await
            {
                Ok((_, resolved_build)) => {
                    installed_build = resolved_build;
                }
                Err(e) => {
                    eprintln!("[create] download_server_jar failed id={}: {e}", id);
                    self.set_create_progress(
                        progress_id,
                        CreateProgress {
                            stage_index: 1,
                            stage_total,
                            stage_title: "Download failed".to_string(),
                            detail: e.to_string(),
                            percent: None,
                            loaded_bytes: 0,
                            total_bytes: 0,
                            done: true,
                            error: Some(format!("download jar: {e}")),
                        },
                    );
                    let _ = std::fs::remove_dir_all(&dir);
                    cleanup.1 = true;
                    return Err(ApiError::internal(format!("download jar: {e}")));
                }
            }
        }

        self.set_create_progress(
            progress_id,
            CreateProgress {
                stage_index: stage_total,
                stage_total,
                stage_title: "Finalizing server configuration...".to_string(),
                detail: String::new(),
                percent: Some(100.0),
                loaded_bytes: 0,
                total_bytes: 0,
                done: false,
                error: None,
            },
        );

        {
            let conn = self.db.lock().unwrap();
            conn.execute(
                "INSERT INTO servers (id, name, server_type, version, build, ram_mb, cpu_limit, memory_limit_mb,
                                      host_port, extra_ports, container_id, state, created_at, updated_at,
                                      started_at, container_config, java_version, auto_start, start_command)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '[]', '', 'stopped', ?10, ?11, '', '', ?12, ?13, ?14)",
                params![
                    id,
                    name,
                    server_type,
                    input.version.trim(),
                    installed_build,
                    input.ram_mb,
                    cpu_limit,
                    memory_limit_mb,
                    host_port as i64,
                    now,
                    now,
                    input.java_version,
                    if input.auto_start { 1 } else { 0 },
                    input.start_command,
                ],
            )?;
        }

        cleanup.1 = true;
        if host_port > 0 {
            crate::runtime::sync_server_properties_port(&dir, host_port);
            if let Err(e) = crate::dns::sync_server_dns(self, &id).await {
                eprintln!("[dns] sync after create failed for {id}: {e}");
            }
        }
        self.set_create_progress(
            progress_id,
            CreateProgress {
                stage_index: stage_total,
                stage_total,
                stage_title: "Server created".to_string(),
                detail: String::new(),
                percent: Some(100.0),
                loaded_bytes: 0,
                total_bytes: 0,
                done: true,
                error: None,
            },
        );
        eprintln!("[create] completed id={}", id);
        self.get(&id)
    }

    pub fn update(&self, id: &str, input: UpdateServerInput) -> Result<Server, ApiError> {
        let mut srv = self.get(id)?;
        if let Some(n) = input.name {
            let trimmed = n.trim().to_string();
            if !trimmed.is_empty() {
                srv.name = trimmed;
            }
        }
        if let Some(r) = input.ram_mb
            && r > 0
        {
            srv.ram_mb = r;
        }
        if let Some(c) = input.cpu_limit {
            srv.cpu_limit = c;
        }
        if let Some(m) = input.memory_limit_mb {
            srv.memory_limit_mb = m;
        }
        if let Some(p) = input.host_port
            && p != srv.host_port
        {
            if p > 0 {
                let _ = allocate_port(&self.db, self.cfg.port_range, Some(p))?;
            }
            srv.host_port = p;
        }
        if let Some(ep) = input.extra_ports {
            srv.extra_ports = ep;
        }
        if let Some(j) = input.java_version {
            srv.java_version = j;
        }
        if let Some(a) = input.auto_start {
            srv.auto_start = a;
        }
        if let Some(sc) = input.start_command {
            srv.start_command = sc;
        }
        if let Some(v) = input.version
            && !v.trim().is_empty()
        {
            srv.version = v.trim().to_string();
        }
        if let Some(b) = input.build {
            srv.build = b.trim().to_string();
        }
        if let Some(st) = input.server_type
            && !st.trim().is_empty()
        {
            srv.server_type = st.trim().to_lowercase();
        }
        let extra_ports_json =
            serde_json::to_string(&srv.extra_ports).unwrap_or_else(|_| "[]".to_string());
        let now = Utc::now().to_rfc3339();
        let conn = self.db.lock().unwrap();
        conn.execute(
            "UPDATE servers SET name=?1, server_type=?2, version=?3, build=?4, ram_mb=?5, cpu_limit=?6,
                                memory_limit_mb=?7, host_port=?8, extra_ports=?9, java_version=?10,
                                auto_start=?11, start_command=?12, updated_at=?13 WHERE id=?14",
            params![
                srv.name,
                srv.server_type,
                srv.version,
                srv.build,
                srv.ram_mb,
                srv.cpu_limit,
                srv.memory_limit_mb,
                srv.host_port as i64,
                extra_ports_json,
                srv.java_version,
                if srv.auto_start { 1 } else { 0 },
                srv.start_command,
                now,
                id,
            ],
        )?;
        drop(conn);
        if srv.host_port > 0 {
            crate::runtime::sync_server_properties_port(&self.server_dir(id), srv.host_port);
        }
        self.get(id)
    }

    pub async fn delete(&self, id: &str) -> Result<(), ApiError> {
        let _ = self.get(id)?;
        let _ = self.runtime.kill(id).await;
        crate::dns::remove_server_dns_quiet(self, id).await;
        let dir = self.server_dir(id);
        let _ = tokio::fs::remove_dir_all(&dir).await;
        let conn = self.db.lock().unwrap();
        conn.execute("DELETE FROM servers WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub async fn start(&self, id: &str) -> Result<Server, ApiError> {
        let srv = self.get(id)?;
        let pid = self
            .runtime
            .start(StartOpts {
                server_id: srv.id.clone(),
                server_dir: self.server_dir(&srv.id),
                ram_mb: srv.ram_mb,
                memory_limit_mb: srv.memory_limit_mb,
                java_version: srv.java_version,
                start_command: srv.start_command.clone(),
                host_port: srv.host_port,
            })
            .await
            .map_err(|e| ApiError::internal(format!("start server process: {e}")))?;

        let now = Utc::now().to_rfc3339();
        {
            let conn = self.db.lock().unwrap();
            conn.execute(
                "UPDATE servers SET container_id=?1, state='running', started_at=?2, updated_at=?3 WHERE id=?4",
                params![format!("pid:{pid}"), now, now, id],
            )?;
        }
        if let Err(e) = crate::dns::sync_server_dns(self, id).await {
            eprintln!("[dns] sync after start failed for {id}: {e}");
        }
        self.get(id)
    }

    pub async fn stop(&self, id: &str) -> Result<Server, ApiError> {
        let _ = self.get(id)?;
        let _ = self.runtime.stop(id, 20).await;
        let now = Utc::now().to_rfc3339();
        {
            let conn = self.db.lock().unwrap();
            conn.execute(
                "UPDATE servers SET state='stopped', updated_at=?1 WHERE id=?2",
                params![now, id],
            )?;
        }
        self.get(id)
    }

    pub async fn kill(&self, id: &str) -> Result<Server, ApiError> {
        let _ = self.get(id)?;
        let _ = self.runtime.kill(id).await;
        let now = Utc::now().to_rfc3339();
        {
            let conn = self.db.lock().unwrap();
            conn.execute(
                "UPDATE servers SET state='stopped', updated_at=?1 WHERE id=?2",
                params![now, id],
            )?;
        }
        self.get(id)
    }

    pub async fn restart(&self, id: &str) -> Result<Server, ApiError> {
        let _ = self.stop(id).await?;
        self.start(id).await
    }

    pub async fn recreate(&self, id: &str) -> Result<Server, ApiError> {
        let _ = self.stop(id).await?;
        self.start(id).await
    }

    pub async fn auto_start_servers(&self) {
        let Ok(list) = self.list() else { return };
        for srv in list {
            if srv.auto_start {
                if let Err(err) = self.start(&srv.id).await {
                    eprintln!(
                        "auto-start failed for server {} ({}): {:?}",
                        srv.name, srv.id, err
                    );
                } else {
                    println!("auto-started server {} ({})", srv.name, srv.id);
                }
            }
        }
    }
}

fn row_to_server(row: &rusqlite::Row) -> rusqlite::Result<Server> {
    let extra_str: String = row.get(9)?;
    let cfg_str: String = row.get(15)?;
    let extra_ports = serde_json::from_str(&extra_str).unwrap_or_default();
    let container_config = if cfg_str.is_empty() {
        None
    } else {
        serde_json::from_str(&cfg_str).ok()
    };
    Ok(Server {
        id: row.get(0)?,
        name: row.get(1)?,
        server_type: row.get(2)?,
        version: row.get(3)?,
        build: row.get(4)?,
        ram_mb: row.get(5)?,
        cpu_limit: row.get(6)?,
        memory_limit_mb: row.get(7)?,
        host_port: row.get::<_, i64>(8)?.max(0) as u16,
        extra_ports,
        container_id: row.get(10)?,
        state: row.get(11)?,
        created_at: row.get(12)?,
        updated_at: row.get(13)?,
        started_at: row.get(14)?,
        container_config,
        java_version: row.get(16)?,
        auto_start: row.get::<_, i64>(17)? != 0,
        start_command: row.get(18)?,
    })
}

// --- HTTP Handlers ---

pub fn check_server_perm(user: &User, server_id: &str, perm: &str) -> Result<(), ApiError> {
    if !user.can_access_server(server_id) {
        return Err(ApiError::forbidden("no access to this server"));
    }
    if !user.has_permission(perm) {
        return Err(ApiError::forbidden(format!("missing permission {perm}")));
    }
    Ok(())
}

pub async fn handle_list_servers(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("servers.view") {
        return Err(ApiError::forbidden("missing permission servers.view"));
    }
    let mut servers: Vec<Server> = store
        .list()?
        .into_iter()
        .filter(|s| user.can_access_server(&s.id))
        .collect();
    for srv in &mut servers {
        srv.state = if store.runtime.is_running(&srv.id).await {
            "running".to_string()
        } else {
            "stopped".to_string()
        };
    }
    Ok(Json(serde_json::json!({ "servers": servers })))
}

pub async fn handle_create_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Json(input): Json<CreateServerInput>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("servers.create") {
        return Err(ApiError::forbidden("missing permission servers.create"));
    }
    let srv = store.create(input).await?;
    Ok((StatusCode::CREATED, Json(srv)))
}

pub async fn handle_create_progress(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(progress_id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("servers.create") && !user.has_permission("servers.view") {
        return Err(ApiError::forbidden("missing permission"));
    }
    let progress = store
        .create_progress
        .lock()
        .ok()
        .and_then(|map| map.get(&progress_id).cloned());
    Ok(Json(serde_json::json!({ "progress": progress })))
}

pub async fn handle_get_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.view")?;
    let mut srv = store.get(&id)?;
    srv.state = if store.runtime.is_running(&id).await {
        "running".to_string()
    } else {
        "stopped".to_string()
    };
    Ok(Json(srv))
}

pub async fn handle_update_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(input): Json<UpdateServerInput>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.edit")?;
    let was_running = store.runtime.is_running(&id).await;
    let mut srv = store.update(&id, input)?;
    if was_running {
        srv = store.restart(&id).await?;
    } else if let Err(e) = crate::dns::sync_server_dns(&store, &id).await {
        eprintln!("[dns] sync after update failed for {id}: {e}");
    }
    Ok(Json(srv))
}

pub async fn handle_delete_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.delete")?;
    store.delete(&id).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn handle_start_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.power")?;
    Ok(Json(store.start(&id).await?))
}

pub async fn handle_stop_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.power")?;
    Ok(Json(store.stop(&id).await?))
}

pub async fn handle_kill_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.power")?;
    Ok(Json(store.kill(&id).await?))
}

pub async fn handle_restart_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.power")?;
    Ok(Json(store.restart(&id).await?))
}

pub async fn handle_recreate_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.rebuild")?;
    Ok(Json(store.recreate(&id).await?))
}

pub async fn handle_server_status(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.view")?;
    let srv = store.get(&id)?;
    let state = if store.runtime.is_running(&id).await {
        "running".to_string()
    } else {
        "stopped".to_string()
    };
    Ok(Json(serde_json::json!({
        "id": srv.id,
        "state": state,
        "host_port": srv.host_port,
        "container_id": srv.container_id,
    })))
}

pub async fn handle_server_stats(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "performance.read")?;
    let srv = store.get(&id)?;
    let online = store.runtime.is_running(&id).await;
    let st = store.runtime.stats(&id, srv.ram_mb).await;
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1);
    let limit_mb = if srv.memory_limit_mb > 0 {
        srv.memory_limit_mb
    } else {
        srv.ram_mb
    }
    .max(1) as u64;
    let memory_bytes = (st.memory_used_mb.max(0.0) * 1024.0 * 1024.0) as u64;
    let memory_limit_bytes = limit_mb * 1024 * 1024;
    let memory_percent = if memory_limit_bytes > 0 {
        (memory_bytes as f64 / memory_limit_bytes as f64) * 100.0
    } else {
        0.0
    };
    let disk_bytes = crate::worlds::dir_size(&store.server_dir(&id));

    Ok(Json(serde_json::json!({
        "server_id": id,
        "online": online,
        "cpu_percent": st.cpu_percent,
        "cpu_cores": cpu_cores,
        "cpu_limit": srv.cpu_limit,
        "memory_bytes": memory_bytes,
        "memory_limit_bytes": memory_limit_bytes,
        "memory_percent": memory_percent,
        "disk_bytes": disk_bytes,
        "net_rx_bytes": st.network_rx_bytes,
        "net_tx_bytes": st.network_tx_bytes,
    })))
}

#[derive(Deserialize)]
pub struct ConsoleCommandReq {
    pub command: String,
}

pub async fn handle_console_command(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<ConsoleCommandReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "console.write")?;
    let _ = store.get(&id)?;
    store
        .runtime
        .send_command(&id, &req.command)
        .await
        .map_err(|e| ApiError::bad_request(format!("send command: {e}")))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct LogsQuery {
    #[serde(default = "default_tail")]
    pub tail: String,
}

fn default_tail() -> String {
    "200".to_string()
}

pub async fn handle_server_logs(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Query(q): Query<LogsQuery>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "logs.read")?;
    let _ = store.get(&id)?;
    let root = store.server_dir(&id);
    let tail = q.tail.parse::<usize>().unwrap_or(200);
    let lines = store.runtime.logs_tail(&id, &root, tail).await;

    let mut files = Vec::new();
    for dir_name in ["logs", "crash-reports"] {
        let dir = root.join(dir_name);
        if let Ok(rd) = std::fs::read_dir(&dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if !path.is_file() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                let meta = entry.metadata().ok();
                let size_bytes = meta.as_ref().map(|m| m.len()).unwrap_or(0);
                let modified_at = meta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .map(|t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339())
                    .unwrap_or_default();
                files.push(serde_json::json!({
                    "path": format!("{dir_name}/{name}"),
                    "name": name,
                    "size_bytes": size_bytes,
                    "modified_at": modified_at,
                    "archive": name.ends_with(".gz"),
                }));
            }
        }
    }
    files.sort_by(|a, b| {
        let an = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let bn = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
        match (an == "latest.log", bn == "latest.log") {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => bn.cmp(an),
        }
    });

    Ok(Json(serde_json::json!({ "files": files, "lines": lines })))
}

#[derive(Deserialize)]
pub struct LogContentQuery {
    pub path: String,
    #[serde(default)]
    pub max_bytes: Option<usize>,
}

pub async fn handle_server_log_content(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Query(q): Query<LogContentQuery>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "logs.read")?;
    let _ = store.get(&id)?;
    // `logs.read` is a viewer permission: never let it read arbitrary server files.
    let top = q.path.trim_start_matches('/').split('/').next().unwrap_or("");
    if !matches!(top, "logs" | "crash-reports") {
        return Err(ApiError::bad_request(
            "log path must be inside logs/ or crash-reports/",
        ));
    }
    let target = crate::files::safe_resolve(&store.server_dir(&id), &q.path)?;
    if !target.is_file() {
        return Err(ApiError::not_found("log file not found"));
    }
    let limit_bytes = q
        .max_bytes
        .unwrap_or(512 * 1024)
        .clamp(1024, 4 * 1024 * 1024);
    let raw = tokio::fs::read(&target)
        .await
        .map_err(|e| ApiError::internal(format!("read log: {e}")))?;

    let decoded = if q.path.ends_with(".gz") {
        use std::io::Read;
        let mut gz = flate2::read::GzDecoder::new(&raw[..]);
        let mut buf = Vec::new();
        gz.read_to_end(&mut buf)
            .map_err(|e| ApiError::internal(format!("decompress log: {e}")))?;
        buf
    } else {
        raw
    };

    let truncated = decoded.len() > limit_bytes;
    let slice = if truncated {
        &decoded[decoded.len() - limit_bytes..]
    } else {
        &decoded[..]
    };
    let content = String::from_utf8_lossy(slice).to_string();

    Ok(Json(serde_json::json!({
        "path": q.path,
        "content": content,
        "truncated": truncated,
        "limit_bytes": limit_bytes,
    })))
}

pub async fn handle_console_ws(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    ws: WebSocketUpgrade,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "console.read")?;
    let srv = store.get(&id)?;
    // Reading the console does not imply the right to type into it.
    let can_write = user.has_permission("console.write");
    Ok(ws.on_upgrade(move |socket| console_ws_loop(socket, store, srv, can_write)))
}

async fn console_ws_loop(mut socket: WebSocket, store: ServerStore, srv: Server, can_write: bool) {
    let Some((snapshot, mut rx)) = store.runtime.subscribe_logs(&srv.id).await else {
        let _ = socket.send(Message::Text("Server is stopped".into())).await;
        return;
    };
    for line in snapshot {
        if socket.send(Message::Text(line.into())).await.is_err() {
            return;
        }
    }

    loop {
        tokio::select! {
            next_log = rx.recv() => {
                match next_log {
                    Ok(line) => {
                        if socket.send(Message::Text(line.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
            next_ws = socket.recv() => {
                match next_ws {
                    Some(Ok(Message::Text(cmd))) => {
                        if !can_write {
                            let _ = socket
                                .send(Message::Text("missing permission console.write".into()))
                                .await;
                            continue;
                        }
                        let _ = store.runtime.send_command(&srv.id, &cmd).await;
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    _ => {}
                }
            }
        }
    }
}

fn format_console_event(line: &str) -> Event {
    let level = if line.contains("ERROR") || line.contains("SEVERE") {
        "error"
    } else if line.contains("WARN") {
        "warn"
    } else {
        "info"
    };
    let payload = serde_json::json!({
        "timestamp": Utc::now().to_rfc3339(),
        "level": level,
        "message": line,
    })
    .to_string();
    Event::default().data(payload)
}

pub async fn handle_console_sse(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<Sse<impl futures_util::Stream<Item = Result<Event, std::convert::Infallible>>>, ApiError>
{
    check_server_perm(&user, &id, "console.read")?;
    let _ = store.get(&id)?;
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, std::convert::Infallible>>(64);

    tokio::spawn(async move {
        let mut sent_tail = false;
        loop {
            if let Some((snapshot, mut log_rx)) = store.runtime.subscribe_logs(&id).await {
                for line in snapshot {
                    if tx.send(Ok(format_console_event(&line))).await.is_err() {
                        return;
                    }
                }
                while let Ok(line) = log_rx.recv().await {
                    if tx.send(Ok(format_console_event(&line))).await.is_err() {
                        return;
                    }
                }
                sent_tail = true;
            } else if !sent_tail {
                let tail = store
                    .runtime
                    .logs_tail(&id, &store.server_dir(&id), 200)
                    .await;
                for line in tail {
                    if tx.send(Ok(format_console_event(&line))).await.is_err() {
                        return;
                    }
                }
                sent_tail = true;
            }
            if tx.is_closed() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    });

    Ok(Sse::new(tokio_stream::wrappers::ReceiverStream::new(rx)).keep_alive(KeepAlive::default()))
}

fn detect_installed_loader_build(server_dir: &std::path::Path, server_type: &str) -> Option<String> {
    let subdir = match server_type.trim().to_lowercase().as_str() {
        "neoforge" => "libraries/net/neoforged/neoforge",
        "forge" => "libraries/net/minecraftforge/forge",
        _ => return None,
    };
    let dir = server_dir.join(subdir);
    let mut dirs: Vec<String> = std::fs::read_dir(&dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .collect();
    dirs.sort();
    dirs.pop()
}

pub async fn handle_get_install(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.view")?;
    let mut srv = store.get(&id)?;
    let dir = store.server_dir(&id);
    let has_runtime = dir.join("server.jar").is_file() || crate::runtime::find_unix_args(&dir).is_some();
    if srv.build.is_empty()
        && let Some(detected) = detect_installed_loader_build(&dir, &srv.server_type)
    {
        srv.build = detected;
    }
    let version_val = if srv.version.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::Value::String(srv.version.clone())
    };
    let build_val = if srv.build.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::Value::String(srv.build.clone())
    };
    Ok(Json(serde_json::json!({
        "server_id": srv.id,
        "installed": has_runtime || !srv.version.is_empty(),
        "server_type": srv.server_type,
        "version": version_val,
        "build": build_val,
        "server": srv,
    })))
}

#[derive(Deserialize)]
pub struct InstallServerReq {
    pub version: String,
    #[serde(default)]
    pub build: String,
}

pub async fn handle_install_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<InstallServerReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.rebuild")?;
    let srv = store.get(&id)?;
    let version = req.version.trim().to_string();
    if version.is_empty() {
        return Err(ApiError::bad_request("version is required"));
    }

    let mut init = TaskProgress::new(&id, "server_install", "preparing");
    init.stage_title = Some(format!("Preparing {} {}", srv.server_type, version));
    init.stage_index = Some(1);
    init.stage_total = Some(3);
    init.percent = 2.0;
    init.message = Some("Checking server status...".to_string());
    let task_guard = store.progress.begin_task(&id, init);

    let was_running = store.runtime.is_running(&id).await;
    if was_running {
        let mut p = TaskProgress::new(&id, "server_install", "stopping");
        p.stage_title = Some("Stopping server before upgrade".to_string());
        p.stage_index = Some(1);
        p.stage_total = Some(3);
        p.percent = 5.0;
        p.message = Some("Waiting for server to stop...".to_string());
        task_guard.update(p);
        let _ = store.stop(&id).await;
    }

    let dir = store.server_dir(&id);
    let requested_build = req.build.trim();

    let hub = task_guard.hub();
    let sid = id.clone();
    let tid = task_guard.task_id().to_string();
    let progress_cb: JarProgressFn = Arc::new(move |u: JarProgressUpdate| {
        let mapped_pct = u
            .percent
            .map(|pct| (8.0 + (pct.clamp(0.0, 100.0) * 0.84)).min(92.0))
            .unwrap_or(15.0);
        let mut p = TaskProgress::new(&sid, "server_install", "downloading_jar");
        p.stage_title = Some(u.stage.clone());
        p.stage_index = Some(2);
        p.stage_total = Some(3);
        p.percent = (mapped_pct * 10.0).round() / 10.0;
        if u.total_bytes > 0 || u.loaded_bytes > 0 {
            p.bytes_done = Some(u.loaded_bytes);
            if u.total_bytes > 0 {
                p.bytes_total = Some(u.total_bytes);
            }
        }
        p.message = Some(if u.detail.is_empty() { u.stage } else { u.detail });
        hub.update_task(&sid, &tid, p, true);
    });

    let (_, resolved_build) = match download_server_jar_with_build(
        &store.http,
        &srv.server_type,
        &version,
        (!requested_build.is_empty()).then_some(requested_build),
        &dir,
        Some(progress_cb),
    )
    .await
    {
        Ok(res) => res,
        Err(e) => {
            let msg = format!("install server jar: {e}");
            task_guard.fail(msg.clone());
            return Err(ApiError::internal(msg));
        }
    };

    let final_build = if !resolved_build.is_empty() {
        resolved_build
    } else {
        requested_build.to_string()
    };

    {
        let mut p = TaskProgress::new(&id, "server_install", "finalizing");
        p.stage_title = Some("Finalizing server configuration".to_string());
        p.stage_index = Some(3);
        p.stage_total = Some(3);
        p.percent = 95.0;
        p.message = Some(if was_running {
            "Saving version metadata and restarting server...".to_string()
        } else {
            "Saving version metadata...".to_string()
        });
        task_guard.update(p);
    }

    let now = Utc::now().to_rfc3339();
    {
        let conn = store.db.lock().unwrap();
        conn.execute(
            "UPDATE servers SET version = ?1, build = ?2, updated_at = ?3 WHERE id = ?4",
            params![version, final_build, now, id],
        )?;
    }
    if was_running {
        let _ = store.start(&id).await?;
    }
    let updated = store.get(&id)?;
    task_guard.complete(
        "Installation Complete",
        format!("Installed {} {}", updated.server_type, version),
    );
    Ok(Json(serde_json::json!({
        "server_id": id,
        "installed": true,
        "server_type": updated.server_type,
        "version": version,
        "build": if final_build.is_empty() { serde_json::Value::Null } else { serde_json::Value::String(final_build) },
        "server": updated,
    })))
}

pub async fn handle_export_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    check_server_perm(&user, &id, "servers.export")?;
    let srv = store.get(&id)?;
    let dir = store.server_dir(&id);
    if !dir.is_dir() {
        return Err(ApiError::not_found("server directory not found"));
    }
    let meta = serde_json::json!({
        "name": srv.name,
        "server_type": srv.server_type,
        "version": srv.version,
        "build": srv.build,
        "ram_mb": srv.ram_mb,
        "java_version": srv.java_version,
    })
    .to_string();
    let tmp_zip = std::env::temp_dir().join(format!("mcm_export_{}.zip", Uuid::new_v4()));
    let zip_c = tmp_zip.clone();
    let dir_c = dir.clone();
    tokio::task::spawn_blocking(move || -> Result<(), ApiError> {
        let script = r#"
import os, sys, zipfile
out, src, meta = sys.argv[1], sys.argv[2], sys.argv[3]
with zipfile.ZipFile(out, 'w', zipfile.ZIP_DEFLATED) as zf:
    zf.writestr('.mcm-export.json', meta)
    for root, _, files in os.walk(src):
        for fn in files:
            full = os.path.join(root, fn)
            rel = os.path.relpath(full, src)
            if rel == '.mcm-export.json':
                continue
            zf.write(full, rel)
"#;
        let out = std::process::Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(&zip_c)
            .arg(&dir_c)
            .arg(&meta)
            .output()
            .map_err(|e| ApiError::internal(format!("export zip failed: {e}")))?;
        if !out.status.success() {
            return Err(ApiError::internal(format!(
                "export zip failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        Ok(())
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))??;

    let bytes = tokio::fs::read(&tmp_zip)
        .await
        .map_err(|e| ApiError::internal(format!("read export archive: {e}")))?;
    let _ = tokio::fs::remove_file(&tmp_zip).await;
    let safe_name: String = srv
        .name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let fname = if safe_name.trim_matches('-').is_empty() {
        format!("server-{id}-export.zip")
    } else {
        format!("{}-export.zip", safe_name.trim_matches('-'))
    };
    Ok(Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/zip")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{fname}\""),
        )
        .body(Body::from(bytes))
        .unwrap())
}

#[derive(Debug, Default, Deserialize)]
struct ImportSettings {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    server_type: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    build: Option<String>,
    #[serde(default)]
    ram_mb: Option<i64>,
    #[serde(default)]
    java_version: Option<i64>,
    #[serde(default)]
    no_host_port: bool,
    #[serde(default)]
    progress_id: Option<String>,
}

pub async fn handle_import_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("servers.create") {
        return Err(ApiError::forbidden("missing permission servers.create"));
    }
    let mut tmp_zip: Option<PathBuf> = None;
    let mut settings = ImportSettings::default();
    let mut upload_filename: Option<String> = None;

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("read import upload: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        if name == "file" {
            upload_filename = field.file_name().map(String::from);
            let p = std::env::temp_dir().join(format!("mcm_import_{}.zip", Uuid::new_v4()));
            let mut out = tokio::fs::File::create(&p)
                .await
                .map_err(|e| ApiError::internal(format!("create temp import: {e}")))?;
            use tokio::io::AsyncWriteExt;
            while let Some(chunk) = field
                .chunk()
                .await
                .map_err(|e| ApiError::bad_request(format!("read import chunk: {e}")))?
            {
                out.write_all(&chunk)
                    .await
                    .map_err(|e| ApiError::internal(format!("write import chunk: {e}")))?;
            }
            out.flush()
                .await
                .map_err(|e| ApiError::internal(format!("flush import archive: {e}")))?;
            tmp_zip = Some(p);
        } else if name == "settings"
            && let Ok(text) = field.text().await
            && !text.trim().is_empty()
        {
            settings = serde_json::from_str(&text)
                .map_err(|e| ApiError::bad_request(format!("invalid settings json: {e}")))?;
        }
    }
    let zip_path = tmp_zip.ok_or_else(|| ApiError::bad_request("missing server ZIP file"))?;

    // Inspect .mcm-export.json if present
    let zp_c = zip_path.clone();
    let export_meta: ImportSettings = tokio::task::spawn_blocking(move || {
        let script = r#"
import sys, zipfile
with zipfile.ZipFile(sys.argv[1], 'r') as zf:
    for candidate in ('.mcm-export.json', 'mcm-export.json'):
        if candidate in zf.namelist():
            sys.stdout.write(zf.read(candidate).decode('utf-8'))
            break
"#;
        let out = std::process::Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(&zp_c)
            .output()
            .ok();
        out.filter(|o| o.status.success() && !o.stdout.is_empty())
            .and_then(|o| serde_json::from_slice(&o.stdout).ok())
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default();

    let srv_name = settings
        .name
        .or(export_meta.name)
        .or_else(|| {
            upload_filename.as_deref().and_then(|f| {
                std::path::Path::new(f)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(String::from)
            })
        })
        .unwrap_or_else(|| "Imported Server".to_string());
    let srv_type = settings
        .server_type
        .or(export_meta.server_type)
        .unwrap_or_else(|| "custom".to_string())
        .to_lowercase();
    let version = settings
        .version
        .or(export_meta.version)
        .unwrap_or_else(|| "custom".to_string());
    let build = settings.build.or(export_meta.build).unwrap_or_default();
    let ram_mb = settings.ram_mb.or(export_meta.ram_mb).unwrap_or(2048).max(256);
    let java_version = settings
        .java_version
        .or(export_meta.java_version)
        .unwrap_or(21);
    let host_port = if settings.no_host_port {
        0
    } else {
        allocate_port(&store.db, store.cfg.port_range, None)?
    };

    let id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let dest_dir = store.server_dir(&id);
    std::fs::create_dir_all(&dest_dir).map_err(|e| ApiError::internal(e.to_string()))?;

    let progress_id = settings.progress_id.as_deref();
    store.set_create_progress(
        progress_id,
        CreateProgress {
            stage_index: 1,
            stage_total: 2,
            stage_title: "Extracting server files...".to_string(),
            detail: "Inspecting archive contents...".to_string(),
            percent: Some(2.0),
            loaded_bytes: 0,
            total_bytes: 0,
            done: false,
            error: None,
        },
    );

    let script = r#"
import json, os, sys, time, zipfile
arch, dest = sys.argv[1], os.path.realpath(sys.argv[2])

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

with zipfile.ZipFile(arch, 'r') as zf:
    infos = zf.infolist()
    top_dirs = set()
    has_root = False
    for info in infos:
        n = info.filename.replace('\\', '/').strip('/')
        if not n: continue
        parts = n.split('/')
        if len(parts) == 1 and not info.is_dir(): has_root = True
        else: top_dirs.add(parts[0])
    prefix = next(iter(top_dirs)) + '/' if (not has_root and len(top_dirs) == 1) else ''
    file_infos = [i for i in infos if not i.is_dir()]
    total_files = len(file_infos)
    total_bytes = sum(max(i.file_size, 0) for i in file_infos)
    bytes_done = 0
    done_files = 0
    last_emit = time.monotonic()
    last_pct = 2
    emit(2.0, 0, total_bytes, 0, total_files, f"Extracting {total_files} file(s)...")
    for info in infos:
        rel = info.filename.replace('\\', '/')
        if prefix and rel.startswith(prefix):
            rel = rel[len(prefix):]
        rel = rel.strip('/')
        if not rel or rel == '.mcm-export.json': continue
        if '..' in rel.split('/'):
            raise ValueError('unsafe path in archive')
        target = os.path.realpath(os.path.join(dest, rel))
        if not (target == dest or target.startswith(dest + os.sep)):
            raise ValueError('path traversal in archive')
        if info.is_dir():
            os.makedirs(target, exist_ok=True)
        else:
            os.makedirs(os.path.dirname(target), exist_ok=True)
            with zf.open(info, 'r') as s, open(target, 'wb') as d:
                while True:
                    c = s.read(262144)
                    if not c: break
                    d.write(c)
                    bytes_done += len(c)
                    now = time.monotonic()
                    pct = 2.0 + ((min(bytes_done, total_bytes) / total_bytes) * 94.0) if total_bytes > 0 else 2.0 + ((done_files + 1) / max(total_files, 1) * 94.0)
                    if int(pct) != last_pct or (now - last_emit) >= 0.15:
                        last_emit = now
                        last_pct = int(pct)
                        emit(min(pct, 96.0), min(bytes_done, total_bytes), total_bytes, done_files, total_files, rel)
            done_files += 1
            now = time.monotonic()
            pct = 2.0 + ((min(bytes_done, total_bytes) / total_bytes) * 94.0) if total_bytes > 0 else 2.0 + (done_files / max(total_files, 1) * 94.0)
            if int(pct) != last_pct or (now - last_emit) >= 0.15 or done_files == total_files:
                last_emit = now
                last_pct = int(pct)
                emit(min(pct, 96.0), min(bytes_done, total_bytes), total_bytes, done_files, total_files, rel)
"#;
    let extract_res = run_python_script_with_progress(
        script,
        [zip_path.as_os_str(), dest_dir.as_os_str()],
        None,
        |ev| {
            store.set_create_progress(
                progress_id,
                CreateProgress {
                    stage_index: 1,
                    stage_total: 2,
                    stage_title: "Extracting server files...".to_string(),
                    detail: ev.message.unwrap_or_default(),
                    percent: Some(ev.percent.clamp(0.0, 96.0)),
                    loaded_bytes: ev.bytes_done.unwrap_or(0),
                    total_bytes: ev.bytes_total.unwrap_or(0),
                    done: false,
                    error: None,
                },
            );
        },
    )
    .await;
    let _ = tokio::fs::remove_file(&zip_path).await;
    if let Err(e) = extract_res {
        let _ = std::fs::remove_dir_all(&dest_dir);
        let msg = format!("invalid server archive: {}", e.message);
        store.set_create_progress(
            progress_id,
            CreateProgress {
                stage_index: 1,
                stage_total: 2,
                stage_title: "Import failed".to_string(),
                detail: msg.clone(),
                percent: None,
                loaded_bytes: 0,
                total_bytes: 0,
                done: true,
                error: Some(msg.clone()),
            },
        );
        return Err(ApiError::bad_request(msg));
    }

    store.set_create_progress(
        progress_id,
        CreateProgress {
            stage_index: 2,
            stage_total: 2,
            stage_title: "Finalizing server import...".to_string(),
            detail: String::new(),
            percent: Some(98.0),
            loaded_bytes: 0,
            total_bytes: 0,
            done: false,
            error: None,
        },
    );

    {
        let conn = store.db.lock().unwrap();
        conn.execute(
            "INSERT INTO servers (id, name, server_type, version, build, ram_mb, cpu_limit, memory_limit_mb,
                                  host_port, extra_ports, container_id, state, created_at, updated_at,
                                  started_at, container_config, java_version, auto_start, start_command)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 0, ?7, '[]', '', 'stopped', ?8, ?9, '', '', ?10, 0, '')",
            params![
                id,
                srv_name,
                srv_type,
                version,
                build,
                ram_mb,
                i64::from(host_port),
                now,
                now,
                java_version,
            ],
        )?;
    }

    store.set_create_progress(
        progress_id,
        CreateProgress {
            stage_index: 2,
            stage_total: 2,
            stage_title: "Import complete".to_string(),
            detail: String::new(),
            percent: Some(100.0),
            loaded_bytes: 0,
            total_bytes: 0,
            done: true,
            error: None,
        },
    );

    let created = store.get(&id)?;
    Ok((StatusCode::CREATED, Json(created)))
}

#[derive(Debug, Deserialize)]
pub struct CopyServerReq {
    pub name: String,
    #[serde(default)]
    pub host_port: Option<u16>,
    #[serde(default)]
    pub ram_mb: Option<i64>,
    #[serde(default)]
    pub cpu_limit: Option<f64>,
    #[serde(default)]
    pub memory_limit_mb: Option<i64>,
    #[serde(default = "default_copy_true")]
    pub include_world: bool,
    #[serde(default = "default_copy_true")]
    pub include_config: bool,
    #[serde(default = "default_copy_true")]
    pub include_plugins: bool,
    #[serde(default = "default_copy_true")]
    pub include_mods: bool,
    #[serde(default = "default_copy_true")]
    pub include_player_data: bool,
    #[serde(default)]
    pub include_logs: bool,
    #[serde(default)]
    pub custom_excludes: Vec<String>,
}

fn default_copy_true() -> bool {
    true
}

pub async fn handle_copy_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<CopyServerReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "servers.copy")?;
    if !user.has_permission("servers.create") || !user.has_permission("files.read") {
        return Err(ApiError::forbidden("missing permission to copy server"));
    }
    let src = store.get(&id)?;
    let new_name = req.name.trim().to_string();
    if new_name.is_empty() {
        return Err(ApiError::bad_request("name is required"));
    }
    let host_port = allocate_port(&store.db, store.cfg.port_range, req.host_port)?;
    let new_id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let src_dir = store.server_dir(&id);
    let dst_dir = store.server_dir(&new_id);
    std::fs::create_dir_all(&dst_dir).map_err(|e| ApiError::internal(e.to_string()))?;

    let mut excludes = req.custom_excludes;
    if !req.include_logs {
        excludes.push("logs".to_string());
        excludes.push("crash-reports".to_string());
    }
    if !req.include_mods {
        excludes.push("mods".to_string());
    }
    if !req.include_plugins {
        excludes.push("plugins".to_string());
    }
    if !req.include_config {
        excludes.push("config".to_string());
    }
    if !req.include_world {
        excludes.push("world".to_string());
        excludes.push("world_nether".to_string());
        excludes.push("world_the_end".to_string());
    }
    let skip_player_data = !req.include_player_data;

    let mut init = TaskProgress::new(&id, "server_copy", "scanning");
    init.stage_title = Some(format!("Copying to {new_name}"));
    init.message = Some("Scanning server files...".to_string());
    let task_guard = store.progress.begin_task(&id, init);

    let script = r#"
import json, os, shutil, sys, time
src, dst, excludes, skip_pdata = sys.argv[1], sys.argv[2], set(json.loads(sys.argv[3])), sys.argv[4] == '1'
if not os.path.isdir(src):
    sys.exit(0)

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

files_to_copy = []
dirs_to_make = []
total_bytes = 0

for root, dirs, files in os.walk(src):
    rel_root = os.path.relpath(root, src)
    if rel_root == '.':
        rel_root = ''
    dirs[:] = [
        d for d in dirs
        if d not in excludes
        and os.path.join(rel_root, d) not in excludes
        and not (skip_pdata and d in ('playerdata', 'stats', 'advancements'))
    ]
    out_dir = os.path.join(dst, rel_root) if rel_root else dst
    dirs_to_make.append(out_dir)
    for fn in files:
        rel_file = os.path.join(rel_root, fn) if rel_root else fn
        if fn in excludes or rel_file in excludes:
            continue
        if skip_pdata and fn in ('usercache.json', 'ops.json', 'whitelist.json', 'banned-players.json', 'banned-ips.json'):
            continue
        full = os.path.join(root, fn)
        try:
            sz = os.path.getsize(full)
        except OSError:
            sz = 0
        files_to_copy.append((full, os.path.join(out_dir, fn), rel_file.replace(os.sep, '/'), sz))
        total_bytes += sz

for d in dirs_to_make:
    os.makedirs(d, exist_ok=True)

total_files = len(files_to_copy)
emit("copying", 5.0, 0, total_bytes, 0, total_files, f"Copying {total_files} file(s)...")
bytes_done = 0
last_emit = time.monotonic()
last_pct = 5

for idx, (src_f, dst_f, rel_f, sz) in enumerate(files_to_copy, start=1):
    with open(src_f, 'rb') as rf, open(dst_f, 'wb') as wf:
        while True:
            chunk = rf.read(262144)
            if not chunk:
                break
            wf.write(chunk)
            bytes_done += len(chunk)
            now = time.monotonic()
            pct = 5.0 + (min(bytes_done, total_bytes) / total_bytes * 92.0) if total_bytes > 0 else 5.0 + (idx / max(total_files, 1) * 92.0)
            if int(pct) != last_pct or (now - last_emit) >= 0.15:
                last_emit = now
                last_pct = int(pct)
                emit("copying", min(pct, 97.0), min(bytes_done, total_bytes), total_bytes, idx, total_files, rel_f)
    try:
        shutil.copystat(src_f, dst_f)
    except OSError:
        pass
    now = time.monotonic()
    pct = 5.0 + (min(bytes_done, total_bytes) / total_bytes * 92.0) if total_bytes > 0 else 5.0 + (idx / max(total_files, 1) * 92.0)
    if int(pct) != last_pct or (now - last_emit) >= 0.15 or idx == total_files:
        last_emit = now
        last_pct = int(pct)
        emit("copying", min(pct, 97.0), min(bytes_done, total_bytes), total_bytes, idx, total_files, rel_f)
"#;
    let ex_json = serde_json::to_string(&excludes).unwrap_or_else(|_| "[]".into());
    let skip_flag = if skip_player_data { "1" } else { "0" };
    let sid = id.clone();
    let copy_title = format!("Copying to {new_name}");
    if let Err(err) = run_python_script_with_progress(
        script,
        [
            src_dir.as_os_str(),
            dst_dir.as_os_str(),
            std::ffi::OsStr::new(&ex_json),
            std::ffi::OsStr::new(skip_flag),
        ],
        Some(task_guard.cancel_token()),
        |ev| {
            let mut p = TaskProgress::new(&sid, "server_copy", "copying");
            p.stage_title = Some(copy_title.clone());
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
        let _ = std::fs::remove_dir_all(&dst_dir);
        task_guard.fail(err.message.clone());
        return Err(err);
    }

    {
        let conn = store.db.lock().unwrap();
        conn.execute(
            "INSERT INTO servers (id, name, server_type, version, build, ram_mb, cpu_limit, memory_limit_mb,
                                  host_port, extra_ports, container_id, state, created_at, updated_at,
                                  started_at, container_config, java_version, auto_start, start_command)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, '[]', '', 'stopped', ?10, ?11, '', '', ?12, ?13, ?14)",
            params![
                new_id,
                new_name,
                src.server_type,
                src.version,
                src.build,
                req.ram_mb.unwrap_or(src.ram_mb),
                req.cpu_limit.unwrap_or(src.cpu_limit),
                req.memory_limit_mb.unwrap_or(src.memory_limit_mb),
                i64::from(host_port),
                now,
                now,
                src.java_version,
                if src.auto_start { 1 } else { 0 },
                src.start_command,
            ],
        )?;
    }

    task_guard.complete("Copy Complete", format!("Created {new_name}"));
    let created = store.get(&new_id)?;
    Ok((StatusCode::CREATED, Json(created)))
}

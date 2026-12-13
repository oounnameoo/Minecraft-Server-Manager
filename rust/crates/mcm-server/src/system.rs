use crate::auth::User;
use crate::error::ApiError;
use crate::jars::{list_builds, list_versions};
use crate::ports::{create_reservation, delete_reservation, list_reservations};
use crate::servers::{ServerStore, check_server_perm};
use axum::{
    Extension, Json,
    body::{Body, Bytes},
    extract::{Multipart, Path, Query, RawQuery, State},
    http::{HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use mcm_core::buildinfo;
use serde::Deserialize;

pub async fn handle_runtime_status(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("system.read") && !user.has_permission("servers.view") {
        return Err(ApiError::forbidden("missing permission"));
    }
    let java_ver = store.runtime.java_version_string().await;
    Ok(Json(serde_json::json!({
        "runtime": "native",
        "arch": std::env::consts::ARCH,
        "connected": java_ver.is_some(),
        "version": java_ver.unwrap_or_else(|| "java not found".to_string()),
        "backend": "rust",
        "panel_version": buildinfo::VERSION,
    })))
}

pub async fn handle_system_capacity(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("system.read") && !user.has_permission("servers.view") {
        return Err(ApiError::forbidden("missing permission"));
    }
    let servers = store.list().unwrap_or_default();
    let allocated_ram_mb: i64 = servers.iter().map(|s| s.ram_mb).sum();

    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(0);
    let memory_total_bytes = read_total_memory_bytes().await;
    let (disk, disk_error) = read_disk_usage(&store.cfg.data_dir).await;

    let mut active_servers: usize = 0;
    let mut cpu_percent: f64 = 0.0;
    let mut memory_bytes: u64 = 0;
    let mut net_rx_bytes: u64 = 0;
    let mut net_tx_bytes: u64 = 0;

    for srv in &servers {
        if store.runtime.is_running(&srv.id).await {
            active_servers += 1;
            let st = store.runtime.stats(&srv.id, srv.ram_mb).await;
            cpu_percent += st.cpu_percent;
            memory_bytes += (st.memory_used_mb.max(0.0) * 1024.0 * 1024.0) as u64;
            net_rx_bytes += st.network_rx_bytes;
            net_tx_bytes += st.network_tx_bytes;
        }
    }
    if net_rx_bytes == 0 && net_tx_bytes == 0 {
        let (rx, tx) = crate::runtime::read_proc_net_dev("/proc/net/dev").await;
        net_rx_bytes = rx;
        net_tx_bytes = tx;
    }

    let host_cpu_percent = if cpu_cores > 0 {
        (cpu_percent / cpu_cores as f64).min(100.0)
    } else {
        cpu_percent
    };

    Ok(Json(serde_json::json!({
        "runtime": "",
        "cpu_cores": cpu_cores,
        "memory_total_bytes": memory_total_bytes,
        "usage": {
            "cpu_percent": host_cpu_percent,
            "memory_bytes": memory_bytes,
            "net_rx_bytes": net_rx_bytes,
            "net_tx_bytes": net_tx_bytes,
            "active_servers": active_servers,
        },
        "disk": disk,
        "disk_error": disk_error,
        "server_count": servers.len(),
        "running_count": active_servers,
        "allocated_ram_mb": allocated_ram_mb,
        "port_range_start": store.cfg.port_range.start,
        "port_range_end": store.cfg.port_range.end,
        "data_dir": store.cfg.data_dir,
        "backup_dir": store.cfg.backup_dir,
    })))
}

async fn read_memtotal_from_path(path: &str) -> Option<u64> {
    let meminfo = tokio::fs::read_to_string(path).await.ok()?;
    for line in meminfo.lines() {
        if let Some(rest) = line.strip_prefix("MemTotal:")
            && let Some(kb_str) = rest.split_whitespace().next()
            && let Ok(kb) = kb_str.parse::<u64>()
            && kb > 0
        {
            return Some(kb * 1024);
        }
    }
    None
}

async fn read_total_memory_bytes() -> u64 {
    if let Ok(raw) = std::env::var("MCM_HOST_MEMORY_MB")
        && let Ok(mb) = raw.trim().parse::<u64>()
        && mb > 0
    {
        return mb * 1024 * 1024;
    }

    // Prefer host-mounted /host/proc/meminfo (preserves LXC/lxcfs memory limits
    // inside nested Docker containers) before falling back to container /proc/meminfo.
    let mut host_total: u64 = 0;
    for path in ["/host/proc/meminfo", "/proc/meminfo"] {
        if let Some(bytes) = read_memtotal_from_path(path).await {
            host_total = bytes;
            break;
        }
    }

    // Respect container cgroup memory limits when configured and stricter
    for cg_path in [
        "/sys/fs/cgroup/memory.max",
        "/sys/fs/cgroup/memory/memory.limit_in_bytes",
    ] {
        if let Ok(raw) = tokio::fs::read_to_string(cg_path).await
            && let Ok(limit) = raw.trim().parse::<u64>()
            && limit > 0
            && (host_total == 0 || limit < host_total)
        {
            return limit;
        }
    }
    if host_total > 0 {
        return host_total;
    }
    if let Ok(out) = tokio::process::Command::new("sysctl")
        .args(["-n", "hw.memsize"])
        .output()
        .await
        && out.status.success()
        && let Ok(bytes) = String::from_utf8_lossy(&out.stdout).trim().parse::<u64>()
    {
        return bytes;
    }
    0
}

async fn read_disk_usage(path: &std::path::Path) -> (Option<serde_json::Value>, Option<String>) {
    let target = if path.exists() {
        path
    } else {
        std::path::Path::new("/")
    };
    let out = match tokio::process::Command::new("df")
        .arg("-kP")
        .arg(target)
        .output()
        .await
    {
        Ok(o) => o,
        Err(e) => return (None, Some(format!("df failed: {e}"))),
    };
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return (None, Some(format!("df exited with error: {err}")));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(line) = text.lines().nth(1) else {
        return (None, Some("unexpected df output".to_string()));
    };
    let cols: Vec<&str> = line.split_whitespace().collect();
    if cols.len() < 4 {
        return (None, Some("unexpected df columns".to_string()));
    }
    let total_kb = cols[1].parse::<u64>().unwrap_or(0);
    let used_kb = cols[2].parse::<u64>().unwrap_or(0);
    let avail_kb = cols[3].parse::<u64>().unwrap_or(0);
    (
        Some(serde_json::json!({
            "path": path,
            "total_bytes": total_kb * 1024,
            "used_bytes": used_kb * 1024,
            "available_bytes": avail_kb * 1024,
        })),
        None,
    )
}

pub async fn handle_java_versions() -> impl IntoResponse {
    Json(serde_json::json!([
        { "version": 25, "is_lts": true, "name": "Java 25 (LTS)" },
        { "version": 24, "is_lts": false, "name": "Java 24" },
        { "version": 21, "is_lts": true, "name": "Java 21 (LTS - Recommended)" },
        { "version": 17, "is_lts": true, "name": "Java 17 (LTS)" },
        { "version": 11, "is_lts": true, "name": "Java 11 (LTS)" },
        { "version": 8, "is_lts": true, "name": "Java 8 (LTS)" }
    ]))
}

pub async fn handle_list_software() -> impl IntoResponse {
    Json(serde_json::json!({
        "software": [
            { "id": "paper", "name": "Paper" },
            { "id": "vanilla", "name": "Vanilla" },
            { "id": "purpur", "name": "Purpur" },
            { "id": "fabric", "name": "Fabric" },
            { "id": "velocity", "name": "Velocity" },
            { "id": "waterfall", "name": "Waterfall" },
            { "id": "custom", "name": "Custom JAR / Command" }
        ]
    }))
}

pub async fn handle_jar_versions(
    State(store): State<ServerStore>,
    Path(software): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    let versions = list_versions(&store.http, &software)
        .await
        .map_err(|e| ApiError::internal(format!("fetch versions: {e}")))?;
    let metas: Vec<serde_json::Value> = versions
        .into_iter()
        .map(|name| serde_json::json!({ "name": name }))
        .collect();
    Ok(Json(metas))
}

pub async fn handle_jar_builds(
    State(store): State<ServerStore>,
    Path((software, version)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    let builds = list_builds(&store.http, &software, &version)
        .await
        .map_err(|e| ApiError::internal(format!("fetch builds: {e}")))?;
    Ok(Json(builds))
}

#[derive(Deserialize)]
pub struct AvailablePortsQuery {
    pub server_id: Option<String>,
}

pub async fn handle_available_ports(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Query(query): Query<AvailablePortsQuery>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("servers.view") {
        return Err(ApiError::forbidden("missing permission servers.view"));
    }
    let servers = store.list().unwrap_or_default();
    let reservations = list_reservations(&store.db).unwrap_or_default();

    let mut used_ports = std::collections::HashSet::new();
    let mut used_details = Vec::new();
    for s in &servers {
        if query.server_id.as_deref() == Some(s.id.as_str()) {
            continue;
        }
        if s.host_port > 0 {
            used_ports.insert(s.host_port);
            used_details.push(serde_json::json!({
                "port": s.host_port,
                "server_id": s.id,
                "server_name": s.name,
                "description": "Primary game port",
            }));
        }
        for ep in &s.extra_ports {
            if let Some(ep_port) = ep
                .get("host_port")
                .and_then(|v| v.as_u64())
                .and_then(|p| u16::try_from(p).ok())
                && ep_port > 0
            {
                used_ports.insert(ep_port);
                let desc = ep.get("description").and_then(|v| v.as_str()).unwrap_or("");
                used_details.push(serde_json::json!({
                    "port": ep_port,
                    "server_id": s.id,
                    "server_name": s.name,
                    "description": desc,
                }));
            }
        }
    }
    for r in &reservations {
        if let Some(r_port) = r
            .get("port")
            .and_then(|v| v.as_u64())
            .and_then(|p| u16::try_from(p).ok())
        {
            used_ports.insert(r_port);
            let label = r.get("label").and_then(|v| v.as_str()).unwrap_or("");
            used_details.push(serde_json::json!({
                "port": r_port,
                "server_id": "",
                "server_name": "Reserved",
                "description": label,
            }));
        }
    }

    let pool: Vec<u16> = (store.cfg.port_range.start..=store.cfg.port_range.end).collect();
    let available: Vec<u16> = pool
        .iter()
        .copied()
        .filter(|p| !used_ports.contains(p))
        .collect();

    Ok(Json(serde_json::json!({
        "available": available,
        "pool": pool,
        "used": used_details,
    })))
}

#[derive(Deserialize)]
pub struct CheckPortQuery {
    pub port: u16,
    pub server_id: Option<String>,
}

pub async fn handle_check_port(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Query(query): Query<CheckPortQuery>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("servers.view") {
        return Err(ApiError::forbidden("missing permission servers.view"));
    }
    let servers = store.list().unwrap_or_default();
    for s in &servers {
        if query.server_id.as_deref() == Some(s.id.as_str()) {
            continue;
        }
        if s.host_port == query.port
            || s.extra_ports.iter().any(|ep| {
                ep.get("host_port")
                    .and_then(|v| v.as_u64())
                    .is_some_and(|p| p == u64::from(query.port))
            })
        {
            return Ok(Json(serde_json::json!({
                "port": query.port,
                "in_use": true,
                "message": format!("Port {} is already used by server {}", query.port, s.name),
            })));
        }
    }
    let reservations = list_reservations(&store.db).unwrap_or_default();
    if let Some(r) = reservations.into_iter().find(|r| {
        r.get("port")
            .and_then(|v| v.as_u64())
            .is_some_and(|p| p == u64::from(query.port))
    }) {
        let label = r.get("label").and_then(|v| v.as_str()).unwrap_or("");
        return Ok(Json(serde_json::json!({
            "port": query.port,
            "in_use": true,
            "message": format!("Port {} is reserved ({})", query.port, label),
        })));
    }
    Ok(Json(serde_json::json!({
        "port": query.port,
        "in_use": false,
        "message": format!("Port {} is available", query.port),
    })))
}

pub async fn handle_list_port_reservations(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("servers.view") {
        return Err(ApiError::forbidden("missing permission servers.view"));
    }
    let list = list_reservations(&store.db)?;
    Ok(Json(serde_json::json!({ "reservations": list })))
}

#[derive(Deserialize)]
pub struct CreateReservationReq {
    pub port: u16,
    #[serde(default)]
    pub label: String,
    #[serde(default = "default_tcp")]
    pub protocol: String,
}

fn default_tcp() -> String {
    "tcp".to_string()
}

pub async fn handle_create_port_reservation(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Json(req): Json<CreateReservationReq>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("settings.manage") {
        return Err(ApiError::forbidden("missing permission settings.manage"));
    }
    let res = create_reservation(&store.db, req.port, &req.label, &req.protocol)?;
    Ok((StatusCode::CREATED, Json(res)))
}

pub async fn handle_delete_port_reservation(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("settings.manage") {
        return Err(ApiError::forbidden("missing permission settings.manage"));
    }
    delete_reservation(&store.db, &id)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn handle_get_settings(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("settings.manage") {
        return Err(ApiError::forbidden("missing permission settings.manage"));
    }
    let conn = store.db.lock().unwrap();
    let mut stmt = conn.prepare("SELECT key, COALESCE(value, '') FROM settings")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut map = serde_json::Map::new();
    for row in rows {
        let (k, v) = row?;
        if k != "discord_notifications" && k != "curseforge_api_key" {
            map.insert(k, serde_json::Value::String(v));
        }
    }
    Ok(Json(serde_json::json!({ "settings": map })))
}

#[derive(Deserialize)]
pub struct PutSettingsReq {
    pub settings: std::collections::HashMap<String, String>,
}

pub async fn handle_put_settings(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Json(req): Json<PutSettingsReq>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("settings.manage") {
        return Err(ApiError::forbidden("missing permission settings.manage"));
    }
    {
        let conn = store.db.lock().unwrap();
        for (k, v) in &req.settings {
            conn.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                rusqlite::params![k, v],
            )?;
        }
    }
    Ok(Json(serde_json::json!({ "settings": req.settings })))
}

fn with_db<T>(
    db: &std::sync::Mutex<rusqlite::Connection>,
    f: impl FnOnce(&rusqlite::Connection) -> rusqlite::Result<T>,
) -> Result<T, ApiError> {
    let conn = db
        .lock()
        .map_err(|_| ApiError::internal("database lock poisoned"))?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS kv_settings (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
        [],
    )
    .map_err(|e| ApiError::internal(format!("db error: {e}")))?;
    f(&conn).map_err(|e| ApiError::internal(format!("db error: {e}")))
}

pub(crate) fn load_curseforge_key(
    db: &std::sync::Mutex<rusqlite::Connection>,
) -> (Option<String>, &'static str) {
    if let Ok(val) = std::env::var("MCM_CURSEFORGE_API_KEY")
        && !val.trim().is_empty()
    {
        return (Some(val.trim().to_string()), "env");
    }
    let stored = with_db(db, |conn| {
        let mut stmt =
            conn.prepare("SELECT value FROM kv_settings WHERE key = 'curseforge_api_key'")?;
        let mut rows = stmt.query([])?;
        if let Some(row) = rows.next()? {
            let v: String = row.get(0)?;
            Ok(Some(v))
        } else {
            Ok(None)
        }
    });
    if let Ok(Some(val)) = stored
        && !val.trim().is_empty()
    {
        return (Some(val.trim().to_string()), "database");
    }
    (None, "")
}

pub async fn handle_get_curseforge_settings(State(store): State<ServerStore>) -> impl IntoResponse {
    let (key, source) = load_curseforge_key(&store.db);
    Json(serde_json::json!({
        "configured": key.is_some(),
        "source": source,
    }))
}

#[derive(Deserialize)]
pub struct CurseForgeSettingsReq {
    #[serde(default)]
    pub api_key: String,
}

pub async fn handle_put_curseforge_settings(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Json(req): Json<CurseForgeSettingsReq>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("settings.manage") {
        return Err(ApiError::forbidden("missing permission settings.manage"));
    }
    let trimmed = req.api_key.trim().to_string();
    with_db(&store.db, |conn| {
        if trimmed.is_empty() {
            conn.execute(
                "DELETE FROM kv_settings WHERE key = 'curseforge_api_key'",
                [],
            )?;
        } else {
            conn.execute(
                "INSERT INTO kv_settings (key, value) VALUES ('curseforge_api_key', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                [&trimmed],
            )?;
        }
        Ok(())
    })?;
    let (key, source) = load_curseforge_key(&store.db);
    Ok(Json(serde_json::json!({
        "configured": key.is_some(),
        "source": source,
    })))
}

pub async fn handle_delete_curseforge_settings(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("settings.manage") {
        return Err(ApiError::forbidden("missing permission settings.manage"));
    }
    with_db(&store.db, |conn| {
        conn.execute(
            "DELETE FROM kv_settings WHERE key = 'curseforge_api_key'",
            [],
        )?;
        Ok(())
    })?;
    let (key, source) = load_curseforge_key(&store.db);
    Ok(Json(serde_json::json!({
        "configured": key.is_some(),
        "source": source,
    })))
}

#[derive(Deserialize)]
pub struct ProxyQuery {
    pub url: String,
}

pub async fn handle_api_proxy(
    State(store): State<ServerStore>,
    Query(query): Query<ProxyQuery>,
) -> Result<Response, ApiError> {
    let parsed =
        reqwest::Url::parse(&query.url).map_err(|_| ApiError::bad_request("invalid proxy url"))?;
    if parsed.scheme() != "https" {
        return Err(ApiError::bad_request("proxy url must use https"));
    }
    let host = parsed.host_str().unwrap_or("");
    let allowed = matches!(
        host,
        "api.modrinth.com" | "hangar.papermc.io" | "api.spiget.org" | "api.curseforge.com"
    );
    if !allowed {
        return Err(ApiError::forbidden(format!("host not allowed: {host}")));
    }

    let mut req = store
        .http
        .get(parsed.as_str())
        .header("User-Agent", "mcm/0.1.0");
    if host == "api.curseforge.com"
        && let (Some(key), _) = load_curseforge_key(&store.db)
    {
        req = req.header("x-api-key", key);
    }

    forward_upstream(req).await
}

pub async fn handle_curseforge_proxy(
    State(store): State<ServerStore>,
    method: Method,
    Path(path): Path<String>,
    RawQuery(raw_query): RawQuery,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (Some(key), _) = load_curseforge_key(&store.db) else {
        return Err(ApiError::bad_request(
            "CurseForge API key is not configured",
        ));
    };
    let clean_path = path.trim_start_matches('/');
    let api_path = if clean_path.starts_with("v1/") {
        clean_path.to_string()
    } else {
        format!("v1/{clean_path}")
    };
    let url = match raw_query {
        Some(q) if !q.is_empty() => format!("https://api.curseforge.com/{api_path}?{q}"),
        _ => format!("https://api.curseforge.com/{api_path}"),
    };
    let req_method = match method {
        Method::POST => reqwest::Method::POST,
        _ => reqwest::Method::GET,
    };
    let mut req = store
        .http
        .request(req_method, &url)
        .header("User-Agent", "mcm/0.1.0")
        .header("Accept", "application/json")
        .header("x-api-key", key);
    if !body.is_empty() {
        req = req.header("Content-Type", "application/json").body(body);
    }
    forward_upstream(req).await
}

async fn forward_upstream(req: reqwest::RequestBuilder) -> Result<Response, ApiError> {
    let resp = req
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("upstream request failed: {e}")))?;
    let status = StatusCode::from_u16(resp.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("application/json")
        .to_string();
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ApiError::internal(format!("read upstream body: {e}")))?;

    let mut builder = Response::builder().status(status);
    if let Ok(val) = HeaderValue::from_str(&content_type) {
        builder = builder.header(header::CONTENT_TYPE, val);
    }
    builder
        .body(Body::from(bytes))
        .map_err(|e| ApiError::internal(format!("build proxy response: {e}")))
}

fn mods_folder_for_type(server_type: &str) -> &'static str {
    match server_type.trim().to_lowercase().as_str() {
        "fabric" | "forge" | "neoforge" | "quilt" => "mods",
        _ => "plugins",
    }
}

fn sanitize_jar_filename(name: &str) -> Result<String, ApiError> {
    let base = std::path::Path::new(name.trim())
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if base.is_empty() || base.contains("..") || base.contains('/') || base.contains('\\') {
        return Err(ApiError::bad_request("invalid filename"));
    }
    Ok(base.to_string())
}

pub async fn handle_list_mods(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("servers.view") {
        return Err(ApiError::forbidden("missing permission servers.view"));
    }
    let srv = store.get(&id)?;
    let kind = mods_folder_for_type(&srv.server_type);
    let dir = store.server_dir(&id).join(kind);
    let mut items = Vec::new();
    if dir.is_dir()
        && let Ok(entries) = std::fs::read_dir(&dir)
    {
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().to_string();
            if fname.ends_with(".jar") || fname.ends_with(".jar.disabled") {
                let enabled = !fname.ends_with(".disabled");
                let name = fname
                    .strip_suffix(".jar.disabled")
                    .or_else(|| fname.strip_suffix(".jar"))
                    .unwrap_or(&fname)
                    .to_string();
                items.push(serde_json::json!({
                    "name": name,
                    "file": fname,
                    "enabled": enabled,
                }));
            }
        }
    }
    items.sort_by(|a, b| {
        a.get("name")
            .and_then(|v| v.as_str())
            .cmp(&b.get("name").and_then(|v| v.as_str()))
    });
    Ok(Json(serde_json::json!({
        "type": kind,
        "items": items,
    })))
}

#[derive(Deserialize)]
pub struct DownloadModReq {
    pub url: String,
    pub filename: String,
    pub delete_old_name: Option<String>,
    pub project_id: Option<String>,
    pub project_slug: Option<String>,
    pub provider: Option<String>,
}

pub async fn handle_download_mod(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<DownloadModReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "mods.manage")?;
    let srv = store.get(&id)?;
    let kind = mods_folder_for_type(&srv.server_type);
    let dir = store.server_dir(&id).join(kind);
    std::fs::create_dir_all(&dir)
        .map_err(|e| ApiError::internal(format!("create {kind} dir: {e}")))?;

    let filename = sanitize_jar_filename(&req.filename)?;
    let resp = store
        .http
        .get(&req.url)
        .header("User-Agent", "mcm/0.1.0")
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("download mod failed: {e}")))?;
    if !resp.status().is_success() {
        return Err(ApiError::internal(format!(
            "mod download returned HTTP {}",
            resp.status()
        )));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| ApiError::internal(format!("read mod bytes: {e}")))?;
    let dest = dir.join(&filename);
    tokio::fs::write(&dest, &bytes)
        .await
        .map_err(|e| ApiError::internal(format!("write mod file: {e}")))?;

    if let Some(old) = req.delete_old_name
        && let Ok(old_safe) = sanitize_jar_filename(&old)
        && old_safe != filename
    {
        let _ = std::fs::remove_file(dir.join(&old_safe));
    }

    let name = filename
        .strip_suffix(".jar")
        .unwrap_or(&filename)
        .to_string();
    Ok(Json(serde_json::json!({
        "name": name,
        "file": filename,
        "enabled": true,
        "project_id": req.project_id,
        "project_slug": req.project_slug,
        "provider": req.provider,
    })))
}

pub async fn handle_upload_mod(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    mut multipart: Multipart,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "mods.manage")?;
    let srv = store.get(&id)?;
    let kind = mods_folder_for_type(&srv.server_type);
    let dir = store.server_dir(&id).join(kind);
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| ApiError::internal(format!("create {kind} dir: {e}")))?;

    let mut uploaded: Option<(String, Vec<u8>)> = None;
    let mut delete_old: Option<String> = None;
    let mut project_id: Option<String> = None;
    let mut project_slug: Option<String> = None;
    let mut provider: Option<String> = None;

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("read upload: {e}")))?
    {
        let fname = field.name().unwrap_or_default().to_string();
        if fname == "file" {
            let file_name = field
                .file_name()
                .map(String::from)
                .ok_or_else(|| ApiError::bad_request("missing filename"))?;
            let bytes = field
                .bytes()
                .await
                .map_err(|e| ApiError::internal(format!("read mod bytes: {e}")))?;
            uploaded = Some((file_name, bytes.to_vec()));
        } else if let Ok(text) = field.text().await {
            match fname.as_str() {
                "delete_old_name" if !text.trim().is_empty() => delete_old = Some(text),
                "project_id" if !text.trim().is_empty() => project_id = Some(text),
                "project_slug" if !text.trim().is_empty() => project_slug = Some(text),
                "provider" if !text.trim().is_empty() => provider = Some(text),
                _ => {}
            }
        }
    }

    let (raw_name, bytes) = uploaded.ok_or_else(|| ApiError::bad_request("missing file"))?;
    let filename = sanitize_jar_filename(&raw_name)?;
    tokio::fs::write(dir.join(&filename), &bytes)
        .await
        .map_err(|e| ApiError::internal(format!("write mod: {e}")))?;
    if let Some(old) = delete_old
        && let Ok(old_safe) = sanitize_jar_filename(&old)
        && old_safe != filename
    {
        let _ = std::fs::remove_file(dir.join(&old_safe));
    }
    let name = filename
        .strip_suffix(".jar.disabled")
        .or_else(|| filename.strip_suffix(".jar"))
        .unwrap_or(&filename)
        .to_string();
    Ok((
        StatusCode::CREATED,
        Json(serde_json::json!({
            "name": name,
            "file": filename,
            "enabled": !filename.ends_with(".disabled"),
            "project_id": project_id,
            "project_slug": project_slug,
            "provider": provider,
        })),
    ))
}

#[derive(Deserialize)]
pub struct ToggleModReq {
    pub enabled: bool,
}

pub async fn handle_toggle_mod(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path((id, name)): Path<(String, String)>,
    Json(req): Json<ToggleModReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "mods.manage")?;
    let srv = store.get(&id)?;
    let kind = mods_folder_for_type(&srv.server_type);
    let dir = store.server_dir(&id).join(kind);
    let safe = sanitize_jar_filename(&name)?;
    let base = safe
        .strip_suffix(".jar.disabled")
        .or_else(|| safe.strip_suffix(".jar"))
        .unwrap_or(&safe);
    let enabled_path = dir.join(format!("{base}.jar"));
    let disabled_path = dir.join(format!("{base}.jar.disabled"));

    let target_file = if req.enabled {
        if disabled_path.is_file() {
            tokio::fs::rename(&disabled_path, &enabled_path)
                .await
                .map_err(|e| ApiError::internal(format!("enable mod: {e}")))?;
        } else if !enabled_path.is_file() {
            return Err(ApiError::not_found("mod not found"));
        }
        format!("{base}.jar")
    } else {
        if enabled_path.is_file() {
            tokio::fs::rename(&enabled_path, &disabled_path)
                .await
                .map_err(|e| ApiError::internal(format!("disable mod: {e}")))?;
        } else if !disabled_path.is_file() {
            return Err(ApiError::not_found("mod not found"));
        }
        format!("{base}.jar.disabled")
    };

    Ok(Json(serde_json::json!({
        "name": base,
        "file": target_file,
        "enabled": req.enabled,
    })))
}

pub async fn handle_mod_versions(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path((id, _name)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "mods.read")?;
    let _ = store.get(&id)?;
    Ok(Json(serde_json::json!([])))
}

#[derive(Deserialize)]
pub struct UpdateModReq {
    pub url: String,
    pub filename: String,
    #[serde(default = "default_delete_old")]
    pub delete_old: bool,
    pub project_id: Option<String>,
    pub project_slug: Option<String>,
    pub provider: Option<String>,
}

fn default_delete_old() -> bool {
    true
}

pub async fn handle_update_mod(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path((id, old_name)): Path<(String, String)>,
    Json(req): Json<UpdateModReq>,
) -> Result<impl IntoResponse, ApiError> {
    let delete_old_name = if req.delete_old {
        Some(if old_name.ends_with(".jar") {
            old_name
        } else {
            format!("{old_name}.jar")
        })
    } else {
        None
    };
    handle_download_mod(
        State(store),
        Extension(user),
        Path(id),
        Json(DownloadModReq {
            url: req.url,
            filename: req.filename,
            delete_old_name,
            project_id: req.project_id,
            project_slug: req.project_slug,
            provider: req.provider,
        }),
    )
    .await
}

#[derive(Deserialize)]
pub struct UpgradeCheckQuery {
    #[serde(default)]
    pub target_version: String,
}

pub async fn handle_mods_upgrade_check(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Query(q): Query<UpgradeCheckQuery>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "mods.read")?;
    let srv = store.get(&id)?;
    let kind = mods_folder_for_type(&srv.server_type);
    let dir = store.server_dir(&id).join(kind);
    let mut mods_map = serde_json::Map::new();
    let mut total = 0usize;
    if dir.is_dir()
        && let Ok(entries) = std::fs::read_dir(&dir)
    {
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().to_string();
            if fname.ends_with(".jar") || fname.ends_with(".jar.disabled") {
                total += 1;
                let name = fname
                    .strip_suffix(".jar.disabled")
                    .or_else(|| fname.strip_suffix(".jar"))
                    .unwrap_or(&fname)
                    .to_string();
                mods_map.insert(
                    name.clone(),
                    serde_json::json!({
                        "mod_name": name,
                        "mod_file": fname,
                        "title": name,
                        "status": "untracked",
                    }),
                );
            }
        }
    }
    Ok(Json(serde_json::json!({
        "current_version": srv.version,
        "target_version": if q.target_version.is_empty() { srv.version } else { q.target_version },
        "server_type": srv.server_type,
        "total_mods": total,
        "compatible_count": 0,
        "update_count": 0,
        "not_available_count": 0,
        "untracked_count": total,
        "ready_to_update": total == 0,
        "mods": mods_map,
        "last_checked": chrono::Utc::now().to_rfc3339(),
    })))
}

#[derive(Deserialize)]
pub struct BatchModsReq {
    #[serde(default)]
    pub target_version: String,
}

pub async fn handle_mods_batch_update(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    body: Option<Json<BatchModsReq>>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "mods.manage")?;
    let srv = store.get(&id)?;
    let target = body
        .map(|b| b.target_version.clone())
        .filter(|v| !v.is_empty())
        .unwrap_or(srv.version);
    Ok(Json(serde_json::json!({
        "target_version": target,
        "total": 0,
        "updated": 0,
        "failed": 0,
        "items": [],
    })))
}

pub async fn handle_delete_mod(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path((id, name)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "mods.manage")?;
    let srv = store.get(&id)?;
    let kind = mods_folder_for_type(&srv.server_type);
    let dir = store.server_dir(&id).join(kind);
    let safe = sanitize_jar_filename(&name)?;
    for candidate in [
        safe.clone(),
        format!("{safe}.jar"),
        format!("{safe}.jar.disabled"),
    ] {
        let p = dir.join(&candidate);
        if p.is_file() {
            let _ = std::fs::remove_file(p);
        }
    }
    Ok(Json(serde_json::json!({ "ok": true })))
}

// --- Discord Notifications ---

#[derive(Debug, Clone, Default, serde::Serialize, Deserialize)]
struct StoredDiscordConfig {
    #[serde(default)]
    enabled: bool,
    #[serde(default)]
    webhook_url: String,
    #[serde(default)]
    events: Vec<String>,
}

fn load_discord_config(db: &std::sync::Mutex<rusqlite::Connection>) -> StoredDiscordConfig {
    let raw = with_db(db, |conn| {
        let mut stmt =
            conn.prepare("SELECT value FROM kv_settings WHERE key = 'discord_notifications'")?;
        let mut rows = stmt.query([])?;
        if let Some(row) = rows.next()? {
            Ok(Some(row.get::<_, String>(0)?))
        } else {
            Ok(None)
        }
    })
    .ok()
    .flatten();
    raw.and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub async fn handle_get_discord_settings(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("settings.manage") {
        return Err(ApiError::forbidden("missing permission settings.manage"));
    }
    let cfg = load_discord_config(&store.db);
    Ok(Json(serde_json::json!({
        "enabled": cfg.enabled,
        "configured": !cfg.webhook_url.is_empty(),
        "events": cfg.events,
    })))
}

#[derive(Deserialize)]
pub struct PutDiscordReq {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub webhook_url: Option<String>,
    #[serde(default)]
    pub events: Vec<String>,
}

pub async fn handle_put_discord_settings(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Json(req): Json<PutDiscordReq>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("settings.manage") {
        return Err(ApiError::forbidden("missing permission settings.manage"));
    }
    let mut cfg = load_discord_config(&store.db);
    if let Some(url) = req.webhook_url {
        let trimmed = url.trim().to_string();
        if !trimmed.is_empty() && !trimmed.starts_with("https://") {
            return Err(ApiError::bad_request(
                "Discord webhook URL must start with https://",
            ));
        }
        cfg.webhook_url = trimmed;
    }
    cfg.enabled = req.enabled && !cfg.webhook_url.is_empty();
    cfg.events = req.events;
    let encoded = serde_json::to_string(&cfg).unwrap_or_default();
    with_db(&store.db, |conn| {
        conn.execute(
            "INSERT INTO kv_settings (key, value) VALUES ('discord_notifications', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [&encoded],
        )?;
        Ok(())
    })?;
    Ok(Json(serde_json::json!({
        "enabled": cfg.enabled,
        "configured": !cfg.webhook_url.is_empty(),
        "events": cfg.events,
    })))
}

#[derive(Default, Deserialize)]
pub struct TestDiscordReq {
    #[serde(default)]
    pub webhook_url: Option<String>,
}

pub async fn handle_test_discord_webhook(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    body: Option<Json<TestDiscordReq>>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("settings.manage") {
        return Err(ApiError::forbidden("missing permission settings.manage"));
    }
    let cfg = load_discord_config(&store.db);
    let url = body
        .and_then(|b| b.0.webhook_url)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or(cfg.webhook_url);
    if url.is_empty() {
        return Err(ApiError::bad_request("Discord webhook URL is not configured"));
    }
    if !url.starts_with("https://") {
        return Err(ApiError::bad_request("Discord webhook URL must use https://"));
    }
    let resp = store
        .http
        .post(&url)
        .header("User-Agent", "mcm/0.1.0")
        .json(&serde_json::json!({
            "content": "Test notification from Minecraft Container Manager (MCM)."
        }))
        .send()
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, "webhook_failed", e.to_string()))?;
    if !resp.status().is_success() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "webhook_failed",
            format!("Discord webhook returned HTTP {}", resp.status()),
        ));
    }
    Ok(Json(serde_json::json!({
        "ok": true,
        "message": "Test notification sent to Discord.",
    })))
}

// --- Update Checker & Panel Updates ---

fn load_updates_enabled(db: &std::sync::Mutex<rusqlite::Connection>) -> bool {
    with_db(db, |conn| {
        let mut stmt =
            conn.prepare("SELECT value FROM kv_settings WHERE key = 'update_checker_enabled'")?;
        let mut rows = stmt.query([])?;
        if let Some(row) = rows.next()? {
            Ok(row.get::<_, String>(0)? == "true")
        } else {
            Ok(false)
        }
    })
    .unwrap_or(false)
}

pub async fn handle_get_updates(State(store): State<ServerStore>) -> impl IntoResponse {
    Json(serde_json::json!({
        "enabled": load_updates_enabled(&store.db),
        "running": false,
        "timezone": "UTC",
        "servers": {},
    }))
}

#[derive(Deserialize)]
pub struct PutUpdatesSettingsReq {
    #[serde(default)]
    pub enabled: bool,
}

pub async fn handle_put_updates_settings(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Json(req): Json<PutUpdatesSettingsReq>,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("updates.manage") {
        return Err(ApiError::forbidden("missing permission updates.manage"));
    }
    let val = if req.enabled { "true" } else { "false" };
    with_db(&store.db, |conn| {
        conn.execute(
            "INSERT INTO kv_settings (key, value) VALUES ('update_checker_enabled', ?1)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [val],
        )?;
        Ok(())
    })?;
    Ok(Json(serde_json::json!({
        "enabled": req.enabled,
        "running": false,
        "timezone": "UTC",
        "servers": {},
    })))
}

pub async fn handle_check_updates() -> impl IntoResponse {
    Json(serde_json::json!({
        "accepted": true,
        "available": false,
        "current_version": buildinfo::VERSION,
        "latest_version": buildinfo::VERSION,
    }))
}

pub async fn handle_panel_update_status() -> impl IntoResponse {
    let info = buildinfo::current();
    Json(serde_json::json!({
        "build": {
            "commit": info.commit,
            "built_at": info.built_at,
            "dirty": info.dirty,
        },
        "supported": false,
        "reason": "Panel updates are managed via Docker or Podman.",
        "latest_commit": info.commit,
        "checked_at": chrono::Utc::now().to_rfc3339(),
        "available": false,
    }))
}

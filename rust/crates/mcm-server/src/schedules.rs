use crate::auth::User;
use crate::error::ApiError;
use crate::servers::{ServerStore, check_server_perm};
use axum::{
    Extension, Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use chrono::Utc;
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Serialize, Deserialize)]
pub struct ScheduledTask {
    pub id: String,
    pub server_id: String,
    pub name: String,
    pub action: String,
    pub command: String,
    pub backup_target: String,
    pub steps: Vec<serde_json::Value>,
    pub cron: String,
    pub timezone: String,
    pub enabled: bool,
    pub next_run_at: String,
    pub last_run_at: String,
    pub last_status: String,
    pub last_error: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateScheduleReq {
    pub name: String,
    pub action: String,
    #[serde(default, alias = "payload")]
    pub command: String,
    #[serde(default)]
    pub backup_target: String,
    #[serde(default)]
    pub steps: Vec<serde_json::Value>,
    #[serde(alias = "cron_expr")]
    pub cron: String,
    #[serde(default = "default_tz")]
    pub timezone: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Deserialize)]
pub struct PatchScheduleReq {
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub backup_target: Option<String>,
    #[serde(default)]
    pub steps: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    pub cron: Option<String>,
    #[serde(default)]
    pub timezone: Option<String>,
}

fn default_tz() -> String {
    "UTC".to_string()
}

fn default_true() -> bool {
    true
}

fn row_to_schedule(r: &rusqlite::Row) -> rusqlite::Result<ScheduledTask> {
    let steps_raw: String = r.get(6)?;
    let steps: Vec<serde_json::Value> = serde_json::from_str(&steps_raw).unwrap_or_default();
    Ok(ScheduledTask {
        id: r.get(0)?,
        server_id: r.get(1)?,
        name: r.get(2)?,
        action: r.get(3)?,
        command: r.get(4)?,
        backup_target: r.get(5)?,
        steps,
        cron: r.get(7)?,
        timezone: r.get(8)?,
        enabled: r.get::<_, i64>(9)? != 0,
        next_run_at: r.get(10)?,
        last_run_at: r.get(11)?,
        last_status: r.get(12)?,
        last_error: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
    })
}

fn fetch_schedule(
    store: &ServerStore,
    server_id: &str,
    task_id: &str,
) -> Result<Option<ScheduledTask>, ApiError> {
    let conn = store.db.lock().unwrap();
    conn.query_row(
        "SELECT id, server_id, name, action, command, COALESCE(backup_target,''), COALESCE(steps,'[]'),
                cron, timezone, enabled, next_run_at, last_run_at, last_status, last_error, created_at, updated_at
         FROM scheduled_tasks WHERE id = ?1 AND server_id = ?2",
        params![task_id, server_id],
        row_to_schedule,
    )
    .optional()
    .map_err(Into::into)
}

pub async fn handle_list_schedules(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "schedules.read")?;
    let _ = store.get(&id)?;
    let conn = store.db.lock().unwrap();
    let mut stmt = conn.prepare(
        "SELECT id, server_id, name, action, command, COALESCE(backup_target,''), COALESCE(steps,'[]'),
                cron, timezone, enabled, next_run_at, last_run_at, last_status, last_error, created_at, updated_at
         FROM scheduled_tasks WHERE server_id = ?1 ORDER BY created_at",
    )?;
    let rows = stmt.query_map(params![id], row_to_schedule)?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(Json(serde_json::json!({
        "schedules": out,
        "default_timezone": "UTC",
    })))
}

pub async fn handle_create_schedule(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    Json(req): Json<CreateScheduleReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "schedules.manage")?;
    let _ = store.get(&id)?;
    let task_id = Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339();
    let steps_json = serde_json::to_string(&req.steps).unwrap_or_else(|_| "[]".into());
    {
        let conn = store.db.lock().unwrap();
        conn.execute(
            "INSERT INTO scheduled_tasks (id, server_id, name, action, command, backup_target, steps, cron, timezone, enabled, next_run_at, last_run_at, last_status, last_error, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, '', '', '', '', ?11, ?12)",
            params![
                task_id,
                id,
                req.name,
                req.action,
                req.command,
                req.backup_target,
                steps_json,
                req.cron,
                req.timezone,
                if req.enabled { 1 } else { 0 },
                now,
                now,
            ],
        )?;
    }
    Ok((
        StatusCode::CREATED,
        Json(ScheduledTask {
            id: task_id,
            server_id: id,
            name: req.name,
            action: req.action,
            command: req.command,
            backup_target: req.backup_target,
            steps: req.steps,
            cron: req.cron,
            timezone: req.timezone,
            enabled: req.enabled,
            next_run_at: String::new(),
            last_run_at: String::new(),
            last_status: String::new(),
            last_error: String::new(),
            created_at: now.clone(),
            updated_at: now,
        }),
    ))
}

pub async fn handle_update_schedule(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path((id, task_id)): Path<(String, String)>,
    Json(req): Json<CreateScheduleReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "schedules.manage")?;
    let Some(_) = fetch_schedule(&store, &id, &task_id)? else {
        return Err(ApiError::not_found("schedule not found"));
    };
    let now = Utc::now().to_rfc3339();
    let steps_json = serde_json::to_string(&req.steps).unwrap_or_else(|_| "[]".into());
    {
        let conn = store.db.lock().unwrap();
        conn.execute(
            "UPDATE scheduled_tasks
             SET name = ?1, action = ?2, command = ?3, backup_target = ?4, steps = ?5,
                 cron = ?6, timezone = ?7, enabled = ?8, updated_at = ?9
             WHERE id = ?10 AND server_id = ?11",
            params![
                req.name,
                req.action,
                req.command,
                req.backup_target,
                steps_json,
                req.cron,
                req.timezone,
                if req.enabled { 1 } else { 0 },
                now,
                task_id,
                id,
            ],
        )?;
    }
    let updated = fetch_schedule(&store, &id, &task_id)?
        .ok_or_else(|| ApiError::not_found("schedule not found"))?;
    Ok(Json(updated))
}

pub async fn handle_patch_schedule(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path((id, task_id)): Path<(String, String)>,
    Json(req): Json<PatchScheduleReq>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "schedules.manage")?;
    let Some(mut cur) = fetch_schedule(&store, &id, &task_id)? else {
        return Err(ApiError::not_found("schedule not found"));
    };
    if let Some(v) = req.enabled {
        cur.enabled = v;
    }
    if let Some(v) = req.name {
        cur.name = v;
    }
    if let Some(v) = req.action {
        cur.action = v;
    }
    if let Some(v) = req.command {
        cur.command = v;
    }
    if let Some(v) = req.backup_target {
        cur.backup_target = v;
    }
    if let Some(v) = req.steps {
        cur.steps = v;
    }
    if let Some(v) = req.cron {
        cur.cron = v;
    }
    if let Some(v) = req.timezone {
        cur.timezone = v;
    }
    let now = Utc::now().to_rfc3339();
    let steps_json = serde_json::to_string(&cur.steps).unwrap_or_else(|_| "[]".into());
    {
        let conn = store.db.lock().unwrap();
        conn.execute(
            "UPDATE scheduled_tasks
             SET name = ?1, action = ?2, command = ?3, backup_target = ?4, steps = ?5,
                 cron = ?6, timezone = ?7, enabled = ?8, updated_at = ?9
             WHERE id = ?10 AND server_id = ?11",
            params![
                cur.name,
                cur.action,
                cur.command,
                cur.backup_target,
                steps_json,
                cur.cron,
                cur.timezone,
                if cur.enabled { 1 } else { 0 },
                now,
                task_id,
                id,
            ],
        )?;
    }
    let updated = fetch_schedule(&store, &id, &task_id)?
        .ok_or_else(|| ApiError::not_found("schedule not found"))?;
    Ok(Json(updated))
}

pub async fn handle_delete_schedule(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path((id, task_id)): Path<(String, String)>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "schedules.manage")?;
    let conn = store.db.lock().unwrap();
    conn.execute(
        "DELETE FROM scheduled_tasks WHERE id = ?1 AND server_id = ?2",
        params![task_id, id],
    )?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

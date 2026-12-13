use crate::error::ApiError;
use axum::http::{HeaderMap, Uri, header};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

#[derive(Debug, Clone)]
pub struct LinkConfig {
    pub panel_id: &'static str,
    pub peer_panel_id: &'static str,
    pub peer_name: String,
    pub link_dir: Option<PathBuf>,
    pub peer_url: String,
    pub peer_port: u16,
    pub secret: String,
}

impl LinkConfig {
    pub fn from_env(panel_id: &'static str) -> Self {
        let (prefix, peer_panel_id, default_peer_name, default_port) = if panel_id == "mcm" {
            ("MCM_LINK", "ssm", "Steam Server Manager", 8443)
        } else {
            ("SSM_LINK", "mcm", "Minecraft Server Manager", 8080)
        };
        let env_str = |suffix: &str| -> String {
            std::env::var(format!("{prefix}_{suffix}"))
                .ok()
                .map(|v| v.trim().to_string())
                .unwrap_or_default()
        };
        let dir_raw = env_str("DIR");
        let link_dir = if dir_raw.is_empty() {
            None
        } else {
            Some(PathBuf::from(dir_raw))
        };
        let peer_name = {
            let v = env_str("PEER_NAME");
            if v.is_empty() {
                default_peer_name.to_string()
            } else {
                v
            }
        };
        let peer_port = env_str("PEER_PORT")
            .parse::<u16>()
            .ok()
            .filter(|&p| p > 0)
            .unwrap_or(default_port);

        Self {
            panel_id,
            peer_panel_id,
            peer_name,
            link_dir,
            peer_url: env_str("PEER_URL"),
            peer_port,
            secret: env_str("SECRET"),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct LinkStatusResponse {
    pub linked: bool,
    pub panel: &'static str,
    pub peer_panel: &'static str,
    pub peer_name: String,
    pub peer_url: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SsoTicketResponse {
    pub token: String,
    pub redirect_url: String,
    pub peer_name: String,
    pub expires_in: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SsoClaims {
    v: u8,
    iss: String,
    aud: String,
    sub: String,
    email: String,
    exp: i64,
    jti: String,
}

#[derive(Debug, Clone)]
struct SyncUserRow {
    id: String,
    email: String,
    password_hash: String,
    totp_secret: String,
    totp_enabled: bool,
    passwordless_totp: bool,
    role: String,
    disabled: bool,
    created_at: String,
    updated_at: String,
}

pub struct PanelLink {
    cfg: LinkConfig,
    shared_db: Option<Arc<Mutex<Connection>>>,
    secret_key: Vec<u8>,
    last_sync_seq: Arc<AtomicI64>,
    is_mcm: bool,
}

impl PanelLink {
    #[allow(dead_code)]
    pub fn disabled(panel_id: &'static str) -> Self {
        let mut cfg = LinkConfig::from_env(panel_id);
        cfg.link_dir = None;
        cfg.secret.clear();
        Self {
            is_mcm: panel_id == "mcm",
            cfg,
            shared_db: None,
            secret_key: Vec::new(),
            last_sync_seq: Arc::new(AtomicI64::new(0)),
        }
    }

    pub fn open(
        cfg: LinkConfig,
        local_db: &Arc<Mutex<Connection>>,
        is_mcm: bool,
    ) -> Result<Self, ApiError> {
        let Some(ref dir) = cfg.link_dir else {
            return Ok(Self {
                cfg,
                shared_db: None,
                secret_key: Vec::new(),
                last_sync_seq: Arc::new(AtomicI64::new(0)),
                is_mcm,
            });
        };

        std::fs::create_dir_all(dir)
            .map_err(|e| ApiError::internal(format!("create link dir: {e}")))?;
        let db_path = dir.join("panel-auth.db");
        let shared_conn = Connection::open(&db_path)?;
        shared_conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA busy_timeout = 5000;
             CREATE TABLE IF NOT EXISTS shared_users (
                 id            TEXT PRIMARY KEY,
                 email         TEXT NOT NULL UNIQUE,
                 password_hash TEXT NOT NULL,
                 totp_secret   TEXT NOT NULL DEFAULT '',
                 totp_enabled  INTEGER NOT NULL DEFAULT 0,
                 passwordless_totp INTEGER NOT NULL DEFAULT 0,
                 role          TEXT NOT NULL DEFAULT 'administrator',
                 disabled      INTEGER NOT NULL DEFAULT 0,
                 created_at    TEXT NOT NULL,
                 updated_at    TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS shared_tombstones (
                 id         TEXT PRIMARY KEY,
                 email      TEXT NOT NULL,
                 deleted_at TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS link_config (
                 key   TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS used_sso_nonces (
                 jti        TEXT PRIMARY KEY,
                 expires_at INTEGER NOT NULL
             );",
        )?;
        let _ = shared_conn.execute(
            "ALTER TABLE shared_users ADD COLUMN passwordless_totp INTEGER NOT NULL DEFAULT 0",
            [],
        );

        ensure_local_link_table(&local_db.lock().unwrap())?;

        let secret_key = init_secret(&shared_conn, &cfg.secret)?;
        let shared_db = Arc::new(Mutex::new(shared_conn));
        let link = Self {
            cfg,
            shared_db: Some(shared_db),
            secret_key,
            last_sync_seq: Arc::new(AtomicI64::new(-1)),
            is_mcm,
        };
        link.reconcile_on_startup(local_db)?;
        Ok(link)
    }

    pub fn is_enabled(&self) -> bool {
        self.shared_db.is_some()
    }

    pub fn status_for(
        &self,
        req_headers: &HeaderMap,
        req_uri: Option<&Uri>,
        default_https: bool,
    ) -> LinkStatusResponse {
        LinkStatusResponse {
            linked: self.is_enabled(),
            panel: self.cfg.panel_id,
            peer_panel: self.cfg.peer_panel_id,
            peer_name: self.cfg.peer_name.clone(),
            peer_url: if self.is_enabled() {
                self.resolve_peer_url(req_headers, req_uri, default_https)
            } else {
                String::new()
            },
        }
    }

    pub fn resolve_peer_url(
        &self,
        req_headers: &HeaderMap,
        req_uri: Option<&Uri>,
        default_https: bool,
    ) -> String {
        if !self.cfg.peer_url.trim().is_empty() {
            return self.cfg.peer_url.trim().trim_end_matches('/').to_string();
        }
        let scheme = detect_scheme(req_headers, default_https);
        let raw_host = req_headers
            .get("x-forwarded-host")
            .or_else(|| req_headers.get(header::HOST))
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.split(',').next())
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.contains('/') && !s.contains('@') && !s.contains(' '))
            .or_else(|| req_uri.and_then(|u| u.authority()).map(|a| a.as_str()));

        if let Some(host) = raw_host
            && let Ok(mut parsed) = url::Url::parse(&format!("{scheme}://{host}"))
        {
            let _ = parsed.set_port(Some(self.cfg.peer_port));
            return parsed.as_str().trim_end_matches('/').to_string();
        }
        for hdr in [header::ORIGIN, header::REFERER] {
            if let Some(val) = req_headers.get(hdr).and_then(|v| v.to_str().ok())
                && let Ok(mut parsed) = url::Url::parse(val.trim())
            {
                let _ = parsed.set_port(Some(self.cfg.peer_port));
                parsed.set_path("");
                parsed.set_query(None);
                parsed.set_fragment(None);
                return parsed.as_str().trim_end_matches('/').to_string();
            }
        }
        String::new()
    }

    pub fn sync_if_needed(&self, local_db: &Arc<Mutex<Connection>>) -> Result<(), ApiError> {
        let Some(ref shared_db) = self.shared_db else {
            return Ok(());
        };
        let seq = {
            let sconn = shared_db.lock().unwrap();
            read_sync_seq(&sconn)?
        };
        if seq == self.last_sync_seq.load(Ordering::Relaxed) {
            return Ok(());
        }

        let mut sconn = shared_db.lock().unwrap();
        let tx = sconn.transaction()?;
        let cur_seq = read_sync_seq(&tx)?;
        let shared_users = load_shared_users(&tx)?;
        let tombstones = load_tombstones(&tx)?;
        tx.commit()?;
        drop(sconn);

        let mut lconn = local_db.lock().unwrap();
        ensure_local_link_table(&lconn)?;
        let local_tx = lconn.transaction()?;
        let mut map = load_local_map(&local_tx)?;
        let mut local_users: HashMap<String, SyncUserRow> = load_local_users(&local_tx)?
            .into_iter()
            .map(|u| (u.id.clone(), u))
            .collect();

        // Apply deletions from tombstones
        for (tid, _email, deleted_at) in &tombstones {
            if let Some(local_id) = map.get(tid).cloned()
                && let Some(lu) = local_users.get(&local_id)
                && parse_ts(deleted_at) >= parse_ts(&lu.updated_at)
            {
                let _ = delete_local_user(&local_tx, &local_id);
                local_users.remove(&local_id);
                map.remove(tid);
            }
        }

        // Pull updates or new accounts from shared_users
        for su in &shared_users {
            if let Some(local_id) = map.get(&su.id).cloned() {
                if let Some(lu) = local_users.get(&local_id) {
                    if parse_ts(&su.updated_at) > parse_ts(&lu.updated_at) {
                        let revoke = su.password_hash != lu.password_hash || su.disabled;
                        update_local_user(&local_tx, &local_id, su, revoke)?;
                    }
                } else {
                    // Mapped row disappeared locally: re-create it
                    insert_local_user(&local_tx, &local_id, su, self.is_mcm)?;
                }
            } else if let Some(existing_local) = local_users
                .values()
                .find(|u| u.email == su.email)
                .cloned()
            {
                let _ = upsert_map(&local_tx, &existing_local.id, &su.id);
                map.insert(su.id.clone(), existing_local.id.clone());
                if parse_ts(&su.updated_at) > parse_ts(&existing_local.updated_at) {
                    let revoke =
                        su.password_hash != existing_local.password_hash || su.disabled;
                    update_local_user(&local_tx, &existing_local.id, su, revoke)?;
                }
            } else {
                let target_id = if local_users.contains_key(&su.id) {
                    Uuid::new_v4().to_string()
                } else {
                    su.id.clone()
                };
                insert_local_user(&local_tx, &target_id, su, self.is_mcm)?;
                let _ = upsert_map(&local_tx, &target_id, &su.id);
                map.insert(su.id.clone(), target_id);
            }
        }

        local_tx.commit()?;
        self.last_sync_seq.store(cur_seq, Ordering::Relaxed);
        Ok(())
    }

    fn reconcile_on_startup(&self, local_db: &Arc<Mutex<Connection>>) -> Result<(), ApiError> {
        let Some(ref shared_db) = self.shared_db else {
            return Ok(());
        };
        let mut sconn = shared_db.lock().unwrap();
        let stx = sconn.transaction()?;

        let mut lconn = local_db.lock().unwrap();
        ensure_local_link_table(&lconn)?;
        let ltx = lconn.transaction()?;

        let mut map = load_local_map(&ltx)?;
        let mut reverse_map: HashMap<String, String> =
            map.iter().map(|(s, l)| (l.clone(), s.clone())).collect();
        let mut local_users = load_local_users(&ltx)?;
        let mut shared_users = load_shared_users(&stx)?;
        let tombstones = load_tombstones(&stx)?;
        let tomb_by_id: HashMap<String, String> =
            tombstones.into_iter().map(|(id, _, dt)| (id, dt)).collect();

        let mut bumped = false;

        // 1. Push or reconcile every local user against shared_users
        for lu in &local_users {
            if let Some(shared_id) = reverse_map.get(&lu.id).cloned() {
                if let Some(su) = shared_users.iter().find(|s| s.id == shared_id).cloned() {
                    let st = parse_ts(&su.updated_at);
                    let lt = parse_ts(&lu.updated_at);
                    if lt > st {
                        upsert_shared_user(&stx, &shared_id, lu)?;
                        bumped = true;
                    } else if st > lt {
                        let revoke = su.password_hash != lu.password_hash || su.disabled;
                        update_local_user(&ltx, &lu.id, &su, revoke)?;
                    }
                } else if let Some(del_at) = tomb_by_id.get(&shared_id)
                    && parse_ts(del_at) >= parse_ts(&lu.updated_at)
                {
                    let _ = delete_local_user(&ltx, &lu.id);
                    map.remove(&shared_id);
                    reverse_map.remove(&lu.id);
                } else {
                    upsert_shared_user(&stx, &shared_id, lu)?;
                    bumped = true;
                }
            } else if let Some(su) = shared_users.iter().find(|s| s.email == lu.email).cloned() {
                upsert_map(&ltx, &lu.id, &su.id)?;
                map.insert(su.id.clone(), lu.id.clone());
                reverse_map.insert(lu.id.clone(), su.id.clone());
                let st = parse_ts(&su.updated_at);
                let lt = parse_ts(&lu.updated_at);
                if lt > st {
                    upsert_shared_user(&stx, &su.id, lu)?;
                    bumped = true;
                } else if st > lt {
                    let revoke = su.password_hash != lu.password_hash || su.disabled;
                    update_local_user(&ltx, &lu.id, &su, revoke)?;
                }
            } else {
                let id_taken = shared_users.iter().any(|s| s.id == lu.id);
                let shared_id = if id_taken {
                    Uuid::new_v4().to_string()
                } else {
                    lu.id.clone()
                };
                upsert_shared_user(&stx, &shared_id, lu)?;
                upsert_map(&ltx, &lu.id, &shared_id)?;
                map.insert(shared_id.clone(), lu.id.clone());
                reverse_map.insert(lu.id.clone(), shared_id);
                bumped = true;
            }
        }

        // Reload local users & shared users before pulling remaining shared-only rows
        local_users = load_local_users(&ltx)?;
        shared_users = load_shared_users(&stx)?;
        let local_ids: HashSet<String> = local_users.into_iter().map(|u| u.id).collect();

        for su in &shared_users {
            if map.contains_key(&su.id) {
                continue;
            }
            let target_id = if local_ids.contains(&su.id) {
                Uuid::new_v4().to_string()
            } else {
                su.id.clone()
            };
            insert_local_user(&ltx, &target_id, su, self.is_mcm)?;
            upsert_map(&ltx, &target_id, &su.id)?;
        }

        let seq = if bumped {
            bump_sync_seq(&stx)?
        } else {
            read_sync_seq(&stx)?
        };
        ltx.commit()?;
        stx.commit()?;
        self.last_sync_seq.store(seq, Ordering::Relaxed);
        Ok(())
    }

    pub fn push_upsert_user(
        &self,
        local_db: &Arc<Mutex<Connection>>,
        local_user_id: &str,
    ) -> Result<(), ApiError> {
        let Some(ref shared_db) = self.shared_db else {
            return Ok(());
        };
        let (lu, existing_shared_id) = {
            let lconn = local_db.lock().unwrap();
            ensure_local_link_table(&lconn)?;
            let lu = load_local_user_by_id(&lconn, local_user_id)?;
            let sid: Option<String> = lconn
                .query_row(
                    "SELECT shared_id FROM linked_user_map WHERE local_id = ?1",
                    params![local_user_id],
                    |r| r.get(0),
                )
                .optional()?;
            (lu, sid)
        };
        let Some(lu) = lu else {
            return Ok(());
        };

        let mut sconn = shared_db.lock().unwrap();
        let stx = sconn.transaction()?;
        let shared_id = match existing_shared_id {
            Some(s) => s,
            None => {
                let by_email: Option<String> = stx
                    .query_row(
                        "SELECT id FROM shared_users WHERE email = ?1",
                        params![lu.email],
                        |r| r.get(0),
                    )
                    .optional()?;
                let sid = by_email.unwrap_or_else(|| lu.id.clone());
                let lconn = local_db.lock().unwrap();
                upsert_map(&lconn, &lu.id, &sid)?;
                sid
            }
        };
        upsert_shared_user(&stx, &shared_id, &lu)?;
        let _ = stx.execute(
            "DELETE FROM shared_tombstones WHERE id = ?1 OR email = ?2",
            params![shared_id, lu.email],
        );
        let seq = bump_sync_seq(&stx)?;
        stx.commit()?;
        self.last_sync_seq.store(seq, Ordering::Relaxed);
        Ok(())
    }

    pub fn push_delete_user(
        &self,
        local_db: &Arc<Mutex<Connection>>,
        local_user_id: &str,
        email: &str,
    ) -> Result<(), ApiError> {
        let Some(ref shared_db) = self.shared_db else {
            return Ok(());
        };
        let shared_id = {
            let lconn = local_db.lock().unwrap();
            ensure_local_link_table(&lconn)?;
            let sid: Option<String> = lconn
                .query_row(
                    "SELECT shared_id FROM linked_user_map WHERE local_id = ?1",
                    params![local_user_id],
                    |r| r.get(0),
                )
                .optional()?;
            let _ = lconn.execute(
                "DELETE FROM linked_user_map WHERE local_id = ?1",
                params![local_user_id],
            );
            sid
        };

        let mut sconn = shared_db.lock().unwrap();
        let stx = sconn.transaction()?;
        let target_sid = match shared_id {
            Some(s) => s,
            None => stx
                .query_row(
                    "SELECT id FROM shared_users WHERE email = ?1",
                    params![email.trim().to_lowercase()],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .unwrap_or_else(|| local_user_id.to_string()),
        };
        let now = Utc::now().to_rfc3339();
        stx.execute("DELETE FROM shared_users WHERE id = ?1", params![target_sid])?;
        stx.execute(
            "INSERT INTO shared_tombstones (id, email, deleted_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET email = excluded.email, deleted_at = excluded.deleted_at",
            params![target_sid, email.trim().to_lowercase(), now],
        )?;
        let seq = bump_sync_seq(&stx)?;
        stx.commit()?;
        self.last_sync_seq.store(seq, Ordering::Relaxed);
        Ok(())
    }

    pub fn create_sso_ticket(
        &self,
        local_db: &Arc<Mutex<Connection>>,
        local_user_id: &str,
        email: &str,
        req_headers: &HeaderMap,
        req_uri: Option<&Uri>,
        default_https: bool,
    ) -> Result<SsoTicketResponse, ApiError> {
        if !self.is_enabled() {
            return Err(ApiError::bad_request(
                "account linking between MCM and SSM is not configured",
            ));
        }
        let shared_id = {
            let lconn = local_db.lock().unwrap();
            lconn
                .query_row(
                    "SELECT shared_id FROM linked_user_map WHERE local_id = ?1",
                    params![local_user_id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
        };
        let sub = match shared_id {
            Some(s) => s,
            None => {
                self.push_upsert_user(local_db, local_user_id)?;
                let lconn = local_db.lock().unwrap();
                lconn
                    .query_row(
                        "SELECT shared_id FROM linked_user_map WHERE local_id = ?1",
                        params![local_user_id],
                        |r| r.get::<_, String>(0),
                    )
                    .optional()?
                    .ok_or_else(|| ApiError::internal("failed to resolve shared user mapping"))?
            }
        };

        let expires_in = 90i64;
        let claims = SsoClaims {
            v: 1,
            iss: self.cfg.panel_id.to_string(),
            aud: self.cfg.peer_panel_id.to_string(),
            sub,
            email: email.to_string(),
            exp: Utc::now().timestamp() + expires_in,
            jti: Uuid::new_v4().to_string(),
        };
        let payload_json = serde_json::to_vec(&claims)
            .map_err(|e| ApiError::internal(format!("encode SSO claims: {e}")))?;
        let payload_b64 = URL_SAFE_NO_PAD.encode(&payload_json);
        let sig = hmac_sha256(&self.secret_key, payload_b64.as_bytes());
        let sig_b64 = URL_SAFE_NO_PAD.encode(sig);
        let token = format!("{payload_b64}.{sig_b64}");

        let base = self.resolve_peer_url(req_headers, req_uri, default_https);
        let redirect_url = if base.is_empty() {
            String::new()
        } else {
            format!("{base}/?sso={}", urlencoding::encode(&token))
        };
        Ok(SsoTicketResponse {
            token,
            redirect_url,
            peer_name: self.cfg.peer_name.clone(),
            expires_in,
        })
    }

    pub fn exchange_sso_token(
        &self,
        local_db: &Arc<Mutex<Connection>>,
        token: &str,
    ) -> Result<String, ApiError> {
        let Some(ref shared_db) = self.shared_db else {
            return Err(ApiError::bad_request(
                "account linking between MCM and SSM is not configured",
            ));
        };
        let (payload_b64, sig_b64) = token
            .trim()
            .split_once('.')
            .ok_or_else(|| ApiError::unauthorized("malformed SSO token"))?;
        let sig_bytes = URL_SAFE_NO_PAD
            .decode(sig_b64)
            .map_err(|_| ApiError::unauthorized("malformed SSO signature"))?;
        let expected_sig = hmac_sha256(&self.secret_key, payload_b64.as_bytes());
        if !constant_time_eq(&sig_bytes, &expected_sig) {
            return Err(ApiError::unauthorized("invalid SSO token signature"));
        }
        let payload_raw = URL_SAFE_NO_PAD
            .decode(payload_b64)
            .map_err(|_| ApiError::unauthorized("malformed SSO claims"))?;
        let claims: SsoClaims = serde_json::from_slice(&payload_raw)
            .map_err(|_| ApiError::unauthorized("malformed SSO claims"))?;

        let now_ts = Utc::now().timestamp();
        if claims.v != 1
            || claims.aud != self.cfg.panel_id
            || claims.iss != self.cfg.peer_panel_id
            || claims.exp < now_ts
        {
            return Err(ApiError::unauthorized("expired or invalid SSO token"));
        }

        // Single-use nonce enforcement across both containers
        {
            let mut sconn = shared_db.lock().unwrap();
            let tx = sconn.transaction()?;
            let _ = tx.execute(
                "DELETE FROM used_sso_nonces WHERE expires_at < ?1",
                params![now_ts - 300],
            );
            let inserted = tx.execute(
                "INSERT INTO used_sso_nonces (jti, expires_at) VALUES (?1, ?2)",
                params![claims.jti, claims.exp],
            );
            if inserted.is_err() {
                return Err(ApiError::unauthorized("SSO token has already been used"));
            }
            tx.commit()?;
        }

        self.sync_if_needed(local_db)?;

        let lconn = local_db.lock().unwrap();
        let local_id: Option<String> = lconn
            .query_row(
                "SELECT local_id FROM linked_user_map WHERE shared_id = ?1",
                params![claims.sub],
                |r| r.get(0),
            )
            .optional()?;
        let resolved_id = match local_id {
            Some(id) => Some(id),
            None => lconn
                .query_row(
                    "SELECT id FROM users WHERE email = ?1",
                    params![claims.email.trim().to_lowercase()],
                    |r| r.get(0),
                )
                .optional()?,
        };
        let Some(uid) = resolved_id else {
            return Err(ApiError::unauthorized(
                "linked account no longer exists on this panel",
            ));
        };
        let disabled: i64 = lconn
            .query_row(
                "SELECT COALESCE(disabled, 0) FROM users WHERE id = ?1",
                params![uid],
                |r| r.get(0),
            )
            .map_err(|_| ApiError::unauthorized("linked account unavailable"))?;
        if disabled != 0 {
            return Err(ApiError::forbidden("account is disabled"));
        }
        Ok(uid)
    }
}

fn ensure_local_link_table(conn: &Connection) -> Result<(), ApiError> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS linked_user_map (
             local_id  TEXT PRIMARY KEY,
             shared_id TEXT NOT NULL UNIQUE
         );",
    )?;
    Ok(())
}

fn init_secret(shared_conn: &Connection, explicit_secret: &str) -> Result<Vec<u8>, ApiError> {
    if !explicit_secret.trim().is_empty() {
        let mut h = Sha256::new();
        h.update(explicit_secret.trim().as_bytes());
        return Ok(h.finalize().to_vec());
    }
    let existing: Option<String> = shared_conn
        .query_row(
            "SELECT value FROM link_config WHERE key = 'sso_secret'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let hex_str = if let Some(v) = existing {
        v
    } else {
        let mut buf = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut buf);
        let generated = hex::encode(buf);
        shared_conn.execute(
            "INSERT OR IGNORE INTO link_config (key, value) VALUES ('sso_secret', ?1)",
            params![generated],
        )?;
        shared_conn.query_row(
            "SELECT value FROM link_config WHERE key = 'sso_secret'",
            [],
            |r| r.get(0),
        )?
    };
    Ok(hex::decode(&hex_str).unwrap_or_else(|_| hex_str.into_bytes()))
}

fn read_sync_seq(conn: &Connection) -> Result<i64, ApiError> {
    conn.execute(
        "INSERT OR IGNORE INTO link_config (key, value) VALUES ('sync_seq', '0')",
        [],
    )?;
    let raw: String = conn.query_row(
        "SELECT value FROM link_config WHERE key = 'sync_seq'",
        [],
        |r| r.get(0),
    )?;
    Ok(raw.parse::<i64>().unwrap_or(0))
}

fn bump_sync_seq(conn: &Connection) -> Result<i64, ApiError> {
    let next = read_sync_seq(conn)? + 1;
    conn.execute(
        "INSERT INTO link_config (key, value) VALUES ('sync_seq', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![next.to_string()],
    )?;
    Ok(next)
}

fn load_shared_users(conn: &Connection) -> Result<Vec<SyncUserRow>, ApiError> {
    let mut stmt = conn.prepare(
        "SELECT id, email, password_hash, totp_secret, totp_enabled, COALESCE(passwordless_totp,0), role, disabled, created_at, updated_at
         FROM shared_users ORDER BY created_at",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(SyncUserRow {
            id: r.get(0)?,
            email: r.get(1)?,
            password_hash: r.get(2)?,
            totp_secret: r.get(3)?,
            totp_enabled: r.get::<_, i64>(4)? != 0,
            passwordless_totp: r.get::<_, i64>(5)? != 0,
            role: r.get(6)?,
            disabled: r.get::<_, i64>(7)? != 0,
            created_at: r.get(8)?,
            updated_at: r.get(9)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn load_tombstones(conn: &Connection) -> Result<Vec<(String, String, String)>, ApiError> {
    let mut stmt = conn.prepare("SELECT id, email, deleted_at FROM shared_tombstones")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn load_local_map(conn: &Connection) -> Result<HashMap<String, String>, ApiError> {
    let mut stmt = conn.prepare("SELECT shared_id, local_id FROM linked_user_map")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
    let mut map = HashMap::new();
    for r in rows {
        let (sid, lid) = r?;
        map.insert(sid, lid);
    }
    Ok(map)
}

fn load_local_users(conn: &Connection) -> Result<Vec<SyncUserRow>, ApiError> {
    let mut stmt = conn.prepare(
        "SELECT id, email, password_hash, COALESCE(totp_secret,''), COALESCE(totp_enabled,0),
                COALESCE(passwordless_totp,0), COALESCE(role,'administrator'), COALESCE(disabled,0), created_at, updated_at
         FROM users ORDER BY created_at",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok(SyncUserRow {
            id: r.get(0)?,
            email: r.get(1)?,
            password_hash: r.get(2)?,
            totp_secret: r.get(3)?,
            totp_enabled: r.get::<_, i64>(4)? != 0,
            passwordless_totp: r.get::<_, i64>(5)? != 0,
            role: r.get(6)?,
            disabled: r.get::<_, i64>(7)? != 0,
            created_at: r.get(8)?,
            updated_at: r.get(9)?,
        })
    })?;
    let mut out = Vec::new();
    for r in rows {
        out.push(r?);
    }
    Ok(out)
}

fn load_local_user_by_id(conn: &Connection, id: &str) -> Result<Option<SyncUserRow>, ApiError> {
    let mut stmt = conn.prepare(
        "SELECT id, email, password_hash, COALESCE(totp_secret,''), COALESCE(totp_enabled,0),
                COALESCE(passwordless_totp,0), COALESCE(role,'administrator'), COALESCE(disabled,0), created_at, updated_at
         FROM users WHERE id = ?1",
    )?;
    stmt.query_row(params![id], |r| {
        Ok(SyncUserRow {
            id: r.get(0)?,
            email: r.get(1)?,
            password_hash: r.get(2)?,
            totp_secret: r.get(3)?,
            totp_enabled: r.get::<_, i64>(4)? != 0,
            passwordless_totp: r.get::<_, i64>(5)? != 0,
            role: r.get(6)?,
            disabled: r.get::<_, i64>(7)? != 0,
            created_at: r.get(8)?,
            updated_at: r.get(9)?,
        })
    })
    .optional()
    .map_err(Into::into)
}

fn upsert_map(conn: &Connection, local_id: &str, shared_id: &str) -> Result<(), ApiError> {
    conn.execute(
        "INSERT INTO linked_user_map (local_id, shared_id) VALUES (?1, ?2)
         ON CONFLICT(local_id) DO UPDATE SET shared_id = excluded.shared_id",
        params![local_id, shared_id],
    )?;
    Ok(())
}

fn upsert_shared_user(conn: &Connection, shared_id: &str, lu: &SyncUserRow) -> Result<(), ApiError> {
    conn.execute(
        "INSERT INTO shared_users (id, email, password_hash, totp_secret, totp_enabled, passwordless_totp, role, disabled, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(id) DO UPDATE SET
             email = excluded.email,
             password_hash = excluded.password_hash,
             totp_secret = excluded.totp_secret,
             totp_enabled = excluded.totp_enabled,
             passwordless_totp = excluded.passwordless_totp,
             role = excluded.role,
             disabled = excluded.disabled,
             updated_at = excluded.updated_at",
        params![
            shared_id,
            lu.email.trim().to_lowercase(),
            lu.password_hash,
            lu.totp_secret,
            if lu.totp_enabled { 1 } else { 0 },
            if lu.passwordless_totp { 1 } else { 0 },
            lu.role,
            if lu.disabled { 1 } else { 0 },
            lu.created_at,
            lu.updated_at,
        ],
    )?;
    Ok(())
}

fn insert_local_user(
    conn: &Connection,
    local_id: &str,
    su: &SyncUserRow,
    is_mcm: bool,
) -> Result<(), ApiError> {
    if is_mcm {
        let valid_role = match su.role.as_str() {
            "administrator" | "operator" | "viewer" | "custom" => su.role.as_str(),
            _ => "viewer",
        };
        let perms: Vec<String> = crate::auth::role_presets()
            .into_iter()
            .find(|p| p.id == valid_role)
            .map(|p| p.permissions.into_iter().map(String::from).collect())
            .unwrap_or_default();
        let perms_json = serde_json::to_string(&perms).unwrap_or_else(|_| "[]".into());
        let all_servers = valid_role == "administrator";
        conn.execute(
            "INSERT INTO users (id, email, password_hash, totp_secret, totp_enabled, passwordless_totp, webauthn_id, created_at, updated_at, role, permissions, all_servers, server_ids, disabled)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, '', ?7, ?8, ?9, ?10, ?11, '[]', ?12)",
            params![
                local_id,
                su.email.trim().to_lowercase(),
                su.password_hash,
                su.totp_secret,
                if su.totp_enabled { 1 } else { 0 },
                if su.passwordless_totp { 1 } else { 0 },
                su.created_at,
                su.updated_at,
                valid_role,
                perms_json,
                if all_servers { 1 } else { 0 },
                if su.disabled { 1 } else { 0 },
            ],
        )?;
    } else {
        conn.execute(
            "INSERT INTO users (id, email, password_hash, totp_secret, totp_enabled, passwordless_totp, role, disabled, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                local_id,
                su.email.trim().to_lowercase(),
                su.password_hash,
                su.totp_secret,
                if su.totp_enabled { 1 } else { 0 },
                if su.passwordless_totp { 1 } else { 0 },
                su.role,
                if su.disabled { 1 } else { 0 },
                su.created_at,
                su.updated_at,
            ],
        )?;
    }
    Ok(())
}

fn update_local_user(
    conn: &Connection,
    local_id: &str,
    su: &SyncUserRow,
    revoke_sessions: bool,
) -> Result<(), ApiError> {
    let res = conn.execute(
        "UPDATE users
         SET email = ?1, password_hash = ?2, totp_secret = ?3, totp_enabled = ?4,
             passwordless_totp = ?5, role = ?6, disabled = ?7, updated_at = ?8
         WHERE id = ?9",
        params![
            su.email.trim().to_lowercase(),
            su.password_hash,
            su.totp_secret,
            if su.totp_enabled { 1 } else { 0 },
            if su.passwordless_totp { 1 } else { 0 },
            su.role,
            if su.disabled { 1 } else { 0 },
            su.updated_at,
            local_id,
        ],
    );
    if let Err(err) = res {
        if err.to_string().contains("last active administrator") {
            let _ = conn.execute(
                "UPDATE users
                 SET email = ?1, password_hash = ?2, totp_secret = ?3, totp_enabled = ?4, passwordless_totp = ?5, updated_at = ?6
                 WHERE id = ?7",
                params![
                    su.email.trim().to_lowercase(),
                    su.password_hash,
                    su.totp_secret,
                    if su.totp_enabled { 1 } else { 0 },
                    if su.passwordless_totp { 1 } else { 0 },
                    su.updated_at,
                    local_id,
                ],
            );
        } else {
            return Err(err.into());
        }
    }
    if revoke_sessions {
        let _ = conn.execute("DELETE FROM sessions WHERE user_id = ?1", params![local_id]);
    }
    Ok(())
}

fn delete_local_user(conn: &Connection, local_id: &str) -> Result<(), ApiError> {
    let _ = conn.execute("DELETE FROM sessions WHERE user_id = ?1", params![local_id]);
    let _ = conn.execute(
        "DELETE FROM linked_user_map WHERE local_id = ?1",
        params![local_id],
    );
    let _ = conn.execute("DELETE FROM users WHERE id = ?1", params![local_id]);
    Ok(())
}

fn parse_ts(raw: &str) -> i64 {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.timestamp_nanos_opt().unwrap_or(dt.timestamp() * 1_000_000_000))
        .unwrap_or(0)
}

fn detect_scheme(headers: &HeaderMap, default_https: bool) -> &'static str {
    if let Some(proto) = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
    {
        let p = proto.trim();
        if p.eq_ignore_ascii_case("https") {
            return "https";
        }
        if p.eq_ignore_ascii_case("http") {
            return "http";
        }
    }
    for hdr in [header::ORIGIN, header::REFERER] {
        if let Some(val) = headers.get(hdr).and_then(|v| v.to_str().ok()) {
            let lower = val.trim().to_ascii_lowercase();
            if lower.starts_with("http://") {
                return "http";
            }
            if lower.starts_with("https://") {
                return "https";
            }
        }
    }
    if default_https { "https" } else { "http" }
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k = if key.len() > 64 {
        Sha256::digest(key).to_vec()
    } else {
        key.to_vec()
    };
    k.resize(64, 0);
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k[i];
        opad[i] ^= k[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{AuthStore, hash_password, verify_password};
    use mcm_core::db::Db;
    use tempfile::TempDir;

    #[test]
    fn two_way_sync_and_single_use_sso_work_across_panels() {
        let tmp = TempDir::new().unwrap();
        let link_dir = tmp.path().join("link");
        let db1 = Db::open(&tmp.path().join("mcm.db")).unwrap().conn_arc();
        let db2 = Db::open(&tmp.path().join("ssm_mock.db")).unwrap().conn_arc();

        let h_old = hash_password("oldpassword123").unwrap();
        let h_new = hash_password("newpassword123").unwrap();
        {
            let c1 = db1.lock().unwrap();
            c1.execute(
                "INSERT INTO users (id, email, password_hash, totp_secret, totp_enabled, webauthn_id, created_at, updated_at, role, permissions, all_servers, server_ids, disabled)
                 VALUES ('u-mcm', 'admin@example.com', ?1, '', 0, '', '2026-12-01T00:00:00Z', '2026-12-02T00:00:00Z', 'administrator', '[]', 1, '[]', 0)",
                params![h_old],
            )
            .unwrap();
        }
        {
            let c2 = db2.lock().unwrap();
            c2.execute(
                "INSERT INTO users (id, email, password_hash, totp_secret, totp_enabled, webauthn_id, created_at, updated_at, role, permissions, all_servers, server_ids, disabled)
                 VALUES ('u-ssm', 'admin@example.com', ?1, 'JBSWY3DPEHPK3PXP', 1, '', '2026-12-01T00:00:00Z', '2026-12-03T00:00:00Z', 'administrator', '[]', 1, '[]', 0)",
                params![h_new],
            )
            .unwrap();
        }

        let cfg_mcm = LinkConfig {
            panel_id: "mcm",
            peer_panel_id: "ssm",
            peer_name: "SSM".into(),
            link_dir: Some(link_dir.clone()),
            peer_url: String::new(),
            peer_port: 8443,
            secret: String::new(),
        };
        let cfg_ssm = LinkConfig {
            panel_id: "ssm",
            peer_panel_id: "mcm",
            peer_name: "MCM".into(),
            link_dir: Some(link_dir),
            peer_url: String::new(),
            peer_port: 8080,
            secret: String::new(),
        };

        let link_mcm = Arc::new(PanelLink::open(cfg_mcm, &db1, true).unwrap());
        let link_ssm = Arc::new(PanelLink::open(cfg_ssm, &db2, true).unwrap());

        // MCM pulls newer hash + 2FA from db2
        link_mcm.sync_if_needed(&db1).unwrap();
        let store1 = AuthStore::with_link(db1.clone(), false, link_mcm.clone());
        let u1 = store1.get_user_by_email("admin@example.com").unwrap().unwrap();
        assert!(verify_password("newpassword123", &u1.password_hash));
        assert!(u1.totp_enabled);

        // Mint SSO ticket on db1, exchange once on db2, replay rejected
        let mut hdrs = HeaderMap::new();
        hdrs.insert(header::HOST, "192.168.1.50:8080".parse().unwrap());
        let ticket = link_mcm
            .create_sso_ticket(&db1, &u1.id, &u1.email, &hdrs, None, true)
            .unwrap();
        assert!(ticket.redirect_url.starts_with("https://192.168.1.50:8443/?sso="));
        let exchanged_uid = link_ssm.exchange_sso_token(&db2, &ticket.token).unwrap();
        assert_eq!(exchanged_uid, "u-ssm");
        assert!(link_ssm.exchange_sso_token(&db2, &ticket.token).is_err());
    }
}

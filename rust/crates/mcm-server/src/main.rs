mod assets;
mod auth;
mod backups;
mod datapacks;
mod dns;
mod error;
mod files;
mod jars;
mod modpacks;
mod nbt;
mod panel_link;
mod performance;
mod players;
mod ports;
mod progress;
mod properties;
mod routes;
mod runtime;
mod schedules;
mod servers;
mod system;
mod tls;
mod worlds;

use anyhow::Result;
use mcm_core::{buildinfo, config::Config, db::Db};
use std::net::SocketAddr;
use std::sync::Arc;

#[tokio::main]
async fn main() -> Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cfg = Arc::new(Config::load()?);
    std::fs::create_dir_all(&cfg.data_dir)?;
    std::fs::create_dir_all(&cfg.backup_dir)?;

    let db = Db::open(&cfg.db_path)?;
    let db_conn = db.conn_arc();
    let runtime = runtime::NativeRuntime::new(db_conn.clone());

    let secure_cookies = !cfg.http_only;
    let link = Arc::new(
        panel_link::PanelLink::open(
            panel_link::LinkConfig::from_env("mcm"),
            &db_conn,
            true,
        )
        .map_err(|e| anyhow::anyhow!(e.message))?,
    );
    let auth_store = auth::AuthStore::with_link(db_conn.clone(), secure_cookies, link);
    let server_store = servers::ServerStore::new(db_conn.clone(), cfg.clone(), runtime);

    // Auto-start servers marked with auto_start = true
    let boot_servers = server_store.clone();
    tokio::spawn(async move {
        boot_servers.auto_start_servers().await;
    });
    performance::spawn_sampler(server_store.clone());

    let app_state = routes::AppState {
        auth: auth_store,
        servers: server_store,
    };
    let app = routes::build_router(app_state);

    let addr: SocketAddr = cfg.addr.parse()?;
    let mode_label = if cfg.http_only {
        "HTTP"
    } else if cfg.tls_redirect {
        "HTTPS, HTTP->HTTPS redirect enabled"
    } else {
        "HTTPS"
    };
    println!(
        "MCM Rust server v{} listening on {} ({})",
        buildinfo::VERSION,
        addr,
        mode_label
    );

    if cfg.http_only {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        axum::serve(listener, app).await?;
    } else {
        let tls_cfg = tls::load_or_generate_tls(
            &cfg.data_dir,
            if cfg.tls_cert.is_empty() {
                None
            } else {
                Some(&cfg.tls_cert)
            },
            if cfg.tls_key.is_empty() {
                None
            } else {
                Some(&cfg.tls_key)
            },
            &cfg.tls_sans,
        )
        .await?;
        let acceptor = tls::TlsOrRedirectAcceptor::new(tls_cfg, cfg.tls_redirect, addr.port());
        axum_server::bind(addr)
            .acceptor(acceptor)
            .serve(app.into_make_service())
            .await?;
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use serde_json::Value;
    use tempfile::TempDir;
    use tower::ServiceExt;

    fn test_app(tmp: &TempDir) -> axum::Router {
        let mut cfg = Config::load().unwrap();
        cfg.data_dir = tmp.path().join("data");
        cfg.backup_dir = tmp.path().join("backups");
        cfg.db_path = tmp.path().join("mcm.db");
        cfg.http_only = true;
        std::fs::create_dir_all(&cfg.data_dir).unwrap();
        std::fs::create_dir_all(&cfg.backup_dir).unwrap();

        let db = Db::open(&cfg.db_path).unwrap();
        let db_conn = db.conn_arc();
        let runtime = runtime::NativeRuntime::new(db_conn.clone());
        let auth_store = auth::AuthStore::new(db_conn.clone(), false);
        let server_store = servers::ServerStore::new(db_conn, Arc::new(cfg), runtime);
        routes::build_router(routes::AppState {
            auth: auth_store,
            servers: server_store,
        })
    }

    #[tokio::test]
    async fn full_onboarding_login_server_files_backup_flow() {
        let tmp = TempDir::new().unwrap();
        let app = test_app(&tmp);

        // 1. Onboarding status should be true
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/onboarding/status")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let val: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(val["onboarding_required"], true);

        // 2. Onboarding creates admin user + session cookie
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/onboarding")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(
                        r#"{"email":"admin@example.com","password":"password123"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let session_cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();

        // 3. Get CSRF token
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/auth/csrf")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let csrf_cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let csrf_token = csrf_cookie.split_once('=').unwrap().1.to_string();
        let cookie_hdr = format!("{session_cookie}; {csrf_cookie}");

        // 4. Create custom server (auto_start + start_command)
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/servers")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        r#"{"name":"survival","server_type":"custom","version":"1.21.4","ram_mb":2048,"auto_start":true,"start_command":"java -Xmx2G -jar custom.jar"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let srv: Value = serde_json::from_slice(&bytes).unwrap();
        let srv_id = srv["id"].as_str().unwrap().to_string();
        assert_eq!(srv["auto_start"], true);
        assert_eq!(srv["start_command"], "java -Xmx2G -jar custom.jar");

        // 5. Write & read file
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/servers/{srv_id}/files/content"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        r#"{"path":"motd.txt","content":"Hello Rust MCM!"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 6. Create & list backup
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/servers/{srv_id}/backup"))
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        // 7. Valid mcm_session_http + mcm_csrf_http succeed even when stale mcm_session/mcm_csrf are also sent
        let shadowed_cookies = format!(
            "mcm_session=stale_invalid; {session_cookie}; mcm_csrf=stale_csrf; {csrf_cookie}"
        );
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/auth/me")
                    .header(header::COOKIE, &shadowed_cookies)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/servers/{srv_id}/files/content"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &shadowed_cookies)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        r#"{"path":"motd.txt","content":"Updated!"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 8. Permission catalog includes roles, permissions, and servers
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/permissions")
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let catalog: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(catalog["roles"].as_array().is_some_and(|r| !r.is_empty()));
        assert!(
            catalog["permissions"]
                .as_array()
                .is_some_and(|p| !p.is_empty())
        );
        assert_eq!(catalog["servers"].as_array().map(|s| s.len()), Some(1));

        // 9. Create & update user with nested access object
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/users")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(format!(
                        r#"{{"email":"op@example.com","password":"password123","access":{{"role":"operator","permissions":[],"all_servers":false,"server_ids":["{srv_id}"],"disabled":false}}}}"#
                    )))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let created_user: Value = serde_json::from_slice(&bytes).unwrap();
        let created_user_id = created_user["id"].as_str().unwrap().to_string();
        assert_eq!(created_user["role"], "operator");
        assert_eq!(created_user["all_servers"], false);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri(format!("/api/users/{created_user_id}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        r#"{"access":{"role":"viewer","permissions":[],"all_servers":true,"server_ids":[],"disabled":true}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let updated_user: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(updated_user["role"], "viewer");
        assert_eq!(updated_user["disabled"], true);

        // 10. Modpack endpoints: GET (none), multipart inspect, multipart install, GET (installed), DELETE
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/servers/{srv_id}/modpack"))
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let mp: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(mp["installed"], false);

        // Build a tiny .mrpack zip in temp dir
        let pack_zip = tmp.path().join("sample.mrpack");
        let zip_script = r#"
import json, sys, zipfile
idx = {
    "formatVersion": 1,
    "game": "minecraft",
    "versionId": "2.0.0",
    "name": "Sample Pack",
    "dependencies": {"minecraft": "1.21.4", "fabric-loader": "0.16.10"},
    "files": []
}
with zipfile.ZipFile(sys.argv[1], 'w') as zf:
    zf.writestr('modrinth.index.json', json.dumps(idx))
    zf.writestr('overrides/config/sample.txt', 'hello modpack')
"#;
        assert!(
            std::process::Command::new("python3")
                .arg("-c")
                .arg(zip_script)
                .arg(&pack_zip)
                .status()
                .unwrap()
                .success()
        );
        let zip_bytes = std::fs::read(&pack_zip).unwrap();

        let boundary = "----mcmtestboundary";
        let mut mp_body = Vec::new();
        mp_body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"auto_configure_server\"\r\n\r\nfalse\r\n"
            )
            .as_bytes(),
        );
        mp_body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"sample.mrpack\"\r\nContent-Type: application/zip\r\n\r\n"
            )
            .as_bytes(),
        );
        mp_body.extend_from_slice(&zip_bytes);
        mp_body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/modpack/inspect")
                    .header(
                        header::CONTENT_TYPE,
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(mp_body.clone()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let manifest: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(manifest["format"], "modrinth");
        assert_eq!(manifest["name"], "Sample Pack");

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/servers/{srv_id}/modpack/install"))
                    .header(
                        header::CONTENT_TYPE,
                        format!("multipart/form-data; boundary={boundary}"),
                    )
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(mp_body))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let installed: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(installed["name"], "Sample Pack");
        assert_eq!(installed["version"], "2.0.0");

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/servers/{srv_id}/modpack"))
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let mp: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(mp["installed"], true);
        assert_eq!(mp["modpack"]["name"], "Sample Pack");

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("DELETE")
                    .uri(format!("/api/servers/{srv_id}/modpack"))
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 11. Settings persistence & DNS endpoints (/api/settings, /api/dns, /api/dns/test, /api/servers/{id}/dns)
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/settings")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        r#"{"settings":{"dns_provider":"cloudflare","dns_domain":"mc.example.com","dns_publish":"false"}}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/settings")
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let settings_val: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(settings_val["settings"]["dns_domain"], "mc.example.com");

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/dns")
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let dns_val: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(dns_val["records"], serde_json::json!([]));
        assert_eq!(dns_val["config"]["domain"], "mc.example.com");

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/dns/test")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(r#"{"provider":"cloudflare"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let test_val: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(test_val["ok"], false);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/servers/{srv_id}/dns"))
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let srv_dns: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(srv_dns["server_id"], srv_id);
        assert_eq!(srv_dns["domain"], "mc.example.com");

        // 12. TOTP 2FA, Schedules (PUT/PATCH), Worlds (POST/PUT/activate/export),
        //     Server (copy/export), Discord settings, Updates, Panel update
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/api/auth/totp")
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let val: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(val["totp_enabled"], false);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/servers/{srv_id}/schedules"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        r#"{"name":"Nightly","action":"restart","command":"","cron":"0 4 * * *","timezone":"UTC","enabled":true}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let sched: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        let sched_id = sched["id"].as_str().unwrap().to_string();

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri(format!("/api/servers/{srv_id}/schedules/{sched_id}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(r#"{"enabled":false}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let sched_patched: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(sched_patched["enabled"], false);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/servers/{srv_id}/worlds"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        r#"{"name":"creative","seed":"12345","level_type":"minecraft:flat","generate_structures":false}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/servers/{srv_id}/copy"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(r#"{"name":"survival-copy"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/servers/{srv_id}/export"))
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/servers/{srv_id}/files/download-zip"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(r#"{"paths":["motd.txt"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some("application/zip")
        );
        assert_eq!(
            resp.headers()
                .get(header::CONTENT_DISPOSITION)
                .and_then(|v| v.to_str().ok()),
            Some("attachment; filename=\"motd.txt.zip\"")
        );
        let zip_bytes = axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        assert!(zip_bytes.starts_with(b"PK\x03\x04"));
        assert!(
            !tmp.path()
                .join("servers")
                .join(&srv_id)
                .join("motd.txt.zip")
                .exists(),
            "download-zip must not write archive inside server directory"
        );

        let bad_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/servers/{srv_id}/files/download-zip"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(r#"{"paths":["../mcm.db"]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);

        let empty_resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/servers/{srv_id}/files/download-zip"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(r#"{"paths":[]}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(empty_resp.status(), StatusCode::BAD_REQUEST);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri("/api/notifications/discord")
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        r#"{"enabled":false,"events":["server_started"]}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/updates/check")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/panel/update/check")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        // 13. Updating server port via PATCH syncs server.properties, and editing server-port in properties syncs host_port
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/servers/{srv_id}/properties"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        r#"{"content":"motd=Test Server\nserver-port=25565\nquery.port=25565\n"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PATCH")
                    .uri(format!("/api/servers/{srv_id}"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(r#"{"host_port":25568}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let updated_srv: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(updated_srv["host_port"], 25568);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/servers/{srv_id}/properties"))
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let props_after_patch: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(props_after_patch["properties"]["server-port"], "25568");
        assert_eq!(props_after_patch["properties"]["query.port"], "25568");

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("PUT")
                    .uri(format!("/api/servers/{srv_id}/properties"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        r#"{"content":"motd=Test Server\nserver-port=25569\n"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/servers/{srv_id}"))
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let srv_after_props: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(srv_after_props["host_port"], 25569);

        // 14. GET /api/servers/{id}/install returns the server's real version instead of null
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/servers/{srv_id}/install"))
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let install_info: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(install_info["version"], "1.21.4");
        assert_eq!(install_info["installed"], true);

        // 15. Backups & file archive record real progress snapshots in ProgressHub
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/servers/{srv_id}/backup"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(r#"{"name":"progress-check"}"#))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/servers/{srv_id}/backups/progress"))
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let backup_prog: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(backup_prog["active"], false);
        assert_eq!(backup_prog["progress"]["operation"], "backup");
        assert_eq!(backup_prog["progress"]["stage"], "completed");
        assert_eq!(backup_prog["progress"]["percent"], 100);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri(format!("/api/servers/{srv_id}/files/archive"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .header(header::COOKIE, &cookie_hdr)
                    .header("X-CSRF-Token", &csrf_token)
                    .body(Body::from(
                        r#"{"sources":["server.properties"],"dir":"","name":"props.zip"}"#,
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);

        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/servers/{srv_id}/tasks/progress"))
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let task_prog: Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), usize::MAX)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(task_prog["active"], false);
        assert_eq!(task_prog["progress"]["operation"], "archive");
        assert_eq!(task_prog["progress"]["stage"], "completed");
        assert_eq!(task_prog["progress"]["percent"], 100.0);

        // 16. Single-file download streams bytes with Content-Length and safe Content-Disposition
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/servers/{srv_id}/files/download?path=server.properties"))
                    .header(header::COOKIE, &cookie_hdr)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let cd = resp
            .headers()
            .get(header::CONTENT_DISPOSITION)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();
        assert!(cd.contains("server.properties"), "unexpected Content-Disposition: {cd}");
        assert!(resp.headers().get(header::CONTENT_LENGTH).is_some());
        let dl_bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        assert!(String::from_utf8_lossy(&dl_bytes).contains("server-port=25569"));

        // 17. TOTP 2FA end-to-end enroll, confirm, login enforcement, and disable
        {
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/auth/totp/enroll")
                        .header(header::COOKIE, &cookie_hdr)
                        .header("X-CSRF-Token", &csrf_token)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
            let enroll: Value = serde_json::from_slice(
                &axum::body::to_bytes(resp.into_body(), usize::MAX)
                    .await
                    .unwrap(),
            )
            .unwrap();
            let secret = enroll["secret"].as_str().unwrap().to_string();
            let code = crate::auth::current_totp_code(&secret).unwrap();

            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/auth/totp/enroll/confirm")
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::COOKIE, &cookie_hdr)
                        .header("X-CSRF-Token", &csrf_token)
                        .body(Body::from(serde_json::json!({ "code": code }).to_string()))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);

            // Password-only login must now fail with totp_required
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            r#"{"email":"admin@example.com","password":"password123"}"#,
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
            let err_val: Value = serde_json::from_slice(
                &axum::body::to_bytes(resp.into_body(), usize::MAX)
                    .await
                    .unwrap(),
            )
            .unwrap();
            assert_eq!(err_val["error"]["code"], "totp_required");

            // Login with valid 6-digit TOTP code succeeds
            let valid_code = crate::auth::current_totp_code(&secret).unwrap();
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/auth/login")
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            serde_json::json!({
                                "email": "admin@example.com",
                                "password": "password123",
                                "totp_code": valid_code,
                            })
                            .to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);

            // Disable 2FA
            let disable_code = crate::auth::current_totp_code(&secret).unwrap();
            let resp = app
                .clone()
                .oneshot(
                    Request::builder()
                        .method("POST")
                        .uri("/api/auth/totp/disable")
                        .header(header::CONTENT_TYPE, "application/json")
                        .header(header::COOKIE, &cookie_hdr)
                        .header("X-CSRF-Token", &csrf_token)
                        .body(Body::from(
                            serde_json::json!({ "code": disable_code }).to_string(),
                        ))
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(resp.status(), StatusCode::OK);
        }
    }
}

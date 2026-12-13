use crate::{
    assets, auth, backups, datapacks, dns, files, modpacks, nbt, performance, players, progress,
    properties, schedules, servers, system, worlds,
};
use axum::{
    Router,
    extract::DefaultBodyLimit,
    middleware,
    routing::{delete, get, post, put},
};

#[derive(Clone)]
pub struct AppState {
    pub auth: auth::AuthStore,
    pub servers: servers::ServerStore,
}

impl axum::extract::FromRef<AppState> for auth::AuthStore {
    fn from_ref(s: &AppState) -> Self {
        s.auth.clone()
    }
}

impl axum::extract::FromRef<AppState> for servers::ServerStore {
    fn from_ref(s: &AppState) -> Self {
        s.servers.clone()
    }
}

pub fn build_router(state: AppState) -> Router {
    let auth_state = state.auth.clone();
    Router::new()
        // Auth & Onboarding
        .route("/api/auth/csrf", get(auth::handle_csrf))
        .route(
            "/api/onboarding/status",
            get(auth::handle_onboarding_status),
        )
        .route("/api/onboarding", post(auth::handle_onboarding))
        .route("/api/auth/login", post(auth::handle_login))
        .route("/api/auth/login/methods", post(auth::handle_login_methods))
        .route("/api/auth/logout", post(auth::handle_logout))
        .route("/api/auth/link", get(auth::handle_link_status))
        .route("/api/auth/sso/ticket", post(auth::handle_sso_ticket))
        .route("/api/auth/sso/exchange", post(auth::handle_sso_exchange))
        .route("/api/auth/me", get(auth::handle_me))
        .route("/api/auth/permissions", get(auth::handle_permissions))
        .route("/api/permissions", get(auth::handle_permissions))
        .route("/api/auth/totp", get(auth::handle_totp_status))
        .route("/api/auth/totp/enroll", post(auth::handle_totp_enroll))
        .route(
            "/api/auth/totp/enroll/confirm",
            post(auth::handle_totp_confirm),
        )
        .route("/api/auth/totp/disable", post(auth::handle_totp_disable))
        .route(
            "/api/auth/totp/passwordless",
            post(auth::handle_totp_passwordless),
        )
        // Users
        .route(
            "/api/users",
            get(auth::handle_list_users).post(auth::handle_create_user),
        )
        .route(
            "/api/users/{id}",
            delete(auth::handle_delete_user).patch(auth::handle_update_user),
        )
        // Servers
        .route(
            "/api/servers",
            get(servers::handle_list_servers).post(servers::handle_create_server),
        )
        .route(
            "/api/servers/create-progress/{id}",
            get(servers::handle_create_progress),
        )
        .route(
            "/api/servers/import",
            post(servers::handle_import_server)
                .layer(DefaultBodyLimit::max(2 * 1024 * 1024 * 1024)),
        )
        .route(
            "/api/servers/{id}",
            get(servers::handle_get_server)
                .patch(servers::handle_update_server)
                .delete(servers::handle_delete_server),
        )
        .route(
            "/api/servers/{id}/copy",
            post(servers::handle_copy_server),
        )
        .route(
            "/api/servers/{id}/export",
            get(servers::handle_export_server),
        )
        .route(
            "/api/servers/{id}/start",
            post(servers::handle_start_server),
        )
        .route("/api/servers/{id}/stop", post(servers::handle_stop_server))
        .route("/api/servers/{id}/kill", post(servers::handle_kill_server))
        .route(
            "/api/servers/{id}/restart",
            post(servers::handle_restart_server),
        )
        .route(
            "/api/servers/{id}/recreate",
            post(servers::handle_recreate_server),
        )
        .route(
            "/api/servers/{id}/status",
            get(servers::handle_server_status),
        )
        .route("/api/servers/{id}/stats", get(servers::handle_server_stats))
        .route("/api/servers/{id}/logs", get(servers::handle_server_logs))
        .route(
            "/api/servers/{id}/logs/content",
            get(servers::handle_server_log_content),
        )
        .route(
            "/api/servers/{id}/console",
            get(servers::handle_console_sse),
        )
        .route(
            "/api/servers/{id}/console/ws",
            get(servers::handle_console_ws),
        )
        .route(
            "/api/servers/{id}/console/command",
            post(servers::handle_console_command),
        )
        // Files
        .route(
            "/api/servers/{id}/files",
            get(files::handle_list_files).delete(files::handle_delete_file),
        )
        .route(
            "/api/servers/{id}/files/content",
            get(files::handle_read_file).put(files::handle_write_file),
        )
        .route(
            "/api/servers/{id}/files/nbt",
            get(nbt::handle_read_nbt).put(nbt::handle_write_nbt),
        )
        .route("/api/servers/{id}/files/mkdir", post(files::handle_mkdir))
        .route(
            "/api/servers/{id}/files/rename",
            post(files::handle_rename_file),
        )
        .route(
            "/api/servers/{id}/files/download",
            get(files::handle_download_file),
        )
        .route(
            "/api/servers/{id}/files/download-zip",
            post(files::handle_download_zip),
        )
        .route(
            "/api/servers/{id}/files/upload",
            post(files::handle_upload_file).layer(DefaultBodyLimit::max(2 * 1024 * 1024 * 1024)),
        )
        .route(
            "/api/servers/{id}/files/from_url",
            post(files::handle_download_from_url),
        )
        .route(
            "/api/servers/{id}/files/copy",
            post(files::handle_copy_files),
        )
        .route(
            "/api/servers/{id}/files/move",
            post(files::handle_move_files),
        )
        .route(
            "/api/servers/{id}/files/archive",
            post(files::handle_archive_files),
        )
        .route(
            "/api/servers/{id}/files/unzip",
            post(files::handle_unzip_file),
        )
        // Properties
        .route(
            "/api/servers/{id}/properties",
            get(properties::handle_get_properties).put(properties::handle_put_properties),
        )
        // Players (Live, Data, Commands, Ops & Whitelist)
        .route(
            "/api/servers/{id}/players",
            get(players::handle_list_players),
        )
        .route(
            "/api/servers/{id}/players/data",
            get(players::handle_list_player_data),
        )
        .route(
            "/api/servers/{id}/players/{name}/command",
            post(players::handle_player_command),
        )
        .route(
            "/api/servers/{id}/ops",
            get(players::handle_list_ops).post(players::handle_add_op),
        )
        .route(
            "/api/servers/{id}/ops/{name}",
            delete(players::handle_remove_op),
        )
        .route(
            "/api/servers/{id}/whitelist",
            get(players::handle_list_whitelist).post(players::handle_add_whitelist),
        )
        .route(
            "/api/servers/{id}/whitelist/{name}",
            delete(players::handle_remove_whitelist),
        )
        // Worlds
        .route(
            "/api/servers/{id}/worlds",
            get(worlds::handle_list_worlds).post(worlds::handle_create_world),
        )
        .route(
            "/api/servers/{id}/worlds/import",
            post(worlds::handle_import_world).layer(DefaultBodyLimit::max(2 * 1024 * 1024 * 1024)),
        )
        .route(
            "/api/servers/{id}/worlds/{name}",
            put(worlds::handle_update_world).delete(worlds::handle_delete_world),
        )
        .route(
            "/api/servers/{id}/worlds/{name}/activate",
            post(worlds::handle_activate_world),
        )
        .route(
            "/api/servers/{id}/worlds/{name}/export",
            get(worlds::handle_export_world),
        )
        .route(
            "/api/servers/{id}/worlds/{name}/regions",
            get(worlds::handle_world_regions),
        )
        .route(
            "/api/servers/{id}/worlds/{name}/chunks",
            get(worlds::handle_world_chunks),
        )
        .route(
            "/api/servers/{id}/worlds/{name}/chunks/reset",
            post(worlds::handle_world_chunks_reset),
        )
        // Datapacks
        .route(
            "/api/servers/{id}/datapacks",
            get(datapacks::handle_list_datapacks),
        )
        .route(
            "/api/servers/{id}/datapacks/download",
            post(datapacks::handle_download_datapack),
        )
        .route(
            "/api/servers/{id}/datapacks/toggle",
            post(datapacks::handle_toggle_datapack),
        )
        .route(
            "/api/servers/{id}/datapacks/{file}",
            delete(datapacks::handle_delete_datapack),
        )
        // Backups
        .route(
            "/api/servers/{id}/backups",
            get(backups::handle_list_backups),
        )
        .route(
            "/api/servers/{id}/backup",
            post(backups::handle_create_backup),
        )
        .route(
            "/api/servers/{id}/restore/{backupId}",
            post(backups::handle_restore_backup),
        )
        .route(
            "/api/servers/{id}/backups/{backupId}/download",
            get(backups::handle_download_backup),
        )
        .route(
            "/api/servers/{id}/backups/upload",
            post(backups::handle_upload_backup)
                .layer(DefaultBodyLimit::max(2 * 1024 * 1024 * 1024)),
        )
        .route(
            "/api/servers/{id}/backups/trash/empty",
            post(backups::handle_empty_trash),
        )
        .route(
            "/api/backups/{backupId}",
            delete(backups::handle_delete_backup),
        )
        .route(
            "/api/backups/{backupId}/download",
            get(backups::handle_download_backup_by_id),
        )
        .route(
            "/api/backups/{backupId}/protect",
            post(backups::handle_protect_backup).patch(backups::handle_protect_backup),
        )
        .route(
            "/api/backups/{backupId}/recover",
            post(backups::handle_recover_backup),
        )
        .route(
            "/api/backups/{backupId}/purge",
            post(backups::handle_purge_backup).delete(backups::handle_purge_backup),
        )
        // Schedules
        .route(
            "/api/servers/{id}/schedules",
            get(schedules::handle_list_schedules).post(schedules::handle_create_schedule),
        )
        .route(
            "/api/servers/{id}/schedules/{taskId}",
            put(schedules::handle_update_schedule)
                .patch(schedules::handle_patch_schedule)
                .delete(schedules::handle_delete_schedule),
        )
        // System & Settings & Ports & Jars
        .route("/api/runtime/status", get(system::handle_runtime_status))
        .route("/api/system/capacity", get(system::handle_system_capacity))
        .route(
            "/api/system/java-versions",
            get(system::handle_java_versions),
        )
        .route("/api/jars/software", get(system::handle_list_software))
        .route(
            "/api/jars/{software}/versions",
            get(system::handle_jar_versions),
        )
        .route(
            "/api/jars/{software}/versions/{version}/builds",
            get(system::handle_jar_builds),
        )
        .route("/api/ports/available", get(system::handle_available_ports))
        .route("/api/ports/check", get(system::handle_check_port))
        .route(
            "/api/ports/reservations",
            get(system::handle_list_port_reservations).post(system::handle_create_port_reservation),
        )
        .route(
            "/api/ports/reservations/{id}",
            delete(system::handle_delete_port_reservation),
        )
        .route(
            "/api/settings",
            get(system::handle_get_settings).put(system::handle_put_settings),
        )
        .route("/api/updates", get(system::handle_get_updates))
        .route(
            "/api/panel/update",
            get(system::handle_panel_update_status).post(system::handle_panel_update_status),
        )
        .route(
            "/api/notifications/discord",
            get(system::handle_get_discord_settings).put(system::handle_put_discord_settings),
        )
        .route(
            "/api/notifications/discord/test",
            post(system::handle_test_discord_webhook),
        )
        .route("/api/dns", get(dns::handle_list_dns))
        .route("/api/dns/test", post(dns::handle_test_dns))
        .route(
            "/api/curseforge/settings",
            get(system::handle_get_curseforge_settings)
                .put(system::handle_put_curseforge_settings)
                .delete(system::handle_delete_curseforge_settings),
        )
        .route(
            "/api/curseforge/{*path}",
            get(system::handle_curseforge_proxy).post(system::handle_curseforge_proxy),
        )
        .route("/api/proxy", get(system::handle_api_proxy))
        .route(
            "/api/servers/{id}/mods",
            get(system::handle_list_mods)
                .post(system::handle_upload_mod)
                .layer(DefaultBodyLimit::max(256 * 1024 * 1024)),
        )
        .route(
            "/api/servers/{id}/mods/download",
            post(system::handle_download_mod),
        )
        .route(
            "/api/servers/{id}/mods/upgrade-check",
            get(system::handle_mods_upgrade_check),
        )
        .route(
            "/api/servers/{id}/mods/upgrade-apply",
            post(system::handle_mods_batch_update),
        )
        .route(
            "/api/servers/{id}/mods/batch-update",
            post(system::handle_mods_batch_update),
        )
        .route(
            "/api/servers/{id}/mods/{name}",
            delete(system::handle_delete_mod).patch(system::handle_toggle_mod),
        )
        .route(
            "/api/servers/{id}/mods/{name}/versions",
            get(system::handle_mod_versions),
        )
        .route(
            "/api/servers/{id}/mods/{name}/update",
            post(system::handle_update_mod),
        )
        .route(
            "/api/servers/{id}/install",
            get(servers::handle_get_install).post(servers::handle_install_server),
        )
        .route(
            "/api/servers/{id}/tasks/progress",
            get(progress::handle_get_task_progress),
        )
        .route(
            "/api/servers/{id}/backups/progress",
            get(progress::handle_get_backup_progress),
        )
        .route(
            "/api/servers/{id}/backups/trash",
            get(|| async { axum::Json(serde_json::json!({ "backups": [] })) })
                .delete(backups::handle_empty_trash),
        )
        .route(
            "/api/servers/{id}/backups/retention",
            get(|| async {
                axum::Json(serde_json::json!({
                    "policy": { "keep_count": 10, "max_age_days": 30, "trash_retention_days": 7 },
                    "to_trash": [],
                    "to_purge": [],
                    "trash_bytes": 0,
                    "purge_bytes": 0
                }))
            })
            .put(
                |axum::Json(policy): axum::Json<serde_json::Value>| async move {
                    axum::Json(serde_json::json!({
                        "policy": policy,
                        "to_trash": [],
                        "to_purge": [],
                        "trash_bytes": 0,
                        "purge_bytes": 0
                    }))
                },
            ),
        )
        .route(
            "/api/servers/{id}/backups/cleanup",
            post(|| async { axum::Json(serde_json::json!({ "trashed": 0, "purged": 0 })) }),
        )
        .route(
            "/api/modpack/inspect",
            post(modpacks::handle_inspect_modpack_global)
                .layer(DefaultBodyLimit::max(512 * 1024 * 1024)),
        )
        .route(
            "/api/servers/{id}/modpack",
            get(modpacks::handle_get_modpack).delete(modpacks::handle_uninstall_modpack),
        )
        .route(
            "/api/servers/{id}/modpack/inspect",
            post(modpacks::handle_inspect_modpack_server)
                .layer(DefaultBodyLimit::max(512 * 1024 * 1024)),
        )
        .route(
            "/api/servers/{id}/modpack/install",
            post(modpacks::handle_install_modpack).layer(DefaultBodyLimit::max(512 * 1024 * 1024)),
        )
        .route(
            "/api/servers/{id}/mods/updates",
            get(|| async {
                axum::Json(serde_json::json!({
                    "updates": {},
                    "last_checked": chrono::Utc::now().to_rfc3339()
                }))
            }),
        )
        .route(
            "/api/servers/{id}/mods/updates/check",
            post(|| async {
                axum::Json(serde_json::json!({
                    "updates": {},
                    "last_checked": chrono::Utc::now().to_rfc3339()
                }))
            }),
        )
        .route(
            "/api/updates/check",
            get(system::handle_check_updates).post(system::handle_check_updates),
        )
        .route(
            "/api/panel/update/check",
            get(system::handle_panel_update_status).post(system::handle_panel_update_status),
        )
        .route(
            "/api/updates/settings",
            get(system::handle_get_updates).put(system::handle_put_updates_settings),
        )
        .route(
            "/api/servers/{id}/performance",
            get(performance::handle_get_performance),
        )
        .route(
            "/api/servers/{id}/performance/settings",
            get(performance::handle_get_performance_settings)
                .put(performance::handle_put_performance_settings),
        )
        .route(
            "/api/servers/{id}/performance/spark",
            post(performance::handle_capture_spark),
        )
        .route(
            "/api/servers/{id}/dns",
            get(dns::handle_get_server_dns)
                .post(dns::handle_publish_server_dns)
                .delete(dns::handle_remove_server_dns),
        )
        .route(
            "/api/servers/{id}/tasks/events",
            get(progress::handle_task_events),
        )
        .route(
            "/api/servers/{id}/tasks/cancel",
            post(progress::handle_cancel_task),
        )
        .route(
            "/api/servers/{id}/backups/events",
            get(progress::handle_backup_events),
        )
        .route(
            "/api/servers/{id}/backups/cancel",
            post(progress::handle_cancel_backup),
        )
        // Middleware & SPA fallback
        .layer(middleware::from_fn_with_state(
            auth_state,
            auth::auth_middleware,
        ))
        .fallback(assets::spa_handler)
        .with_state(state)
}

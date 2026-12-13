use crate::auth::User;
use crate::error::ApiError;
use crate::files::safe_resolve;
use crate::jars::{JarProgressFn, JarProgressUpdate, download_server_jar_with_build};
use crate::progress::{TaskGuard, TaskProgress, run_python_script_with_progress};
use crate::servers::{ServerStore, UpdateServerInput, check_server_perm};
use crate::system::load_curseforge_key;
use axum::{
    Extension, Json,
    extract::{FromRequest, Multipart, Path, Request, State},
    http::{StatusCode, header},
    response::IntoResponse,
};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path as StdPath, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use uuid::Uuid;

const MODPACK_META_FILE: &str = ".mcm_modpack.json";
const MAX_CONCURRENT_DOWNLOADS: usize = 6;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ModpackFormat {
    Modrinth,
    CurseForge,
    Generic,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModpackManifest {
    pub format: ModpackFormat,
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub minecraft_version: String,
    pub loader: String,
    pub loader_version: String,
    pub total_files: usize,
    pub server_files: usize,
    pub client_only_files: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_required_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledModpack {
    pub name: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub format: ModpackFormat,
    pub minecraft_version: String,
    pub loader: String,
    pub loader_version: String,
    pub installed_at: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    #[serde(default)]
    pub installed_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub user_required_files: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_url: Option<String>,
    #[serde(default)]
    pub created_with_modpack: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct InstallModpackOpts {
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub project_id: Option<String>,
    #[serde(default)]
    pub project_slug: Option<String>,
    #[serde(default)]
    pub version_id: Option<String>,
    #[serde(default)]
    pub auto_configure_server: bool,
    #[serde(default)]
    pub created_with_modpack: bool,
}

#[derive(Debug, Deserialize)]
struct InspectUrlReq {
    url: String,
}

#[derive(Debug, Deserialize)]
struct ModrinthIndex {
    #[serde(default, rename = "versionId")]
    version_id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    summary: String,
    #[serde(default)]
    files: Vec<ModrinthIndexFile>,
    #[serde(default)]
    dependencies: HashMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ModrinthIndexFile {
    path: String,
    #[serde(default)]
    env: ModrinthFileEnv,
    #[serde(default)]
    downloads: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ModrinthFileEnv {
    #[serde(default)]
    server: String,
}

#[derive(Debug, Deserialize)]
struct CurseForgeManifest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    overrides: String,
    #[serde(default)]
    minecraft: CurseForgeMinecraft,
    #[serde(default)]
    files: Vec<CurseForgeManifestFile>,
}

#[derive(Debug, Default, Deserialize)]
struct CurseForgeMinecraft {
    #[serde(default)]
    version: String,
    #[serde(default, rename = "modLoaders")]
    mod_loaders: Vec<CurseForgeModLoader>,
}

#[derive(Debug, Deserialize)]
struct CurseForgeModLoader {
    #[serde(default)]
    id: String,
}

#[derive(Debug, Clone, Deserialize)]
struct CurseForgeManifestFile {
    #[serde(rename = "projectID")]
    project_id: i64,
    #[serde(rename = "fileID")]
    file_id: i64,
    #[serde(default = "default_true")]
    required: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug)]
struct ParsedArchive {
    manifest: ModpackManifest,
    modrinth: Option<ModrinthIndex>,
    curseforge: Option<CurseForgeManifest>,
}

fn recommend_java_version(mc_version: &str) -> i64 {
    let clean = mc_version.trim().trim_start_matches(['v', 'V']);
    if clean.starts_with("25w") || clean.starts_with("26w") {
        return 25;
    }
    let parts: Vec<u32> = clean
        .split(['.', '-', '_'])
        .take(3)
        .filter_map(|p| p.parse::<u32>().ok())
        .collect();
    if let Some(&major) = parts.first() {
        if major >= 25 {
            return 25;
        }
        if major == 1
            && let Some(&minor) = parts.get(1)
        {
            let patch = parts.get(2).copied().unwrap_or(0);
            if minor >= 22 {
                return 25;
            }
            if minor >= 21 || (minor == 20 && patch >= 5) {
                return 21;
            }
            if minor >= 17 {
                return 17;
            }
            if minor > 0 && minor <= 16 {
                return 8;
            }
        }
    }
    21
}

fn read_installed_modpack(server_dir: &StdPath) -> Result<Option<InstalledModpack>, ApiError> {
    let path = server_dir.join(MODPACK_META_FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| ApiError::internal(format!("read modpack metadata: {e}")))?;
    let parsed: InstalledModpack = serde_json::from_str(&raw)
        .map_err(|e| ApiError::internal(format!("parse modpack metadata: {e}")))?;
    Ok(Some(parsed))
}

fn write_installed_modpack(
    server_dir: &StdPath,
    installed: &InstalledModpack,
) -> Result<(), ApiError> {
    let path = server_dir.join(MODPACK_META_FILE);
    let data = serde_json::to_string_pretty(installed)
        .map_err(|e| ApiError::internal(format!("serialize modpack metadata: {e}")))?;
    std::fs::write(&path, data)
        .map_err(|e| ApiError::internal(format!("write modpack metadata: {e}")))?;
    Ok(())
}

fn has_server_runtime(server_dir: &StdPath) -> bool {
    if server_dir.join("server.jar").is_file() {
        return true;
    }
    let libs = server_dir.join("libraries");
    if libs.is_dir() {
        for base in [
            libs.join("net/minecraftforge/forge"),
            libs.join("net/neoforged/neoforge"),
        ] {
            if let Ok(rd) = std::fs::read_dir(base) {
                for entry in rd.flatten() {
                    if entry.path().join("unix_args.txt").is_file() {
                        return true;
                    }
                }
            }
        }
    }
    false
}

fn inspect_archive_sync(
    archive_path: &StdPath,
    fallback_name: Option<&str>,
) -> Result<ParsedArchive, ApiError> {
    let script = r#"
import json, sys, zipfile
arch = sys.argv[1]
try:
    with zipfile.ZipFile(arch, 'r') as zf:
        names = []
        modrinth = None
        curseforge = None
        file_count = 0
        for info in zf.infolist():
            name = info.filename.replace('\\', '/')
            if name.startswith('/') or '..' in name.split('/'):
                raise ValueError('unsafe path in archive')
            names.append(name)
            if not info.is_dir():
                file_count += 1
            if name == 'modrinth.index.json':
                modrinth = zf.read(info).decode('utf-8')
            elif name == 'manifest.json':
                curseforge = zf.read(info).decode('utf-8')
        print(json.dumps({
            'file_count': file_count,
            'modrinth': modrinth,
            'curseforge': curseforge,
        }))
except zipfile.BadZipFile:
    sys.stderr.write('invalid or unsupported modpack archive')
    sys.exit(2)
"#;

    let out = std::process::Command::new("python3")
        .arg("-c")
        .arg(script)
        .arg(archive_path)
        .output()
        .map_err(|e| ApiError::internal(format!("inspect modpack archive: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_modpack",
            if stderr.is_empty() {
                "invalid or unsupported modpack archive".to_string()
            } else {
                stderr
            },
        ));
    }

    let summary: serde_json::Value = serde_json::from_slice(&out.stdout)
        .map_err(|e| ApiError::internal(format!("parse archive inspection output: {e}")))?;

    if let Some(mr_raw) = summary.get("modrinth").and_then(|v| v.as_str()) {
        let idx: ModrinthIndex = serde_json::from_str(mr_raw).map_err(|e| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_modpack",
                format!("invalid modrinth.index.json: {e}"),
            )
        })?;
        let manifest = manifest_from_modrinth(&idx, fallback_name);
        return Ok(ParsedArchive {
            manifest,
            modrinth: Some(idx),
            curseforge: None,
        });
    }

    if let Some(cf_raw) = summary.get("curseforge").and_then(|v| v.as_str())
        && let Ok(cf) = serde_json::from_str::<CurseForgeManifest>(cf_raw)
        && (!cf.minecraft.version.is_empty() || !cf.files.is_empty())
    {
        let manifest = manifest_from_curseforge(&cf, fallback_name);
        return Ok(ParsedArchive {
            manifest,
            modrinth: None,
            curseforge: Some(cf),
        });
    }

    let file_count = summary
        .get("file_count")
        .and_then(|v| v.as_u64())
        .unwrap_or(0) as usize;
    let name = fallback_name
        .and_then(|n| StdPath::new(n).file_stem().and_then(|s| s.to_str()))
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Modpack")
        .to_string();
    Ok(ParsedArchive {
        manifest: ModpackManifest {
            format: ModpackFormat::Generic,
            name,
            version: "1.0".to_string(),
            summary: None,
            author: None,
            minecraft_version: String::new(),
            loader: String::new(),
            loader_version: String::new(),
            total_files: file_count,
            server_files: file_count,
            client_only_files: 0,
            user_required_files: Vec::new(),
            icon_url: None,
        },
        modrinth: None,
        curseforge: None,
    })
}

fn manifest_from_modrinth(idx: &ModrinthIndex, fallback_name: Option<&str>) -> ModpackManifest {
    let mc_version = idx
        .dependencies
        .get("minecraft")
        .cloned()
        .unwrap_or_default();
    let (loader, loader_version) = if let Some(v) = idx.dependencies.get("fabric-loader") {
        ("fabric".to_string(), v.clone())
    } else if let Some(v) = idx.dependencies.get("quilt-loader") {
        ("quilt".to_string(), v.clone())
    } else if let Some(v) = idx.dependencies.get("neoforge") {
        ("neoforge".to_string(), v.clone())
    } else if let Some(v) = idx.dependencies.get("forge") {
        ("forge".to_string(), v.clone())
    } else {
        (String::new(), String::new())
    };

    let mut server_files = 0usize;
    let mut client_only_files = 0usize;
    let mut user_required_files = Vec::new();
    for f in &idx.files {
        if f.env.server.eq_ignore_ascii_case("unsupported") {
            client_only_files += 1;
            continue;
        }
        server_files += 1;
        if f.downloads.is_empty() {
            user_required_files.push(f.path.clone());
        }
    }

    let name = if !idx.name.trim().is_empty() {
        idx.name.trim().to_string()
    } else {
        fallback_name
            .and_then(|n| StdPath::new(n).file_stem().and_then(|s| s.to_str()))
            .unwrap_or("Modpack")
            .to_string()
    };

    ModpackManifest {
        format: ModpackFormat::Modrinth,
        name,
        version: idx.version_id.clone(),
        summary: (!idx.summary.trim().is_empty()).then(|| idx.summary.clone()),
        author: None,
        minecraft_version: mc_version,
        loader,
        loader_version,
        total_files: idx.files.len(),
        server_files,
        client_only_files,
        user_required_files,
        icon_url: None,
    }
}

fn manifest_from_curseforge(
    man: &CurseForgeManifest,
    fallback_name: Option<&str>,
) -> ModpackManifest {
    let mut loader = "forge".to_string();
    let mut loader_version = String::new();
    for ml in &man.minecraft.mod_loaders {
        let lower = ml.id.to_lowercase();
        if let Some(v) = lower.strip_prefix("fabric-") {
            loader = "fabric".to_string();
            loader_version = v.to_string();
            break;
        } else if let Some(v) = lower.strip_prefix("neoforge-") {
            loader = "neoforge".to_string();
            loader_version = v.to_string();
            break;
        } else if let Some(v) = lower.strip_prefix("forge-") {
            loader = "forge".to_string();
            loader_version = v.to_string();
            break;
        } else if let Some(v) = lower.strip_prefix("quilt-") {
            loader = "quilt".to_string();
            loader_version = v.to_string();
            break;
        }
    }

    let name = if !man.name.trim().is_empty() {
        man.name.trim().to_string()
    } else {
        fallback_name
            .and_then(|n| StdPath::new(n).file_stem().and_then(|s| s.to_str()))
            .unwrap_or("Modpack")
            .to_string()
    };

    ModpackManifest {
        format: ModpackFormat::CurseForge,
        name,
        version: man.version.clone(),
        summary: None,
        author: (!man.author.trim().is_empty()).then(|| man.author.clone()),
        minecraft_version: man.minecraft.version.clone(),
        loader,
        loader_version,
        total_files: man.files.len(),
        server_files: man.files.len(),
        client_only_files: 0,
        user_required_files: Vec::new(),
        icon_url: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn emit_modpack_progress(
    guard: Option<&TaskGuard>,
    stage: &str,
    stage_title: impl Into<String>,
    stage_index: u32,
    percent: f64,
    message: impl Into<String>,
    current: Option<u64>,
    total: Option<u64>,
    bytes_done: Option<u64>,
    bytes_total: Option<u64>,
    throttled: bool,
) {
    let Some(g) = guard else {
        return;
    };
    let mut p = TaskProgress::new(g.server_id(), "modpack_install", stage);
    p.stage_title = Some(stage_title.into());
    p.stage_index = Some(stage_index);
    p.stage_total = Some(4);
    p.percent = (percent.clamp(0.0, 99.0) * 10.0).round() / 10.0;
    let msg = message.into();
    if !msg.is_empty() {
        p.message = Some(msg);
    }
    p.current = current;
    p.total = total;
    p.bytes_done = bytes_done;
    p.bytes_total = bytes_total;
    if throttled {
        g.update_throttled(p);
    } else {
        g.update(p);
    }
}

fn check_modpack_cancelled(guard: Option<&TaskGuard>) -> Result<(), ApiError> {
    if guard.is_some_and(TaskGuard::is_cancelled) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "cancelled",
            "Modpack installation cancelled by user",
        ));
    }
    Ok(())
}

fn make_modpack_jar_cb(guard: Option<&TaskGuard>) -> Option<JarProgressFn> {
    let g = guard?;
    let hub = g.hub();
    let sid = g.server_id().to_string();
    let tid = g.task_id().to_string();
    Some(Arc::new(move |u: JarProgressUpdate| {
        let mapped = u
            .percent
            .map(|pct| 15.0 + (pct.clamp(0.0, 100.0) * 0.20))
            .unwrap_or(20.0);
        let mut p = TaskProgress::new(&sid, "modpack_install", "installing_loader");
        p.stage_title = Some(u.stage.clone());
        p.stage_index = Some(2);
        p.stage_total = Some(4);
        p.percent = (mapped.min(35.0) * 10.0).round() / 10.0;
        if u.total_bytes > 0 || u.loaded_bytes > 0 {
            p.bytes_done = Some(u.loaded_bytes);
            if u.total_bytes > 0 {
                p.bytes_total = Some(u.total_bytes);
            }
        }
        p.message = Some(if u.detail.is_empty() { u.stage } else { u.detail });
        hub.update_task(&sid, &tid, p, true);
    }) as JarProgressFn)
}

async fn extract_zip_prefixes_with_progress<F>(
    archive_path: &StdPath,
    dest_dir: &StdPath,
    prefixes: &[String],
    strip_single_root: bool,
    cancel: Option<Arc<AtomicBool>>,
    mut on_progress: F,
) -> Result<Vec<String>, ApiError>
where
    F: FnMut(f64, u64, u64, u64, u64, String),
{
    let script = r#"
import json, os, sys, time, zipfile
arch = sys.argv[1]
dest = os.path.realpath(sys.argv[2])
prefixes = json.loads(sys.argv[3])
strip_root = sys.argv[4] == '1'
extracted = []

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
    plan = []
    if prefixes:
        for pref in prefixes:
            p = pref.strip('/') + '/'
            for info in infos:
                name = info.filename.replace('\\', '/')
                if name.startswith(p) and not info.is_dir():
                    rel = name[len(p):].strip('/')
                    if rel:
                        plan.append((info, rel))
    else:
        top_dirs = set()
        has_root_files = False
        for info in infos:
            name = info.filename.replace('\\', '/').strip('/')
            if not name:
                continue
            parts = name.split('/')
            if len(parts) == 1 and not info.is_dir():
                has_root_files = True
            else:
                top_dirs.add(parts[0])
        common_prefix = ''
        if strip_root and not has_root_files and len(top_dirs) == 1:
            common_prefix = next(iter(top_dirs)) + '/'
        for info in infos:
            name = info.filename.replace('\\', '/')
            if common_prefix and name.startswith(common_prefix):
                name = name[len(common_prefix):]
            rel = name.strip('/')
            if not info.is_dir() and rel:
                plan.append((info, rel))

    total_files = len(plan)
    total_bytes = sum(max(info.file_size, 0) for info, _ in plan)
    bytes_done = 0
    last_emit = time.monotonic()
    last_pct = 0
    if total_files > 0:
        emit(0.0, 0, total_bytes, 0, total_files, f"Extracting {total_files} file(s)...")

    for idx, (info, rel) in enumerate(plan, start=1):
        parts = rel.split('/')
        if any(p in ('', '.', '..') for p in parts):
            raise ValueError('unsafe path in archive: ' + rel)
        target = os.path.realpath(os.path.join(dest, rel))
        if not (target == dest or target.startswith(dest + os.sep)):
            raise ValueError('path traversal in archive: ' + rel)
        os.makedirs(os.path.dirname(target), exist_ok=True)
        with zf.open(info, 'r') as src, open(target, 'wb') as dst:
            while True:
                chunk = src.read(262144)
                if not chunk:
                    break
                dst.write(chunk)
                bytes_done += len(chunk)
                now = time.monotonic()
                pct = (min(bytes_done, total_bytes) / total_bytes * 100.0) if total_bytes > 0 else (idx / max(total_files, 1) * 100.0)
                if int(pct) != last_pct or (now - last_emit) >= 0.15:
                    last_emit = now
                    last_pct = int(pct)
                    emit(min(pct, 100.0), min(bytes_done, total_bytes), total_bytes, idx, total_files, rel)
        extracted.append(rel)
        now = time.monotonic()
        pct = (min(bytes_done, total_bytes) / total_bytes * 100.0) if total_bytes > 0 else (idx / max(total_files, 1) * 100.0)
        if int(pct) != last_pct or (now - last_emit) >= 0.15 or idx == total_files:
            last_emit = now
            last_pct = int(pct)
            emit(min(pct, 100.0), min(bytes_done, total_bytes), total_bytes, idx, total_files, rel)

print(json.dumps(extracted))
"#;
    let prefixes_json = serde_json::to_string(prefixes).unwrap_or_else(|_| "[]".into());
    let strip_flag = if strip_single_root { "1" } else { "0" };
    let stdout = run_python_script_with_progress(
        script,
        [
            archive_path.as_os_str(),
            dest_dir.as_os_str(),
            std::ffi::OsStr::new(&prefixes_json),
            std::ffi::OsStr::new(strip_flag),
        ],
        cancel,
        |ev| {
            on_progress(
                ev.percent,
                ev.current.unwrap_or(0),
                ev.total.unwrap_or(0),
                ev.bytes_done.unwrap_or(0),
                ev.bytes_total.unwrap_or(0),
                ev.message.unwrap_or_default(),
            );
        },
    )
    .await
    .map_err(|err| {
        if err.code == "cancelled" {
            err
        } else {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "invalid_modpack",
                format!("extract modpack failed: {}", err.message),
            )
        }
    })?;
    let last_line = stdout.lines().last().unwrap_or("[]");
    let files: Vec<String> = serde_json::from_str(last_line)
        .map_err(|e| ApiError::internal(format!("parse extracted files: {e}")))?;
    Ok(files)
}

async fn download_url_to_temp(
    client: &reqwest::Client,
    raw_url: &str,
) -> Result<(PathBuf, Option<String>), ApiError> {
    download_url_to_temp_with_progress(client, raw_url, None, |_, _| {}).await
}

async fn download_url_to_temp_with_progress<F>(
    client: &reqwest::Client,
    raw_url: &str,
    cancel: Option<Arc<AtomicBool>>,
    mut on_progress: F,
) -> Result<(PathBuf, Option<String>), ApiError>
where
    F: FnMut(u64, u64),
{
    let parsed = reqwest::Url::parse(raw_url).map_err(|_| ApiError::bad_request("invalid url"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(ApiError::bad_request("url must use http or https"));
    }
    let fallback_name = parsed
        .path_segments()
        .and_then(|mut s| s.next_back())
        .filter(|s| !s.is_empty())
        .map(String::from);

    let resp = client
        .get(parsed)
        .header("User-Agent", "mcm/0.1.0")
        .send()
        .await
        .map_err(|e| {
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "download_failed",
                format!("failed to download modpack: {e}"),
            )
        })?;
    if !resp.status().is_success() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "download_failed",
            format!("modpack download returned HTTP {}", resp.status()),
        ));
    }

    let total = resp.content_length().unwrap_or(0);
    on_progress(0, total);

    let tmp_path = std::env::temp_dir().join(format!("mcm_modpack_{}.zip", Uuid::new_v4()));
    let mut file = tokio::fs::File::create(&tmp_path)
        .await
        .map_err(|e| ApiError::internal(format!("create temp archive: {e}")))?;
    use futures_util::StreamExt;
    use tokio::io::AsyncWriteExt;
    let mut stream = resp.bytes_stream();
    let mut loaded: u64 = 0;
    let mut last_report: u64 = 0;
    while let Some(chunk) = stream.next().await {
        if cancel.as_ref().is_some_and(|c| c.load(Ordering::SeqCst)) {
            drop(file);
            let _ = std::fs::remove_file(&tmp_path);
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "cancelled",
                "Modpack download cancelled by user",
            ));
        }
        let bytes = chunk.map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            ApiError::new(
                StatusCode::BAD_GATEWAY,
                "download_failed",
                format!("read modpack stream: {e}"),
            )
        })?;
        file.write_all(&bytes).await.map_err(|e| {
            let _ = std::fs::remove_file(&tmp_path);
            ApiError::internal(format!("write temp archive: {e}"))
        })?;
        loaded = loaded.saturating_add(bytes.len() as u64);
        if loaded - last_report >= 65_536 {
            last_report = loaded;
            on_progress(loaded, total);
        }
    }
    file.flush()
        .await
        .map_err(|e| ApiError::internal(format!("flush temp archive: {e}")))?;
    on_progress(loaded, total.max(loaded));
    Ok((tmp_path, fallback_name))
}

async fn download_file_any_url(
    client: &reqwest::Client,
    urls: &[String],
    dest: &StdPath,
) -> Result<(), String> {
    let mut last_err = "no download URLs".to_string();
    for raw_url in urls {
        let parsed = match reqwest::Url::parse(raw_url) {
            Ok(u) if matches!(u.scheme(), "http" | "https") => u,
            _ => {
                last_err = format!("invalid url: {raw_url}");
                continue;
            }
        };
        let resp = match client
            .get(parsed)
            .header("User-Agent", "mcm/0.1.0")
            .send()
            .await
        {
            Ok(r) => r,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        if !resp.status().is_success() {
            last_err = format!("HTTP {}", resp.status());
            continue;
        }
        let bytes = match resp.bytes().await {
            Ok(b) => b,
            Err(e) => {
                last_err = e.to_string();
                continue;
            }
        };
        if let Some(parent) = dest.parent()
            && let Err(e) = tokio::fs::create_dir_all(parent).await
        {
            return Err(format!("create parent dir: {e}"));
        }
        if let Err(e) = tokio::fs::write(dest, &bytes).await {
            return Err(format!("write file: {e}"));
        }
        return Ok(());
    }
    Err(last_err)
}

async fn resolve_curseforge_file(
    client: &reqwest::Client,
    api_key: &str,
    project_id: i64,
    file_id: i64,
) -> Result<(String, Option<String>), String> {
    let meta_url = format!("https://api.curseforge.com/v1/mods/{project_id}/files/{file_id}");
    let resp = client
        .get(&meta_url)
        .header("User-Agent", "mcm/0.1.0")
        .header("Accept", "application/json")
        .header("x-api-key", api_key)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("CurseForge API returned HTTP {}", resp.status()));
    }
    let body: serde_json::Value = resp.json().await.map_err(|e| e.to_string())?;
    let data = body
        .get("data")
        .ok_or_else(|| "missing CurseForge file data".to_string())?;
    let file_name = data
        .get("fileName")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| format!("missing filename for file {file_id}"))?
        .to_string();
    if let Some(url) = data
        .get("downloadUrl")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        return Ok((file_name, Some(url.to_string())));
    }

    let dl_url_ep =
        format!("https://api.curseforge.com/v1/mods/{project_id}/files/{file_id}/download-url");
    if let Ok(r) = client
        .get(&dl_url_ep)
        .header("User-Agent", "mcm/0.1.0")
        .header("Accept", "application/json")
        .header("x-api-key", api_key)
        .send()
        .await
        && r.status().is_success()
        && let Ok(v) = r.json::<serde_json::Value>().await
        && let Some(url) = v
            .get("data")
            .and_then(|d| d.as_str())
            .filter(|s| !s.is_empty())
    {
        return Ok((file_name, Some(url.to_string())));
    }

    // Fallback: if CurseForge distribution is disabled, check if the exact same
    // SHA-1 file is published on Modrinth via its public version_file hash API.
    if let Some(sha1) = data
        .get("hashes")
        .and_then(|h| h.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|entry| entry.get("algo").and_then(|a| a.as_i64()) == Some(1))
                .and_then(|entry| entry.get("value").and_then(|v| v.as_str()))
        })
        .filter(|s| !s.is_empty())
    {
        let mr_url = format!(
            "https://api.modrinth.com/v2/version_file/{}?algorithm=sha1",
            urlencoding::encode(sha1)
        );
        if let Ok(r) = client
            .get(&mr_url)
            .header("User-Agent", "mcm/0.1.0")
            .header("Accept", "application/json")
            .send()
            .await
            && r.status().is_success()
            && let Ok(v) = r.json::<serde_json::Value>().await
            && let Some(files) = v.get("files").and_then(|f| f.as_array())
            && let Some(url) = files
                .iter()
                .find(|f| {
                    f.pointer("/hashes/sha1")
                        .and_then(|h| h.as_str())
                        .is_some_and(|h| h.eq_ignore_ascii_case(sha1))
                })
                .or_else(|| files.first())
                .and_then(|f| f.get("url").and_then(|u| u.as_str()))
                .filter(|s| !s.is_empty())
        {
            return Ok((file_name, Some(url.to_string())));
        }
    }
    Ok((file_name, None))
}

#[derive(Debug, Clone, Deserialize)]
struct FtbManifestFile {
    #[serde(default)]
    path: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    clientonly: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct FtbTarget {
    #[serde(default)]
    name: String,
    #[serde(default)]
    version: String,
    #[serde(default, rename = "type")]
    target_type: String,
}

fn parse_ftb_url(url: &str) -> Option<(u64, u64)> {
    let trimmed = url.trim();
    let idx = trimmed.find("api.feed-the-beast.com/v1/modpacks/public/modpack/")?;
    let rest = &trimmed[idx + "api.feed-the-beast.com/v1/modpacks/public/modpack/".len()..];
    let path_only = rest.split(['?', '#']).next().unwrap_or("");
    let mut parts = path_only.split('/').filter(|s| !s.is_empty());
    let pack_id = parts.next()?.parse::<u64>().ok()?;
    let version_id = parts.next()?.parse::<u64>().ok()?;
    Some((pack_id, version_id))
}

fn normalize_pack_name(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_ftb_pack(name: &str, author: Option<&str>, slug: Option<&str>) -> bool {
    let n = name.trim().to_ascii_lowercase();
    if n.starts_with("ftb ") || n.starts_with("ftb:") || n.starts_with("feed the beast") {
        return true;
    }
    if let Some(a) = author {
        let al = a.trim().to_ascii_lowercase();
        if al.contains("ftb") || al.contains("feed the beast") {
            return true;
        }
    }
    if let Some(sl) = slug {
        let s = sl.trim().to_ascii_lowercase();
        if s.starts_with("ftb-") || s.starts_with("feed-the-beast") {
            return true;
        }
    }
    false
}

async fn fetch_ftb_manifest(
    client: &reqwest::Client,
    pack_id: u64,
    version_id: u64,
) -> Result<(ModpackManifest, Vec<FtbManifestFile>), ApiError> {
    let ver_url =
        format!("https://api.feed-the-beast.com/v1/modpacks/public/modpack/{pack_id}/{version_id}");
    let resp = client
        .get(&ver_url)
        .header("User-Agent", "mcm/0.1.0")
        .header("Accept", "application/json")
        .send()
        .await
        .map_err(|e| ApiError::new(StatusCode::BAD_GATEWAY, "ftb_fetch_failed", e.to_string()))?;
    if !resp.status().is_success() {
        return Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "ftb_fetch_failed",
            format!("FTB API returned HTTP {}", resp.status()),
        ));
    }
    let ver_val: serde_json::Value = resp
        .json()
        .await
        .map_err(|e| ApiError::internal(format!("decode FTB version manifest: {e}")))?;

    let mut pack_name = format!("FTB Pack {pack_id}");
    let mut summary = None;
    let mut author = Some("FTB Team".to_string());
    let mut icon_url = None;
    let pack_url = format!("https://api.feed-the-beast.com/v1/modpacks/public/modpack/{pack_id}");
    if let Ok(pr) = client
        .get(&pack_url)
        .header("User-Agent", "mcm/0.1.0")
        .header("Accept", "application/json")
        .send()
        .await
        && pr.status().is_success()
        && let Ok(pv) = pr.json::<serde_json::Value>().await
    {
        if let Some(n) = pv.get("name").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            pack_name = n.to_string();
        }
        summary = pv
            .get("synopsis")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);
        if let Some(a) = pv
            .pointer("/authors/0/name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            author = Some(a.to_string());
        }
        icon_url = pv
            .get("art")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|item| item.get("type").and_then(|t| t.as_str()) == Some("square"))
                    .or_else(|| arr.first())
            })
            .and_then(|item| item.get("url"))
            .and_then(|u| u.as_str())
            .filter(|s| !s.is_empty())
            .map(String::from);
    }

    let version_name = ver_val
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(&version_id.to_string())
        .to_string();

    let targets: Vec<FtbTarget> = ver_val
        .get("targets")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let mut minecraft_version = String::new();
    let mut loader = String::new();
    let mut loader_version = String::new();
    for t in targets {
        match t.target_type.as_str() {
            "game" => minecraft_version = t.version,
            "modloader" => {
                loader = t.name.to_lowercase();
                loader_version = t.version;
            }
            _ => {}
        }
    }

    let files: Vec<FtbManifestFile> = ver_val
        .get("files")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    let total_files = files.len();
    let client_only_files = files.iter().filter(|f| f.clientonly).count();
    let server_files = total_files.saturating_sub(client_only_files);

    let manifest = ModpackManifest {
        format: ModpackFormat::CurseForge,
        name: pack_name,
        version: version_name,
        summary,
        author,
        minecraft_version,
        loader,
        loader_version,
        total_files,
        server_files,
        client_only_files,
        user_required_files: Vec::new(),
        icon_url,
    };
    Ok((manifest, files))
}

async fn try_resolve_official_ftb_version(
    client: &reqwest::Client,
    pack_name: &str,
    pack_version: &str,
    author: Option<&str>,
    slug: Option<&str>,
) -> Option<(u64, u64)> {
    if !is_ftb_pack(pack_name, author, slug) || pack_name.trim().is_empty() {
        return None;
    }
    let search_url = format!(
        "https://api.feed-the-beast.com/v1/modpacks/public/modpack/search/8?term={}",
        urlencoding::encode(pack_name.trim())
    );
    let resp = client
        .get(&search_url)
        .header("User-Agent", "mcm/0.1.0")
        .header("Accept", "application/json")
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let search_val: serde_json::Value = resp.json().await.ok()?;
    let pack_ids: Vec<u64> = search_val
        .get("packs")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_u64()).take(5).collect())
        .unwrap_or_default();

    let want_name = normalize_pack_name(pack_name);
    let want_ver = pack_version.trim().trim_start_matches(['v', 'V']);

    for pid in pack_ids {
        let pack_url =
            format!("https://api.feed-the-beast.com/v1/modpacks/public/modpack/{pid}");
        let Ok(pr) = client
            .get(&pack_url)
            .header("User-Agent", "mcm/0.1.0")
            .header("Accept", "application/json")
            .send()
            .await
        else {
            continue;
        };
        if !pr.status().is_success() {
            continue;
        }
        let Ok(pv) = pr.json::<serde_json::Value>().await else {
            continue;
        };
        let cand_name = pv
            .get("name")
            .and_then(|v| v.as_str())
            .map(normalize_pack_name)
            .unwrap_or_default();
        if cand_name != want_name && !cand_name.contains(&want_name) && !want_name.contains(&cand_name) {
            continue;
        }
        if let Some(versions) = pv.get("versions").and_then(|v| v.as_array()) {
            let matched = if !want_ver.is_empty() {
                versions.iter().rev().find(|v| {
                    v.get("name")
                        .and_then(|n| n.as_str())
                        .map(|n| n.trim().trim_start_matches(['v', 'V']))
                        == Some(want_ver)
                })
            } else {
                versions.last()
            };
            if let Some(ver_id) = matched.and_then(|v| v.get("id")).and_then(|id| id.as_u64()) {
                return Some((pid, ver_id));
            }
        }
    }
    None
}

async fn try_resolve_curseforge_server_pack_url(
    client: &reqwest::Client,
    api_key: &str,
    project_id: i64,
    file_id: i64,
) -> Option<String> {
    let meta_url = format!("https://api.curseforge.com/v1/mods/{project_id}/files/{file_id}");
    let resp = client
        .get(&meta_url)
        .header("User-Agent", "mcm/0.1.0")
        .header("Accept", "application/json")
        .header("x-api-key", api_key)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body: serde_json::Value = resp.json().await.ok()?;
    let data = body.get("data")?;
    if data.get("isServerPack").and_then(|v| v.as_bool()) == Some(true) {
        return None;
    }
    let sp_id = data
        .get("serverPackFileId")
        .and_then(|v| v.as_i64())
        .filter(|id| *id > 0 && *id != file_id)?;
    let (_, url_opt) = resolve_curseforge_file(client, api_key, project_id, sp_id)
        .await
        .ok()?;
    url_opt
}

async fn install_modpack_from_ftb_manifest(
    store: &ServerStore,
    server_id: &str,
    pack_id: u64,
    version_id: u64,
    opts: InstallModpackOpts,
    guard: Option<&TaskGuard>,
) -> Result<InstalledModpack, ApiError> {
    check_modpack_cancelled(guard)?;
    let srv = store.get(server_id)?;
    let _ = store.stop(server_id).await;
    let server_dir = store.server_dir(server_id);
    std::fs::create_dir_all(&server_dir)
        .map_err(|e| ApiError::internal(format!("create server dir: {e}")))?;

    emit_modpack_progress(
        guard,
        "inspecting",
        "Loading FTB modpack manifest",
        1,
        10.0,
        format!("Fetching FTB pack {pack_id} version {version_id}..."),
        None,
        None,
        None,
        None,
        false,
    );

    let existing = read_installed_modpack(&server_dir)?;
    let (manifest, files) = fetch_ftb_manifest(&store.http, pack_id, version_id).await?;

    let mut created_with_modpack = opts.created_with_modpack;
    if let Some(ref ex) = existing {
        if ex.created_with_modpack {
            created_with_modpack = true;
        }
        if let (Some(a), Some(b)) = (&ex.project_id, &opts.project_id)
            && !a.is_empty()
            && !b.is_empty()
            && a != b
        {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "modpack_locked",
                format!("server is locked to modpack {}", ex.name),
            ));
        }
    }

    // Auto-configure server loader/version/exact loader build/java from official FTB targets
    if opts.auto_configure_server
        && !manifest.loader.is_empty()
        && !manifest.minecraft_version.is_empty()
    {
        let target_loader = manifest.loader.to_lowercase();
        let target_version = manifest.minecraft_version.clone();
        let target_loader_ver = manifest.loader_version.trim().to_string();
        let target_java = recommend_java_version(&target_version);
        let needs_jar = srv.server_type.to_lowercase() != target_loader
            || srv.version != target_version
            || (!target_loader_ver.is_empty() && srv.build != target_loader_ver)
            || !has_server_runtime(&server_dir);

        let mut resolved_build = if !target_loader_ver.is_empty() {
            target_loader_ver.clone()
        } else {
            srv.build.clone()
        };

        if needs_jar {
            emit_modpack_progress(
                guard,
                "installing_loader",
                format!("Installing {target_loader} {target_version}"),
                2,
                15.0,
                "Downloading server runtime...",
                None,
                None,
                None,
                None,
                false,
            );
            let (_, installed_b) = download_server_jar_with_build(
                &store.http,
                &target_loader,
                &target_version,
                (!target_loader_ver.is_empty()).then_some(target_loader_ver.as_str()),
                &server_dir,
                make_modpack_jar_cb(guard),
            )
            .await
            .map_err(|e| ApiError::internal(format!("install FTB server runtime: {e}")))?;
            if !installed_b.is_empty() {
                resolved_build = installed_b;
            }
        }

        if srv.server_type.to_lowercase() != target_loader
            || srv.version != target_version
            || srv.build != resolved_build
            || srv.java_version != target_java
        {
            let _ = store.update(
                server_id,
                UpdateServerInput {
                    java_version: Some(target_java),
                    version: Some(target_version.clone()),
                    build: Some(resolved_build),
                    server_type: Some(target_loader.clone()),
                    ..Default::default()
                },
            )?;
        }
    }

    check_modpack_cancelled(guard)?;
    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS));
    let mut join_set: JoinSet<Result<(String, bool), String>> = JoinSet::new();
    let mut total_tasks: u64 = 0;
    for f in files {
        if f.clientonly || f.name.trim().is_empty() {
            continue;
        }
        let dir_part = f.path.trim().trim_start_matches("./").trim_matches('/');
        let rel = if dir_part.is_empty() {
            f.name.trim().to_string()
        } else {
            format!("{dir_part}/{}", f.name.trim())
        };
        if f.url.trim().is_empty() {
            total_tasks += 1;
            join_set.spawn(async move { Ok((rel, false)) });
            continue;
        }
        let Ok(dest) = safe_resolve(&server_dir, &rel) else {
            continue;
        };
        total_tasks += 1;
        let sem_c = sem.clone();
        let client = store.http.clone();
        let url = f.url.clone();
        join_set.spawn(async move {
            let _permit = sem_c.acquire().await.map_err(|e| e.to_string())?;
            download_file_any_url(&client, &[url], &dest).await?;
            Ok((rel, true))
        });
    }

    emit_modpack_progress(
        guard,
        "downloading_mods",
        format!("Downloading Mods (0/{total_tasks})"),
        4,
        40.0,
        format!("Downloading {total_tasks} server file(s)..."),
        Some(0),
        Some(total_tasks),
        None,
        None,
        false,
    );

    let mut installed_files = Vec::new();
    let mut user_required_files = Vec::new();
    let mut done_tasks: u64 = 0;
    while let Some(res) = join_set.join_next().await {
        if guard.is_some_and(TaskGuard::is_cancelled) {
            join_set.abort_all();
            return check_modpack_cancelled(guard).map(|_| unreachable!());
        }
        match res {
            Ok(Ok((rel, true))) => {
                done_tasks += 1;
                let pct = 40.0 + ((done_tasks as f64 / total_tasks.max(1) as f64) * 58.0);
                emit_modpack_progress(
                    guard,
                    "downloading_mods",
                    format!("Downloading Mods ({done_tasks}/{total_tasks})"),
                    4,
                    pct.min(98.0),
                    rel.clone(),
                    Some(done_tasks),
                    Some(total_tasks),
                    None,
                    None,
                    true,
                );
                installed_files.push(rel);
            }
            Ok(Ok((rel, false))) => {
                done_tasks += 1;
                user_required_files.push(rel);
            }
            Ok(Err(e)) => {
                join_set.abort_all();
                return Err(ApiError::new(
                    StatusCode::BAD_GATEWAY,
                    "download_failed",
                    e,
                ));
            }
            Err(e) => {
                join_set.abort_all();
                return Err(ApiError::internal(format!("download task error: {e}")));
            }
        }
    }

    let mut seen = HashSet::new();
    installed_files.retain(|f| seen.insert(f.clone()));
    installed_files.sort();
    user_required_files.sort();
    user_required_files.dedup();

    if let Some(ex) = existing {
        for old_rel in ex.installed_files {
            if !seen.contains(&old_rel)
                && let Ok(old_path) = safe_resolve(&server_dir, &old_rel)
                && old_path.is_file()
            {
                let _ = std::fs::remove_file(old_path);
            }
        }
    }

    eprintln!(
        "[modpack] installed official FTB server pack {pack_id}/{version_id} ({} server files, skipped {} client-only files)",
        installed_files.len(),
        manifest.client_only_files
    );

    let installed = InstalledModpack {
        name: manifest.name,
        version: manifest.version,
        summary: manifest.summary,
        author: manifest.author,
        format: ModpackFormat::CurseForge,
        minecraft_version: manifest.minecraft_version,
        loader: manifest.loader,
        loader_version: manifest.loader_version,
        installed_at: Utc::now().to_rfc3339(),
        source: "ftb".to_string(),
        project_id: opts.project_id.or_else(|| Some(pack_id.to_string())),
        project_slug: opts.project_slug,
        installed_files,
        user_required_files,
        icon_url: manifest.icon_url,
        created_with_modpack,
    };
    write_installed_modpack(&server_dir, &installed)?;
    Ok(installed)
}

struct TempFileGuard(PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

async fn save_multipart_file_and_fields(
    mut multipart: Multipart,
) -> Result<(TempFileGuard, Option<String>, HashMap<String, String>), ApiError> {
    let mut tmp_file: Option<TempFileGuard> = None;
    let mut filename: Option<String> = None;
    let mut fields = HashMap::new();

    while let Some(mut field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError::bad_request(format!("read multipart upload: {e}")))?
    {
        let name = field.name().unwrap_or_default().to_string();
        if name == "file" {
            filename = field.file_name().map(String::from);
            let tmp_path =
                std::env::temp_dir().join(format!("mcm_modpack_up_{}.zip", Uuid::new_v4()));
            let mut out = tokio::fs::File::create(&tmp_path)
                .await
                .map_err(|e| ApiError::internal(format!("create temp upload: {e}")))?;
            use tokio::io::AsyncWriteExt;
            while let Some(chunk) = field
                .chunk()
                .await
                .map_err(|e| ApiError::bad_request(format!("read upload chunk: {e}")))?
            {
                out.write_all(&chunk)
                    .await
                    .map_err(|e| ApiError::internal(format!("write temp upload: {e}")))?;
            }
            out.flush()
                .await
                .map_err(|e| ApiError::internal(format!("flush temp upload: {e}")))?;
            tmp_file = Some(TempFileGuard(tmp_path));
        } else if let Ok(text) = field.text().await {
            fields.insert(name, text);
        }
    }

    let guard = tmp_file.ok_or_else(|| ApiError::bad_request("missing file in upload"))?;
    Ok((guard, filename, fields))
}

async fn install_modpack_from_archive(
    store: &ServerStore,
    server_id: &str,
    archive_path: &StdPath,
    fallback_name: Option<String>,
    opts: InstallModpackOpts,
    guard: Option<&TaskGuard>,
) -> Result<InstalledModpack, ApiError> {
    check_modpack_cancelled(guard)?;
    let srv = store.get(server_id)?;
    let _ = store.stop(server_id).await;
    let server_dir = store.server_dir(server_id);
    std::fs::create_dir_all(&server_dir)
        .map_err(|e| ApiError::internal(format!("create server dir: {e}")))?;

    emit_modpack_progress(
        guard,
        "inspecting",
        "Inspecting modpack archive",
        1,
        14.0,
        "Reading manifest and pack metadata...",
        None,
        None,
        None,
        None,
        false,
    );

    let existing = read_installed_modpack(&server_dir)?;

    let arch_c = archive_path.to_path_buf();
    let fb_c = fallback_name.clone();
    let parsed = tokio::task::spawn_blocking(move || inspect_archive_sync(&arch_c, fb_c.as_deref()))
        .await
        .map_err(|e| ApiError::internal(e.to_string()))??;

    // Prefer official FTB server manifest first whenever a CurseForge pack is an FTB pack
    if parsed.manifest.format == ModpackFormat::CurseForge
        && let Some((ftb_pack_id, ftb_ver_id)) = try_resolve_official_ftb_version(
            &store.http,
            &parsed.manifest.name,
            &parsed.manifest.version,
            parsed.manifest.author.as_deref(),
            opts.project_slug.as_deref(),
        )
        .await
    {
        eprintln!(
            "[modpack] resolved official FTB server pack {ftb_pack_id}/{ftb_ver_id} for {:?} {}",
            parsed.manifest.name, parsed.manifest.version
        );
        return install_modpack_from_ftb_manifest(store, server_id, ftb_pack_id, ftb_ver_id, opts, guard)
            .await;
    }

    let mut created_with_modpack = opts.created_with_modpack;
    if let Some(ref ex) = existing {
        if ex.created_with_modpack {
            created_with_modpack = true;
        }
        if let (Some(a), Some(b)) = (&ex.project_id, &opts.project_id)
            && !a.is_empty()
            && !b.is_empty()
            && a != b
        {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "modpack_locked",
                format!("server is locked to modpack {}", ex.name),
            ));
        }
        if let (Some(a), Some(b)) = (&ex.project_slug, &opts.project_slug)
            && !a.is_empty()
            && !b.is_empty()
            && !a.eq_ignore_ascii_case(b)
        {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "modpack_locked",
                format!("server is locked to modpack {}", ex.name),
            ));
        }
    }

    // Auto-configure server loader/version/jar if needed
    if opts.auto_configure_server
        && !parsed.manifest.loader.is_empty()
        && !parsed.manifest.minecraft_version.is_empty()
    {
        let target_loader = parsed.manifest.loader.to_lowercase();
        let target_version = parsed.manifest.minecraft_version.clone();
        let target_loader_ver = parsed.manifest.loader_version.trim().to_string();
        let target_java = recommend_java_version(&target_version);
        let needs_jar = srv.server_type.to_lowercase() != target_loader
            || srv.version != target_version
            || (!target_loader_ver.is_empty() && srv.build != target_loader_ver)
            || !has_server_runtime(&server_dir);

        let mut resolved_build = if !target_loader_ver.is_empty() {
            target_loader_ver.clone()
        } else {
            srv.build.clone()
        };

        if needs_jar {
            emit_modpack_progress(
                guard,
                "installing_loader",
                format!("Installing {target_loader} {target_version}"),
                2,
                16.0,
                "Downloading server runtime...",
                None,
                None,
                None,
                None,
                false,
            );
            let (_, installed_b) = download_server_jar_with_build(
                &store.http,
                &target_loader,
                &target_version,
                (!target_loader_ver.is_empty()).then_some(target_loader_ver.as_str()),
                &server_dir,
                make_modpack_jar_cb(guard),
            )
            .await
            .map_err(|e| ApiError::internal(format!("install modpack server runtime: {e}")))?;
            if !installed_b.is_empty() {
                resolved_build = installed_b;
            }
        }

        if srv.server_type.to_lowercase() != target_loader
            || srv.version != target_version
            || srv.build != resolved_build
            || srv.java_version != target_java
        {
            let _ = store.update(
                server_id,
                UpdateServerInput {
                    java_version: Some(target_java),
                    version: Some(target_version.clone()),
                    build: Some(resolved_build),
                    server_type: Some(target_loader.clone()),
                    ..Default::default()
                },
            )?;
        }
    }

    check_modpack_cancelled(guard)?;
    let mut installed_files: Vec<String> = Vec::new();
    let mut user_required_files: Vec<String> = Vec::new();
    let cancel_token = guard.map(TaskGuard::cancel_token);

    match parsed.manifest.format {
        ModpackFormat::Modrinth => {
            let idx = parsed
                .modrinth
                .ok_or_else(|| ApiError::internal("missing modrinth index"))?;

            // Extract overrides first, then server-overrides so server-overrides win
            emit_modpack_progress(
                guard,
                "extracting",
                "Extracting Overrides",
                3,
                36.0,
                "Extracting modpack override files...",
                None,
                None,
                None,
                None,
                false,
            );
            let extracted = extract_zip_prefixes_with_progress(
                archive_path,
                &server_dir,
                &["overrides".to_string(), "server-overrides".to_string()],
                false,
                cancel_token.clone(),
                |pct, cur, tot, bd, bt, msg| {
                    let mapped = 36.0 + (pct.clamp(0.0, 100.0) * 0.14);
                    emit_modpack_progress(
                        guard,
                        "extracting",
                        format!("Extracting Files ({cur}/{tot})"),
                        3,
                        mapped.min(50.0),
                        msg,
                        Some(cur),
                        Some(tot),
                        Some(bd),
                        Some(bt),
                        true,
                    );
                },
            )
            .await?;
            installed_files.extend(extracted);

            check_modpack_cancelled(guard)?;
            // Download eligible server files concurrently
            let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS));
            let mut join_set: JoinSet<Result<(String, bool), String>> = JoinSet::new();
            let mut total_mods: u64 = 0;

            for mf in idx.files {
                if mf.env.server.eq_ignore_ascii_case("unsupported") {
                    continue;
                }
                let dest = safe_resolve(&server_dir, &mf.path)?;
                if mf.downloads.is_empty() {
                    user_required_files.push(mf.path);
                    continue;
                }
                total_mods += 1;
                let optional = mf.env.server.eq_ignore_ascii_case("optional");
                let sem_c = sem.clone();
                let client = store.http.clone();
                join_set.spawn(async move {
                    let _permit = sem_c.acquire().await.map_err(|e| e.to_string())?;
                    match download_file_any_url(&client, &mf.downloads, &dest).await {
                        Ok(()) => Ok((mf.path, true)),
                        Err(_) if optional => Ok((mf.path, false)),
                        Err(e) => Err(format!("download {}: {e}", mf.path)),
                    }
                });
            }

            emit_modpack_progress(
                guard,
                "downloading_mods",
                format!("Downloading Mods (0/{total_mods})"),
                4,
                50.0,
                format!("Downloading {total_mods} mod(s)..."),
                Some(0),
                Some(total_mods),
                None,
                None,
                false,
            );

            let mut done_mods: u64 = 0;
            while let Some(res) = join_set.join_next().await {
                if guard.is_some_and(TaskGuard::is_cancelled) {
                    join_set.abort_all();
                    return check_modpack_cancelled(guard).map(|_| unreachable!());
                }
                match res {
                    Ok(Ok((rel, true))) => {
                        done_mods += 1;
                        let pct = 50.0 + ((done_mods as f64 / total_mods.max(1) as f64) * 48.0);
                        emit_modpack_progress(
                            guard,
                            "downloading_mods",
                            format!("Downloading Mods ({done_mods}/{total_mods})"),
                            4,
                            pct.min(98.0),
                            rel.clone(),
                            Some(done_mods),
                            Some(total_mods),
                            None,
                            None,
                            true,
                        );
                        installed_files.push(rel);
                    }
                    Ok(Ok((rel, false))) => {
                        done_mods += 1;
                        user_required_files.push(rel);
                    }
                    Ok(Err(e)) => {
                        join_set.abort_all();
                        return Err(ApiError::new(
                            StatusCode::BAD_GATEWAY,
                            "download_failed",
                            e,
                        ));
                    }
                    Err(e) => {
                        join_set.abort_all();
                        return Err(ApiError::internal(format!("download task error: {e}")));
                    }
                }
            }
        }
        ModpackFormat::CurseForge => {
            // Prefer the official CurseForge Server Pack zip (serverPackFileId) when available
            let mut used_official_server_pack = false;
            if let (Some(pid_str), Some(fid_str)) = (&opts.project_id, &opts.version_id)
                && let (Ok(pid), Ok(fid)) = (pid_str.trim().parse::<i64>(), fid_str.trim().parse::<i64>())
                && let (Some(api_key), _) = load_curseforge_key(&store.db)
                && let Some(sp_url) =
                    try_resolve_curseforge_server_pack_url(&store.http, &api_key, pid, fid).await
            {
                emit_modpack_progress(
                    guard,
                    "downloading_mods",
                    "Downloading Official Server Pack",
                    3,
                    36.0,
                    "Downloading server pack archive...",
                    None,
                    None,
                    None,
                    None,
                    false,
                );
                if let Ok((sp_tmp, _)) = download_url_to_temp_with_progress(
                    &store.http,
                    &sp_url,
                    cancel_token.clone(),
                    |loaded, total| {
                        let pct = if total > 0 {
                            36.0 + ((loaded.min(total) as f64 / total as f64) * 32.0)
                        } else {
                            45.0
                        };
                        emit_modpack_progress(
                            guard,
                            "downloading_mods",
                            "Downloading Official Server Pack",
                            3,
                            pct.min(68.0),
                            "Downloading server pack archive...",
                            None,
                            None,
                            Some(loaded),
                            (total > 0).then_some(total),
                            true,
                        );
                    },
                )
                .await
                {
                    let _sp_guard = TempFileGuard(sp_tmp.clone());
                    if let Ok(extracted) = extract_zip_prefixes_with_progress(
                        &sp_tmp,
                        &server_dir,
                        &[],
                        true,
                        cancel_token.clone(),
                        |pct, cur, tot, bd, bt, msg| {
                            let mapped = 68.0 + (pct.clamp(0.0, 100.0) * 0.30);
                            emit_modpack_progress(
                                guard,
                                "extracting",
                                format!("Extracting Server Pack ({cur}/{tot})"),
                                4,
                                mapped.min(98.0),
                                msg,
                                Some(cur),
                                Some(tot),
                                Some(bd),
                                Some(bt),
                                true,
                            );
                        },
                    )
                    .await
                        && !extracted.is_empty()
                    {
                        eprintln!(
                            "[modpack] installed official CurseForge server pack for {pid}/{fid} ({} files)",
                            extracted.len()
                        );
                        installed_files.extend(extracted);
                        used_official_server_pack = true;
                    }
                }
            }

            if !used_official_server_pack {
                let man = parsed
                    .curseforge
                    .ok_or_else(|| ApiError::internal("missing curseforge manifest"))?;
                let overrides_dir = if man.overrides.trim().is_empty() {
                    "overrides".to_string()
                } else {
                    man.overrides.trim().to_string()
                };

                emit_modpack_progress(
                    guard,
                    "extracting",
                    "Extracting Overrides",
                    3,
                    36.0,
                    "Extracting modpack override files...",
                    None,
                    None,
                    None,
                    None,
                    false,
                );
                let extracted = extract_zip_prefixes_with_progress(
                    archive_path,
                    &server_dir,
                    &[overrides_dir],
                    false,
                    cancel_token.clone(),
                    |pct, cur, tot, bd, bt, msg| {
                        let mapped = 36.0 + (pct.clamp(0.0, 100.0) * 0.14);
                        emit_modpack_progress(
                            guard,
                            "extracting",
                            format!("Extracting Files ({cur}/{tot})"),
                            3,
                            mapped.min(50.0),
                            msg,
                            Some(cur),
                            Some(tot),
                            Some(bd),
                            Some(bt),
                            true,
                        );
                    },
                )
                .await?;
                installed_files.extend(extracted);

                if !man.files.is_empty() {
                    check_modpack_cancelled(guard)?;
                    let (Some(api_key), _) = load_curseforge_key(&store.db) else {
                        return Err(ApiError::bad_request(
                            "CurseForge API key is required to install CurseForge modpacks. Configure it in App Settings.",
                        ));
                    };
                    let mods_dir = server_dir.join("mods");
                    tokio::fs::create_dir_all(&mods_dir)
                        .await
                        .map_err(|e| ApiError::internal(format!("create mods dir: {e}")))?;

                    let total_mods = man.files.len() as u64;
                    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_DOWNLOADS));
                    let mut join_set: JoinSet<Result<(String, bool), String>> = JoinSet::new();

                    for cf in man.files {
                        let sem_c = sem.clone();
                        let client = store.http.clone();
                        let key_c = api_key.clone();
                        let mods_c = mods_dir.clone();
                        join_set.spawn(async move {
                            let _permit = sem_c.acquire().await.map_err(|e| e.to_string())?;
                            let (file_name, url_opt) =
                                match resolve_curseforge_file(&client, &key_c, cf.project_id, cf.file_id)
                                    .await
                                {
                                    Ok(v) => v,
                                    Err(_) if !cf.required => {
                                        return Ok((
                                            format!("curseforge:{}/{}", cf.project_id, cf.file_id),
                                            false,
                                        ));
                                    }
                                    Err(e) => {
                                        return Err(format!(
                                            "resolve CurseForge mod {}/{}: {e}",
                                            cf.project_id, cf.file_id
                                        ));
                                    }
                                };
                            let safe_name = StdPath::new(&file_name)
                                .file_name()
                                .and_then(|s| s.to_str())
                                .ok_or_else(|| format!("invalid CurseForge filename: {file_name}"))?
                                .to_string();
                            let rel = format!("mods/{safe_name}");
                            let Some(dl_url) = url_opt else {
                                return Ok((rel, false));
                            };
                            let dest = mods_c.join(&safe_name);
                            match download_file_any_url(&client, &[dl_url], &dest).await {
                                Ok(()) => Ok((rel, true)),
                                Err(_) if !cf.required => Ok((rel, false)),
                                Err(e) => Err(format!("download {safe_name}: {e}")),
                            }
                        });
                    }

                    emit_modpack_progress(
                        guard,
                        "downloading_mods",
                        format!("Downloading Mods (0/{total_mods})"),
                        4,
                        50.0,
                        format!("Downloading {total_mods} mod(s)..."),
                        Some(0),
                        Some(total_mods),
                        None,
                        None,
                        false,
                    );

                    let mut done_mods: u64 = 0;
                    while let Some(res) = join_set.join_next().await {
                        if guard.is_some_and(TaskGuard::is_cancelled) {
                            join_set.abort_all();
                            return check_modpack_cancelled(guard).map(|_| unreachable!());
                        }
                        match res {
                            Ok(Ok((rel, true))) => {
                                done_mods += 1;
                                let pct = 50.0 + ((done_mods as f64 / total_mods.max(1) as f64) * 48.0);
                                emit_modpack_progress(
                                    guard,
                                    "downloading_mods",
                                    format!("Downloading Mods ({done_mods}/{total_mods})"),
                                    4,
                                    pct.min(98.0),
                                    rel.clone(),
                                    Some(done_mods),
                                    Some(total_mods),
                                    None,
                                    None,
                                    true,
                                );
                                installed_files.push(rel);
                            }
                            Ok(Ok((rel, false))) => {
                                done_mods += 1;
                                user_required_files.push(rel);
                            }
                            Ok(Err(e)) => {
                                join_set.abort_all();
                                return Err(ApiError::new(
                                    StatusCode::BAD_GATEWAY,
                                    "download_failed",
                                    e,
                                ));
                            }
                            Err(e) => {
                                join_set.abort_all();
                                return Err(ApiError::internal(format!("download task error: {e}")));
                            }
                        }
                    }
                }
            }
        }
        ModpackFormat::Generic => {
            emit_modpack_progress(
                guard,
                "extracting",
                "Extracting Archive",
                3,
                36.0,
                "Extracting modpack archive...",
                None,
                None,
                None,
                None,
                false,
            );
            let extracted = extract_zip_prefixes_with_progress(
                archive_path,
                &server_dir,
                &[],
                true,
                cancel_token,
                |pct, cur, tot, bd, bt, msg| {
                    let mapped = 36.0 + (pct.clamp(0.0, 100.0) * 0.62);
                    emit_modpack_progress(
                        guard,
                        "extracting",
                        format!("Extracting Files ({cur}/{tot})"),
                        3,
                        mapped.min(98.0),
                        msg,
                        Some(cur),
                        Some(tot),
                        Some(bd),
                        Some(bt),
                        true,
                    );
                },
            )
            .await?;
            installed_files.extend(extracted);
        }
    }

    // Deduplicate & sort tracked files
    let mut seen = HashSet::new();
    installed_files.retain(|f| seen.insert(f.clone()));
    installed_files.sort();
    user_required_files.sort();
    user_required_files.dedup();

    // Clean up obsolete files from a previous modpack version on update
    if let Some(ex) = existing {
        for old_rel in ex.installed_files {
            if !seen.contains(&old_rel)
                && let Ok(old_path) = safe_resolve(&server_dir, &old_rel)
                && old_path.is_file()
            {
                let _ = std::fs::remove_file(old_path);
            }
        }
    }

    let source = if !opts.source.trim().is_empty() {
        opts.source
    } else if !opts.url.trim().is_empty() {
        "url".to_string()
    } else {
        "upload".to_string()
    };

    let installed = InstalledModpack {
        name: parsed.manifest.name,
        version: if !parsed.manifest.version.is_empty() {
            parsed.manifest.version
        } else {
            opts.version_id.unwrap_or_else(|| "1.0".to_string())
        },
        summary: parsed.manifest.summary,
        author: parsed.manifest.author,
        format: parsed.manifest.format,
        minecraft_version: parsed.manifest.minecraft_version,
        loader: parsed.manifest.loader,
        loader_version: parsed.manifest.loader_version,
        installed_at: Utc::now().to_rfc3339(),
        source,
        project_id: opts.project_id,
        project_slug: opts.project_slug,
        installed_files,
        user_required_files,
        icon_url: parsed.manifest.icon_url,
        created_with_modpack,
    };

    write_installed_modpack(&server_dir, &installed)?;
    Ok(installed)
}

// --- HTTP Handlers ---

pub async fn handle_get_modpack(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "mods.read")?;
    let _ = store.get(&id)?;
    let modpack = read_installed_modpack(&store.server_dir(&id))?;
    Ok(Json(serde_json::json!({
        "installed": modpack.is_some(),
        "modpack": modpack,
    })))
}

pub async fn handle_uninstall_modpack(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "mods.manage")?;
    let _ = store.get(&id)?;
    let server_dir = store.server_dir(&id);
    let Some(pack) = read_installed_modpack(&server_dir)? else {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "modpack_not_found",
            "no modpack installed",
        ));
    };
    if pack.created_with_modpack {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "modpack_locked",
            "servers created with a modpack cannot have their modpack removed",
        ));
    }

    let _ = store.stop(&id).await;
    for rel in pack.installed_files {
        if let Ok(p) = safe_resolve(&server_dir, &rel)
            && p.is_file()
        {
            let _ = std::fs::remove_file(p);
        }
    }
    let _ = std::fs::remove_file(server_dir.join(MODPACK_META_FILE));
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn handle_inspect_modpack_global(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    req: Request,
) -> Result<impl IntoResponse, ApiError> {
    if !user.has_permission("servers.create") && !user.has_permission("mods.manage") {
        return Err(ApiError::forbidden("missing permission"));
    }
    inspect_modpack_request(&store, req).await
}

pub async fn handle_inspect_modpack_server(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    req: Request,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "mods.manage")?;
    let _ = store.get(&id)?;
    inspect_modpack_request(&store, req).await
}

async fn inspect_modpack_request(
    store: &ServerStore,
    req: Request,
) -> Result<Json<ModpackManifest>, ApiError> {
    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    if content_type.starts_with("multipart/form-data") {
        let multipart = Multipart::from_request(req, &())
            .await
            .map_err(|e| ApiError::bad_request(format!("invalid multipart upload: {e}")))?;
        let (guard, filename, _fields) = save_multipart_file_and_fields(multipart).await?;
        let path_c = guard.0.clone();
        let parsed =
            tokio::task::spawn_blocking(move || inspect_archive_sync(&path_c, filename.as_deref()))
                .await
                .map_err(|e| ApiError::internal(e.to_string()))??;
        return Ok(Json(parsed.manifest));
    }

    let body = axum::body::to_bytes(req.into_body(), 1024 * 1024)
        .await
        .map_err(|e| ApiError::bad_request(format!("read request body: {e}")))?;
    let input: InspectUrlReq = serde_json::from_slice(&body)
        .map_err(|e| ApiError::bad_request(format!("invalid json body: {e}")))?;
    if input.url.trim().is_empty() {
        return Err(ApiError::bad_request("url is required"));
    }

    if let Some((pack_id, version_id)) = parse_ftb_url(input.url.trim()) {
        let (manifest, _) = fetch_ftb_manifest(&store.http, pack_id, version_id).await?;
        return Ok(Json(manifest));
    }

    let (tmp_path, fallback_name) = download_url_to_temp(&store.http, input.url.trim()).await?;
    let _guard = TempFileGuard(tmp_path.clone());
    let parsed = tokio::task::spawn_blocking(move || {
        inspect_archive_sync(&tmp_path, fallback_name.as_deref())
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))??;
    Ok(Json(parsed.manifest))
}

pub async fn handle_install_modpack(
    State(store): State<ServerStore>,
    Extension(user): Extension<User>,
    Path(id): Path<String>,
    req: Request,
) -> Result<impl IntoResponse, ApiError> {
    check_server_perm(&user, &id, "mods.manage")?;
    let _ = store.get(&id)?;

    let content_type = req
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let mut init = TaskProgress::new(&id, "modpack_install", "downloading");
    init.stage_title = Some("Preparing Modpack Installation".to_string());
    init.stage_index = Some(1);
    init.stage_total = Some(4);
    init.percent = 1.0;
    init.message = Some("Starting modpack install...".to_string());
    let task_guard = store.progress.begin_task(&id, init);

    if content_type.starts_with("multipart/form-data") {
        let multipart = match Multipart::from_request(req, &()).await {
            Ok(m) => m,
            Err(e) => {
                let msg = format!("invalid multipart upload: {e}");
                task_guard.fail(msg.clone());
                return Err(ApiError::bad_request(msg));
            }
        };
        emit_modpack_progress(
            Some(&task_guard),
            "downloading",
            "Saving Uploaded Modpack",
            1,
            10.0,
            "Writing uploaded archive to temporary storage...",
            None,
            None,
            None,
            None,
            false,
        );
        let (guard, filename, fields) = match save_multipart_file_and_fields(multipart).await {
            Ok(v) => v,
            Err(e) => {
                task_guard.fail(e.message.clone());
                return Err(e);
            }
        };
        let auto_configure = fields
            .get("auto_configure_server")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
            .unwrap_or(true);
        let created_with = fields
            .get("created_with_modpack")
            .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "yes"))
            .unwrap_or(false);
        let opts = InstallModpackOpts {
            source: "upload".to_string(),
            auto_configure_server: auto_configure,
            created_with_modpack: created_with,
            ..Default::default()
        };
        match install_modpack_from_archive(&store, &id, &guard.0, filename, opts, Some(&task_guard)).await {
            Ok(installed) => {
                task_guard.complete(
                    "Installation Complete",
                    format!("Installed {} {}", installed.name, installed.version),
                );
                return Ok(Json(installed));
            }
            Err(err) => {
                task_guard.fail(err.message.clone());
                return Err(err);
            }
        }
    }

    let body = match axum::body::to_bytes(req.into_body(), 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => {
            let msg = format!("read request body: {e}");
            task_guard.fail(msg.clone());
            return Err(ApiError::bad_request(msg));
        }
    };
    let opts: InstallModpackOpts = match serde_json::from_slice(&body) {
        Ok(o) => o,
        Err(e) => {
            let msg = format!("invalid json body: {e}");
            task_guard.fail(msg.clone());
            return Err(ApiError::bad_request(msg));
        }
    };
    if opts.url.trim().is_empty() {
        task_guard.fail("url is required");
        return Err(ApiError::bad_request("url is required"));
    }

    if let Some((pack_id, version_id)) = parse_ftb_url(opts.url.trim()) {
        match install_modpack_from_ftb_manifest(&store, &id, pack_id, version_id, opts, Some(&task_guard)).await {
            Ok(installed) => {
                task_guard.complete(
                    "Installation Complete",
                    format!("Installed {} {}", installed.name, installed.version),
                );
                return Ok(Json(installed));
            }
            Err(err) => {
                task_guard.fail(err.message.clone());
                return Err(err);
            }
        }
    }

    emit_modpack_progress(
        Some(&task_guard),
        "downloading",
        "Downloading Modpack Archive",
        1,
        2.0,
        "Fetching modpack package...",
        None,
        None,
        None,
        None,
        false,
    );
    let (tmp_path, fallback_name) = match download_url_to_temp_with_progress(
        &store.http,
        opts.url.trim(),
        Some(task_guard.cancel_token()),
        |loaded, total| {
            let pct = if total > 0 {
                2.0 + ((loaded.min(total) as f64 / total as f64) * 12.0)
            } else {
                6.0
            };
            emit_modpack_progress(
                Some(&task_guard),
                "downloading",
                "Downloading Modpack Archive",
                1,
                pct.min(14.0),
                "Downloading modpack archive...",
                None,
                None,
                Some(loaded),
                (total > 0).then_some(total),
                true,
            );
        },
    )
    .await
    {
        Ok(v) => v,
        Err(err) => {
            task_guard.fail(err.message.clone());
            return Err(err);
        }
    };
    let _guard = TempFileGuard(tmp_path.clone());
    match install_modpack_from_archive(&store, &id, &tmp_path, fallback_name, opts, Some(&task_guard)).await {
        Ok(installed) => {
            task_guard.complete(
                "Installation Complete",
                format!("Installed {} {}", installed.name, installed.version),
            );
            Ok(Json(installed))
        }
        Err(err) => {
            task_guard.fail(err.message.clone());
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_test_mrpack(path: &StdPath) {
        let script = r#"
import json, sys, zipfile
out = sys.argv[1]
idx = {
    "formatVersion": 1,
    "game": "minecraft",
    "versionId": "1.2.0",
    "name": "Test Pack",
    "summary": "A test modpack",
    "dependencies": {
        "minecraft": "1.21.4",
        "fabric-loader": "0.16.10"
    },
    "files": [
        {
            "path": "mods/client-only.jar",
            "env": {"client": "required", "server": "unsupported"},
            "downloads": ["https://example.invalid/client.jar"]
        },
        {
            "path": "mods/manual-mod.jar",
            "env": {"client": "required", "server": "required"},
            "downloads": []
        }
    ]
}
with zipfile.ZipFile(out, 'w') as zf:
    zf.writestr('modrinth.index.json', json.dumps(idx))
    zf.writestr('overrides/config/pack.toml', 'mode = "base"\n')
    zf.writestr('server-overrides/config/pack.toml', 'mode = "server"\n')
"#;
        let status = std::process::Command::new("python3")
            .arg("-c")
            .arg(script)
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[tokio::test]
    async fn inspect_and_extract_modrinth_mrpack() {
        let tmp = tempfile::tempdir().unwrap();
        let pack_path = tmp.path().join("test.mrpack");
        create_test_mrpack(&pack_path);

        let parsed = inspect_archive_sync(&pack_path, Some("test.mrpack")).unwrap();
        assert_eq!(parsed.manifest.format, ModpackFormat::Modrinth);
        assert_eq!(parsed.manifest.name, "Test Pack");
        assert_eq!(parsed.manifest.version, "1.2.0");
        assert_eq!(parsed.manifest.minecraft_version, "1.21.4");
        assert_eq!(parsed.manifest.loader, "fabric");
        assert_eq!(parsed.manifest.loader_version, "0.16.10");
        assert_eq!(parsed.manifest.total_files, 2);
        assert_eq!(parsed.manifest.server_files, 1);
        assert_eq!(parsed.manifest.client_only_files, 1);
        assert_eq!(
            parsed.manifest.user_required_files,
            vec!["mods/manual-mod.jar".to_string()]
        );

        let dest = tmp.path().join("srv");
        std::fs::create_dir_all(&dest).unwrap();
        let mut progress_updates = Vec::new();
        let extracted = extract_zip_prefixes_with_progress(
            &pack_path,
            &dest,
            &["overrides".to_string(), "server-overrides".to_string()],
            false,
            None,
            |pct, cur, tot, _bd, _bt, _msg| {
                progress_updates.push((pct, cur, tot));
            },
        )
        .await
        .unwrap();
        assert!(!progress_updates.is_empty());
        assert_eq!(progress_updates.last().unwrap().0, 100.0);
        assert!(extracted.contains(&"config/pack.toml".to_string()));
        assert_eq!(
            std::fs::read_to_string(dest.join("config/pack.toml")).unwrap(),
            "mode = \"server\"\n"
        );
    }

    #[test]
    fn parse_ftb_url_and_detect_ftb_packs() {
        assert_eq!(
            parse_ftb_url(
                "https://api.feed-the-beast.com/v1/modpacks/public/modpack/126/100596/server/linux"
            ),
            Some((126, 100596))
        );
        assert_eq!(
            parse_ftb_url("https://api.feed-the-beast.com/v1/modpacks/public/modpack/126/100596"),
            Some((126, 100596))
        );
        assert_eq!(parse_ftb_url("https://example.com/modpack.zip"), None);

        assert!(is_ftb_pack("FTB Presents Direwolf20 1.21", None, None));
        assert!(is_ftb_pack("Direwolf20", Some("FTB Team"), None));
        assert!(is_ftb_pack("StoneBlock 3", None, Some("ftb-stoneblock-3")));
        assert!(!is_ftb_pack("All the Mods 10", Some("ATMTeam"), Some("all-the-mods-10")));
    }
}

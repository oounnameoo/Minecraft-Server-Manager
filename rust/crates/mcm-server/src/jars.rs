use anyhow::{Context, Result, anyhow};
use serde_json::Value;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};

#[derive(Debug, Clone)]
pub struct JarProgressUpdate {
    pub stage: String,
    pub detail: String,
    pub percent: Option<f64>,
    pub loaded_bytes: u64,
    pub total_bytes: u64,
}

impl JarProgressUpdate {
    pub fn stage_only(stage: impl Into<String>, detail: impl Into<String>, percent: Option<f64>) -> Self {
        Self {
            stage: stage.into(),
            detail: detail.into(),
            percent,
            loaded_bytes: 0,
            total_bytes: 0,
        }
    }
}

pub type JarProgressFn = Arc<dyn Fn(JarProgressUpdate) + Send + Sync>;

#[allow(dead_code)]
pub async fn download_server_jar(
    client: &reqwest::Client,
    software: &str,
    version: &str,
    dest_dir: &Path,
    progress: Option<JarProgressFn>,
) -> Result<String> {
    let (jar_name, _) =
        download_server_jar_with_build(client, software, version, None, dest_dir, progress).await?;
    Ok(jar_name)
}

pub async fn download_server_jar_with_build(
    client: &reqwest::Client,
    software: &str,
    version: &str,
    build: Option<&str>,
    dest_dir: &Path,
    progress: Option<JarProgressFn>,
) -> Result<(String, String)> {
    let sw = software.trim().to_lowercase();
    let req_build = build.map(str::trim).filter(|b| !b.is_empty() && *b != "latest");
    if sw == "custom" {
        return Ok(("server.jar".to_string(), req_build.unwrap_or("").to_string()));
    }

    std::fs::create_dir_all(dest_dir).context("create server directory")?;
    if sw == "forge" {
        return install_forge_server(client, version, req_build, dest_dir, progress).await;
    }
    if sw == "neoforge" {
        return install_neoforge_server(client, version, req_build, dest_dir, progress).await;
    }
    if sw == "quilt" {
        return install_quilt_server(client, version, req_build, dest_dir, progress).await;
    }
    let jar_name = "server.jar".to_string();
    let dest_path = dest_dir.join(&jar_name);

    let stage = format!("Resolving {sw} {version}...");
    if let Some(cb) = &progress {
        cb(JarProgressUpdate::stage_only(&stage, "", Some(2.0)));
    }

    let (url, resolved_build) = match sw.as_str() {
        "paper" | "velocity" | "waterfall" => {
            resolve_papermc_url(client, &sw, version, req_build).await?
        }
        "purpur" => {
            let b = req_build.unwrap_or("latest");
            (
                format!("https://api.purpurmc.org/v2/purpur/{version}/{b}/download"),
                req_build.unwrap_or("").to_string(),
            )
        }
        "vanilla" => (resolve_vanilla_url(client, version).await?, version.to_string()),
        "fabric" => resolve_fabric_url(client, version, req_build).await?,
        other => return Err(anyhow!("unsupported server software: {other}")),
    };

    let dl_stage = format!("Downloading {sw} {version}...");
    download_to_file_with_progress(client, &url, &dest_path, &dl_stage, 2.0, 100.0, progress)
        .await
        .with_context(|| format!("download {sw} {version} from {url}"))?;

    Ok((jar_name, resolved_build))
}

async fn resolve_papermc_url(
    client: &reqwest::Client,
    project: &str,
    version: &str,
    build: Option<&str>,
) -> Result<(String, String)> {
    let builds_url =
        format!("https://fill.papermc.io/v3/projects/{project}/versions/{version}/builds");
    let val: Value = client
        .get(&builds_url)
        .header("User-Agent", "mcm/0.1.0")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    if let Some(req_b) = build
        && let Some(arr) = val.as_array()
        && let Some(matched) = arr
            .iter()
            .find(|b| b.get("id").and_then(|id| id.as_i64()).map(|n| n.to_string()).as_deref() == Some(req_b))
    {
        let single = Value::Array(vec![matched.clone()]);
        let url = extract_papermc_download_url(&single, project, version)?;
        return Ok((url, req_b.to_string()));
    }
    let url = extract_papermc_download_url(&val, project, version)?;
    let selected_id = val
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|b| b.get("channel").and_then(|c| c.as_str()) == Some("STABLE"))
                .or_else(|| arr.first())
        })
        .and_then(|b| b.get("id"))
        .and_then(|id| id.as_i64())
        .map(|n| n.to_string())
        .unwrap_or_default();
    Ok((url, selected_id))
}

fn extract_papermc_download_url(val: &Value, project: &str, version: &str) -> Result<String> {
    let builds = val
        .as_array()
        .ok_or_else(|| anyhow!("no builds found for {project} {version}"))?;
    let selected = builds
        .iter()
        .find(|b| b.get("channel").and_then(|c| c.as_str()) == Some("STABLE"))
        .or_else(|| builds.first())
        .ok_or_else(|| anyhow!("empty builds list for {project} {version}"))?;
    selected
        .pointer("/downloads/server:default/url")
        .and_then(|u| u.as_str())
        .or_else(|| {
            selected
                .get("downloads")
                .and_then(|d| d.as_object())
                .and_then(|map| map.values().next())
                .and_then(|entry| entry.get("url"))
                .and_then(|u| u.as_str())
        })
        .map(String::from)
        .ok_or_else(|| anyhow!("missing download url for {project} {version}"))
}

async fn resolve_vanilla_url(client: &reqwest::Client, version: &str) -> Result<String> {
    let manifest: Value = client
        .get("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let versions = manifest
        .get("versions")
        .and_then(|v| v.as_array())
        .ok_or_else(|| anyhow!("invalid mojang manifest"))?;
    let entry = versions
        .iter()
        .find(|v| v.get("id").and_then(|id| id.as_str()) == Some(version))
        .ok_or_else(|| anyhow!("vanilla version {version} not found"))?;
    let meta_url = entry
        .get("url")
        .and_then(|u| u.as_str())
        .ok_or_else(|| anyhow!("missing version meta url"))?;
    let meta: Value = client
        .get(meta_url)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let server_url = meta
        .pointer("/downloads/server/url")
        .and_then(|u| u.as_str())
        .ok_or_else(|| anyhow!("missing server download url for {version}"))?;
    Ok(server_url.to_string())
}

async fn resolve_fabric_url(
    client: &reqwest::Client,
    version: &str,
    build: Option<&str>,
) -> Result<(String, String)> {
    let loader = if let Some(b) = build {
        b.to_string()
    } else {
        let loaders: Value = client
            .get("https://meta.fabricmc.net/v2/versions/loader")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        loaders
            .as_array()
            .and_then(|arr| arr.first())
            .and_then(|v| v.get("version"))
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("no fabric loader version"))?
            .to_string()
    };

    let installers: Value = client
        .get("https://meta.fabricmc.net/v2/versions/installer")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let installer = installers
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|v| v.get("version"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| anyhow!("no fabric installer version"))?;

    Ok((
        format!(
            "https://meta.fabricmc.net/v2/versions/loader/{version}/{loader}/{installer}/server/jar"
        ),
        loader,
    ))
}

pub async fn list_versions(client: &reqwest::Client, software: &str) -> Result<Vec<String>> {
    let sw = software.trim().to_lowercase();
    match sw.as_str() {
        "paper" | "velocity" | "waterfall" => {
            let val: Value = client
                .get(format!("https://fill.papermc.io/v3/projects/{sw}"))
                .header("User-Agent", "mcm/0.1.0")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            Ok(extract_papermc_versions(&val))
        }
        "purpur" => {
            let val: Value = client
                .get("https://api.purpurmc.org/v2/purpur")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let mut versions: Vec<String> = val
                .get("versions")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            versions.reverse();
            Ok(versions)
        }
        "vanilla" => {
            let val: Value = client
                .get("https://piston-meta.mojang.com/mc/game/version_manifest_v2.json")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            Ok(val
                .get("versions")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter(|v| v.get("type").and_then(|t| t.as_str()) == Some("release"))
                        .filter_map(|v| v.get("id").and_then(|id| id.as_str()).map(String::from))
                        .collect()
                })
                .unwrap_or_default())
        }
        "fabric" => {
            let val: Value = client
                .get("https://meta.fabricmc.net/v2/versions/game")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            Ok(val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter(|v| v.get("stable").and_then(|s| s.as_bool()) == Some(true))
                        .filter_map(|v| {
                            v.get("version")
                                .and_then(|id| id.as_str())
                                .map(String::from)
                        })
                        .collect()
                })
                .unwrap_or_default())
        }
        "quilt" => {
            let val: Value = client
                .get("https://meta.quiltmc.org/v3/versions/game")
                .header("User-Agent", "mcm/0.1.0")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            Ok(val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter(|v| v.get("stable").and_then(|s| s.as_bool()) == Some(true))
                        .filter_map(|v| {
                            v.get("version")
                                .and_then(|id| id.as_str())
                                .map(String::from)
                        })
                        .collect()
                })
                .unwrap_or_default())
        }
        "forge" => {
            let val: Value = client
                .get("https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json")
                .header("User-Agent", "mcm/0.1.0")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let mut set = std::collections::BTreeSet::new();
            if let Some(promos) = val.get("promos").and_then(|p| p.as_object()) {
                for key in promos.keys() {
                    if let Some(ver) = key
                        .strip_suffix("-recommended")
                        .or_else(|| key.strip_suffix("-latest"))
                    {
                        set.insert(ver.to_string());
                    }
                }
            }
            let mut versions: Vec<String> = set.into_iter().collect();
            versions.sort_by_key(|v| std::cmp::Reverse(parse_version_group(v)));
            Ok(versions)
        }
        "neoforge" => {
            let xml = client
                .get("https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml")
                .header("User-Agent", "mcm/0.1.0")
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            let mut set = std::collections::BTreeSet::new();
            for nf in extract_xml_versions(&xml) {
                if let Some(mc) = neoforge_to_mc_version(&nf) {
                    set.insert(mc);
                }
            }
            let mut versions: Vec<String> = set.into_iter().collect();
            versions.sort_by_key(|v| std::cmp::Reverse(parse_version_group(v)));
            Ok(versions)
        }
        _ => Ok(vec![]),
    }
}

#[derive(serde::Serialize)]
pub struct JarBuildInfo {
    pub version: String,
    pub build: String,
    pub display: String,
}

pub async fn list_builds(
    client: &reqwest::Client,
    software: &str,
    version: &str,
) -> Result<Vec<JarBuildInfo>> {
    let sw = software.trim().to_lowercase();
    match sw.as_str() {
        "paper" | "velocity" | "waterfall" => {
            let val: Value = client
                .get(format!(
                    "https://fill.papermc.io/v3/projects/{sw}/versions/{version}/builds"
                ))
                .header("User-Agent", "mcm/0.1.0")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let builds = val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|b| {
                            let id = b.get("id")?.as_i64()?.to_string();
                            let channel = b.get("channel").and_then(|c| c.as_str()).unwrap_or("");
                            let display = if channel.is_empty() || channel == "STABLE" {
                                id.clone()
                            } else {
                                format!("{id} ({channel})")
                            };
                            Some(JarBuildInfo {
                                version: version.to_string(),
                                build: id,
                                display,
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(builds)
        }
        "purpur" => {
            let val: Value = client
                .get(format!("https://api.purpurmc.org/v2/purpur/{version}"))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let mut builds: Vec<JarBuildInfo> = val
                .pointer("/builds/all")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|b| b.as_str())
                        .map(|b| JarBuildInfo {
                            version: version.to_string(),
                            build: b.to_string(),
                            display: b.to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default();
            builds.reverse();
            Ok(builds)
        }
        "fabric" => {
            let val: Value = client
                .get("https://meta.fabricmc.net/v2/versions/loader")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            Ok(val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|b| b.get("version").and_then(|v| v.as_str()))
                        .take(25)
                        .map(|b| JarBuildInfo {
                            version: version.to_string(),
                            build: b.to_string(),
                            display: b.to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default())
        }
        "quilt" => {
            let val: Value = client
                .get("https://meta.quiltmc.org/v3/versions/loader")
                .header("User-Agent", "mcm/0.1.0")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            Ok(val
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .filter_map(|b| b.get("version").and_then(|v| v.as_str()))
                        .take(25)
                        .map(|b| JarBuildInfo {
                            version: version.to_string(),
                            build: b.to_string(),
                            display: b.to_string(),
                        })
                        .collect()
                })
                .unwrap_or_default())
        }
        "forge" => {
            let val: Value = client
                .get("https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json")
                .header("User-Agent", "mcm/0.1.0")
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let mut builds = Vec::new();
            if let Some(promos) = val.get("promos").and_then(|p| p.as_object()) {
                for suffix in ["recommended", "latest"] {
                    let key = format!("{version}-{suffix}");
                    if let Some(fv) = promos.get(&key).and_then(|v| v.as_str()) {
                        let fv_str = fv.to_string();
                        if !builds.iter().any(|b: &JarBuildInfo| b.build == fv_str) {
                            builds.push(JarBuildInfo {
                                version: version.to_string(),
                                build: fv_str.clone(),
                                display: format!("{fv_str} ({suffix})"),
                            });
                        }
                    }
                }
            }
            Ok(builds)
        }
        "neoforge" => {
            let xml = client
                .get("https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml")
                .header("User-Agent", "mcm/0.1.0")
                .send()
                .await?
                .error_for_status()?
                .text()
                .await?;
            let prefix = mc_to_neoforge_prefix(version);
            let mut builds: Vec<JarBuildInfo> = extract_xml_versions(&xml)
                .into_iter()
                .filter(|v| v.starts_with(&prefix))
                .map(|v| JarBuildInfo {
                    version: version.to_string(),
                    build: v.clone(),
                    display: v,
                })
                .collect();
            builds.reverse();
            builds.truncate(100);
            Ok(builds)
        }
        _ => Ok(vec![JarBuildInfo {
            version: version.to_string(),
            build: "latest".to_string(),
            display: "latest".to_string(),
        }]),
    }
}

async fn run_java_installer(
    dest_dir: &Path,
    installer_name: &str,
    args: &[&str],
    stage_label: &str,
    pct_start: f64,
    pct_end: f64,
    progress: Option<JarProgressFn>,
) -> Result<()> {
    let mut child = tokio::process::Command::new("java")
        .arg("-jar")
        .arg(installer_name)
        .args(args)
        .current_dir(dest_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("run java -jar {installer_name}"))?;

    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("capture installer stdout"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow!("capture installer stderr"))?;

    let stderr_task = tokio::spawn(async move {
        let mut buf = String::new();
        let _ = stderr.read_to_string(&mut buf).await;
        buf
    });

    if let Some(cb) = &progress {
        cb(JarProgressUpdate::stage_only(
            stage_label,
            "Starting installer...",
            Some(pct_start),
        ));
    }

    let mut stdout_log = Vec::new();
    let mut lines = BufReader::new(stdout).lines();
    let mut current_pct = pct_start;
    let span = (pct_end - pct_start).max(1.0);
    let mut dl_lines: u32 = 0;
    let mut proc_lines: u32 = 0;

    while let Some(line) = lines.next_line().await? {
        let trimmed = line.trim();
        if stdout_log.len() < 200 {
            stdout_log.push(trimmed.to_string());
        }
        if trimmed.is_empty() {
            continue;
        }
        let lower = trimmed.to_ascii_lowercase();
        let target_ratio = if lower.contains("successfully installed") || lower.contains("finished") {
            0.99
        } else if lower.contains("building processors")
            || lower.contains("patching")
            || lower.contains("remapping")
            || lower.contains("task:")
            || lower.contains("processing")
        {
            proc_lines = proc_lines.saturating_add(1);
            (0.68 + (proc_lines.min(25) as f64 / 25.0) * 0.28).min(0.96)
        } else if lower.contains("extracting") || lower.contains("unpacking") {
            0.60
        } else if lower.contains("downloading") || lower.contains("considering library") || lower.contains("validating") {
            dl_lines = dl_lines.saturating_add(1);
            (0.08 + (dl_lines.min(60) as f64 / 60.0) * 0.50).min(0.58)
        } else {
            ((current_pct - pct_start) / span + 0.005).min(0.95)
        };
        let next_pct = (pct_start + target_ratio * span).min(pct_end);
        if next_pct > current_pct {
            current_pct = next_pct;
        }
        if let Some(cb) = &progress {
            let detail = if trimmed.chars().count() > 96 {
                format!("{}...", trimmed.chars().take(93).collect::<String>())
            } else {
                trimmed.to_string()
            };
            cb(JarProgressUpdate::stage_only(
                stage_label,
                detail,
                Some((current_pct * 10.0).round() / 10.0),
            ));
        }
    }

    let status = child.wait().await?;
    let stderr_str = stderr_task.await.unwrap_or_default();
    if !status.success() {
        let tail = stdout_log
            .iter()
            .rev()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        return Err(anyhow!(
            "{installer_name} failed ({}): {} {}",
            status,
            tail.trim(),
            stderr_str.trim()
        ));
    }
    if let Some(cb) = &progress {
        cb(JarProgressUpdate::stage_only(
            stage_label,
            "Installer finished",
            Some(pct_end),
        ));
    }
    Ok(())
}

async fn download_to_file_with_progress(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    stage: &str,
    pct_start: f64,
    pct_end: f64,
    progress: Option<JarProgressFn>,
) -> Result<()> {
    let mut resp = client
        .get(url)
        .header("User-Agent", "mcm/0.1.0")
        .send()
        .await
        .with_context(|| format!("download {url}"))?;
    if !resp.status().is_success() {
        return Err(anyhow!(
            "upstream download failed ({}): {}",
            resp.status(),
            url
        ));
    }
    let total = resp.content_length().unwrap_or(0);
    let span = (pct_end - pct_start).max(0.0);
    if let Some(cb) = &progress {
        cb(JarProgressUpdate {
            stage: stage.to_string(),
            detail: String::new(),
            percent: Some(pct_start),
            loaded_bytes: 0,
            total_bytes: total,
        });
    }
    let mut file = tokio::fs::File::create(dest)
        .await
        .context("create destination file")?;
    let mut loaded: u64 = 0;
    let mut last_report: u64 = 0;
    while let Some(chunk) = resp.chunk().await? {
        file.write_all(&chunk).await?;
        loaded += chunk.len() as u64;
        if loaded - last_report >= 65_536 {
            last_report = loaded;
            if let Some(cb) = &progress {
                let pct = if total > 0 {
                    Some((pct_start + (loaded.min(total) as f64 / total as f64) * span).min(pct_end))
                } else {
                    None
                };
                cb(JarProgressUpdate {
                    stage: stage.to_string(),
                    detail: String::new(),
                    percent: pct,
                    loaded_bytes: loaded,
                    total_bytes: total,
                });
            }
        }
    }
    file.flush().await?;
    if let Some(cb) = &progress {
        cb(JarProgressUpdate {
            stage: stage.to_string(),
            detail: String::new(),
            percent: Some(pct_end),
            loaded_bytes: loaded,
            total_bytes: total.max(loaded),
        });
    }
    Ok(())
}

async fn install_forge_server(
    client: &reqwest::Client,
    version: &str,
    build: Option<&str>,
    dest_dir: &Path,
    progress: Option<JarProgressFn>,
) -> Result<(String, String)> {
    if let Some(cb) = &progress {
        cb(JarProgressUpdate::stage_only(
            format!("Resolving Forge {version}..."),
            "",
            Some(2.0),
        ));
    }
    let forge_ver = if let Some(b) = build {
        b.trim_start_matches(&format!("{version}-")).to_string()
    } else {
        let val: Value = client
            .get("https://files.minecraftforge.net/net/minecraftforge/forge/promotions_slim.json")
            .header("User-Agent", "mcm/0.1.0")
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let promos = val
            .get("promos")
            .and_then(|p| p.as_object())
            .ok_or_else(|| anyhow!("invalid forge promotions response"))?;
        promos
            .get(&format!("{version}-recommended"))
            .or_else(|| promos.get(&format!("{version}-latest")))
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow!("no forge build found for Minecraft {version}"))?
            .to_string()
    };

    let url = format!(
        "https://maven.minecraftforge.net/net/minecraftforge/forge/{version}-{forge_ver}/forge-{version}-{forge_ver}-installer.jar"
    );
    let installer_path = dest_dir.join("forge-installer.jar");
    download_to_file_with_progress(
        client,
        &url,
        &installer_path,
        &format!("Downloading Forge {version}-{forge_ver} installer..."),
        2.0,
        30.0,
        progress.clone(),
    )
    .await?;
    // Remove previous Forge loader dirs so unix_args.txt always resolves to the installed build
    let _ = std::fs::remove_dir_all(dest_dir.join("libraries/net/minecraftforge/forge"));
    run_java_installer(
        dest_dir,
        "forge-installer.jar",
        &["--installServer"],
        "Running Forge server installer...",
        30.0,
        98.0,
        progress,
    )
    .await?;
    let _ = std::fs::remove_file(&installer_path);
    let _ = std::fs::remove_file(dest_dir.join("forge-installer.jar.log"));

    for candidate in [
        format!("forge-{version}-{forge_ver}.jar"),
        format!("forge-{version}-{forge_ver}-universal.jar"),
    ] {
        let p = dest_dir.join(&candidate);
        if p.is_file() {
            let _ = std::fs::rename(&p, dest_dir.join("server.jar"));
            break;
        }
    }
    Ok(("server.jar".to_string(), forge_ver))
}

async fn install_neoforge_server(
    client: &reqwest::Client,
    version: &str,
    build: Option<&str>,
    dest_dir: &Path,
    progress: Option<JarProgressFn>,
) -> Result<(String, String)> {
    if let Some(cb) = &progress {
        cb(JarProgressUpdate::stage_only(
            format!("Resolving NeoForge {version}..."),
            "",
            Some(2.0),
        ));
    }
    let nf_ver = if let Some(b) = build {
        b.to_string()
    } else {
        let xml = client
            .get("https://maven.neoforged.net/releases/net/neoforged/neoforge/maven-metadata.xml")
            .header("User-Agent", "mcm/0.1.0")
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        let prefix = mc_to_neoforge_prefix(version);
        let matching: Vec<String> = extract_xml_versions(&xml)
            .into_iter()
            .filter(|v| v.starts_with(&prefix))
            .collect();
        matching
            .iter()
            .rfind(|v| !v.contains("-beta"))
            .or_else(|| matching.last())
            .ok_or_else(|| anyhow!("no neoforge build found for Minecraft {version}"))?
            .clone()
    };

    let url = format!(
        "https://maven.neoforged.net/releases/net/neoforged/neoforge/{nf_ver}/neoforge-{nf_ver}-installer.jar"
    );
    let installer_path = dest_dir.join("neoforge-installer.jar");
    download_to_file_with_progress(
        client,
        &url,
        &installer_path,
        &format!("Downloading NeoForge {nf_ver} installer..."),
        2.0,
        30.0,
        progress.clone(),
    )
    .await?;
    // Remove previous NeoForge loader dirs so unix_args.txt always resolves to the installed build
    let _ = std::fs::remove_dir_all(dest_dir.join("libraries/net/neoforged/neoforge"));
    run_java_installer(
        dest_dir,
        "neoforge-installer.jar",
        &["--installServer"],
        "Running NeoForge server installer...",
        30.0,
        98.0,
        progress,
    )
    .await?;
    let _ = std::fs::remove_file(&installer_path);
    let _ = std::fs::remove_file(dest_dir.join("neoforge-installer.jar.log"));
    Ok(("server.jar".to_string(), nf_ver))
}

async fn install_quilt_server(
    client: &reqwest::Client,
    version: &str,
    build: Option<&str>,
    dest_dir: &Path,
    progress: Option<JarProgressFn>,
) -> Result<(String, String)> {
    if let Some(cb) = &progress {
        cb(JarProgressUpdate::stage_only(
            format!("Resolving Quilt {version}..."),
            "",
            Some(2.0),
        ));
    }
    let installers: Value = client
        .get("https://meta.quiltmc.org/v3/versions/installer")
        .header("User-Agent", "mcm/0.1.0")
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let url = installers
        .as_array()
        .and_then(|arr| arr.first())
        .and_then(|v| v.get("url"))
        .and_then(|u| u.as_str())
        .ok_or_else(|| anyhow!("no quilt installer found"))?;
    let installer_path = dest_dir.join("quilt-installer.jar");
    download_to_file_with_progress(
        client,
        url,
        &installer_path,
        "Downloading Quilt installer...",
        2.0,
        30.0,
        progress.clone(),
    )
    .await?;
    let mut args = vec!["install", "server", version];
    if let Some(b) = build {
        args.push(b);
    }
    args.push("--download-server");
    args.push("--install-dir=.");
    run_java_installer(
        dest_dir,
        "quilt-installer.jar",
        &args,
        "Running Quilt server installer...",
        30.0,
        98.0,
        progress,
    )
    .await?;
    let _ = std::fs::remove_file(&installer_path);
    let launch_jar = dest_dir.join("quilt-server-launch.jar");
    if launch_jar.is_file() {
        let _ = std::fs::rename(&launch_jar, dest_dir.join("server.jar"));
    }
    Ok(("server.jar".to_string(), build.unwrap_or("").to_string()))
}

fn extract_xml_versions(xml: &str) -> Vec<String> {
    let mut versions = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<version>") {
        let after = &rest[start + "<version>".len()..];
        if let Some(end) = after.find("</version>") {
            let v = after[..end].trim();
            if !v.is_empty() {
                versions.push(v.to_string());
            }
            rest = &after[end + "</version>".len()..];
        } else {
            break;
        }
    }
    versions
}

fn mc_to_neoforge_prefix(mc: &str) -> String {
    let parts: Vec<&str> = mc.trim().split('.').collect();
    if parts.first() == Some(&"1") && parts.len() >= 2 {
        let minor = parts[1];
        let patch = parts.get(2).copied().unwrap_or("0");
        return format!("{minor}.{patch}.");
    }
    format!("{}.", mc.trim())
}

fn neoforge_to_mc_version(nf: &str) -> Option<String> {
    let parts: Vec<&str> = nf.split('.').collect();
    if parts.len() < 3 {
        return None;
    }
    let major: u32 = parts[0].parse().ok()?;
    if major >= 26 {
        let third = parts[2];
        if third == "0" {
            Some(format!("{}.{}", parts[0], parts[1]))
        } else {
            Some(format!("{}.{}.{}", parts[0], parts[1], third))
        }
    } else if parts[1] == "0" {
        Some(format!("1.{}", parts[0]))
    } else {
        Some(format!("1.{}.{}", parts[0], parts[1]))
    }
}

fn parse_version_group(group: &str) -> Vec<u32> {
    group
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .filter_map(|part| part.parse::<u32>().ok())
        .collect()
}

fn extract_papermc_versions(val: &Value) -> Vec<String> {
    if let Some(obj) = val.get("versions").and_then(|v| v.as_object()) {
        let mut groups: Vec<(&String, &Value)> = obj.iter().collect();
        groups.sort_by_key(|(b, _)| std::cmp::Reverse(parse_version_group(b)));
        let mut versions = Vec::new();
        for (_, list) in groups {
            if let Some(arr) = list.as_array() {
                for item in arr {
                    if let Some(ver) = item.as_str() {
                        versions.push(ver.to_string());
                    }
                }
            }
        }
        return versions;
    }

    let mut versions: Vec<String> = val
        .get("versions")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    versions.reverse();
    versions
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extract_papermc_versions_orders_groups_newest_first() {
        let payload = json!({
            "project": { "id": "paper", "name": "Paper" },
            "versions": {
                "1.8": ["1.8.8"],
                "1.21": ["1.21.11", "1.21.4"],
                "26.1": ["26.1.2", "26.1.1"],
                "1.20": ["1.20.6", "1.20.4"]
            }
        });
        assert_eq!(
            extract_papermc_versions(&payload),
            vec![
                "26.1.2", "26.1.1", "1.21.11", "1.21.4", "1.20.6", "1.20.4", "1.8.8"
            ]
        );
    }

    #[test]
    fn extract_papermc_download_url_prefers_stable_build() {
        let payload = json!([
            {
                "id": 233,
                "channel": "EXPERIMENTAL",
                "downloads": {
                    "server:default": {
                        "url": "https://fill-data.papermc.io/v1/objects/exp/paper-exp.jar"
                    }
                }
            },
            {
                "id": 232,
                "channel": "STABLE",
                "downloads": {
                    "server:default": {
                        "url": "https://fill-data.papermc.io/v1/objects/stable/paper-232.jar"
                    }
                }
            }
        ]);
        let url = extract_papermc_download_url(&payload, "paper", "1.21.4").unwrap();
        assert_eq!(
            url,
            "https://fill-data.papermc.io/v1/objects/stable/paper-232.jar"
        );
    }
}

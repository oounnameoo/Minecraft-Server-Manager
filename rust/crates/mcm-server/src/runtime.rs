use anyhow::{Context, Result, anyhow};
use rusqlite::{Connection, params};
use serde::Serialize;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{Mutex as AsyncMutex, broadcast};

const MAX_LOG_LINES: usize = 1000;

#[derive(Debug, Clone, Serialize)]
pub struct ProcessStats {
    pub cpu_percent: f64,
    pub memory_used_mb: f64,
    pub memory_limit_mb: f64,
    pub memory_percent: f64,
    pub network_rx_bytes: u64,
    pub network_tx_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct StartOpts {
    pub server_id: String,
    pub server_dir: PathBuf,
    pub ram_mb: i64,
    #[allow(dead_code)]
    pub memory_limit_mb: i64,
    pub java_version: i64,
    pub start_command: String,
    pub host_port: u16,
}

struct RunningProcess {
    pid: Option<u32>,
    child: Child,
    stdin: Option<ChildStdin>,
    logs: Arc<Mutex<VecDeque<String>>>,
    perf_logs: Arc<Mutex<VecDeque<String>>>,
    suppress_spark_until: Arc<Mutex<Option<std::time::Instant>>>,
    log_tx: broadcast::Sender<String>,
    net_rx_baseline: u64,
    net_tx_baseline: u64,
    last_cpu_sample: Arc<Mutex<Option<(u64, std::time::Instant)>>>,
}

#[derive(Clone)]
pub struct NativeRuntime {
    processes: Arc<AsyncMutex<HashMap<String, RunningProcess>>>,
    db: Arc<Mutex<Connection>>,
}

impl NativeRuntime {
    pub fn new(db: Arc<Mutex<Connection>>) -> Self {
        Self {
            processes: Arc::new(AsyncMutex::new(HashMap::new())),
            db,
        }
    }

    pub async fn java_version_string(&self) -> Option<String> {
        let out = Command::new("java").arg("-version").output().await.ok()?;
        let text = String::from_utf8_lossy(&out.stderr).to_string()
            + &String::from_utf8_lossy(&out.stdout);
        text.lines().next().map(|s| s.trim().to_string())
    }

    pub fn java_bin_candidates(java_version: i64, arch: &str) -> Vec<String> {
        if java_version <= 0 {
            return Vec::new();
        }
        let arch_suffixes: &[&str] = match arch {
            "x86_64" | "amd64" => &["amd64", "x86_64", "arm64", "aarch64"],
            "aarch64" | "arm64" => &["arm64", "aarch64", "amd64", "x86_64"],
            _ => &["amd64", "x86_64", "arm64", "aarch64"],
        };
        let mut candidates = Vec::with_capacity(arch_suffixes.len() * 3 + 3);
        for suffix in arch_suffixes {
            candidates.push(format!(
                "/usr/lib/jvm/java-{java_version}-openjdk-{suffix}/bin/java"
            ));
            candidates.push(format!(
                "/usr/lib/jvm/temurin-{java_version}-jre-{suffix}/bin/java"
            ));
            candidates.push(format!(
                "/usr/lib/jvm/temurin-{java_version}-jdk-{suffix}/bin/java"
            ));
        }
        candidates.push(format!("/usr/lib/jvm/java-{java_version}-openjdk/bin/java"));
        candidates.push(format!("/usr/lib/jvm/temurin-{java_version}-jre/bin/java"));
        candidates.push(format!("/usr/lib/jvm/temurin-{java_version}-jdk/bin/java"));
        candidates
    }

    pub fn resolve_java_bin(java_version: i64) -> String {
        for c in Self::java_bin_candidates(java_version, std::env::consts::ARCH) {
            if Path::new(&c).exists() {
                return c;
            }
        }
        "java".to_string()
    }

    pub async fn is_running(&self, server_id: &str) -> bool {
        let mut procs = self.processes.lock().await;
        if let Some(p) = procs.get_mut(server_id) {
            match p.child.try_wait() {
                Ok(None) => return true,
                _ => {
                    procs.remove(server_id);
                    return false;
                }
            }
        }
        false
    }

    pub async fn start(&self, opts: StartOpts) -> Result<u32> {
        if self.is_running(&opts.server_id).await {
            let procs = self.processes.lock().await;
            return Ok(procs.get(&opts.server_id).and_then(|p| p.pid).unwrap_or(0));
        }

        std::fs::create_dir_all(&opts.server_dir).context("create server dir")?;

        // Auto-accept EULA if missing
        let eula_path = opts.server_dir.join("eula.txt");
        if !eula_path.exists() {
            let _ = std::fs::write(&eula_path, "eula=true\n");
        }

        // Keep server.properties port synced with the configured host_port
        if opts.host_port > 0 {
            sync_server_properties_port(&opts.server_dir, opts.host_port);
        }

        let mut cmd = if !opts.start_command.trim().is_empty() {
            let mut c = Command::new("sh");
            c.arg("-c").arg(opts.start_command.trim());
            c
        } else {
            let java_bin = Self::resolve_java_bin(opts.java_version);
            let xms_mb = opts.ram_mb.clamp(128, 512);
            let mut c = Command::new(java_bin);
            c.arg(format!("-Xms{}M", xms_mb))
                .arg(format!("-Xmx{}M", opts.ram_mb))
                .arg("-XX:+UseG1GC")
                .arg("-XX:+ParallelRefProcEnabled")
                .arg("-XX:MaxGCPauseMillis=200");
            if opts.server_dir.join("server.jar").is_file() {
                c.arg("-jar").arg("server.jar").arg("nogui");
            } else if let Some(unix_args) = find_unix_args(&opts.server_dir) {
                c.arg(format!("@{unix_args}")).arg("nogui");
            } else {
                c.arg("-jar").arg("server.jar").arg("nogui");
            }
            c
        };

        cmd.current_dir(&opts.server_dir)
            .env("SERVER_RAM_MB", opts.ram_mb.to_string())
            .env("SERVER_PORT", opts.host_port.to_string())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = cmd.spawn().context("spawn minecraft server process")?;
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();

        let logs = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_LINES)));
        let perf_logs = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_LOG_LINES)));
        let suppress_spark_until = Arc::new(Mutex::new(None));
        let (log_tx, _) = broadcast::channel(256);

        if let Some(out) = stdout {
            let logs_clone = logs.clone();
            let perf_clone = perf_logs.clone();
            let suppress_clone = suppress_spark_until.clone();
            let tx_clone = log_tx.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(out).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    push_log(&logs_clone, &perf_clone, &suppress_clone, &tx_clone, line);
                }
            });
        }

        if let Some(err) = stderr {
            let logs_clone = logs.clone();
            let perf_clone = perf_logs.clone();
            let suppress_clone = suppress_spark_until.clone();
            let tx_clone = log_tx.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    push_log(&logs_clone, &perf_clone, &suppress_clone, &tx_clone, line);
                }
            });
        }

        let (net_rx_baseline, net_tx_baseline) = match pid {
            Some(p) => read_proc_net_dev(&format!("/proc/{p}/net/dev")).await,
            None => (0, 0),
        };

        let mut procs = self.processes.lock().await;
        procs.insert(
            opts.server_id.clone(),
            RunningProcess {
                pid,
                child,
                stdin,
                logs,
                perf_logs,
                suppress_spark_until,
                log_tx,
                net_rx_baseline,
                net_tx_baseline,
                last_cpu_sample: Arc::new(Mutex::new(None)),
            },
        );

        // Background watcher to update DB state when process exits
        let procs_ref = self.processes.clone();
        let db_ref = self.db.clone();
        let sid = opts.server_id;
        let watched_pid = pid;
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                let exited = {
                    let mut map = procs_ref.lock().await;
                    match map.get_mut(&sid) {
                        Some(p) if p.pid == watched_pid => {
                            if matches!(p.child.try_wait(), Ok(Some(_)) | Err(_)) {
                                map.remove(&sid);
                                true
                            } else {
                                false
                            }
                        }
                        _ => return,
                    }
                };
                if exited {
                    if let Ok(conn) = db_ref.lock() {
                        let now = chrono::Utc::now().to_rfc3339();
                        let _ = conn.execute(
                            "UPDATE servers SET state='stopped', updated_at=?1 WHERE id=?2",
                            params![now, sid],
                        );
                    }
                    break;
                }
            }
        });

        Ok(pid.unwrap_or(0))
    }

    pub async fn send_command(&self, server_id: &str, command: &str) -> Result<()> {
        self.write_stdin(server_id, command, false).await
    }

    /// Send an automated performance poll command (`spark tps` / `tps`) and
    /// suppress its output from the user-facing console for a short window,
    /// while still capturing it in `perf_logs` for metrics parsing.
    #[allow(dead_code)]
    pub async fn send_silent_perf_command(&self, server_id: &str, command: &str) -> Result<()> {
        self.write_stdin(server_id, command, true).await
    }

    async fn write_stdin(
        &self,
        server_id: &str,
        command: &str,
        suppress_spark: bool,
    ) -> Result<()> {
        let mut procs = self.processes.lock().await;
        let proc = procs
            .get_mut(server_id)
            .ok_or_else(|| anyhow!("server is not running"))?;
        if suppress_spark {
            *proc.suppress_spark_until.lock().unwrap() =
                Some(std::time::Instant::now() + std::time::Duration::from_secs(2));
        }
        let stdin = proc
            .stdin
            .as_mut()
            .ok_or_else(|| anyhow!("server stdin closed"))?;
        let command = command.trim_end_matches(['\r', '\n']);
        // An embedded line break would smuggle a second command into stdin.
        if command.contains(['\r', '\n']) {
            return Err(anyhow!("command must be a single line"));
        }
        let line = format!("{command}\n");
        stdin
            .write_all(line.as_bytes())
            .await
            .context("write command to stdin")?;
        stdin.flush().await.ok();
        Ok(())
    }

    pub async fn stop(&self, server_id: &str, timeout_secs: u64) -> Result<()> {
        let _ = self.send_command(server_id, "stop").await;
        for _ in 0..(timeout_secs * 2) {
            if !self.is_running(server_id).await {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
        self.kill(server_id).await
    }

    pub async fn kill(&self, server_id: &str) -> Result<()> {
        let mut procs = self.processes.lock().await;
        if let Some(mut p) = procs.remove(server_id) {
            let _ = p.child.kill().await;
            let _ = p.child.wait().await;
        }
        Ok(())
    }

    pub async fn logs_tail(&self, server_id: &str, server_dir: &Path, tail: usize) -> Vec<String> {
        let procs = self.processes.lock().await;
        if let Some(p) = procs.get(server_id) {
            let guard = p.logs.lock().unwrap();
            let skip = guard.len().saturating_sub(tail);
            return guard.iter().skip(skip).cloned().collect();
        }
        drop(procs);

        let latest = server_dir.join("logs").join("latest.log");
        if let Ok(content) = tokio::fs::read_to_string(&latest).await {
            let all: Vec<String> = content.lines().map(String::from).collect();
            let skip = all.len().saturating_sub(tail);
            return all.into_iter().skip(skip).collect();
        }
        Vec::new()
    }

    pub async fn perf_logs_tail(
        &self,
        server_id: &str,
        server_dir: &Path,
        tail: usize,
    ) -> Vec<String> {
        let procs = self.processes.lock().await;
        if let Some(p) = procs.get(server_id) {
            let guard = p.perf_logs.lock().unwrap();
            let skip = guard.len().saturating_sub(tail);
            return guard.iter().skip(skip).cloned().collect();
        }
        drop(procs);

        self.logs_tail(server_id, server_dir, tail).await
    }

    pub async fn subscribe_logs(
        &self,
        server_id: &str,
    ) -> Option<(Vec<String>, broadcast::Receiver<String>)> {
        let procs = self.processes.lock().await;
        let p = procs.get(server_id)?;
        let snapshot: Vec<String> = p.logs.lock().unwrap().iter().cloned().collect();
        let rx = p.log_tx.subscribe();
        Some((snapshot, rx))
    }

    pub async fn stats(&self, server_id: &str, ram_mb: i64) -> ProcessStats {
        let (pid, base_rx, base_tx, last_cpu_sample) = {
            let procs = self.processes.lock().await;
            match procs.get(server_id) {
                Some(p) => (
                    p.pid,
                    p.net_rx_baseline,
                    p.net_tx_baseline,
                    Some(p.last_cpu_sample.clone()),
                ),
                None => (None, 0, 0, None),
            }
        };
        let mut mem_used_mb = 0.0;
        let mut cpu_percent = 0.0;
        let mut network_rx_bytes = 0;
        let mut network_tx_bytes = 0;
        if let Some(pid) = pid {
            let (rss_mb, total_ticks) = tokio::task::spawn_blocking(move || {
                read_process_tree_stats(pid)
            })
            .await
            .unwrap_or((0.0, 0));
            mem_used_mb = rss_mb;

            if let Some(sample_lock) = last_cpu_sample {
                let now = std::time::Instant::now();
                let mut guard = sample_lock.lock().unwrap();
                if let Some((prev_ticks, prev_time)) = *guard {
                    let elapsed = now.duration_since(prev_time).as_secs_f64();
                    if elapsed > 0.05 {
                        let delta_ticks = total_ticks.saturating_sub(prev_ticks) as f64;
                        let clk_tck = linux_clk_tck();
                        cpu_percent = ((delta_ticks / clk_tck) / elapsed) * 100.0;
                    }
                }
                *guard = Some((total_ticks, now));
            }

            let (rx, tx) = read_proc_net_dev(&format!("/proc/{pid}/net/dev")).await;
            network_rx_bytes = rx.saturating_sub(base_rx);
            network_tx_bytes = tx.saturating_sub(base_tx);
        }
        let limit_mb = ram_mb.max(1) as f64;
        ProcessStats {
            cpu_percent,
            memory_used_mb: mem_used_mb,
            memory_limit_mb: limit_mb,
            memory_percent: (mem_used_mb / limit_mb) * 100.0,
            network_rx_bytes,
            network_tx_bytes,
        }
    }
}

fn linux_clk_tck() -> f64 {
    static CLK: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *CLK.get_or_init(|| {
        std::process::Command::new("getconf")
            .arg("CLK_TCK")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8_lossy(&o.stdout).trim().parse::<f64>().ok())
            .filter(|v| *v > 0.0)
            .unwrap_or(100.0)
    })
}

/// Parses `(ppid, utime + stime)` from a `/proc/<pid>/stat` line.
fn parse_proc_stat(content: &str) -> Option<(u32, u64)> {
    let rparen = content.rfind(')')?;
    let after = content.get(rparen + 2..)?;
    let mut fields = after.split_whitespace();
    let _state = fields.next()?;
    let ppid: u32 = fields.next()?.parse().ok()?;
    // After state(0), ppid(1): pgrp(2), session(3), tty_nr(4), tpgid(5),
    // flags(6), minflt(7), cminflt(8), majflt(9), cmajflt(10), utime(11), stime(12)
    let utime: u64 = fields.nth(9)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    Some((ppid, utime.saturating_add(stime)))
}

fn read_proc_vmrss_kb(pid: u32) -> f64 {
    let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
        return 0.0;
    };
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:")
            && let Some(kb_str) = rest.split_whitespace().next()
            && let Ok(kb) = kb_str.parse::<f64>()
        {
            return kb;
        }
    }
    0.0
}

fn read_process_tree_stats(root_pid: u32) -> (f64, u64) {
    let mut children_map: HashMap<u32, Vec<u32>> = HashMap::new();
    let mut ticks_map: HashMap<u32, u64> = HashMap::new();

    if let Ok(entries) = std::fs::read_dir("/proc") {
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if let Ok(stat) = std::fs::read_to_string(entry.path().join("stat"))
                && let Some((ppid, ticks)) = parse_proc_stat(&stat)
            {
                children_map.entry(ppid).or_default().push(pid);
                ticks_map.insert(pid, ticks);
            }
        }
    }

    let mut stack = vec![root_pid];
    let mut visited = std::collections::HashSet::new();
    let mut total_rss_kb = 0.0;
    let mut total_ticks = 0u64;

    while let Some(pid) = stack.pop() {
        if !visited.insert(pid) {
            continue;
        }
        total_rss_kb += read_proc_vmrss_kb(pid);
        if let Some(&t) = ticks_map.get(&pid) {
            total_ticks = total_ticks.saturating_add(t);
        }
        if let Some(kids) = children_map.get(&pid) {
            stack.extend(kids.iter().copied());
        }
    }

    (total_rss_kb / 1024.0, total_ticks)
}

pub(crate) async fn read_proc_net_dev(path: &str) -> (u64, u64) {
    let Ok(content) = tokio::fs::read_to_string(path).await else {
        return (0, 0);
    };
    let mut rx_total = 0u64;
    let mut tx_total = 0u64;
    for line in content.lines().skip(2) {
        let Some((iface, rest)) = line.split_once(':') else {
            continue;
        };
        if iface.trim() == "lo" {
            continue;
        }
        let mut cols = rest.split_whitespace();
        let rx = cols.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        let tx = cols.nth(7).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
        rx_total = rx_total.saturating_add(rx);
        tx_total = tx_total.saturating_add(tx);
    }
    (rx_total, tx_total)
}

fn is_spark_tps_output(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed.contains("[⚡]")
        || trimmed.contains("[?]")
        || trimmed.contains("TPS from last")
        || trimmed.contains("Tick durations (")
        || trimmed.contains("CPU usage from last")
        || trimmed.ends_with("(system)")
        || trimmed.ends_with("(process)")
}

fn push_ring(ring: &Arc<Mutex<VecDeque<String>>>, line: String) {
    let mut guard = ring.lock().unwrap();
    if guard.len() >= MAX_LOG_LINES {
        guard.pop_front();
    }
    guard.push_back(line);
}

fn push_log(
    logs: &Arc<Mutex<VecDeque<String>>>,
    perf_logs: &Arc<Mutex<VecDeque<String>>>,
    suppress_spark_until: &Arc<Mutex<Option<std::time::Instant>>>,
    tx: &broadcast::Sender<String>,
    line: String,
) {
    push_ring(perf_logs, line.clone());

    let suppressed = {
        let mut guard = suppress_spark_until.lock().unwrap();
        match *guard {
            Some(until) if std::time::Instant::now() < until => is_spark_tps_output(&line),
            Some(_) => {
                *guard = None;
                false
            }
            None => false,
        }
    };
    if suppressed {
        return;
    }

    push_ring(logs, line.clone());
    let _ = tx.send(line);
}

pub fn find_unix_args(server_dir: &Path) -> Option<String> {
    let lib_dir = server_dir.join("libraries");
    if !lib_dir.is_dir() {
        return None;
    }
    let mut stack = vec![lib_dir];
    while let Some(dir) = stack.pop() {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.file_name().and_then(|n| n.to_str()) == Some("unix_args.txt")
                    && let Ok(rel) = path.strip_prefix(server_dir)
                {
                    return Some(rel.to_string_lossy().to_string());
                }
            }
        }
    }
    None
}

pub fn sync_server_properties_port(server_dir: &Path, port: u16) {
    if port == 0 {
        return;
    }
    let _ = std::fs::create_dir_all(server_dir);
    let props_path = server_dir.join("server.properties");
    if !props_path.exists() {
        let _ = std::fs::write(&props_path, format!("server-port={port}\n"));
        return;
    }
    let Ok(content) = std::fs::read_to_string(&props_path) else {
        return;
    };
    let mut found_server_port = false;
    let mut out_lines: Vec<String> = Vec::new();
    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && let Some((k, _)) = trimmed.split_once('=')
        {
            match k.trim() {
                "server-port" => {
                    out_lines.push(format!("server-port={port}"));
                    found_server_port = true;
                    continue;
                }
                "query.port" => {
                    out_lines.push(format!("query.port={port}"));
                    continue;
                }
                _ => {}
            }
        }
        out_lines.push(line.to_string());
    }
    if !found_server_port {
        out_lines.push(format!("server-port={port}"));
    }
    let mut updated = out_lines.join("\n");
    updated.push('\n');
    let _ = std::fs::write(&props_path, updated);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn push_log_suppresses_spark_tps_only_during_active_window() {
        let logs = Arc::new(Mutex::new(VecDeque::new()));
        let perf_logs = Arc::new(Mutex::new(VecDeque::new()));
        let suppress_until = Arc::new(Mutex::new(Some(Instant::now() + Duration::from_secs(5))));
        let (tx, mut rx) = broadcast::channel(32);

        let spark_lines = [
            "[16:45:12 INFO]: [?] TPS from last 5s, 10s, 1m, 5m, 15m:",
            "[16:45:12 INFO]: [?]  20.0, 20.0, *20.0, *20.0, *20.0",
            "[16:45:12 INFO]: [?] ",
            "[16:45:12 INFO]: [?] Tick durations (min/med/95%ile/max ms) from last 10s, 1m:",
            "[16:45:12 INFO]: [?]  0.2/1.6/2.6/9.6;  0.2/2.0/3.6/71.7",
            "[16:45:12 INFO]: [?] CPU usage from last 10s, 1m, 15m:",
            "[16:45:12 INFO]: [?]  1%, 1%, 1%  (system)",
            "[16:45:12 INFO]: [?]  1%, 1%, 1%  (process)",
        ];
        for l in spark_lines {
            push_log(&logs, &perf_logs, &suppress_until, &tx, l.to_string());
        }
        // Normal server output during suppression still shows in console
        push_log(
            &logs,
            &perf_logs,
            &suppress_until,
            &tx,
            "[16:45:13 INFO]: Done (2.1s)! For help, type \"help\"".to_string(),
        );

        assert_eq!(perf_logs.lock().unwrap().len(), 9);
        assert_eq!(logs.lock().unwrap().len(), 1);
        assert_eq!(
            rx.try_recv().unwrap(),
            "[16:45:13 INFO]: Done (2.1s)! For help, type \"help\""
        );
        assert!(rx.try_recv().is_err());

        // Once the window expires (e.g. manual `spark tps`), output is visible again
        *suppress_until.lock().unwrap() = Some(Instant::now() - Duration::from_secs(1));
        push_log(
            &logs,
            &perf_logs,
            &suppress_until,
            &tx,
            "[16:46:00 INFO]: [?] TPS from last 5s, 10s, 1m, 5m, 15m:".to_string(),
        );
        assert_eq!(logs.lock().unwrap().len(), 2);
        assert!(suppress_until.lock().unwrap().is_none());
        assert!(rx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn read_proc_net_dev_sums_non_loopback_interfaces() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("net_dev");
        let sample = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 1000000     100    0    0    0     0          0         0  2000000     100    0    0    0     0       0          0
  eth0:    1500      10    0    0    0     0          0         0     2500      12    0    0    0     0       0          0
  eth1:     500       5    0    0    0     0          0         0      700       8    0    0    0     0       0          0
";
        tokio::fs::write(&path, sample).await.unwrap();
        let (rx, tx) = read_proc_net_dev(path.to_str().unwrap()).await;
        assert_eq!(rx, 2000);
        assert_eq!(tx, 3200);
    }

    #[test]
    fn parse_proc_stat_handles_parens_and_spaces_in_comm() {
        let sample = "200 (java (mc)) S 1 200 200 0 -1 4194304 100 0 2 0 450 120 0 0 20 0 42 0 1234";
        let (ppid, ticks) = parse_proc_stat(sample).unwrap();
        assert_eq!(ppid, 1);
        assert_eq!(ticks, 570);
    }

    #[test]
    fn sync_server_properties_port_updates_existing_and_creates_missing() {
        let dir = tempfile::tempdir().unwrap();
        let props = dir.path().join("server.properties");

        // Creates file when missing
        sync_server_properties_port(dir.path(), 25566);
        assert_eq!(std::fs::read_to_string(&props).unwrap(), "server-port=25566\n");

        // Updates existing server-port and query.port while preserving comments and other keys
        std::fs::write(
            &props,
            "#Minecraft server properties\nmotd=Hello\nserver-port=25565\nquery.port=25565\npvp=true\n",
        )
        .unwrap();
        sync_server_properties_port(dir.path(), 25570);
        let updated = std::fs::read_to_string(&props).unwrap();
        assert!(updated.contains("#Minecraft server properties\n"));
        assert!(updated.contains("motd=Hello\n"));
        assert!(updated.contains("server-port=25570\n"));
        assert!(updated.contains("query.port=25570\n"));
        assert!(updated.contains("pvp=true\n"));
        assert!(!updated.contains("25565"));

        // Appends server-port when missing from an existing file
        std::fs::write(&props, "motd=NoPort\n").unwrap();
        sync_server_properties_port(dir.path(), 25571);
        assert_eq!(
            std::fs::read_to_string(&props).unwrap(),
            "motd=NoPort\nserver-port=25571\n"
        );
    }

    #[test]
    fn java_bin_candidates_prioritize_host_architecture() {
        let x64 = NativeRuntime::java_bin_candidates(21, "x86_64");
        assert_eq!(x64[0], "/usr/lib/jvm/java-21-openjdk-amd64/bin/java");
        assert_eq!(x64[1], "/usr/lib/jvm/temurin-21-jre-amd64/bin/java");
        assert_eq!(x64[2], "/usr/lib/jvm/temurin-21-jdk-amd64/bin/java");
        assert!(
            x64.iter().position(|p| p.contains("-amd64")).unwrap()
                < x64.iter().position(|p| p.contains("-arm64")).unwrap()
        );

        let arm = NativeRuntime::java_bin_candidates(21, "aarch64");
        assert_eq!(arm[0], "/usr/lib/jvm/java-21-openjdk-arm64/bin/java");
        assert_eq!(arm[1], "/usr/lib/jvm/temurin-21-jre-arm64/bin/java");
        assert_eq!(arm[2], "/usr/lib/jvm/temurin-21-jdk-arm64/bin/java");
        assert!(
            arm.iter().position(|p| p.contains("-arm64")).unwrap()
                < arm.iter().position(|p| p.contains("-amd64")).unwrap()
        );

        assert!(NativeRuntime::java_bin_candidates(0, "aarch64").is_empty());
    }
}

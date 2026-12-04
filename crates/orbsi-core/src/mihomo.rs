use serde::Deserialize;
use std::fs::{self, OpenOptions};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;
use tokio::task::AbortHandle;

use crate::config::{AppPaths, AppSettings, NodeItem, ProxyMode};
use crate::core_binary::{locate_and_verify_core, locate_helper_exe};
use crate::helper_proto::{
    HelperPingResponse, HelperStartRequest, HelperStartResponse, HelperStopResponse,
    HELPER_PROTOCOL_VERSION,
};
use crate::parser::{
    build_runtime_config, decode_base64_utf8, decode_percent_utf8, RuntimeConfigOptions,
};
use crate::win_net::{
    flush_windows_dns_cache, install_helper_via_uac, is_process_elevated, query_helper_state,
    HelperServiceState,
};

#[derive(Debug, Clone)]
pub struct FetchedSubscription {
    pub content: String,
    pub suggested_name: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct TrafficSample {
    pub up_bytes_per_sec: u64,
    pub down_bytes_per_sec: u64,
}

#[derive(Debug, Clone)]
pub struct ActiveSession {
    pub controller_addr: String,
    pub controller_secret: String,
    pub primary_group: String,
    pub core_version: String,
    pub using_helper: bool,
    pub helper_port: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct MihomoVersionResp {
    version: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MihomoDelayResp {
    delay: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct MihomoTrafficResp {
    up: u64,
    down: u64,
}

#[derive(Debug, Deserialize)]
struct MihomoConnectionsResp {
    connections: Option<Vec<MihomoConnItem>>,
}

#[derive(Debug, Deserialize)]
struct MihomoConnItem {
    id: String,
    chains: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
struct MihomoRuleProvidersResp {
    providers: Option<std::collections::HashMap<String, MihomoRuleProviderItem>>,
}

#[derive(Debug, Deserialize)]
struct MihomoRuleProviderItem {
    #[serde(rename = "ruleCount")]
    rule_count: Option<usize>,
}

#[derive(Clone)]
pub struct ProxyEngine {
    paths: AppPaths,
    http: reqwest::Client,
    inner: Arc<Mutex<EngineInner>>,
}

struct TrafficStreamShared {
    up_bps: AtomicU64,
    down_bps: AtomicU64,
    /// Epoch milliseconds of the last valid traffic tick (or stream start).
    last_seen_ms: AtomicU64,
    /// Set to `false` if the persistent `/traffic` stream disconnects and cannot reconnect.
    alive: AtomicBool,
}

impl TrafficStreamShared {
    fn new() -> Self {
        Self {
            up_bps: AtomicU64::new(0),
            down_bps: AtomicU64::new(0),
            last_seen_ms: AtomicU64::new(now_epoch_ms()),
            alive: AtomicBool::new(true),
        }
    }
}

struct EngineInner {
    session: Option<ActiveSession>,
    direct_child: Option<Child>,
    #[cfg(windows)]
    direct_job: Option<WinJobHandle>,
    traffic_shared: Option<Arc<TrafficStreamShared>>,
    traffic_abort: Option<AbortHandle>,
}

#[cfg(windows)]
struct WinJobHandle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
unsafe impl Send for WinJobHandle {}

#[cfg(windows)]
impl Drop for WinJobHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(self.0);
            }
        }
    }
}

impl ProxyEngine {
    pub fn new(paths: AppPaths) -> Self {
        let http = reqwest::Client::builder()
            .no_proxy()
            .connect_timeout(Duration::from_secs(4))
            .timeout(Duration::from_secs(8))
            .build()
            .expect("build loopback http client");
        Self {
            paths,
            http,
            inner: Arc::new(Mutex::new(EngineInner {
                session: None,
                direct_child: None,
                #[cfg(windows)]
                direct_job: None,
                traffic_shared: None,
                traffic_abort: None,
            })),
        }
    }

    pub fn paths(&self) -> &AppPaths {
        &self.paths
    }

    pub async fn active_session(&self) -> Option<ActiveSession> {
        self.inner.lock().await.session.clone()
    }

    /// Downloads a remote subscription URL and extracts any server-provided profile title
    /// (`profile-title` or `Content-Disposition` filename).
    pub async fn fetch_subscription_url(&self, raw_url: &str) -> Result<FetchedSubscription, String> {
        let trimmed = raw_url.trim();
        if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
            return Err("订阅链接必须以 http:// 或 https:// 开头".to_string());
        }
        let client = reqwest::Client::builder()
            .user_agent(concat!(
                "clash-verge/v2.0.0 mihomo/1.19.34 Orbsi/",
                env!("CARGO_PKG_VERSION")
            ))
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| format!("初始化 HTTP 客户端失败: {e}"))?;

        let resp = client
            .get(trimmed)
            .send()
            .await
            .map_err(|e| format!("拉取订阅失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("订阅服务器返回状态码 HTTP {}", resp.status()));
        }
        let suggested_name = extract_subscription_title(resp.headers());
        let text = resp
            .text()
            .await
            .map_err(|e| format!("读取订阅响应内容失败: {e}"))?;
        if text.trim().is_empty() {
            return Err("订阅链接返回内容为空".to_string());
        }
        Ok(FetchedSubscription {
            content: text,
            suggested_name,
        })
    }

    /// Starts Mihomo in pure TUN mode (zero system proxy).
    /// Prefers the installed LocalSystem `OrbsiTunHelper` service (no UAC after first install);
    /// falls back to direct elevated launch if already admin, or installs the helper once via UAC.
    pub async fn start_tun(
        &self,
        raw_profile_yaml: &str,
        settings: &AppSettings,
    ) -> Result<ActiveSession, String> {
        self.stop_tun().await;

        let core = locate_and_verify_core(&self.paths)?;
        let port = pick_ephemeral_port()?;
        let controller_addr = format!("127.0.0.1:{port}");
        let controller_secret = generate_secret();

        let global_rules_yaml = if settings.use_global_rules {
            Some(self.paths.load_global_rules_yaml()?)
        } else {
            None
        };
        let built = build_runtime_config(
            raw_profile_yaml,
            &RuntimeConfigOptions {
                controller_addr: controller_addr.clone(),
                controller_secret: controller_secret.clone(),
                mode: settings.mode,
                override_dns: settings.override_dns,
                ipv6: settings.ipv6,
                tun_enable: true,
                selected_node: settings.selected_node.clone(),
                global_rules_yaml,
            },
        )?;

        // Decide launch strategy: Helper Service (preferred) -> Direct if already Admin -> One-time UAC helper install
        let helper_port = self.ensure_helper_if_needed(&core.path).await?;

        // When using the LocalSystem helper service from Portable mode OR a custom ORBSI_DATA_DIR
        // outside `%LOCALAPPDATA%\Orbsi`, stage ONLY the ephemeral runtime dir inside
        // `%LOCALAPPDATA%\Orbsi\runtime` so the helper's strict allowlist stays airtight while
        // user profiles/settings stay portable.
        let needs_local_stage = helper_port.is_some()
            && dirs::data_local_dir().is_some_and(|local_base| {
                let allowed = local_base.join("Orbsi");
                !path_starts_with_ci(&self.paths.runtime_dir, &allowed)
            });
        let (launch_home_dir, launch_cfg_path, launch_log_path) = if needs_local_stage {
            if let Some(local_base) = dirs::data_local_dir() {
                let staged_rt = local_base.join("Orbsi").join("runtime");
                fs::create_dir_all(&staged_rt)
                    .map_err(|e| format!("创建运行暂存目录失败: {e}"))?;
                let staged_cfg = staged_rt.join("config.yaml");
                let staged_log = staged_rt.join("mihomo.log");
                (staged_rt, staged_cfg, staged_log)
            } else {
                (
                    self.paths.runtime_dir.clone(),
                    self.paths.runtime_config_path(),
                    self.paths.runtime_log_path(),
                )
            }
        } else {
            (
                self.paths.runtime_dir.clone(),
                self.paths.runtime_config_path(),
                self.paths.runtime_log_path(),
            )
        };

        fs::write(&launch_cfg_path, built.yaml.as_bytes())
            .map_err(|e| format!("写入运行配置失败: {e}"))?;

        let using_helper = if let Some(hport) = helper_port {
            self.helper_start(hport, &launch_home_dir, &launch_cfg_path)
                .await?;
            true
        } else {
            // Current process is elevated (or helper unavailable while elevated) -> direct child in Job Object
            let (child, job) =
                spawn_mihomo_direct(&core.path, &launch_home_dir, &launch_cfg_path, &launch_log_path)?;
            let mut guard = self.inner.lock().await;
            guard.direct_child = Some(child);
            #[cfg(windows)]
            {
                guard.direct_job = job;
            }
            #[cfg(not(windows))]
            let _ = job;
            false
        };

        // Wait until Mihomo REST controller answers `/version` (20s ceiling covers cold remote
        // rule-provider downloads; warm starts still return in ~200-600ms via 160ms polling).
        let core_version = match self
            .wait_controller_ready(&controller_addr, &controller_secret, Duration::from_secs(20))
            .await
        {
            Ok(ver) => ver,
            Err(err) => {
                if using_helper {
                    if let Some(hport) = helper_port {
                        let _ = self.helper_stop(hport).await;
                    }
                }
                self.stop_tun().await;
                let tail = read_log_tail(&launch_log_path, 8);
                return Err(if tail.is_empty() {
                    err
                } else {
                    format!("{err}\n内核日志: {tail}")
                });
            }
        };

        let session = ActiveSession {
            controller_addr: controller_addr.clone(),
            controller_secret: controller_secret.clone(),
            primary_group: built.primary_group.clone(),
            core_version,
            using_helper,
            helper_port,
        };

        // Start a single persistent `/traffic` stream for this session (zero per-second TCP
        // handshakes or TIME_WAIT socket buildup!).
        let traffic_shared = Arc::new(TrafficStreamShared::new());
        let traffic_task = spawn_persistent_traffic_reader(
            controller_addr.clone(),
            controller_secret.clone(),
            Arc::clone(&traffic_shared),
        );

        {
            let mut guard = self.inner.lock().await;
            if let Some(prev_abort) = guard.traffic_abort.take() {
                prev_abort.abort();
            }
            guard.traffic_shared = Some(traffic_shared);
            guard.traffic_abort = Some(traffic_task);
            guard.session = Some(session.clone());
        }

        // Explicitly apply selected node (both primary_group and built-in GLOBAL) & mode
        if let Some(node) = settings.selected_node.as_deref() {
            if let Err(err) = self.select_node(node).await {
                self.stop_tun().await;
                let tail = read_log_tail(&launch_log_path, 8);
                return Err(if tail.is_empty() {
                    err
                } else {
                    format!("{err}\n内核日志: {tail}")
                });
            }
        }
        if let Err(err) = self.set_mode(settings.mode).await {
            self.stop_tun().await;
            let tail = read_log_tail(&launch_log_path, 8);
            return Err(if tail.is_empty() {
                err
            } else {
                format!("{err}\n内核日志: {tail}")
            });
        }
        // Flush Windows resolver cache so pre-TUN DNS entries don't linger
        flush_windows_dns_cache();

        Ok(session)
    }

    /// Gracefully disables TUN via controller first (so Windows releases the Wintun adapter instantly),
    /// then stops the Mihomo core process cleanly.
    pub async fn stop_tun(&self) {
        let session = {
            let mut guard = self.inner.lock().await;
            if let Some(abort) = guard.traffic_abort.take() {
                abort.abort();
            }
            guard.traffic_shared = None;
            guard.session.take()
        };

        if let Some(sess) = &session {
            // Ask Mihomo to cleanly tear down TUN adapter first
            let url = format!("http://{}/configs", sess.controller_addr);
            let _ = self
                .http
                .patch(&url)
                .bearer_auth(&sess.controller_secret)
                .json(&serde_json::json!({ "tun": { "enable": false } }))
                .timeout(Duration::from_millis(1200))
                .send()
                .await;
            tokio::time::sleep(Duration::from_millis(180)).await;

            if sess.using_helper {
                if let Some(hport) = sess.helper_port {
                    let _ = self.helper_stop(hport).await;
                }
            }
        }

        let mut guard = self.inner.lock().await;
        if let Some(mut child) = guard.direct_child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        #[cfg(windows)]
        {
            guard.direct_job = None;
        }
        drop(guard);

        if session.is_some() {
            // Flush Windows DNS cache after TUN teardown so browsers immediately resume direct DNS
            flush_windows_dns_cache();
        }
    }

    /// Stops any orphaned core process still held by `OrbsiTunHelper` on fresh app startup
    /// (defense-in-depth alongside helper's own `client_pid` watcher).
    pub async fn cleanup_orphan_helper_core(&self) {
        if self.active_session().await.is_some() {
            return;
        }
        if let HelperServiceState::Running { port } = query_helper_state() {
            if let Ok(ping) = self.helper_ping(port).await {
                if ping.core_running {
                    let _ = self.helper_stop(port).await;
                    flush_windows_dns_cache();
                }
            }
        }
    }

    /// Live-switches Mihomo mode (`rule` / `global` / `direct`) without dropping TUN.
    pub async fn set_mode(&self, mode: ProxyMode) -> Result<(), String> {
        let Some(sess) = self.active_session().await else {
            return Ok(());
        };
        let url = format!("http://{}/configs", sess.controller_addr);
        let resp = self
            .http
            .patch(&url)
            .bearer_auth(&sess.controller_secret)
            .json(&serde_json::json!({ "mode": mode.as_mihomo_str() }))
            .send()
            .await
            .map_err(|e| format!("切换代理模式失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("内核拒绝切换模式 (HTTP {})", resp.status()));
        }
        flush_windows_dns_cache();
        if mode == ProxyMode::Direct {
            let http = self.http.clone();
            let addr = sess.controller_addr.clone();
            let secret = sess.controller_secret.clone();
            tokio::spawn(async move {
                close_non_direct_connections(&http, &addr, &secret).await;
            });
        }
        Ok(())
    }

    /// Live-switches the active proxy node inside BOTH the primary selector group AND Mihomo's
    /// built-in `GLOBAL` selector (so Global mode always honors the selected node), then cleanly
    /// closes only non-`DIRECT` proxy connections (leaving domestic direct streams untouched) and
    /// retries any empty remote `rule-providers` over the newly selected node.
    pub async fn select_node(&self, node_name: &str) -> Result<(), String> {
        let Some(sess) = self.active_session().await else {
            return Ok(());
        };
        let encoded_group = urlencoding_path_segment(&sess.primary_group);
        let url = format!("http://{}/proxies/{encoded_group}", sess.controller_addr);
        let resp = self
            .http
            .put(&url)
            .bearer_auth(&sess.controller_secret)
            .json(&serde_json::json!({ "name": node_name }))
            .send()
            .await
            .map_err(|e| format!("切换节点失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("内核切换节点失败 (HTTP {})", resp.status()));
        }

        // Keep Mihomo's built-in `GLOBAL` selector aligned so Global mode uses the exact chosen node
        let global_url = format!("http://{}/proxies/GLOBAL", sess.controller_addr);
        let global_resp = self
            .http
            .put(&global_url)
            .bearer_auth(&sess.controller_secret)
            .json(&serde_json::json!({ "name": node_name }))
            .timeout(Duration::from_millis(1200))
            .send()
            .await
            .map_err(|e| format!("同步全局节点失败: {e}"))?;
        if !global_resp.status().is_success() {
            return Err(format!(
                "内核同步全局节点失败 (HTTP {})",
                global_resp.status()
            ));
        }

        // Close stale proxied connections (leaving DIRECT domestic connections intact) so tabs
        // immediately transition off a dead/slow node, and refresh any 0-rule remote rulesets.
        let http = self.http.clone();
        let addr = sess.controller_addr.clone();
        let secret = sess.controller_secret.clone();
        tokio::spawn(async move {
            close_non_direct_connections(&http, &addr, &secret).await;
            refresh_empty_rule_providers(&http, &addr, &secret).await;
        });

        Ok(())
    }

    /// Tests latency for all nodes.
    /// If TUN is already running, uses the live controller; otherwise spins up a short-lived,
    /// non-TUN localhost Mihomo instance (no admin needed!) so users can test latency before connecting.
    pub async fn test_nodes_delay(
        &self,
        raw_profile_yaml: &str,
        settings: &AppSettings,
        nodes: &[NodeItem],
    ) -> Result<Vec<(String, Option<u32>)>, String> {
        if nodes.is_empty() {
            return Ok(Vec::new());
        }

        if let Some(sess) = self.active_session().await {
            return Ok(self
                .measure_delays_against(&sess.controller_addr, &sess.controller_secret, nodes)
                .await);
        }

        // Disconnected: spin up temporary non-TUN Mihomo process in runtime/probe
        let core = locate_and_verify_core(&self.paths)?;
        let port = pick_ephemeral_port()?;
        let addr = format!("127.0.0.1:{port}");
        let secret = generate_secret();
        let probe_dir = self.paths.runtime_dir.join("probe");
        fs::create_dir_all(&probe_dir).map_err(|e| format!("创建测速目录失败: {e}"))?;
        let cfg_path = probe_dir.join("config.yaml");
        let log_path = probe_dir.join("probe.log");

        let built = build_runtime_config(
            raw_profile_yaml,
            &RuntimeConfigOptions {
                controller_addr: addr.clone(),
                controller_secret: secret.clone(),
                mode: ProxyMode::Rule,
                override_dns: settings.override_dns,
                ipv6: settings.ipv6,
                tun_enable: false,
                selected_node: None,
                global_rules_yaml: None,
            },
        )?;
        fs::write(&cfg_path, built.yaml.as_bytes()).map_err(|e| format!("写入测速配置失败: {e}"))?;

        let (mut child, _job) = spawn_mihomo_direct(&core.path, &probe_dir, &cfg_path, &log_path)?;
        let ready = self
            .wait_controller_ready(&addr, &secret, Duration::from_secs(6))
            .await;
        let results = if ready.is_ok() {
            self.measure_delays_against(&addr, &secret, nodes).await
        } else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("启动临时测速内核失败".to_string());
        };
        let _ = child.kill();
        let _ = child.wait();
        Ok(results)
    }

    async fn measure_delays_against(
        &self,
        addr: &str,
        secret: &str,
        nodes: &[NodeItem],
    ) -> Vec<(String, Option<u32>)> {
        let sem = Arc::new(tokio::sync::Semaphore::new(16));
        let mut handles = Vec::with_capacity(nodes.len());
        for node in nodes {
            let permit_sem = Arc::clone(&sem);
            let http = self.http.clone();
            let addr = addr.to_string();
            let secret = secret.to_string();
            let name = node.name.clone();
            handles.push(tokio::spawn(async move {
                let _permit = permit_sem.acquire().await;
                let enc = urlencoding_path_segment(&name);
                let url = format!(
                    "http://{addr}/proxies/{enc}/delay?url=https://www.gstatic.com/generate_204&timeout=3000"
                );
                let delay = match http
                    .get(&url)
                    .bearer_auth(&secret)
                    .timeout(Duration::from_millis(3800))
                    .send()
                    .await
                {
                    Ok(resp) if resp.status().is_success() => resp
                        .json::<MihomoDelayResp>()
                        .await
                        .ok()
                        .and_then(|r| r.delay)
                        .filter(|&d| d > 0),
                    _ => None,
                };
                (name, delay)
            }));
        }

        let mut out = Vec::with_capacity(handles.len());
        for h in handles {
            if let Ok(pair) = h.await {
                out.push(pair);
            }
        }
        out
    }

    /// Probes latency for a single node through the already-running live Mihomo controller
    /// (zero extra processes; ~200-400ms turnaround). Returns `None` if disconnected or timed out.
    pub async fn test_single_node_delay(&self, node_name: &str) -> Option<u32> {
        let sess = self.active_session().await?;
        let enc = urlencoding_path_segment(node_name);
        let url = format!(
            "http://{}/proxies/{enc}/delay?url=https://www.gstatic.com/generate_204&timeout=3500",
            sess.controller_addr
        );
        match self
            .http
            .get(&url)
            .bearer_auth(&sess.controller_secret)
            .timeout(Duration::from_millis(4200))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => resp
                .json::<MihomoDelayResp>()
                .await
                .ok()
                .and_then(|r| r.delay)
                .filter(|&d| d > 0),
            _ => None,
        }
    }

    /// Reads the latest live traffic sample (`up`, `down` bytes/s) from the session's single
    /// persistent `/traffic` stream (zero per-second TCP handshakes or `TIME_WAIT` sockets).
    pub async fn read_one_traffic_sample(&self) -> Option<TrafficSample> {
        let shared = { self.inner.lock().await.traffic_shared.clone() }?;
        if !shared.alive.load(Ordering::Acquire) {
            return None;
        }
        let last = shared.last_seen_ms.load(Ordering::Acquire);
        let now = now_epoch_ms();
        if now.saturating_sub(last) > 4500 {
            return None;
        }
        Some(TrafficSample {
            up_bytes_per_sec: shared.up_bps.load(Ordering::Relaxed),
            down_bytes_per_sec: shared.down_bps.load(Ordering::Relaxed),
        })
    }

    /// Checks whether the active Mihomo controller is still alive.
    pub async fn is_core_alive(&self) -> bool {
        let Some(sess) = self.active_session().await else {
            return false;
        };
        let url = format!("http://{}/version", sess.controller_addr);
        self.http
            .get(&url)
            .bearer_auth(&sess.controller_secret)
            .timeout(Duration::from_millis(1200))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }

    async fn wait_controller_ready(
        &self,
        addr: &str,
        secret: &str,
        timeout: Duration,
    ) -> Result<String, String> {
        let deadline = tokio::time::Instant::now() + timeout;
        let url = format!("http://{addr}/version");
        loop {
            if let Ok(resp) = self
                .http
                .get(&url)
                .bearer_auth(secret)
                .timeout(Duration::from_millis(600))
                .send()
                .await
            {
                if resp.status().is_success() {
                    let ver = resp
                        .json::<MihomoVersionResp>()
                        .await
                        .ok()
                        .and_then(|v| v.version)
                        .unwrap_or_else(|| "v1.19.34".to_string());
                    return Ok(ver);
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("Mihomo 内核启动超时，未能打开控制接口".to_string());
            }
            tokio::time::sleep(Duration::from_millis(160)).await;
        }
    }

    async fn ensure_helper_if_needed(&self, core_exe: &Path) -> Result<Option<u16>, String> {
        // 1. If OrbsiTunHelper service is already running & healthy -> use it immediately (0 UAC!)
        if let HelperServiceState::Running { port } = query_helper_state() {
            if self.helper_ping(port).await.is_ok() {
                return Ok(Some(port));
            }
        }

        // 2. If user already ran orbsi.exe as Administrator -> direct TUN launch works without UAC
        if is_process_elevated() {
            return Ok(None);
        }

        // 3. Standard non-admin user: trigger one-time UAC install of OrbsiTunHelper
        let helper_exe = locate_helper_exe().ok_or_else(|| {
            "开启 TUN 虚拟网卡需要管理员权限，未找到同目录的 orbsi-helper.exe 服务程序".to_string()
        })?;

        let core_owned = core_exe.to_path_buf();
        tokio::task::spawn_blocking(move || install_helper_via_uac(&helper_exe, &core_owned))
            .await
            .map_err(|e| format!("等待权限服务安装失败: {e}"))??;

        // Wait up to 6 seconds for the newly installed service to publish its volatile port
        let deadline = tokio::time::Instant::now() + Duration::from_secs(6);
        loop {
            if let HelperServiceState::Running { port } = query_helper_state() {
                if self.helper_ping(port).await.is_ok() {
                    return Ok(Some(port));
                }
            }
            if tokio::time::Instant::now() >= deadline {
                return Err("Orbsi TUN 服务安装完成但未能就绪，请重试".to_string());
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    async fn helper_ping(&self, port: u16) -> Result<HelperPingResponse, String> {
        let resp = self
            .http
            .get(format!("http://127.0.0.1:{port}/ping"))
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .map_err(|e| format!("连接 TUN 服务失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("TUN 服务拒绝访问 (HTTP {})", resp.status()));
        }
        let body: HelperPingResponse = resp
            .json()
            .await
            .map_err(|e| format!("解析 TUN 服务状态失败: {e}"))?;
        if body.version != HELPER_PROTOCOL_VERSION {
            return Err("TUN 服务协议版本不匹配，需要重新安装".to_string());
        }
        Ok(body)
    }

    async fn helper_start(
        &self,
        port: u16,
        home_dir: &Path,
        config_path: &Path,
    ) -> Result<u32, String> {
        let req = HelperStartRequest {
            home_dir: home_dir.to_string_lossy().into_owned(),
            config_path: config_path.to_string_lossy().into_owned(),
            client_pid: std::process::id(),
        };
        let resp = self
            .http
            .post(format!("http://127.0.0.1:{port}/start"))
            .json(&req)
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .map_err(|e| format!("请求 TUN 服务启动内核失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("TUN 服务拒绝启动请求 (HTTP {})", resp.status()));
        }
        let body: HelperStartResponse = resp
            .json()
            .await
            .map_err(|e| format!("解析 TUN 服务响应失败: {e}"))?;
        if body.ok {
            Ok(body.core_pid.unwrap_or(0))
        } else {
            Err(body
                .error
                .unwrap_or_else(|| "TUN 服务启动内核失败".to_string()))
        }
    }

    async fn helper_stop(&self, port: u16) -> Result<(), String> {
        let resp = self
            .http
            .post(format!("http://127.0.0.1:{port}/stop"))
            .timeout(Duration::from_secs(3))
            .send()
            .await
            .map_err(|e| format!("停止 TUN 内核失败: {e}"))?;
        let _ = resp.json::<HelperStopResponse>().await;
        Ok(())
    }
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn path_starts_with_ci(path: &Path, base: &Path) -> bool {
    let p_parts: Vec<String> = path
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    let b_parts: Vec<String> = base
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
        .collect();
    p_parts.len() >= b_parts.len() && p_parts[..b_parts.len()] == b_parts[..]
}

/// Keeps a single persistent HTTP stream open to Mihomo's `/traffic` endpoint for the whole
/// TUN session, updating atomic speed counters once per second without per-second TCP socket churn.
fn spawn_persistent_traffic_reader(
    addr: String,
    secret: String,
    shared: Arc<TrafficStreamShared>,
) -> AbortHandle {
    let handle = tokio::spawn(async move {
        let mut consecutive_failures = 0u32;
        loop {
            let connected = tokio::time::timeout(
                Duration::from_millis(1500),
                tokio::net::TcpStream::connect(&addr),
            )
            .await;

            let Ok(Ok(mut stream)) = connected else {
                consecutive_failures += 1;
                if consecutive_failures >= 2 {
                    shared.alive.store(false, Ordering::Release);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
                continue;
            };

            let req = format!(
                "GET /traffic HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {secret}\r\nConnection: keep-alive\r\n\r\n"
            );
            if stream.write_all(req.as_bytes()).await.is_err() {
                consecutive_failures += 1;
                if consecutive_failures >= 2 {
                    shared.alive.store(false, Ordering::Release);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
                continue;
            }

            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            // Drain HTTP response headers
            let mut headers_ok = false;
            for _ in 0..32 {
                line.clear();
                match tokio::time::timeout(Duration::from_millis(2000), reader.read_line(&mut line))
                    .await
                {
                    Ok(Ok(0)) | Err(_) | Ok(Err(_)) => break,
                    Ok(Ok(_)) => {
                        if line == "\r\n" || line == "\n" {
                            headers_ok = true;
                            break;
                        }
                    }
                }
            }
            if !headers_ok {
                consecutive_failures += 1;
                if consecutive_failures >= 2 {
                    shared.alive.store(false, Ordering::Release);
                    return;
                }
                tokio::time::sleep(Duration::from_millis(400)).await;
                continue;
            }

            consecutive_failures = 0;
            shared.alive.store(true, Ordering::Release);
            shared.last_seen_ms.store(now_epoch_ms(), Ordering::Release);

            // Continuously read newline-delimited (or chunked) `{ "up": ..., "down": ... }` JSON frames
            loop {
                line.clear();
                match tokio::time::timeout(Duration::from_millis(3500), reader.read_line(&mut line))
                    .await
                {
                    Ok(Ok(0)) | Err(_) | Ok(Err(_)) => break,
                    Ok(Ok(_)) => {
                        let t = line.trim();
                        if t.starts_with('{') {
                            if let Ok(parsed) = serde_json::from_str::<MihomoTrafficResp>(t) {
                                shared.up_bps.store(parsed.up, Ordering::Relaxed);
                                shared.down_bps.store(parsed.down, Ordering::Relaxed);
                                shared.last_seen_ms.store(now_epoch_ms(), Ordering::Release);
                            }
                        }
                    }
                }
            }
            // Stream ended unexpectedly; retry once after short pause before marking dead
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    });
    handle.abort_handle()
}

async fn close_non_direct_connections(http: &reqwest::Client, addr: &str, secret: &str) {
    let url = format!("http://{addr}/connections");
    let Ok(resp) = http
        .get(&url)
        .bearer_auth(secret)
        .timeout(Duration::from_millis(1200))
        .send()
        .await
    else {
        return;
    };
    let Ok(body) = resp.json::<MihomoConnectionsResp>().await else {
        return;
    };
    let Some(conns) = body.connections else {
        return;
    };
    for conn in conns {
        let is_direct = conn
            .chains
            .as_deref()
            .is_some_and(|ch| ch.iter().any(|c| c.eq_ignore_ascii_case("DIRECT")));
        if is_direct {
            continue;
        }
        let enc_id = urlencoding_path_segment(&conn.id);
        let del_url = format!("http://{addr}/connections/{enc_id}");
        let _ = http
            .delete(&del_url)
            .bearer_auth(secret)
            .timeout(Duration::from_millis(800))
            .send()
            .await;
    }
}

async fn refresh_empty_rule_providers(http: &reqwest::Client, addr: &str, secret: &str) {
    let url = format!("http://{addr}/providers/rules");
    let Ok(resp) = http
        .get(&url)
        .bearer_auth(secret)
        .timeout(Duration::from_millis(1200))
        .send()
        .await
    else {
        return;
    };
    let Ok(body) = resp.json::<MihomoRuleProvidersResp>().await else {
        return;
    };
    let Some(providers) = body.providers else {
        return;
    };
    for (name, info) in providers {
        if info.rule_count.unwrap_or(0) == 0 {
            let enc = urlencoding_path_segment(&name);
            let upd = format!("http://{addr}/providers/rules/{enc}");
            let _ = http
                .put(&upd)
                .bearer_auth(secret)
                .timeout(Duration::from_secs(12))
                .send()
                .await;
        }
    }
}

fn spawn_mihomo_direct(
    core_exe: &Path,
    home_dir: &Path,
    config_path: &Path,
    log_path: &Path,
) -> Result<(Child, Option<WinJobHandle>), String> {
    let log_file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(log_path)
        .map_err(|e| format!("创建内核日志文件失败: {e}"))?;
    let log_err = log_file
        .try_clone()
        .map_err(|e| format!("复制内核日志句柄失败: {e}"))?;

    let mut cmd = Command::new(core_exe);
    cmd.arg("-d")
        .arg(home_dir)
        .arg("-f")
        .arg(config_path)
        // Cap Go GC heap so mihomo.exe stays ~35-70 MB even with 140k+ rulesets
        .env("GOMEMLIMIT", "96MiB")
        .env("GOGC", "40")
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(log_err));

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let child = cmd
        .spawn()
        .map_err(|e| format!("启动 Mihomo 内核进程失败: {e}"))?;

    #[cfg(windows)]
    let job = attach_kill_on_close_job(&child);
    #[cfg(not(windows))]
    let job = None;

    Ok((child, job))
}

#[cfg(windows)]
fn attach_kill_on_close_job(child: &Child) -> Option<WinJobHandle> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const _,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        AssignProcessToJobObject(job, child.as_raw_handle() as _);
        Some(WinJobHandle(job))
    }
}

fn pick_ephemeral_port() -> Result<u16, String> {
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| format!("分配本地控制端口失败: {e}"))?;
    listener
        .local_addr()
        .map(|a| a.port())
        .map_err(|e| format!("读取本地控制端口失败: {e}"))
}

fn generate_secret() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("orbsi-{:x}-{:x}", std::process::id(), nanos)
}

fn read_log_tail(path: &Path, max_lines: usize) -> String {
    let Ok(raw) = fs::read_to_string(path) else {
        return String::new();
    };
    let lines: Vec<&str> = raw.lines().collect();
    let start = lines.len().saturating_sub(max_lines);
    lines[start..].join(" | ")
}

fn extract_subscription_title(headers: &reqwest::header::HeaderMap) -> Option<String> {
    if let Some(raw) = headers.get("profile-title").and_then(|v| v.to_str().ok()) {
        let t = raw.trim();
        let decoded = if let Some(b64) = t.strip_prefix("base64:") {
            decode_base64_utf8(b64).unwrap_or_else(|| t.to_string())
        } else {
            decode_percent_utf8(t)
        };
        let clean = clean_profile_title(&decoded);
        if !clean.is_empty() {
            return Some(clean);
        }
    }

    if let Some(cd) = headers
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
    {
        for part in cd.split(';').map(str::trim) {
            if let Some(rest) = part
                .strip_prefix("filename*=")
                .or_else(|| part.strip_prefix("FILENAME*="))
            {
                let val = rest
                    .split("''")
                    .nth(1)
                    .unwrap_or(rest)
                    .trim_matches('"');
                let clean = clean_profile_title(&decode_percent_utf8(val));
                if !clean.is_empty() {
                    return Some(clean);
                }
            }
        }
        for part in cd.split(';').map(str::trim) {
            if let Some(rest) = part
                .strip_prefix("filename=")
                .or_else(|| part.strip_prefix("FILENAME="))
            {
                let val = rest.trim_matches('"');
                let clean = clean_profile_title(&decode_percent_utf8(val));
                if !clean.is_empty() {
                    return Some(clean);
                }
            }
        }
    }
    None
}

fn clean_profile_title(s: &str) -> String {
    let trimmed = s.trim();
    let stripped = trimmed
        .strip_suffix(".yaml")
        .or_else(|| trimmed.strip_suffix(".yml"))
        .or_else(|| trimmed.strip_suffix(".YAML"))
        .or_else(|| trimmed.strip_suffix(".YML"))
        .unwrap_or(trimmed);
    stripped.trim().to_string()
}

fn urlencoding_path_segment(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            other => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{other:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderMap, HeaderValue, CONTENT_DISPOSITION};

    #[test]
    fn extracts_profile_title_base64_and_content_disposition() {
        use base64::Engine as _;
        let encoded = format!(
            "base64:{}",
            base64::engine::general_purpose::STANDARD.encode("极速订阅")
        );
        let mut h = HeaderMap::new();
        h.insert("profile-title", HeaderValue::from_str(&encoded).unwrap());
        assert_eq!(extract_subscription_title(&h).as_deref(), Some("极速订阅"));

        let mut h2 = HeaderMap::new();
        h2.insert(
            CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment; filename*=UTF-8''Orbsi%20Pro.yaml"),
        );
        assert_eq!(extract_subscription_title(&h2).as_deref(), Some("Orbsi Pro"));
    }

    #[test]
    fn path_starts_with_ci_handles_windows_casing_and_boundary() {
        assert!(path_starts_with_ci(
            Path::new(r"C:\Users\Demo\AppData\Local\Orbsi\runtime"),
            Path::new(r"c:\users\demo\appdata\local\orbsi")
        ));
        assert!(!path_starts_with_ci(
            Path::new(r"C:\Users\Demo\AppData\Local\OrbsiBackup\runtime"),
            Path::new(r"C:\Users\Demo\AppData\Local\Orbsi")
        ));
        assert!(!path_starts_with_ci(
            Path::new(r"D:\Portable\Orbsi\data\runtime"),
            Path::new(r"C:\Users\Demo\AppData\Local\Orbsi")
        ));
    }
}

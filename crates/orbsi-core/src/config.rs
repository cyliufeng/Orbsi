use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    #[default]
    Rule,
    Global,
    Direct,
}

impl ProxyMode {
    pub fn as_mihomo_str(self) -> &'static str {
        match self {
            Self::Rule => "rule",
            Self::Global => "global",
            Self::Direct => "direct",
        }
    }

    pub fn label_zh(self) -> &'static str {
        match self {
            Self::Rule => "规则",
            Self::Global => "全局",
            Self::Direct => "直连",
        }
    }

    pub fn hint_zh(self) -> &'static str {
        match self {
            Self::Rule => "国内直连 · 海外走节点",
            Self::Global => "全部流量走节点",
            Self::Direct => "全部流量直连",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    Light,
    Dark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum MiniStyle {
    /// Tokline-inspired ultra-slim 31px single-line speed strip.
    #[default]
    Compact,
    /// Tokline-inspired narrow 42px stacked speed card with live background wave.
    Meter,
}

impl MiniStyle {
    pub fn toggled(self) -> Self {
        match self {
            Self::Compact => Self::Meter,
            Self::Meter => Self::Compact,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub mode: ProxyMode,
    /// Whether Orbsi applies its built-in global routing rules (`global-rules.yaml`) instead of
    /// relying on each subscription's bundled rules. Enabled by default so users only need to
    /// import proxy nodes; advanced users can edit `global-rules.yaml` externally.
    #[serde(default = "default_true")]
    pub use_global_rules: bool,
    /// Override DNS is strictly OFF by default.
    #[serde(default)]
    pub override_dns: bool,
    /// IPv6 is strictly OFF by default.
    #[serde(default)]
    pub ipv6: bool,
    #[serde(default)]
    pub theme: ThemeMode,
    /// Preferred floating mini speed strip layout (`compact` 31px or `meter` 42px).
    #[serde(default)]
    pub mini_style: MiniStyle,
    /// Optional manual UI scale percentage (e.g. Some(100), Some(115), Some(130));
    /// None means Auto (follows Windows DPI × Windows TextScaleFactor, clamped to monitor work area).
    #[serde(default)]
    pub ui_scale_percent: Option<u16>,
    /// Whether the user has explicitly accepted the non-commercial disclaimer on first launch.
    #[serde(default)]
    pub disclaimer_accepted: bool,
    /// Whether the 2-step onboarding tutorial has been completed or skipped.
    #[serde(default)]
    pub onboarding_done: bool,
    /// Whether Orbsi checks 拾穗发布服务 automatically for newer releases.
    #[serde(default = "default_true")]
    pub auto_check_updates: bool,
    /// Whether Orbsi registers a per-user Windows startup entry that launches silently to the tray.
    #[serde(default)]
    pub startup_silent: bool,
    /// Whether background startup should restore the last active proxy connection.
    #[serde(default)]
    pub connect_on_startup: bool,
    #[serde(default)]
    pub active_profile_id: Option<String>,
    #[serde(default)]
    pub selected_node: Option<String>,
}

fn default_true() -> bool {
    true
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            mode: ProxyMode::Rule,
            use_global_rules: true,
            override_dns: false,
            ipv6: false,
            theme: ThemeMode::Light,
            mini_style: MiniStyle::Compact,
            ui_scale_percent: None,
            disclaimer_accepted: false,
            onboarding_done: false,
            auto_check_updates: true,
            startup_silent: false,
            connect_on_startup: false,
            active_profile_id: None,
            selected_node: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ProfileSource {
    Url { url: String },
    LocalFile { original_path: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfileMeta {
    pub id: String,
    pub name: String,
    pub source: ProfileSource,
    pub node_count: usize,
    pub primary_group: String,
    pub updated_at_secs: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeItem {
    pub name: String,
    pub protocol: String,
    pub region_code: String,
    pub delay_ms: Option<u32>,
    pub delay_failed: bool,
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub root: PathBuf,
    pub is_portable: bool,
    pub profiles_dir: PathBuf,
    pub runtime_dir: PathBuf,
    pub core_dir: PathBuf,
    pub updates_dir: PathBuf,
    pub settings_file: PathBuf,
    pub global_rules_file: PathBuf,
    pub profiles_index_file: PathBuf,
    pub update_state_file: PathBuf,
}

/// Portable mode follows Win顺's exact convention: when a `data` directory exists next to
/// `orbsi.exe`, all settings, profiles, runtime configs and update downloads stay inside
/// `<exe_dir>\data` instead of `%LOCALAPPDATA%\Orbsi`.
pub fn detect_portable_data_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidate = dir.join("data");
    let meta = fs::symlink_metadata(&candidate).ok()?;
    if meta.is_dir() && !meta.file_type().is_symlink() {
        Some(candidate)
    } else {
        None
    }
}

impl AppPaths {
    pub fn default_app() -> Result<Self, String> {
        if let Some(custom) = std::env::var_os("ORBSI_DATA_DIR").filter(|s| !s.is_empty()) {
            return Self::from_root_with_mode(PathBuf::from(custom), false);
        }
        if let Some(portable_dir) = detect_portable_data_dir() {
            return Self::from_root_with_mode(portable_dir, true);
        }
        let base = dirs::data_local_dir()
            .ok_or_else(|| "无法定位系统 LocalAppData 目录".to_string())?;
        Self::from_root_with_mode(base.join("Orbsi"), false)
    }

    pub fn from_root(root: PathBuf) -> Result<Self, String> {
        Self::from_root_with_mode(root, false)
    }

    pub fn from_root_with_mode(root: PathBuf, is_portable: bool) -> Result<Self, String> {
        let profiles_dir = root.join("profiles");
        let runtime_dir = root.join("runtime");
        let core_dir = root.join("core");
        let updates_dir = root.join("Updates");
        fs::create_dir_all(&profiles_dir).map_err(|e| format!("创建配置目录失败: {e}"))?;
        fs::create_dir_all(&runtime_dir).map_err(|e| format!("创建运行目录失败: {e}"))?;
        fs::create_dir_all(&core_dir).map_err(|e| format!("创建内核目录失败: {e}"))?;
        fs::create_dir_all(&updates_dir).map_err(|e| format!("创建更新目录失败: {e}"))?;
        Ok(Self {
            settings_file: root.join("settings.json"),
            global_rules_file: root.join("global-rules.yaml"),
            profiles_index_file: profiles_dir.join("index.json"),
            update_state_file: root.join("update-state.json"),
            root,
            is_portable,
            profiles_dir,
            runtime_dir,
            core_dir,
            updates_dir,
        })
    }

    pub fn profile_yaml_path(&self, id: &str) -> PathBuf {
        self.profiles_dir.join(format!("{id}.yaml"))
    }

    pub fn runtime_config_path(&self) -> PathBuf {
        self.runtime_dir.join("config.yaml")
    }

    pub fn runtime_log_path(&self) -> PathBuf {
        self.runtime_dir.join("mihomo.log")
    }

    pub fn load_settings(&self) -> AppSettings {
        let Ok(raw) = fs::read_to_string(&self.settings_file) else {
            return AppSettings::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save_settings(&self, settings: &AppSettings) -> Result<(), String> {
        let json = serde_json::to_string_pretty(settings)
            .map_err(|e| format!("序列化设置失败: {e}"))?;
        atomic_write(&self.settings_file, json.as_bytes())
    }

    /// Materializes `global-rules.yaml` with Orbsi's built-in template if it does not exist yet.
    pub fn ensure_global_rules_file(&self) -> Result<PathBuf, String> {
        if !self.global_rules_file.exists() {
            atomic_write(
                &self.global_rules_file,
                crate::global_rules::DEFAULT_GLOBAL_RULES_YAML.as_bytes(),
            )?;
        }
        Ok(self.global_rules_file.clone())
    }

    /// Ensures `global-rules.yaml` exists and reads its current contents (including any user edits).
    pub fn load_global_rules_yaml(&self) -> Result<String, String> {
        let path = self.ensure_global_rules_file()?;
        fs::read_to_string(&path).map_err(|e| format!("读取全局规则文件失败: {e}"))
    }

    /// Overwrites `global-rules.yaml` back to Orbsi's built-in default template.
    pub fn reset_global_rules_file(&self) -> Result<(), String> {
        atomic_write(
            &self.global_rules_file,
            crate::global_rules::DEFAULT_GLOBAL_RULES_YAML.as_bytes(),
        )
    }

    pub fn load_profiles(&self) -> Vec<ProfileMeta> {
        let Ok(raw) = fs::read_to_string(&self.profiles_index_file) else {
            return Vec::new();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save_profiles_index(&self, profiles: &[ProfileMeta]) -> Result<(), String> {
        let json = serde_json::to_string_pretty(profiles)
            .map_err(|e| format!("序列化订阅列表失败: {e}"))?;
        atomic_write(&self.profiles_index_file, json.as_bytes())
    }

    pub fn save_profile_yaml(&self, id: &str, raw_yaml: &str) -> Result<(), String> {
        atomic_write(&self.profile_yaml_path(id), raw_yaml.as_bytes())
    }

    pub fn load_profile_yaml(&self, id: &str) -> Result<String, String> {
        fs::read_to_string(self.profile_yaml_path(id))
            .map_err(|e| format!("读取配置文件失败: {e}"))
    }

    pub fn remove_profile(&self, id: &str) -> Result<Vec<ProfileMeta>, String> {
        let mut profiles = self.load_profiles();
        profiles.retain(|p| p.id != id);
        let _ = fs::remove_file(self.profile_yaml_path(id));
        self.save_profiles_index(&profiles)?;
        Ok(profiles)
    }
}

pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn new_profile_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("p-{:x}", nanos)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {e}"))?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, bytes).map_err(|e| format!("写入临时文件失败: {e}"))?;
    if path.exists() {
        let _ = fs::remove_file(path);
    }
    fs::rename(&tmp, path).map_err(|e| format!("替换目标文件失败: {e}"))?;
    Ok(())
}

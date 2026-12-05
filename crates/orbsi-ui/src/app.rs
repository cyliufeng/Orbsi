use iced::alignment::{Horizontal, Vertical};
use iced::border::Radius;
use iced::gradient::Linear;
use iced::widget::{
    button, canvas, column, container, mouse_area, opaque, row, scrollable, stack, text,
    text_input, tooltip, Space,
};
use iced::{
    event, keyboard, mouse, window, Background, Border, Color, Element, Gradient, Length, Padding,
    Rectangle, Shadow, Size, Subscription, Task, Theme,
};
use orbsi_core::config::{
    new_profile_id, now_epoch_secs, AppPaths, AppSettings, MiniStyle, NodeItem, ProfileMeta,
    ProfileSource, ProxyMode, ThemeMode,
};
use orbsi_core::core_binary::{locate_and_verify_core, locate_helper_exe};
use orbsi_core::mihomo::{FetchedSubscription, ProxyEngine, TrafficSample};
use orbsi_core::parser::{looks_like_proxy_uri_list, parse_subscription_content};
use orbsi_core::updater::{
    check_for_update, detect_install_kind, download_and_verify_asset,
    launch_prepared_update, package_target_path,
    startup_post_update_check, CheckOutcome, InstallKind, ReleaseAsset, ReleaseInfo, UpdateState,
    DOWNLOADS_PAGE_URL,
};
use orbsi_core::win_net::{
    detect_system_proxy_warning, install_helper_via_uac, is_process_elevated, query_helper_state,
    uninstall_helper_via_uac, HelperServiceState,
};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[cfg(windows)]
static ACTIVE_MAIN_HWND: AtomicIsize = AtomicIsize::new(0);
#[cfg(windows)]
static LAST_MAIN_HMONITOR: AtomicIsize = AtomicIsize::new(0);

use crate::assets::{FONT_REGULAR, FONT_SEMIBOLD};
use crate::file_dialog::pick_local_yaml_file;
use crate::globe::{
    DonutCanvas, EarthSwitchCanvas, GlowingDotCanvas, MiniWaveCanvas,
    ModeSliderCanvas, OrbsiLogoCanvas, SparklineCanvas, TutorialSpotlightCanvas, WorldMapCanvas,
};
use crate::icons::{phosphor, PhosphorIcon};
use crate::styles::{
    banner_box, card_style, custom_input_style, flat_icon_btn_style, format_bytes,
    format_speed, format_speed_parts, hairline, infer_name_from_url, mode_slider_btn_style,
    node_row_style, primary_btn_style, scroll_fade_overlay, scroll_fade_strength,
    secondary_btn_style, seg_btn_style, slide_clip, slide_up_clip, small_outline_btn_style,
    thin_scrollbar_style, thin_v_scroll, toggle_card, tokline_segment_style, truncate_visual,
    vline, SCROLL_FADE_HEIGHT,
};
use crate::theme::OrbsiPalette;
#[cfg(windows)]
use crate::tray::{take_tray_receiver, OrbsiTray, TrayCommand};
#[cfg(not(windows))]
use crate::window_plan::MonitorMetrics;
use crate::window_plan::{
    clamp_to_work_area, mini_design_size, place_main_on_expand_button, place_mini_on_shrink_button,
    plan_for_monitor, DisplayPlan, DESIGN_HEIGHT, DESIGN_WIDTH,
};
#[cfg(windows)]
use crate::window_win;

pub const MAIN_WINDOW_TITLE: &str = "Orbsi";
pub const MINI_WINDOW_TITLE: &str = "Orbsi · 网速";
pub const BACKGROUND_STARTUP_ARG: &str = "--background";
const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
const SITE_URL: &str = "https://github.com/LingCore/Orbsi";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollArea {
    Nodes = 0,
    Subs = 1,
    Settings = 2,
    About = 3,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivePane {
    Nodes,
    Import,
    Settings,
    About,
}

impl ActivePane {
    const ALL: [Self; 4] = [Self::Nodes, Self::Import, Self::Settings, Self::About];

    fn next(self) -> Self {
        match self {
            Self::Nodes => Self::Import,
            Self::Import => Self::Settings,
            Self::Settings => Self::Nodes,
            Self::About => Self::Nodes,
        }
    }

    fn label_zh(self) -> &'static str {
        match self {
            Self::Nodes => "节点",
            Self::Import => "订阅",
            Self::Settings => "设置",
            Self::About => "关于",
        }
    }

    fn icon(self, active: bool) -> PhosphorIcon {
        match self {
            Self::Nodes => {
                if active {
                    PhosphorIcon::GlobeSimpleFill
                } else {
                    PhosphorIcon::GlobeSimpleDuotone
                }
            }
            Self::Import => {
                if active {
                    PhosphorIcon::FoldersFill
                } else {
                    PhosphorIcon::FoldersDuotone
                }
            }
            Self::Settings => {
                if active {
                    PhosphorIcon::SlidersHorizontalFill
                } else {
                    PhosphorIcon::SlidersHorizontalDuotone
                }
            }
            Self::About => PhosphorIcon::InfoDuotone,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ConnState {
    Disconnected,
    Connecting,
    Connected { core_version: String },
    Error(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpdateStage {
    Idle,
    Downloading { received: u64, total: u64 },
    Installing,
}

#[derive(Debug, Clone)]
pub enum Message {
    WindowOpened(window::Id),
    WindowHandleReady(window::Id, Option<isize>),
    WindowFocused(window::Id, bool),
    WindowRescaled(window::Id),
    WindowMoved(window::Id),
    MonitorRefitTick,
    ApplyWindowResize,
    EnterMiniMode(bool),
    ExitMiniMode,
    ToggleMiniStyle,
    MiniCursorEntered(window::Id),
    MiniCursorLeft(window::Id),
    MiniWheelScrolled(window::Id),
    MiniSpeedPollTick,
    DragMainWindow,
    DragMiniWindow,
    MinimizeWindow,
    CloseRequested(window::Id),
    ForceQuit,
    GracefulExitDone,

    OpenPane(ActivePane),
    SelectPane(ActivePane),
    NextPane,
    GoBackPane,
    ToggleViewMenu,
    CloseViewMenu,
    ViewCaretHoverChanged(bool),
    ViewSwitcherHoverChanged(bool),
    ViewMenuHoverChanged(bool),
    ViewMenuHoverGraceTick(u64),
    EscapePressed,
    OpenTutorial,
    TutorialNext,
    TutorialPrev,
    TutorialSkip,
    ToggleConnect,
    EarthHoverChanged(bool),
    ConnectDone {
        gen_id: u64,
        result: Result<String, String>,
    },
    ActiveNodeProbeDone {
        gen_id: u64,
        node_name: String,
        delay_ms: Option<u32>,
    },
    AutoFailoverProbeDone {
        gen_id: u64,
        node_name: String,
        delay_ms: Option<u32>,
    },
    AutoFailoverDone {
        gen_id: u64,
        failed_node: String,
        next_node: String,
        delays: Vec<(String, Option<u32>)>,
        result: Result<(), String>,
    },
    AutoFailoverCandidatesDone {
        gen_id: u64,
        failed_node: String,
        result: Result<(String, Vec<(String, Option<u32>)>), String>,
    },
    AutoFailoverTick,
    DisconnectDone,

    SelectMode(ProxyMode),
    CycleMode,
    SelectNode(String),
    StepNode(i32),
    ModeSyncErr(String),
    NodeSyncErr(String),

    StartDelayTest,
    DelaysDone(Result<Vec<(String, Option<u32>)>, String>),
    NodeSearchChanged(String),
    ClearNodeSearch,
    ToggleSortByDelay,
    DismissBanner,

    UrlInputChanged(String),
    SubmitUrlImport,
    UrlImportDone {
        url: String,
        result: Result<FetchedSubscription, String>,
    },
    PickLocalYaml,
    LocalFilePicked(Option<PathBuf>),
    ActivateProfile(String),
    RefreshUrlProfile(String, String),
    UrlRefreshDone {
        profile_id: String,
        result: Result<FetchedSubscription, String>,
    },
    DeleteProfile(String),

    ToggleGlobalRules,
    OpenGlobalRulesFile,
    ResetGlobalRulesFile,
    ToggleOverrideDns,
    ToggleIpv6,
    AcceptDisclaimer,
    DeclineDisclaimer,
    OpenDisclaimerPreview,
    CloseDisclaimerPreview,
    ToggleAutoCheckUpdates,
    ToggleStartupSilent,
    TitleToolsHoverChanged(bool),
    TitleToolsHoverGraceTick(u64),
    ToggleTitleTools,
    OpenExternalUrl(&'static str),
    CheckForUpdates(bool),
    UpdateCheckDone {
        manual: bool,
        result: Result<CheckOutcome, String>,
    },
    StartUpdateDownload,
    CancelUpdateDownload,
    UpdateProgressTick,
    UpdateDownloadDone {
        version: String,
        result: Result<PathBuf, String>,
    },
    UpdateHandoffReady {
        version: String,
        package_path: PathBuf,
    },
    SkipAvailableUpdate,
    SetTheme(ThemeMode),
    ToggleThemeQuick,
    SetUiScale(Option<u16>),
    CycleUiScale,

    InstallHelper,
    UninstallHelper,
    HelperOpDone(Result<String, String>),

    AnimTick(Instant),
    TrafficPollTick,
    TrafficSampleReady(Option<TrafficSample>, bool),
    ListScrolled(ScrollArea, scrollable::Viewport),

    #[cfg(windows)]
    Tray(TrayCommand),
    Noop,
}

pub struct OrbsiApp {
    paths: AppPaths,
    engine: ProxyEngine,
    scroll_edges: [Option<(f32, f32)>; 4],

    settings: AppSettings,
    profiles: Vec<ProfileMeta>,
    nodes: Vec<NodeItem>,
    active_raw_yaml: Option<String>,
    core_version_label: String,
    helper_state: HelperServiceState,
    system_proxy_warning: Option<String>,

    pane: ActivePane,
    pane_history: Vec<ActivePane>,
    view_menu_open: bool,
    view_menu_pinned: bool,
    view_switcher_hovered: bool,
    view_menu_hovered: bool,
    view_menu_hover_gen: u64,
    view_menu_t: f32,
    conn: ConnState,
    connect_gen: u64,
    auto_failover_misses: u8,
    auto_failover_in_flight: bool,
    conn_morph_t: f32,
    mode_pill_t: f32,
    mode_slider_cache: canvas::Cache,
    logo_cache: canvas::Cache,
    toggle_rules_t: f32,
    toggle_dns_t: f32,
    toggle_ipv6_t: f32,
    toggle_auto_update_t: f32,
    toggle_startup_t: f32,
    testing_delays: bool,
    importing_busy: bool,
    helper_busy: bool,
    banner_msg: Option<(bool, String)>,
    url_draft: String,
    node_query: String,
    sort_by_delay: bool,

    speed_down_bps: u64,
    speed_up_bps: u64,
    total_down_bytes: u64,
    total_up_bytes: u64,
    speed_history: VecDeque<u64>,

    mini_entering: bool,
    mini_hovered: bool,
    mini_pending_rect: Option<(i32, i32, i32, i32)>,
    nic_last_sample: Option<(u64, u64, Instant)>,
    mini_down_bps: u64,
    mini_up_bps: u64,
    mini_history: VecDeque<u64>,
    mini_wave_cache: canvas::Cache,

    anim_phase: f32,
    anim_last_tick: Instant,
    earth_hovered: bool,
    earth_hover_t: f32,
    disclaimer_preview_open: bool,
    title_tools_hovered: bool,
    title_tools_open: bool,
    title_tools_hover_gen: u64,
    title_tools_t: f32,
    install_kind: InstallKind,
    update_state: UpdateState,
    update_checking: bool,
    update_available: Option<(ReleaseInfo, Option<ReleaseAsset>)>,
    update_error: Option<String>,
    update_status_msg: Option<String>,
    update_stage: UpdateStage,
    update_cancel: Option<Arc<AtomicBool>>,
    update_progress_shared: Arc<(AtomicU64, AtomicU64)>,
    tutorial_step: Option<u8>,
    tutorial_cache: canvas::Cache,
    earth_cache: canvas::Cache,
    world_map_cache: canvas::Cache,
    sparkline_cache: canvas::Cache,
    donut_cache: canvas::Cache,
    window_focused: bool,
    main_window_id: Option<window::Id>,
    mini_window_id: Option<window::Id>,
    display_plan: DisplayPlan,
    pending_monitor_refit: bool,
    initial_centered: bool,
    #[cfg(windows)]
    main_hwnd: Option<isize>,
    #[cfg(windows)]
    mini_hwnd: Option<isize>,
    #[cfg(windows)]
    tray: Option<OrbsiTray>,
    traffic_miss_count: u32,
}

/// ViewMenu glide timings (seconds) + one-frame head start applied the moment it is triggered.
const VIEW_MENU_OPEN_S: f32 = 0.18;
const VIEW_MENU_CLOSE_S: f32 = 0.14;
const VIEW_MENU_PRIME_S: f32 = 0.016;

impl OrbsiApp {
    pub fn boot() -> (Self, Task<Message>) {
        let paths = AppPaths::default_app().expect("init Orbsi AppPaths");
        let engine = ProxyEngine::new(paths.clone());
        let mut settings = paths.load_settings();
        let background_startup = std::env::args()
            .any(|a| a.eq_ignore_ascii_case(BACKGROUND_STARTUP_ARG));
        let profiles = paths.load_profiles();
        let (active_raw_yaml, nodes) =
            load_active_profile_state(&paths, &profiles, &mut settings);
        let _ = paths.save_settings(&settings);
        let restore_connection = background_startup
            && settings.startup_silent
            && settings.connect_on_startup
            && active_raw_yaml.is_some();

        let core_version_label = locate_and_verify_core(&paths)
            .map(|c| format!("Mihomo {}", c.version))
            .unwrap_or_else(|_| "内核未就绪".to_string());

        let helper_state = query_helper_state();
        let system_proxy_warning = detect_system_proxy_warning();

        #[cfg(windows)]
        let (initial_monitor, initial_text_scale) = (
            window_win::query_primary_monitor_metrics(),
            window_win::read_windows_text_scale_percent(),
        );
        #[cfg(not(windows))]
        let (initial_monitor, initial_text_scale) = (MonitorMetrics::fallback_1080p(), 100u32);
        let display_plan = plan_for_monitor(
            initial_monitor,
            initial_text_scale,
            settings.ui_scale_percent,
        );

        #[cfg(windows)]
        let (tray, tray_error) = match OrbsiTray::create() {
            Ok(tray) => (Some(tray), None),
            Err(error) => {
                window_win::show_fatal_error("Orbsi 托盘初始化失败", &error);
                (None, Some(error))
            }
        };
        #[cfg(not(windows))]
        let tray_error: Option<String> = None;

        let mut history = VecDeque::with_capacity(28);
        for _ in 0..24 {
            history.push_back(0);
        }

        let tutorial_step = if settings.disclaimer_accepted && !settings.onboarding_done {
            Some(0)
        } else {
            None
        };

        let main_settings = window::Settings {
            size: Size::new(
                DESIGN_WIDTH * display_plan.app_scale_factor,
                DESIGN_HEIGHT * display_plan.app_scale_factor,
            ),
            position: window::Position::Centered,
            resizable: false,
            decorations: false,
            transparent: false,
            visible: !std::env::args().any(|a| {
                a.eq_ignore_ascii_case(BACKGROUND_STARTUP_ARG)
            }),
            exit_on_close_request: false,
            icon: None,
            ..window::Settings::default()
        };
        let (main_id, open_main) = window::open(main_settings);

        let install_kind = detect_install_kind(&paths);
        let post_notice = startup_post_update_check(&paths, APP_VERSION);
        let update_state = UpdateState::load(&paths);
        let auto_updates = settings.auto_check_updates;
        let startup_banner = post_notice.map(|n| (n.is_error, n.message));

        let _ = paths.ensure_global_rules_file();
        let init_mode_t = mode_to_pill_pos(settings.mode);
        let init_rules_t = if settings.use_global_rules { 1.0 } else { 0.0 };
        let init_dns_t = if settings.override_dns { 1.0 } else { 0.0 };
        let init_ipv6_t = if settings.ipv6 { 1.0 } else { 0.0 };
        let init_auto_update_t = if settings.auto_check_updates { 1.0 } else { 0.0 };
        let init_startup_t = if settings.startup_silent { 1.0 } else { 0.0 };

        let app = Self {
            paths,
            engine: engine.clone(),
            scroll_edges: [None; 4],
            settings,
            profiles,
            nodes,
            active_raw_yaml,
            core_version_label,
            helper_state,
            system_proxy_warning,
            pane: ActivePane::Nodes,
            pane_history: Vec::new(),
            view_menu_open: false,
            view_menu_pinned: false,
            view_switcher_hovered: false,
            view_menu_hovered: false,
            view_menu_hover_gen: 0,
            view_menu_t: 0.0,
            conn: if restore_connection {
                ConnState::Connecting
            } else {
                ConnState::Disconnected
            },
            connect_gen: 0,
            auto_failover_misses: 0,
            auto_failover_in_flight: false,
            conn_morph_t: 0.0,
            mode_pill_t: init_mode_t,
            mode_slider_cache: canvas::Cache::new(),
            logo_cache: canvas::Cache::new(),
            toggle_rules_t: init_rules_t,
            toggle_dns_t: init_dns_t,
            toggle_ipv6_t: init_ipv6_t,
            toggle_auto_update_t: init_auto_update_t,
            toggle_startup_t: init_startup_t,
            testing_delays: false,
            importing_busy: false,
            helper_busy: false,
            banner_msg: tray_error
                .map(|error| (true, error))
                .or(startup_banner),
            url_draft: String::new(),
            node_query: String::new(),
            sort_by_delay: false,
            speed_down_bps: 0,
            speed_up_bps: 0,
            total_down_bytes: 0,
            total_up_bytes: 0,
            speed_history: history.clone(),
            mini_entering: false,
            mini_hovered: false,
            mini_pending_rect: None,
            nic_last_sample: None,
            mini_down_bps: 0,
            mini_up_bps: 0,
            mini_history: history,
            mini_wave_cache: canvas::Cache::new(),
            anim_phase: 0.0,
            anim_last_tick: Instant::now(),
            earth_hovered: false,
            earth_hover_t: 0.0,
            disclaimer_preview_open: false,
            title_tools_hovered: false,
            title_tools_open: false,
            title_tools_hover_gen: 0,
            title_tools_t: 0.0,
            install_kind,
            update_state,
            update_checking: false,
            update_available: None,
            update_error: None,
            update_status_msg: None,
            update_stage: UpdateStage::Idle,
            update_cancel: None,
            update_progress_shared: Arc::new((AtomicU64::new(0), AtomicU64::new(0))),
            tutorial_step,
            tutorial_cache: canvas::Cache::new(),
            earth_cache: canvas::Cache::new(),
            world_map_cache: canvas::Cache::new(),
            sparkline_cache: canvas::Cache::new(),
            donut_cache: canvas::Cache::new(),
            window_focused: true,
            main_window_id: Some(main_id),
            mini_window_id: None,
            display_plan,
            pending_monitor_refit: false,
            initial_centered: false,
            #[cfg(windows)]
            main_hwnd: None,
            #[cfg(windows)]
            mini_hwnd: None,
            #[cfg(windows)]
            tray,
            traffic_miss_count: 0,
        };
        if let Err(error) = app.sync_tray() {
            #[cfg(windows)]
            window_win::show_fatal_error("Orbsi 托盘图标注册失败", &error);
        }

        let cleanup_task = if restore_connection {
            let raw_yaml = app.active_raw_yaml.clone().expect("checked above");
            let settings = app.settings.clone();
            Task::perform(
                async move {
                    engine.cleanup_orphan_helper_core().await;
                    engine
                        .start_tun(&raw_yaml, &settings)
                        .await
                        .map(|s| s.core_version)
                },
                move |result| Message::ConnectDone { gen_id: 0, result },
            )
        } else {
            Task::perform(
                async move {
                    engine.cleanup_orphan_helper_core().await;
                },
                |_| Message::Noop,
            )
        };

        let startup_task = if auto_updates {
            let delay = if std::env::var_os("ORBSI_UPDATE_FEED").is_some() {
                Duration::from_millis(600)
            } else {
                Duration::from_secs(15)
            };
            Task::batch([
                open_main.discard(),
                cleanup_task,
                Task::perform(
                    async move {
                        tokio::time::sleep(delay).await;
                    },
                    |_| Message::CheckForUpdates(false),
                ),
            ])
        } else {
            Task::batch([open_main.discard(), cleanup_task])
        };

        (app, startup_task)
    }

    fn has_unskipped_update(&self) -> bool {
        let Some((info, _)) = &self.update_available else {
            return false;
        };
        self.update_state.skipped_version.as_deref() != Some(info.version.as_str())
    }

    /// Starts (or reverses into) the ViewMenu open glide.
    ///
    /// Open uses cubic ease-out (`1-(1-t)^3`) and close uses its mirror (`t^3`), so BOTH directions
    /// leave at full speed instead of easing in. On a mid-flight reversal the timeline is remapped
    /// so the card keeps its exact on-screen height (no jump), and it is primed by one frame so the
    /// very first repaint already shows motion instead of waiting for the VSync ticker to spin up.
    fn begin_view_menu_open(&mut self) {
        if self.view_menu_open {
            return;
        }
        let shown = self.view_menu_t.clamp(0.0, 1.0).powi(3);
        let t = 1.0 - (1.0 - shown).cbrt();
        self.view_menu_t = (t + VIEW_MENU_PRIME_S / VIEW_MENU_OPEN_S).min(1.0);
        self.anim_last_tick = Instant::now();
    }

    fn close_view_menu(&mut self, immediate: bool) {
        if self.view_menu_open && !immediate && self.view_menu_t > 0.0 {
            let shown = 1.0 - (1.0 - self.view_menu_t.clamp(0.0, 1.0)).powi(3);
            self.view_menu_t = (shown.cbrt() - VIEW_MENU_PRIME_S / VIEW_MENU_CLOSE_S).max(0.0);
        }
        self.view_menu_open = false;
        self.view_menu_pinned = false;
        self.view_menu_hovered = false;
        self.view_menu_hover_gen = self.view_menu_hover_gen.wrapping_add(1);
        if immediate {
            self.view_menu_t = 0.0;
        } else if self.view_menu_t > 0.0 {
            self.anim_last_tick = Instant::now();
        }
    }

    fn schedule_view_menu_hover_grace(&mut self) -> Task<Message> {
        if !self.view_menu_open || self.view_menu_pinned {
            return Task::none();
        }
        if self.view_switcher_hovered || self.view_menu_hovered {
            self.view_menu_hover_gen = self.view_menu_hover_gen.wrapping_add(1);
            return Task::none();
        }
        self.view_menu_hover_gen = self.view_menu_hover_gen.wrapping_add(1);
        let token = self.view_menu_hover_gen;
        Task::perform(
            async {
                tokio::time::sleep(Duration::from_millis(140)).await;
            },
            move |_| Message::ViewMenuHoverGraceTick(token),
        )
    }

    fn close_title_tools(&mut self, immediate: bool) {
        self.title_tools_hovered = false;
        self.title_tools_open = false;
        self.title_tools_hover_gen = self.title_tools_hover_gen.wrapping_add(1);
        if immediate {
            self.title_tools_t = 0.0;
        } else if self.title_tools_t > 0.0 {
            self.anim_last_tick = Instant::now();
        }
    }

    fn navigate_to_pane(&mut self, next: ActivePane, push_history: bool) -> Task<Message> {
        if push_history && self.pane != next {
            if self.pane_history.last().copied() != Some(self.pane) {
                self.pane_history.push(self.pane);
                if self.pane_history.len() > 16 {
                    self.pane_history.remove(0);
                }
            }
        }
        self.pane = next;
        self.banner_msg = None;
        self.close_view_menu(false);
        self.close_title_tools(false);
        if self.pane == ActivePane::Settings {
            self.helper_state = query_helper_state();
            self.system_proxy_warning = detect_system_proxy_warning();
        }
        Task::none()
    }

    fn scroll_fade_strengths(&self, area: ScrollArea, fallback_below: f32) -> (f32, f32) {
        let (above, below) = self.scroll_edges[area as usize].unwrap_or((0.0, fallback_below));
        (scroll_fade_strength(above), scroll_fade_strength(below))
    }

    pub fn title(&self, window_id: window::Id) -> String {
        if Some(window_id) == self.mini_window_id {
            MINI_WINDOW_TITLE.to_string()
        } else {
            MAIN_WINDOW_TITLE.to_string()
        }
    }

    pub fn theme(&self, _window_id: window::Id) -> Theme {
        match self.settings.theme {
            ThemeMode::Light => Theme::Light,
            ThemeMode::Dark => Theme::Dark,
        }
    }

    pub fn scale_factor(&self, _window_id: window::Id) -> f32 {
        self.display_plan.app_scale_factor
    }

    fn is_mini_active(&self) -> bool {
        self.mini_window_id.is_some()
    }

    fn is_connected(&self) -> bool {
        matches!(self.conn, ConnState::Connected { .. })
    }

    fn is_connecting(&self) -> bool {
        matches!(self.conn, ConnState::Connecting)
    }

    fn active_node(&self) -> Option<&NodeItem> {
        let sel = self.settings.selected_node.as_deref();
        sel.and_then(|name| self.nodes.iter().find(|n| n.name == name))
            .or_else(|| self.nodes.first())
    }

    fn active_profile(&self) -> Option<&ProfileMeta> {
        let id = self.settings.active_profile_id.as_deref()?;
        self.profiles.iter().find(|p| p.id == id)
    }

    fn save_settings_quiet(&self) {
        let _ = self.paths.save_settings(&self.settings);
    }

    fn sync_tray(&self) -> Result<(), String> {
        #[cfg(windows)]
        if let Some(tray) = &self.tray {
            let label = self
                .active_node()
                .map(|n| n.name.as_str())
                .unwrap_or("未选节点");
            return tray.update_state(self.is_connected(), label, self.settings.mode);
        }
        Ok(())
    }

    fn clear_hero_caches(&self) {
        self.logo_cache.clear();
        self.mode_slider_cache.clear();
        self.earth_cache.clear();
        self.world_map_cache.clear();
        self.sparkline_cache.clear();
        self.donut_cache.clear();
        self.tutorial_cache.clear();
        self.mini_wave_cache.clear();
    }

    fn apply_win11_theme_frame(&self) {
        #[cfg(windows)]
        {
            let pal = OrbsiPalette::for_mode(self.settings.theme);
            if let Some(hwnd) = self.main_hwnd {
                window_win::apply_win11_frame(hwnd, pal.is_dark, pal.dwm_border_rgb);
            }
            if let Some(hwnd) = self.mini_hwnd {
                window_win::apply_win11_mini_frame(hwnd, pal.is_dark, pal.dwm_border_rgb);
            }
        }
    }

    /// Recomputes `DisplayPlan` for the currently active window's live monitor and resizes it ONLY
    /// when not inside a Windows interactive move/size loop and when actual client size differs.
    fn refit_display_plan(&mut self, force_resize: bool) -> Task<Message> {
        let active_mini = self.is_mini_active();
        #[cfg(windows)]
        let active_hwnd = if active_mini {
            self.mini_hwnd
        } else {
            self.main_hwnd
        };

        #[cfg(windows)]
        let (monitor, text_scale) = {
            let m = active_hwnd
                .and_then(window_win::query_window_monitor_metrics)
                .unwrap_or_else(window_win::query_primary_monitor_metrics);
            (m, window_win::read_windows_text_scale_percent())
        };
        #[cfg(not(windows))]
        let (monitor, text_scale) = (MonitorMetrics::fallback_1080p(), 100u32);

        let next = plan_for_monitor(monitor, text_scale, self.settings.ui_scale_percent);
        let scale_changed =
            (next.app_scale_factor - self.display_plan.app_scale_factor).abs() > 0.001;
        let dpi_changed = next.monitor.dpi != self.display_plan.monitor.dpi;
        self.display_plan = next;
        if scale_changed || dpi_changed {
            self.clear_hero_caches();
        }

        #[cfg(windows)]
        if dpi_changed {
            if let Some(h) = self.main_hwnd {
                window_win::apply_win32_window_icons(h, next.monitor.dpi);
            }
        }

        let target_logical = if active_mini {
            let (dw, dh) = mini_design_size(self.settings.mini_style);
            Size::new(dw, dh)
        } else {
            Size::new(DESIGN_WIDTH, DESIGN_HEIGHT)
        };
        let target_phys_w = (target_logical.width * next.effective_scale()).round() as u32;
        let target_phys_h = (target_logical.height * next.effective_scale()).round() as u32;

        #[cfg(windows)]
        let size_mismatch = active_hwnd
            .and_then(window_win::window_client_physical_size)
            .map(|(w, h)| w.abs_diff(target_phys_w) > 2 || h.abs_diff(target_phys_h) > 2)
            .unwrap_or(false);
        #[cfg(not(windows))]
        let size_mismatch = false;

        let target_id = if active_mini {
            self.mini_window_id
        } else {
            self.main_window_id
        };

        if force_resize || scale_changed || size_mismatch {
            if target_id.is_some() {
                if scale_changed {
                    return Task::perform(
                        async {
                            tokio::time::sleep(Duration::from_millis(20)).await;
                        },
                        |_| Message::ApplyWindowResize,
                    );
                }
                if let Some(id) = target_id {
                    return window::resize(id, target_logical);
                }
            }
        }
        Task::none()
    }

    pub fn subscription(&self) -> Subscription<Message> {
        let mut subs = Vec::new();

        // Window lifecycle, focus & cross-monitor DPI events (tagged by window::Id).
        // `Moved` is filtered to actual monitor changes so dragging on the same monitor never
        // triggers per-pixel `update()`/`view()` software repaints during Windows' native drag loop.
        subs.push(window::events().filter_map(|(id, ev)| match ev {
            window::Event::Opened { .. } => Some(Message::WindowOpened(id)),
            window::Event::Focused => Some(Message::WindowFocused(id, true)),
            window::Event::Unfocused => Some(Message::WindowFocused(id, false)),
            window::Event::Rescaled(_) => Some(Message::WindowRescaled(id)),
            window::Event::Moved(_) => {
                #[cfg(windows)]
                {
                    let h = ACTIVE_MAIN_HWND.load(Ordering::Relaxed);
                    if h != 0 {
                        let cur_mon = window_win::monitor_handle_for_window(h);
                        let prev_mon = LAST_MAIN_HMONITOR.load(Ordering::Relaxed);
                        if cur_mon == 0 || cur_mon == prev_mon {
                            return None;
                        }
                        LAST_MAIN_HMONITOR.store(cur_mon, Ordering::Relaxed);
                    }
                }
                Some(Message::WindowMoved(id))
            }
            window::Event::CloseRequested => Some(Message::CloseRequested(id)),
            _ => None,
        }));

        // Short one-shot wait ONLY while user is dragging across monitors with different DPIs
        if self.pending_monitor_refit {
            subs.push(iced::time::every(Duration::from_millis(60)).map(|_| Message::MonitorRefitTick));
        }

        // Mini bar hover & wheel style switching (only subscribed while mini window is open)
        if self.is_mini_active() {
            subs.push(event::listen_with(|ev, _status, id| match ev {
                event::Event::Mouse(mouse::Event::CursorEntered) => {
                    Some(Message::MiniCursorEntered(id))
                }
                event::Event::Mouse(mouse::Event::CursorLeft) => {
                    Some(Message::MiniCursorLeft(id))
                }
                event::Event::Mouse(mouse::Event::WheelScrolled { delta }) => {
                    let dy = match delta {
                        mouse::ScrollDelta::Lines { y, .. } => y,
                        mouse::ScrollDelta::Pixels { y, .. } => y,
                    };
                    if dy.abs() > 0.01 {
                        Some(Message::MiniWheelScrolled(id))
                    } else {
                        None
                    }
                }
                _ => None,
            }));
        }

        // Keyboard shortcuts (non-capturing fn pointers, only when not captured by text_input!)
        if self.is_mini_active() {
            subs.push(event::listen_with(|ev, status, _| {
                if status != event::Status::Ignored {
                    return None;
                }
                let event::Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) = ev else {
                    return None;
                };
                use keyboard::key::Named;
                match key {
                    keyboard::Key::Named(Named::Escape) | keyboard::Key::Named(Named::F7) => {
                        Some(Message::ExitMiniMode)
                    }
                    keyboard::Key::Named(Named::F4) => Some(Message::ToggleThemeQuick),
                    keyboard::Key::Named(Named::F8) => Some(Message::ToggleMiniStyle),
                    _ => None,
                }
            }));
        } else if self.tutorial_step.is_some() {
            subs.push(event::listen_with(|ev, status, _| {
                if status != event::Status::Ignored {
                    return None;
                }
                let event::Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) = ev else {
                    return None;
                };
                use keyboard::key::Named;
                match key {
                    keyboard::Key::Named(Named::Escape) => Some(Message::TutorialSkip),
                    keyboard::Key::Named(Named::Enter)
                    | keyboard::Key::Named(Named::Space)
                    | keyboard::Key::Named(Named::ArrowRight) => Some(Message::TutorialNext),
                    keyboard::Key::Named(Named::ArrowLeft) => Some(Message::TutorialPrev),
                    _ => None,
                }
            }));
        } else {
            subs.push(event::listen_with(|ev, status, _| {
                if status != event::Status::Ignored {
                    return None;
                }
                let event::Event::Keyboard(keyboard::Event::KeyPressed { key, .. }) = ev else {
                    return None;
                };
                use keyboard::key::Named;
                match key {
                    keyboard::Key::Named(Named::F1) => Some(Message::OpenTutorial),
                    keyboard::Key::Named(Named::Escape) => Some(Message::EscapePressed),
                    keyboard::Key::Named(Named::F2) => Some(Message::OpenPane(ActivePane::Settings)),
                    keyboard::Key::Named(Named::F3) => Some(Message::OpenPane(ActivePane::Import)),
                    keyboard::Key::Named(Named::F4) => Some(Message::ToggleThemeQuick),
                    keyboard::Key::Named(Named::F5) => Some(Message::CycleMode),
                    keyboard::Key::Named(Named::F6) => Some(Message::CycleUiScale),
                    keyboard::Key::Named(Named::F7) => Some(Message::EnterMiniMode(false)),
                    keyboard::Key::Named(Named::F8) => Some(Message::ToggleTitleTools),
                    keyboard::Key::Named(Named::F9) => Some(Message::OpenPane(ActivePane::About)),
                    keyboard::Key::Named(Named::F11) => Some(Message::ToggleViewMenu),
                    keyboard::Key::Named(Named::BrowserBack) => Some(Message::GoBackPane),
                    keyboard::Key::Named(Named::ArrowDown) => Some(Message::StepNode(1)),
                    keyboard::Key::Named(Named::ArrowUp) => Some(Message::StepNode(-1)),
                    _ => None,
                }
            }));
        }

        // Windows System Tray & graceful `--quit` event streams (both kernel-blocked, 0% CPU!)
        #[cfg(windows)]
        {
            subs.push(Subscription::run(tray_event_stream));
            subs.push(Subscription::run(quit_event_stream));
        }

        // Periodic ETag-based update check when enabled (304 Not Modified costs ~200 B)
        if self.settings.auto_check_updates {
            subs.push(
                iced::time::every(Duration::from_secs(30 * 60))
                    .map(|_| Message::CheckForUpdates(false)),
            );
        }

        // Live download progress tick ONLY while an update package is actively downloading
        if matches!(self.update_stage, UpdateStage::Downloading { .. }) {
            subs.push(
                iced::time::every(Duration::from_millis(200)).map(|_| Message::UpdateProgressTick),
            );
        }

        // Animation VSync subscription:
        // - Short finite micro-transitions (~150-220ms: titlebar gear drawer, mode slider pill,
        //   Settings toggle thumbs, ViewMenu lift-in, Earth connect morph) use native `window::frames()`
        //   for instant native-Hz silk and immediately drop to strictly 0.000% CPU upon settle.
        // - Longer Earth / Donate animations use the 60fps-capped `vsync_60fps_stream` (energy-efficient).
        let mode_target = mode_to_pill_pos(self.settings.mode);
        let conn_target = if self.is_connected() || self.is_connecting() {
            1.0_f32
        } else {
            0.0_f32
        };
        let rules_target = if self.settings.use_global_rules { 1.0_f32 } else { 0.0_f32 };
        let dns_target = if self.settings.override_dns { 1.0_f32 } else { 0.0_f32 };
        let ipv6_target = if self.settings.ipv6 { 1.0_f32 } else { 0.0_f32 };
        let auto_upd_target = if self.settings.auto_check_updates {
            1.0_f32
        } else {
            0.0_f32
        };
        let startup_target = if self.settings.startup_silent {
            1.0_f32
        } else {
            0.0_f32
        };
        let finite_ui_animating = (self.title_tools_open && self.title_tools_t < 1.0)
            || (!self.title_tools_open && self.title_tools_t > 0.0)
            || (self.view_menu_open && self.view_menu_t < 1.0)
            || (!self.view_menu_open && self.view_menu_t > 0.0)
            || (mode_target - self.mode_pill_t).abs() > 0.0
            || (conn_target - self.conn_morph_t).abs() > 0.0
            || (rules_target - self.toggle_rules_t).abs() > 0.0
            || (dns_target - self.toggle_dns_t).abs() > 0.0
            || (ipv6_target - self.toggle_ipv6_t).abs() > 0.0
            || (auto_upd_target - self.toggle_auto_update_t).abs() > 0.0
            || (startup_target - self.toggle_startup_t).abs() > 0.0;
        let continuous_animating = self.window_focused
            && (self.is_connected()
                || self.is_connecting()
                || self.earth_hovered
                || self.earth_hover_t > 0.001
                || self.tutorial_step == Some(1));
        if !self.is_mini_active() && (finite_ui_animating || continuous_animating) {
            subs.push(Subscription::run(vsync_60fps_stream));
        }

        // Live Mihomo /traffic polling while connected
        if self.is_connected() {
            subs.push(iced::time::every(Duration::from_secs(1)).map(|_| Message::TrafficPollTick));
            if self.settings.mode != ProxyMode::Direct {
                subs.push(
                    iced::time::every(Duration::from_secs(30))
                        .map(|_| Message::AutoFailoverTick),
                );
            }
        } else if self.is_mini_active() {
            // In Mini speed strip while TUN is off, sample real Windows NIC throughput once per second
            subs.push(iced::time::every(Duration::from_secs(1)).map(|_| Message::MiniSpeedPollTick));
        }

        Subscription::batch(subs)
    }

    pub fn update(&mut self, msg: Message) -> Task<Message> {
        match msg {
            Message::WindowOpened(id) => {
                #[cfg(windows)]
                {
                    return window::run(id, |w| {
                        w.window_handle()
                            .ok()
                            .and_then(|h| window_win::hwnd_from_raw(h.as_raw()))
                    })
                    .map(move |maybe_hwnd| Message::WindowHandleReady(id, maybe_hwnd));
                }
                #[cfg(not(windows))]
                {
                    let _ = id;
                    Task::none()
                }
            }
            Message::WindowHandleReady(id, maybe_hwnd) => {
                #[cfg(windows)]
                if let Some(h) = maybe_hwnd {
                    if Some(id) == self.mini_window_id {
                        // Tokline exact swap sequence:
                        // 1) Style hidden mini tool-window (WS_EX_TOOLWINDOW, no taskbar, no DWM transitions)
                        // 2) Position & size hidden mini bar with expand button on main shrink button
                        // 3) Instantly hide main window (zero fade)
                        // 4) Instantly show & focus mini bar (zero fade, zero overlap)
                        self.mini_hwnd = Some(h);
                        self.mini_entering = false;
                        let pal = OrbsiPalette::for_mode(self.settings.theme);
                        window_win::apply_mini_toolwindow_style(h);
                        window_win::apply_win11_mini_frame(h, pal.is_dark, pal.dwm_border_rgb);
                        if let Some((x, y, w, hh)) = self.mini_pending_rect.take() {
                            window_win::set_window_rect_topmost(h, x, y, w, hh);
                        }
                        if let Some(main_h) = self.main_hwnd {
                            window_win::hide_window_instantly(main_h);
                        }
                        window_win::show_mini_window_instantly(h);
                        window_win::trim_working_set();
                        return Task::none();
                    }
                    if Some(id) == self.main_window_id {
                        self.main_hwnd = Some(h);
                        ACTIVE_MAIN_HWND.store(h, Ordering::Relaxed);
                        LAST_MAIN_HMONITOR.store(
                            window_win::monitor_handle_for_window(h),
                            Ordering::Relaxed,
                        );
                        self.apply_win11_theme_frame();
                        window_win::apply_win32_window_icons(h, self.display_plan.monitor.dpi);
                        let task = self.refit_display_plan(false);
                        if !self.initial_centered {
                            self.initial_centered = true;
                            window_win::center_window_in_monitor_work_area(h);
                        }
                        return task;
                    }
                }
                #[cfg(not(windows))]
                let _ = (id, maybe_hwnd);
                Task::none()
            }
            Message::WindowFocused(id, focused) => {
                if Some(id) == self.main_window_id {
                    self.window_focused = focused;
                    if focused {
                        self.anim_last_tick = Instant::now();
                    } else {
                        self.earth_hovered = false;
                        if self.earth_hover_t > 0.0 {
                            self.earth_hover_t = 0.0;
                            self.earth_cache.clear();
                        }
                        self.close_title_tools(true);
                        self.close_view_menu(true);
                        self.view_switcher_hovered = false;
                    }
                } else if Some(id) == self.mini_window_id && !focused {
                    self.mini_hovered = false;
                }
                Task::none()
            }
            Message::WindowRescaled(id) | Message::WindowMoved(id) => {
                let is_active_win = if self.is_mini_active() {
                    Some(id) == self.mini_window_id
                } else {
                    Some(id) == self.main_window_id
                };
                if !is_active_win {
                    return Task::none();
                }
                #[cfg(windows)]
                {
                    let h_opt = if self.is_mini_active() {
                        self.mini_hwnd
                    } else {
                        self.main_hwnd
                    };
                    if let Some(h) = h_opt {
                        if window_win::in_move_size_loop(h) {
                            self.pending_monitor_refit = true;
                            return Task::none();
                        }
                        return self.refit_display_plan(false);
                    }
                }
                Task::none()
            }
            Message::MonitorRefitTick => {
                #[cfg(windows)]
                {
                    let h_opt = if self.is_mini_active() {
                        self.mini_hwnd
                    } else {
                        self.main_hwnd
                    };
                    if let Some(h) = h_opt {
                        if window_win::in_move_size_loop(h) {
                            return Task::none();
                        }
                        self.pending_monitor_refit = false;
                        return self.refit_display_plan(false);
                    }
                }
                self.pending_monitor_refit = false;
                Task::none()
            }
            Message::ApplyWindowResize => {
                if let Some(mini_id) = self.mini_window_id {
                    let (dw, dh) = mini_design_size(self.settings.mini_style);
                    return window::resize(mini_id, Size::new(dw, dh));
                }
                if let Some(main_id) = self.main_window_id {
                    return window::resize(main_id, Size::new(DESIGN_WIDTH, DESIGN_HEIGHT));
                }
                Task::none()
            }
            Message::EnterMiniMode(from_pointer) => {
                if self.is_mini_active() || self.mini_entering {
                    return Task::none();
                }
                let eff = self.display_plan.effective_scale();
                let style = self.settings.mini_style;
                let (dw, dh) = mini_design_size(style);

                // Compute exact Tokline button-on-button placement so mini expand button lands
                // directly under the cursor (on main shrink button), clamped to the monitor work area.
                #[cfg(windows)]
                let pending = if let Some(main_h) = self.main_hwnd {
                    let mon = window_win::query_window_monitor_metrics(main_h)
                        .unwrap_or_else(window_win::query_primary_monitor_metrics);
                    if let Some((mx, my, _mw, _mh)) = window_win::get_window_rect(main_h) {
                        place_mini_on_shrink_button((mx, my), style, eff, mon)
                    } else {
                        let w = (dw * eff).round() as i32;
                        let h = (dh * eff).round() as i32;
                        (
                            mon.work_left + (mon.work_w - w) / 2,
                            mon.work_top + (mon.work_h - h) / 2,
                            w,
                            h,
                        )
                    }
                } else {
                    (80, 80, (dw * eff).round() as i32, (dh * eff).round() as i32)
                };
                #[cfg(not(windows))]
                let pending = (80, 80, (dw * eff).round() as i32, (dh * eff).round() as i32);

                self.mini_entering = true;
                self.mini_hovered = from_pointer;
                self.mini_pending_rect = Some(pending);
                self.tutorial_step = None;
                self.earth_hovered = false;
                self.earth_hover_t = 0.0;
                self.earth_cache.clear();
                self.disclaimer_preview_open = false;
                self.close_title_tools(true);
                self.close_view_menu(true);
                self.view_switcher_hovered = false;
                self.mini_wave_cache.clear();

                // Seed physical NIC byte baseline immediately when disconnected so first 1s delta is exact
                #[cfg(windows)]
                if !self.is_connected() {
                    if let Some((rx, tx)) = window_win::read_system_nic_totals() {
                        self.nic_last_sample = Some((rx, tx, Instant::now()));
                    }
                }

                let app_s = self.display_plan.app_scale_factor;
                let mut mini_settings = window::Settings {
                    size: Size::new(dw * app_s, dh * app_s),
                    position: window::Position::Default,
                    visible: false,
                    resizable: false,
                    minimizable: false,
                    closeable: false,
                    decorations: false,
                    transparent: false,
                    level: window::Level::AlwaysOnTop,
                    exit_on_close_request: false,
                    icon: None,
                    ..window::Settings::default()
                };
                #[cfg(windows)]
                {
                    mini_settings.platform_specific = window::settings::PlatformSpecific {
                        skip_taskbar: true,
                        drag_and_drop: false,
                        undecorated_shadow: true,
                        ..Default::default()
                    };
                }
                let (mini_id, open_mini) = window::open(mini_settings);
                self.mini_window_id = Some(mini_id);
                open_mini.discard()
            }
            Message::ExitMiniMode => {
                let Some(mini_id) = self.mini_window_id.take() else {
                    return Task::none();
                };
                self.mini_entering = false;
                self.mini_hovered = false;
                self.mini_pending_rect = None;
                self.nic_last_sample = None;
                self.mini_down_bps = 0;
                self.mini_up_bps = 0;
                self.clear_hero_caches();

                // Tokline exact reverse swap order:
                // 1) Move hidden main window so its shrink button lands on mini's expand button
                // 2) Hide mini bar instantly
                // 3) Show & focus main window instantly (zero zoom/fade)
                // 4) Close/drop mini window so no extra surface stays allocated
                #[cfg(windows)]
                {
                    let mini_h_opt = self.mini_hwnd.take();
                    if let (Some(main_h), Some(mini_h)) = (self.main_hwnd, mini_h_opt) {
                        if let Some((mx, my, mw, mh)) = window_win::get_window_rect(mini_h) {
                            let mon =
                                window_win::query_monitor_metrics_at_point(mx + mw / 2, my + mh / 2);
                            let tsf = window_win::read_windows_text_scale_percent();
                            let next_plan =
                                plan_for_monitor(mon, tsf, self.settings.ui_scale_percent);
                            let (tx, ty) = place_main_on_expand_button(
                                (mx, my),
                                self.settings.mini_style,
                                self.display_plan.effective_scale(),
                                next_plan.effective_scale(),
                                mon,
                            );
                            window_win::move_window_to(main_h, tx, ty);
                        }
                        window_win::hide_window_instantly(mini_h);
                        window_win::show_window_instantly(main_h);
                    } else if let Some(main_h) = self.main_hwnd {
                        window_win::show_window_instantly(main_h);
                    }
                }
                self.window_focused = true;
                self.anim_last_tick = Instant::now();
                let close_mini = window::close(mini_id);
                let refit = self.refit_display_plan(false);
                Task::batch([close_mini, refit])
            }
            Message::ToggleMiniStyle => {
                if !self.is_mini_active() {
                    return Task::none();
                }
                let next_style = self.settings.mini_style.toggled();
                self.settings.mini_style = next_style;
                self.save_settings_quiet();
                self.mini_wave_cache.clear();

                let (dw, dh) = mini_design_size(next_style);
                let eff = self.display_plan.effective_scale();
                let new_w = (dw * eff).round() as i32;
                let new_h = (dh * eff).round() as i32;

                #[cfg(windows)]
                if let Some(mini_h) = self.mini_hwnd {
                    if let Some((x, y, _w, _h)) = window_win::get_window_rect(mini_h) {
                        let mon =
                            window_win::query_monitor_metrics_at_point(x + new_w / 2, y + new_h / 2);
                        let (cx, cy) = clamp_to_work_area(x, y, new_w, new_h, mon);
                        window_win::set_window_rect_topmost(mini_h, cx, cy, new_w, new_h);
                    }
                }
                if let Some(mini_id) = self.mini_window_id {
                    return window::resize(mini_id, Size::new(dw, dh));
                }
                Task::none()
            }
            Message::MiniCursorEntered(id) => {
                if Some(id) == self.mini_window_id {
                    self.mini_hovered = true;
                }
                Task::none()
            }
            Message::MiniCursorLeft(id) => {
                if Some(id) == self.mini_window_id {
                    self.mini_hovered = false;
                }
                Task::none()
            }
            Message::MiniWheelScrolled(id) => {
                if Some(id) == self.mini_window_id {
                    return self.update(Message::ToggleMiniStyle);
                }
                Task::none()
            }
            Message::MiniSpeedPollTick => {
                if !self.is_mini_active() || self.is_connected() {
                    return Task::none();
                }
                #[cfg(windows)]
                if let Some((rx, tx)) = window_win::read_system_nic_totals() {
                    let now = Instant::now();
                    if let Some((prev_rx, prev_tx, prev_at)) = self.nic_last_sample {
                        let dt = now.saturating_duration_since(prev_at).as_secs_f64();
                        if dt >= 0.2 {
                            self.mini_down_bps =
                                ((rx.saturating_sub(prev_rx)) as f64 / dt).round() as u64;
                            self.mini_up_bps =
                                ((tx.saturating_sub(prev_tx)) as f64 / dt).round() as u64;
                            if self.mini_history.len() >= 24 {
                                self.mini_history.pop_front();
                            }
                            self.mini_history.push_back(self.mini_down_bps);
                            self.mini_wave_cache.clear();
                        }
                    }
                    self.nic_last_sample = Some((rx, tx, now));
                }
                Task::none()
            }
            Message::DragMainWindow => {
                self.close_view_menu(true);
                self.close_title_tools(true);
                if let Some(id) = self.main_window_id {
                    window::drag(id)
                } else {
                    Task::none()
                }
            }
            Message::DragMiniWindow => {
                if let Some(id) = self.mini_window_id {
                    window::drag(id)
                } else {
                    Task::none()
                }
            }
            Message::MinimizeWindow => {
                if let Some(id) = self.main_window_id {
                    window::minimize(id, true)
                } else {
                    Task::none()
                }
            }
            Message::CloseRequested(id) => {
                // Tokline rule: Alt+F4 / WM_CLOSE on the mini bar expands back to the main window
                // instead of leaving the process stranded or accidentally exiting!
                if Some(id) == self.mini_window_id {
                    return self.update(Message::ExitMiniMode);
                }
                // Hidden main window cannot be closed while mini bar is up
                if self.is_mini_active() {
                    return Task::none();
                }
                // Hide to tray while TUN is active; gracefully tear down and exit when disconnected
                #[cfg(windows)]
                if self.is_connected() {
                    if let Some(h) = self.main_hwnd {
                        window_win::hide_window_instantly(h);
                        window_win::trim_working_set();
                        self.window_focused = false;
                        return Task::none();
                    }
                }
                let engine = self.engine.clone();
                Task::perform(
                    async move {
                        engine.stop_tun().await;
                    },
                    |_| Message::GracefulExitDone,
                )
            }
            Message::ForceQuit => {
                self.settings.connect_on_startup = false;
                self.save_settings_quiet();
                let engine = self.engine.clone();
                Task::perform(
                    async move {
                        engine.stop_tun().await;
                    },
                    |_| Message::GracefulExitDone,
                )
            }
            Message::GracefulExitDone => iced::exit(),

            Message::OpenPane(target) => {
                let next = if self.pane == target && target != ActivePane::Nodes {
                    ActivePane::Nodes
                } else {
                    target
                };
                self.navigate_to_pane(next, true)
            }
            Message::SelectPane(target) => self.navigate_to_pane(target, true),
            Message::NextPane => {
                let next = self.pane.next();
                self.navigate_to_pane(next, true)
            }
            Message::GoBackPane => {
                if let Some(prev) = self.pane_history.pop() {
                    self.navigate_to_pane(prev, false)
                } else {
                    Task::none()
                }
            }
            Message::ToggleViewMenu => {
                if self.tutorial_step.is_some() {
                    return Task::none();
                }
                if self.view_menu_open && self.view_menu_pinned {
                    self.close_view_menu(false);
                } else {
                    self.close_title_tools(false);
                    self.view_menu_hover_gen = self.view_menu_hover_gen.wrapping_add(1);
                    self.begin_view_menu_open();
                    self.view_menu_open = true;
                    self.view_menu_pinned = true;
                }
                Task::none()
            }
            Message::CloseViewMenu => {
                self.close_view_menu(false);
                Task::none()
            }
            Message::ViewCaretHoverChanged(hovered) => {
                if hovered && self.tutorial_step.is_none() {
                    self.close_title_tools(false);
                    self.view_menu_hover_gen = self.view_menu_hover_gen.wrapping_add(1);
                    self.begin_view_menu_open();
                    self.view_menu_open = true;
                }
                Task::none()
            }
            Message::ViewSwitcherHoverChanged(hovered) => {
                self.view_switcher_hovered = hovered;
                self.schedule_view_menu_hover_grace()
            }
            Message::ViewMenuHoverChanged(hovered) => {
                self.view_menu_hovered = hovered;
                self.schedule_view_menu_hover_grace()
            }
            Message::ViewMenuHoverGraceTick(token) => {
                if token == self.view_menu_hover_gen
                    && !self.view_menu_pinned
                    && !self.view_switcher_hovered
                    && !self.view_menu_hovered
                {
                    self.close_view_menu(false);
                }
                Task::none()
            }
            Message::EscapePressed => {
                if !self.settings.disclaimer_accepted {
                    // First-launch disclaimer cannot be dismissed via Escape.
                } else if self.disclaimer_preview_open {
                    self.disclaimer_preview_open = false;
                } else if self.view_menu_open {
                    self.close_view_menu(false);
                } else if self.title_tools_open || self.title_tools_hovered {
                    self.close_title_tools(false);
                } else if self.pane != ActivePane::Nodes {
                    return self.navigate_to_pane(ActivePane::Nodes, true);
                }
                Task::none()
            }

            Message::OpenTutorial => {
                self.pane = ActivePane::Nodes;
                self.disclaimer_preview_open = false;
                self.close_view_menu(true);
                self.tutorial_step = Some(0);
                self.tutorial_cache.clear();
                self.close_title_tools(true);
                self.banner_msg = None;
                Task::none()
            }
            Message::TutorialNext => {
                match self.tutorial_step {
                    Some(0) => {
                        self.pane = ActivePane::Nodes;
                        self.tutorial_step = Some(1);
                        self.tutorial_cache.clear();
                        self.earth_cache.clear();
                        self.anim_last_tick = Instant::now();
                    }
                    _ => {
                        self.tutorial_step = None;
                        self.tutorial_cache.clear();
                        self.earth_cache.clear();
                        self.anim_last_tick = Instant::now();
                        if !self.window_focused {
                            self.earth_hover_t = 0.0;
                        }
                        if !self.settings.onboarding_done {
                            self.settings.onboarding_done = true;
                            self.save_settings_quiet();
                        }
                    }
                }
                Task::none()
            }
            Message::TutorialPrev => {
                if self.tutorial_step == Some(1) {
                    self.tutorial_step = Some(0);
                    self.tutorial_cache.clear();
                    self.earth_cache.clear();
                    self.anim_last_tick = Instant::now();
                    if !self.window_focused {
                        self.earth_hover_t = 0.0;
                    }
                }
                Task::none()
            }
            Message::TutorialSkip => {
                self.tutorial_step = None;
                self.tutorial_cache.clear();
                self.earth_cache.clear();
                self.anim_last_tick = Instant::now();
                if !self.window_focused {
                    self.earth_hover_t = 0.0;
                }
                if !self.settings.onboarding_done {
                    self.settings.onboarding_done = true;
                    self.save_settings_quiet();
                }
                Task::none()
            }

            Message::EarthHoverChanged(hovered) => {
                if self.earth_hovered != hovered {
                    self.earth_hovered = hovered;
                    self.anim_last_tick = Instant::now();
                    self.earth_cache.clear();
                }
                Task::none()
            }
            Message::ToggleConnect => {
                // Clicking Earth while connecting cancels cleanly instead of stranding the user!
                if self.is_connecting() || self.is_connected() {
                    return self.start_disconnect();
                }
                let Some(raw_yaml) = self.active_raw_yaml.clone() else {
                    self.pane = ActivePane::Import;
                    self.banner_msg = Some((
                        true,
                        "请先导入订阅链接或本地 YAML 配置文件，再点击地球连接".to_string(),
                    ));
                    return Task::none();
                };
                self.start_connect(raw_yaml)
            }

            Message::ConnectDone { gen_id, result } => {
                // Discard stale async connect results (e.g. user clicked cancel or switched profile mid-connect)
                if gen_id != self.connect_gen {
                    if result.is_ok() {
                        let engine = self.engine.clone();
                        return Task::perform(
                            async move {
                                engine.stop_tun().await;
                            },
                            |_| Message::DisconnectDone,
                        );
                    }
                    return Task::none();
                }
                match result {
                    Ok(ver) => {
                        self.core_version_label = format!("Mihomo {ver}");
                        self.helper_state = query_helper_state();
                        self.conn = ConnState::Connected { core_version: ver };
                        self.settings.connect_on_startup = true;
                        self.save_settings_quiet();
                        self.banner_msg = None;
                        self.traffic_miss_count = 0;
                        self.anim_last_tick = Instant::now();
                        self.clear_hero_caches();
                        let _ = self.sync_tray();
                        // Immediately probe the active node through the live controller (~250ms,
                        // zero extra processes) so the Hero card shows real latency OR immediately
                        // alerts the user if their chosen node is unresponsive!
                        if self.settings.mode != ProxyMode::Direct {
                            if let Some(node_name) =
                                self.active_node().map(|n| n.name.clone())
                            {
                                let engine = self.engine.clone();
                                return Task::perform(
                                    async move {
                                        let delay = engine.test_single_node_delay(&node_name).await;
                                        (node_name, delay)
                                    },
                                    move |(node_name, delay_ms)| Message::ActiveNodeProbeDone {
                                        gen_id,
                                        node_name,
                                        delay_ms,
                                    },
                                );
                            }
                        }
                        Task::none()
                    }
                    Err(err) => {
                        self.helper_state = query_helper_state();
                        self.banner_msg = Some((true, err.clone()));
                        self.conn = ConnState::Error(err);
                        self.anim_last_tick = Instant::now();
                        self.clear_hero_caches();
                        let _ = self.sync_tray();
                        Task::none()
                    }
                }
            }
            Message::ActiveNodeProbeDone {
                gen_id,
                node_name,
                delay_ms,
            } => {
                if gen_id != self.connect_gen || !self.is_connected() {
                    return Task::none();
                }
                if let Some(node) = self.nodes.iter_mut().find(|n| n.name == node_name) {
                    node.delay_ms = delay_ms;
                    node.delay_failed = delay_ms.is_none();
                }
                Task::none()
            }
            Message::AutoFailoverTick => {
                if !self.is_connected()
                    || self.settings.mode == ProxyMode::Direct
                    || self.auto_failover_in_flight
                {
                    return Task::none();
                }
                let Some(node_name) = self.settings.selected_node.clone() else {
                    return Task::none();
                };
                self.auto_failover_in_flight = true;
                let engine = self.engine.clone();
                let gen_id = self.connect_gen;
                Task::perform(
                    async move {
                        let delay_ms = engine.test_single_node_delay(&node_name).await;
                        (node_name, delay_ms)
                    },
                    move |(node_name, delay_ms)| Message::AutoFailoverProbeDone {
                        gen_id,
                        node_name,
                        delay_ms,
                    },
                )
            }
            Message::AutoFailoverProbeDone {
                gen_id,
                node_name,
                delay_ms,
            } => {
                if gen_id != self.connect_gen {
                    return Task::none();
                }
                self.auto_failover_in_flight = false;
                if !self.is_connected()
                    || self.settings.mode == ProxyMode::Direct
                    || self.settings.selected_node.as_deref() != Some(node_name.as_str())
                {
                    return Task::none();
                }
                if let Some(node) = self.nodes.iter_mut().find(|n| n.name == node_name) {
                    node.delay_ms = delay_ms;
                    node.delay_failed = delay_ms.is_none();
                }
                if delay_ms.is_some() {
                    self.auto_failover_misses = 0;
                    return Task::none();
                }
                self.auto_failover_misses = self.auto_failover_misses.saturating_add(1);
                if self.auto_failover_misses < 2 {
                    return Task::none();
                }
                let Some(raw_yaml) = self.active_raw_yaml.clone() else {
                    return Task::none();
                };
                self.auto_failover_in_flight = true;
                let settings = self.settings.clone();
                let nodes = self.nodes.clone();
                let engine = self.engine.clone();
                let failed_node = node_name.clone();
                Task::perform(
                    async move {
                        let delays = engine.test_nodes_delay(&raw_yaml, &settings, &nodes).await?;
                        let fastest = delays
                            .iter()
                            .filter(|(name, delay)| name != &node_name && delay.is_some())
                            .min_by_key(|(_, delay)| delay.unwrap_or(u32::MAX))
                            .map(|(name, _)| name.clone())
                            .ok_or_else(|| "其他节点测速均超时，暂时无法自动切换".to_string())?;
                        Ok((fastest, delays))
                    },
                    move |result| Message::AutoFailoverCandidatesDone {
                        gen_id,
                        failed_node,
                        result,
                    },
                )
            }
            Message::AutoFailoverCandidatesDone {
                gen_id,
                failed_node,
                result,
            } => {
                if gen_id != self.connect_gen {
                    return Task::none();
                }
                if !self.is_connected()
                    || self.settings.mode == ProxyMode::Direct
                    || self.settings.selected_node.as_deref() != Some(failed_node.as_str())
                {
                    self.auto_failover_in_flight = false;
                    return Task::none();
                }
                match result {
                    Ok((next_node, delays)) => {
                        let engine = self.engine.clone();
                        let failed_node_for_msg = failed_node.clone();
                        let next_node_for_msg = next_node.clone();
                        Task::perform(
                            async move { engine.select_node(&next_node).await },
                            move |result| Message::AutoFailoverDone {
                                gen_id,
                                failed_node: failed_node_for_msg,
                                next_node: next_node_for_msg,
                                delays,
                                result,
                            },
                        )
                    }
                    Err(error) => {
                        self.auto_failover_in_flight = false;
                        self.banner_msg = Some((true, error));
                        Task::none()
                    }
                }
            }
            Message::AutoFailoverDone {
                gen_id,
                failed_node,
                next_node,
                delays,
                result,
            } => {
                if gen_id != self.connect_gen {
                    return Task::none();
                }
                self.auto_failover_in_flight = false;
                if !self.is_connected()
                    || self.settings.mode == ProxyMode::Direct
                    || self.settings.selected_node.as_deref() != Some(failed_node.as_str())
                {
                    return Task::none();
                }
                match result {
                    Ok(()) => {
                        for (name, delay) in delays {
                            if let Some(node) = self.nodes.iter_mut().find(|n| n.name == name) {
                                node.delay_ms = delay;
                                node.delay_failed = delay.is_none();
                            }
                        }
                        self.settings.selected_node = Some(next_node.clone());
                        self.auto_failover_misses = 0;
                        self.save_settings_quiet();
                        self.world_map_cache.clear();
                        let _ = self.sync_tray();
                        self.banner_msg = Some((
                            false,
                            format!("当前节点连续超时，已自动切换到「{next_node}」"),
                        ));
                    }
                    Err(error) => {
                        self.banner_msg = Some((true, error));
                    }
                }
                Task::none()
            }
            Message::DisconnectDone => {
                self.helper_state = query_helper_state();
                Task::none()
            }

            Message::SelectMode(mode) => {
                if self.settings.mode == mode {
                    return Task::none();
                }
                self.settings.mode = mode;
                self.anim_last_tick = Instant::now();
                self.mode_slider_cache.clear();
                self.save_settings_quiet();
                let _ = self.sync_tray();
                if self.is_connected() {
                    let engine = self.engine.clone();
                    return Task::perform(
                        async move { engine.set_mode(mode).await },
                        |res| match res {
                            Ok(()) => Message::Noop,
                            Err(e) => Message::ModeSyncErr(e),
                        },
                    );
                }
                Task::none()
            }
            Message::CycleMode => {
                let next = match self.settings.mode {
                    ProxyMode::Rule => ProxyMode::Global,
                    ProxyMode::Global => ProxyMode::Direct,
                    ProxyMode::Direct => ProxyMode::Rule,
                };
                self.update(Message::SelectMode(next))
            }
            Message::StepNode(delta) => {
                if self.pane != ActivePane::Nodes || self.nodes.is_empty() {
                    return Task::none();
                }
                let cur = self
                    .settings
                    .selected_node
                    .as_deref()
                    .and_then(|name| self.nodes.iter().position(|n| n.name == name))
                    .unwrap_or(0);
                let len = self.nodes.len() as i32;
                let next_idx = ((cur as i32 + delta).rem_euclid(len)) as usize;
                let next_name = self.nodes[next_idx].name.clone();
                let target_y = ((next_idx as f32) * 44.0 - 88.0).max(0.0);
                let scroll_task = iced::widget::operation::scroll_to(
                    iced::widget::Id::new("orbsi-node-list"),
                    scrollable::AbsoluteOffset {
                        x: Some(0.0),
                        y: Some(target_y),
                    },
                );
                let select_task = self.update(Message::SelectNode(next_name));
                Task::batch([select_task, scroll_task])
            }
            Message::SelectNode(name) => {
                self.settings.selected_node = Some(name.clone());
                self.auto_failover_misses = 0;
                self.save_settings_quiet();
                self.world_map_cache.clear();
                let _ = self.sync_tray();
                if self.is_connected() {
                    let engine = self.engine.clone();
                    let gen_id = self.connect_gen;
                    let should_probe = self.settings.mode != ProxyMode::Direct;
                    return Task::perform(
                        async move {
                            match engine.select_node(&name).await {
                                Ok(()) => {
                                    let delay = if should_probe {
                                        Some(engine.test_single_node_delay(&name).await)
                                    } else {
                                        None
                                    };
                                    Ok((name, delay))
                                }
                                Err(e) => Err(e),
                            }
                        },
                        move |res| match res {
                            Ok((node_name, Some(delay_ms))) => Message::ActiveNodeProbeDone {
                                gen_id,
                                node_name,
                                delay_ms,
                            },
                            Ok((_, None)) => Message::Noop,
                            Err(e) => Message::NodeSyncErr(e),
                        },
                    );
                }
                Task::none()
            }
            Message::ModeSyncErr(e) | Message::NodeSyncErr(e) => {
                self.banner_msg = Some((true, e));
                Task::none()
            }

            Message::StartDelayTest => {
                if self.testing_delays || self.nodes.is_empty() {
                    return Task::none();
                }
                let Some(raw_yaml) = self.active_raw_yaml.clone() else {
                    return Task::none();
                };
                self.testing_delays = true;
                let engine = self.engine.clone();
                let settings = self.settings.clone();
                let nodes = self.nodes.clone();
                Task::perform(
                    async move { engine.test_nodes_delay(&raw_yaml, &settings, &nodes).await },
                    Message::DelaysDone,
                )
            }
            Message::DelaysDone(Ok(pairs)) => {
                self.testing_delays = false;
                for (name, delay) in pairs {
                    if let Some(node) = self.nodes.iter_mut().find(|n| n.name == name) {
                        node.delay_ms = delay;
                        node.delay_failed = delay.is_none();
                    }
                }
                Task::none()
            }
            Message::DelaysDone(Err(err)) => {
                self.testing_delays = false;
                self.banner_msg = Some((true, err));
                Task::none()
            }
            Message::NodeSearchChanged(q) => {
                self.node_query = q;
                Task::none()
            }
            Message::ClearNodeSearch => {
                self.node_query.clear();
                Task::none()
            }
            Message::ToggleSortByDelay => {
                self.sort_by_delay = !self.sort_by_delay;
                Task::none()
            }
            Message::DismissBanner => {
                self.banner_msg = None;
                Task::none()
            }

            Message::UrlInputChanged(val) => {
                self.url_draft = val;
                Task::none()
            }
            Message::SubmitUrlImport => {
                if self.importing_busy {
                    return Task::none();
                }
                let raw_input = self.url_draft.trim().to_string();
                if raw_input.is_empty() {
                    self.banner_msg = Some((true, "请先粘贴订阅链接或节点 URI".to_string()));
                    return Task::none();
                }
                // Direct offline URI / YAML paste (vless://, hy2://, ss://, vmess://, trojan://, tuic://)
                if looks_like_proxy_uri_list(&raw_input) {
                    let label = match parse_subscription_content(&raw_input) {
                        Ok(p) if p.nodes.len() == 1 => p.nodes[0].name.clone(),
                        Ok(_) => "粘贴节点组".to_string(),
                        Err(e) => {
                            self.banner_msg = Some((true, e));
                            return Task::none();
                        }
                    };
                    return self.commit_imported_profile(
                        None,
                        label,
                        ProfileSource::LocalFile {
                            original_path: "剪贴板粘贴".to_string(),
                        },
                        &raw_input,
                    );
                }
                self.importing_busy = true;
                self.banner_msg = Some((false, "正在拉取并解析订阅配置…".to_string()));
                let engine = self.engine.clone();
                Task::perform(
                    async move {
                        let result = engine.fetch_subscription_url(&raw_input).await;
                        (raw_input, result)
                    },
                    |(url, result)| Message::UrlImportDone { url, result },
                )
            }
            Message::UrlImportDone { url, result } => {
                self.importing_busy = false;
                match result {
                    Ok(fetched) => {
                        let name = fetched
                            .suggested_name
                            .unwrap_or_else(|| infer_name_from_url(&url));
                        return self.commit_imported_profile(
                            None,
                            name,
                            ProfileSource::Url { url },
                            &fetched.content,
                        );
                    }
                    Err(e) => {
                        self.banner_msg = Some((true, e));
                    }
                }
                Task::none()
            }
            Message::PickLocalYaml => {
                if self.importing_busy {
                    return Task::none();
                }
                self.importing_busy = true;
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(pick_local_yaml_file)
                            .await
                            .ok()
                            .flatten()
                    },
                    Message::LocalFilePicked,
                )
            }
            Message::LocalFilePicked(maybe_path) => {
                self.importing_busy = false;
                let Some(path) = maybe_path else {
                    return Task::none();
                };
                match std::fs::read_to_string(&path) {
                    Ok(raw) => {
                        let name = path
                            .file_stem()
                            .and_then(|s| s.to_str())
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or("本地配置")
                            .to_string();
                        return self.commit_imported_profile(
                            None,
                            name,
                            ProfileSource::LocalFile {
                                original_path: path.to_string_lossy().into_owned(),
                            },
                            &raw,
                        );
                    }
                    Err(e) => {
                        self.banner_msg = Some((true, format!("读取本地文件失败: {e}")));
                    }
                }
                Task::none()
            }
            Message::ActivateProfile(id) => match self.paths.load_profile_yaml(&id) {
                Ok(raw) => match parse_subscription_content(&raw) {
                    Ok(parsed) => {
                        self.settings.active_profile_id = Some(id);
                        self.settings.selected_node = parsed.nodes.first().map(|n| n.name.clone());
                        self.nodes = parsed.nodes;
                        self.active_raw_yaml = Some(raw.clone());
                        self.node_query.clear();
                        self.sort_by_delay = false;
                        self.save_settings_quiet();
                        self.pane = ActivePane::Nodes;
                        self.banner_msg = None;
                        let _ = self.sync_tray();
                        if self.is_connected() {
                            return self.start_connect(raw);
                        }
                        Task::none()
                    }
                    Err(e) => {
                        self.banner_msg = Some((true, format!("配置解析失败: {e}")));
                        Task::none()
                    }
                },
                Err(e) => {
                    self.banner_msg = Some((true, e));
                    Task::none()
                }
            },
            Message::RefreshUrlProfile(profile_id, url) => {
                if self.importing_busy {
                    return Task::none();
                }
                self.importing_busy = true;
                self.banner_msg = Some((false, "正在更新远程订阅…".to_string()));
                let engine = self.engine.clone();
                Task::perform(
                    async move {
                        let result = engine.fetch_subscription_url(&url).await;
                        (profile_id, result)
                    },
                    |(profile_id, result)| Message::UrlRefreshDone { profile_id, result },
                )
            }
            Message::UrlRefreshDone { profile_id, result } => {
                self.importing_busy = false;
                match result {
                    Ok(fetched) => {
                        if let Some(existing) =
                            self.profiles.iter().find(|p| p.id == profile_id).cloned()
                        {
                            let name = fetched.suggested_name.unwrap_or(existing.name);
                            return self.commit_imported_profile(
                                Some(existing.id),
                                name,
                                existing.source,
                                &fetched.content,
                            );
                        }
                    }
                    Err(e) => {
                        self.banner_msg = Some((true, format!("订阅更新失败: {e}")));
                    }
                }
                Task::none()
            }
            Message::DeleteProfile(id) => {
                match self.paths.remove_profile(&id) {
                    Ok(remaining) => {
                        self.profiles = remaining;
                        if self.settings.active_profile_id.as_deref() == Some(id.as_str()) {
                            self.settings.active_profile_id =
                                self.profiles.first().map(|p| p.id.clone());
                            let (raw, nodes) = load_active_profile_state(
                                &self.paths,
                                &self.profiles,
                                &mut self.settings,
                            );
                            self.active_raw_yaml = raw;
                            self.nodes = nodes;
                            self.save_settings_quiet();
                            let _ = self.sync_tray();
                            if self.is_connected() || self.is_connecting() {
                                if let Some(next_raw) = self.active_raw_yaml.clone() {
                                    return self.start_connect(next_raw);
                                }
                                return self.start_disconnect();
                            }
                        }
                    }
                    Err(e) => {
                        self.banner_msg = Some((true, e));
                    }
                }
                Task::none()
            }

            Message::ToggleGlobalRules => {
                self.settings.use_global_rules = !self.settings.use_global_rules;
                self.anim_last_tick = Instant::now();
                self.save_settings_quiet();
                if self.is_connected() {
                    if let Some(raw) = self.active_raw_yaml.clone() {
                        return self.start_connect(raw);
                    }
                }
                Task::none()
            }
            Message::OpenGlobalRulesFile => {
                match self.paths.ensure_global_rules_file() {
                    Ok(path) => {
                        #[cfg(windows)]
                        window_win::open_external_url(&path.to_string_lossy());
                        #[cfg(not(windows))]
                        let _ = path;
                    }
                    Err(e) => {
                        self.banner_msg = Some((true, e));
                    }
                }
                Task::none()
            }
            Message::ResetGlobalRulesFile => {
                match self.paths.reset_global_rules_file() {
                    Ok(()) => {
                        self.banner_msg = Some((
                            false,
                            if self.is_connected() && self.settings.use_global_rules {
                                "已恢复默认全局规则，正在重新应用…".to_string()
                            } else {
                                "已恢复默认全局规则".to_string()
                            },
                        ));
                        if self.is_connected() && self.settings.use_global_rules {
                            if let Some(raw) = self.active_raw_yaml.clone() {
                                return self.start_connect(raw);
                            }
                        }
                    }
                    Err(e) => {
                        self.banner_msg = Some((true, e));
                    }
                }
                Task::none()
            }
            Message::ToggleOverrideDns => {
                self.settings.override_dns = !self.settings.override_dns;
                self.anim_last_tick = Instant::now();
                self.save_settings_quiet();
                if self.is_connected() {
                    if let Some(raw) = self.active_raw_yaml.clone() {
                        return self.start_connect(raw);
                    }
                }
                Task::none()
            }
            Message::ToggleIpv6 => {
                self.settings.ipv6 = !self.settings.ipv6;
                self.anim_last_tick = Instant::now();
                self.save_settings_quiet();
                if self.is_connected() {
                    if let Some(raw) = self.active_raw_yaml.clone() {
                        return self.start_connect(raw);
                    }
                }
                Task::none()
            }
            Message::AcceptDisclaimer => {
                self.settings.disclaimer_accepted = true;
                self.disclaimer_preview_open = false;
                if !self.settings.onboarding_done && self.tutorial_step.is_none() {
                    self.tutorial_step = Some(0);
                    self.tutorial_cache.clear();
                }
                self.save_settings_quiet();
                Task::none()
            }
            Message::DeclineDisclaimer => self.update(Message::ForceQuit),
            Message::OpenDisclaimerPreview => {
                self.close_view_menu(true);
                self.close_title_tools(true);
                self.disclaimer_preview_open = true;
                Task::none()
            }
            Message::CloseDisclaimerPreview => {
                self.disclaimer_preview_open = false;
                Task::none()
            }
            Message::ToggleAutoCheckUpdates => {
                self.settings.auto_check_updates = !self.settings.auto_check_updates;
                self.anim_last_tick = Instant::now();
                self.save_settings_quiet();
                Task::none()
            }
            Message::ToggleStartupSilent => {
                let enabled = !self.settings.startup_silent;
                #[cfg(windows)]
                match window_win::set_startup_silent(enabled) {
                    Ok(()) => {
                        self.settings.startup_silent = enabled;
                        self.anim_last_tick = Instant::now();
                        self.save_settings_quiet();
                        self.banner_msg = Some((
                            false,
                            if enabled {
                                "已启用开机后台静默启动".to_string()
                            } else {
                                "已关闭开机后台静默启动".to_string()
                            },
                        ));
                    }
                    Err(err) => self.banner_msg = Some((true, err)),
                }
                #[cfg(not(windows))]
                {
                    self.banner_msg = Some((true, "开机后台静默启动仅支持 Windows".to_string()));
                }
                Task::none()
            }
            Message::TitleToolsHoverChanged(hovered) => {
                if self.tutorial_step.is_some() && hovered {
                    return Task::none();
                }
                self.title_tools_hovered = hovered;
                self.title_tools_hover_gen = self.title_tools_hover_gen.wrapping_add(1);
                if hovered {
                    self.close_view_menu(false);
                    if !self.title_tools_open {
                        self.title_tools_open = true;
                        self.anim_last_tick = Instant::now();
                    }
                    Task::none()
                } else if self.title_tools_open {
                    let token = self.title_tools_hover_gen;
                    Task::perform(
                        async {
                            tokio::time::sleep(Duration::from_millis(160)).await;
                        },
                        move |_| Message::TitleToolsHoverGraceTick(token),
                    )
                } else {
                    Task::none()
                }
            }
            Message::TitleToolsHoverGraceTick(token) => {
                if token == self.title_tools_hover_gen && !self.title_tools_hovered {
                    self.title_tools_open = false;
                    self.anim_last_tick = Instant::now();
                }
                Task::none()
            }
            Message::ToggleTitleTools => {
                if self.tutorial_step.is_some() {
                    return Task::none();
                }
                self.title_tools_hover_gen = self.title_tools_hover_gen.wrapping_add(1);
                let next_open = !self.title_tools_open;
                if next_open {
                    self.close_view_menu(false);
                }
                self.title_tools_open = next_open;
                self.title_tools_hovered = next_open;
                self.anim_last_tick = Instant::now();
                Task::none()
            }
            Message::OpenExternalUrl(url) => {
                self.close_title_tools(false);
                #[cfg(windows)]
                window_win::open_external_url(url);
                #[cfg(not(windows))]
                let _ = url;
                Task::none()
            }
            Message::CheckForUpdates(manual) => {
                if self.update_checking || self.update_stage != UpdateStage::Idle {
                    return Task::none();
                }
                self.update_checking = true;
                if manual {
                    self.update_error = None;
                    self.update_status_msg = Some("正在检查更新…".to_string());
                }
                let kind = self.install_kind;
                let etag = if manual {
                    None
                } else {
                    self.update_state.etag.clone()
                };
                Task::perform(
                    async move { check_for_update(APP_VERSION, kind, etag.as_deref()).await },
                    move |result| Message::UpdateCheckDone { manual, result },
                )
            }
            Message::UpdateCheckDone { manual, result } => {
                self.update_checking = false;
                self.update_state.last_checked_secs = now_epoch_secs();
                match result {
                    Ok(CheckOutcome::NotModified) => {
                        if manual {
                            self.update_status_msg = Some(format!("已是最新版本 v{APP_VERSION}"));
                        }
                    }
                    Ok(CheckOutcome::UpToDate { etag }) => {
                        if etag.is_some() {
                            self.update_state.etag = etag;
                        }
                        self.update_available = None;
                        self.update_error = None;
                        if manual {
                            self.update_status_msg = Some(format!("已是最新版本 v{APP_VERSION}"));
                        }
                        let _ = self.update_state.save(&self.paths);
                    }
                    Ok(CheckOutcome::UpdateAvailable {
                        release,
                        asset,
                        etag,
                    }) => {
                        if etag.is_some() {
                            self.update_state.etag = etag;
                        }
                        if manual && self.update_state.skipped_version.as_deref() == Some(release.version.as_str()) {
                            self.update_state.skipped_version = None;
                        }
                        self.update_error = None;
                        self.update_status_msg = None;
                        self.update_available = Some((release, asset));
                        let _ = self.update_state.save(&self.paths);
                    }
                    Err(e) => {
                        if manual {
                            self.update_status_msg = None;
                            self.update_error = Some(e);
                        }
                    }
                }
                Task::none()
            }
            Message::StartUpdateDownload => {
                if self.update_stage != UpdateStage::Idle {
                    return Task::none();
                }
                let Some((release, maybe_asset)) = self.update_available.clone() else {
                    return Task::none();
                };
                let Some(asset) = maybe_asset else {
                    #[cfg(windows)]
                    window_win::open_external_url(&release.page_url);
                    return Task::none();
                };
                if !self.install_kind.can_self_update() {
                    #[cfg(windows)]
                    window_win::open_external_url(&release.page_url);
                    return Task::none();
                }

                let target = package_target_path(&self.paths, &release.version, self.install_kind);
                let cancel = Arc::new(AtomicBool::new(false));
                self.update_cancel = Some(cancel.clone());
                self.update_progress_shared.0.store(0, Ordering::Relaxed);
                self.update_progress_shared
                    .1
                    .store(asset.size, Ordering::Relaxed);
                self.update_stage = UpdateStage::Downloading {
                    received: 0,
                    total: asset.size,
                };
                self.update_error = None;
                self.update_status_msg = Some("正在下载并校验更新包…".to_string());

                let shared = self.update_progress_shared.clone();
                let ver = release.version.clone();
                Task::perform(
                    async move {
                        download_and_verify_asset(&asset, &target, cancel, |rec, tot| {
                            shared.0.store(rec, Ordering::Relaxed);
                            shared.1.store(tot, Ordering::Relaxed);
                        })
                        .await
                    },
                    move |result| Message::UpdateDownloadDone {
                        version: ver,
                        result,
                    },
                )
            }
            Message::CancelUpdateDownload => {
                if let Some(flag) = &self.update_cancel {
                    flag.store(true, Ordering::Relaxed);
                }
                self.update_stage = UpdateStage::Idle;
                self.update_cancel = None;
                self.update_status_msg = Some("已取消下载".to_string());
                Task::none()
            }
            Message::UpdateProgressTick => {
                if matches!(self.update_stage, UpdateStage::Downloading { .. }) {
                    let rec = self.update_progress_shared.0.load(Ordering::Relaxed);
                    let tot = self.update_progress_shared.1.load(Ordering::Relaxed);
                    self.update_stage = UpdateStage::Downloading {
                        received: rec,
                        total: tot,
                    };
                }
                Task::none()
            }
            Message::UpdateDownloadDone { version, result } => {
                self.update_cancel = None;
                match result {
                    Ok(package_path) => {
                        self.update_stage = UpdateStage::Installing;
                        self.update_error = None;
                        self.update_status_msg = Some("校验通过，正在准备重启更新…".to_string());
                        let engine = self.engine.clone();
                        Task::perform(
                            async move {
                                engine.stop_tun().await;
                                (version, package_path)
                            },
                            |(version, package_path)| Message::UpdateHandoffReady {
                                version,
                                package_path,
                            },
                        )
                    }
                    Err(e) => {
                        self.update_stage = UpdateStage::Idle;
                        self.update_status_msg = None;
                        self.update_error = Some(e);
                        Task::none()
                    }
                }
            }
            Message::UpdateHandoffReady {
                version,
                package_path,
            } => {
                match launch_prepared_update(
                    &self.paths,
                    self.install_kind,
                    &version,
                    &package_path,
                ) {
                    Ok(()) => iced::exit(),
                    Err(e) => {
                        self.update_stage = UpdateStage::Idle;
                        self.update_status_msg = None;
                        self.update_error = Some(e);
                        Task::none()
                    }
                }
            }
            Message::SkipAvailableUpdate => {
                if let Some((info, _)) = &self.update_available {
                    self.update_state.skipped_version = Some(info.version.clone());
                    let _ = self.update_state.save(&self.paths);
                }
                self.update_available = None;
                self.update_error = None;
                self.update_status_msg = None;
                Task::none()
            }
            Message::SetTheme(mode) => {
                if self.settings.theme != mode {
                    self.settings.theme = mode;
                    self.save_settings_quiet();
                    self.apply_win11_theme_frame();
                    self.clear_hero_caches();
                }
                Task::none()
            }
            Message::ToggleThemeQuick => {
                let next = match self.settings.theme {
                    ThemeMode::Light => ThemeMode::Dark,
                    ThemeMode::Dark => ThemeMode::Light,
                };
                self.settings.theme = next;
                self.save_settings_quiet();
                self.apply_win11_theme_frame();
                self.clear_hero_caches();
                Task::none()
            }
            Message::SetUiScale(pref) => {
                if self.settings.ui_scale_percent != pref {
                    self.settings.ui_scale_percent = pref;
                    self.save_settings_quiet();
                    return self.refit_display_plan(true);
                }
                Task::none()
            }
            Message::CycleUiScale => {
                let next = match self.settings.ui_scale_percent {
                    None => Some(90),
                    Some(90) => Some(100),
                    Some(100) => Some(125),
                    _ => None,
                };
                self.settings.ui_scale_percent = next;
                self.save_settings_quiet();
                self.refit_display_plan(true)
            }

            Message::InstallHelper => {
                if self.helper_busy {
                    return Task::none();
                }
                let Ok(core) = locate_and_verify_core(&self.paths) else {
                    self.banner_msg = Some((true, "未找到已校验的 Mihomo 内核".to_string()));
                    return Task::none();
                };
                let Some(helper_exe) = locate_helper_exe() else {
                    self.banner_msg = Some((true, "未找到同目录的 orbsi-helper.exe".to_string()));
                    return Task::none();
                };
                self.helper_busy = true;
                Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            install_helper_via_uac(&helper_exe, &core.path)
                                .map(|()| "Orbsi TUN 服务已安装并启动，后续开关免弹窗".to_string())
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("安装线程失败: {e}")))
                    },
                    Message::HelperOpDone,
                )
            }
            Message::UninstallHelper => {
                if self.helper_busy {
                    return Task::none();
                }
                let Some(helper_exe) = locate_helper_exe() else {
                    self.banner_msg = Some((true, "未找到同目录的 orbsi-helper.exe".to_string()));
                    return Task::none();
                };
                let stop_task = if self.is_connected() {
                    self.start_disconnect()
                } else {
                    Task::none()
                };
                self.helper_busy = true;
                let uninstall_task = Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || {
                            uninstall_helper_via_uac(&helper_exe)
                                .map(|()| "已卸载 Orbsi TUN 权限服务".to_string())
                        })
                        .await
                        .unwrap_or_else(|e| Err(format!("卸载线程失败: {e}")))
                    },
                    Message::HelperOpDone,
                );
                Task::batch([stop_task, uninstall_task])
            }
            Message::HelperOpDone(res) => {
                self.helper_busy = false;
                self.helper_state = query_helper_state();
                match res {
                    Ok(msg) => self.banner_msg = Some((false, msg)),
                    Err(e) => self.banner_msg = Some((true, e)),
                }
                Task::none()
            }

            Message::AnimTick(now) => {
                let dt = (now.saturating_duration_since(self.anim_last_tick))
                    .as_secs_f32()
                    .min(0.05);
                self.anim_last_tick = now;

                // 1. Earth switch animation + smooth connect/disconnect state morph (~220ms)
                let wake_earth = self.earth_hovered || self.tutorial_step == Some(1);
                let conn_target = if self.is_connected() || self.is_connecting() {
                    1.0_f32
                } else {
                    0.0_f32
                };
                let conn_morph_moving = step_exp_toward(&mut self.conn_morph_t, conn_target, 16.0, dt);
                let earth_active = self.is_connected()
                    || self.is_connecting()
                    || wake_earth
                    || self.earth_hover_t > 0.0
                    || conn_morph_moving;
                if earth_active {
                    if wake_earth {
                        self.earth_hover_t = (self.earth_hover_t + dt * 4.5).min(1.0);
                    } else if self.earth_hover_t > 0.0 {
                        let next = self.earth_hover_t - dt * 3.8;
                        self.earth_hover_t = if next <= 0.002 { 0.0 } else { next };
                    }
                    let motion_rate = if self.is_connecting() {
                        2.6
                    } else if self.is_connected() {
                        1.0 + self.earth_hover_t * 0.45
                    } else {
                        self.earth_hover_t * 0.90 + self.conn_morph_t * 0.55
                    };
                    self.anim_phase = (self.anim_phase + dt * motion_rate) % 1000.0;
                    self.earth_cache.clear();
                }

                // 3. Titlebar hover-expanding tools capsule (clean linear timeline 190ms open /
                // 160ms close; `SlideClip` applies cubic ease-out + integer-pixel rigid clip ->
                // zero tail-crawl, zero text reflow, zero jitter, 0% CPU once settled).
                if self.title_tools_open && self.title_tools_t < 1.0 {
                    self.title_tools_t = (self.title_tools_t + dt / 0.19).min(1.0);
                } else if !self.title_tools_open && self.title_tools_t > 0.0 {
                    self.title_tools_t = (self.title_tools_t - dt / 0.16).max(0.0);
                }

                // 4. Mode segmented control sliding pill (`规则 | 全局 | 直连`, ~160ms glide)
                let mode_target = mode_to_pill_pos(self.settings.mode);
                if step_exp_toward(&mut self.mode_pill_t, mode_target, 22.0, dt) {
                    self.mode_slider_cache.clear();
                }

                // 5. Upward ViewMenu rigid-clip slide (linear timeline: 180ms open / 140ms close;
                // `SlideUpClip` applies direction-aware cubic ease-out, see `begin_view_menu_open`).
                if self.view_menu_open && self.view_menu_t < 1.0 {
                    self.view_menu_t = (self.view_menu_t + dt / VIEW_MENU_OPEN_S).min(1.0);
                } else if !self.view_menu_open && self.view_menu_t > 0.0 {
                    self.view_menu_t = (self.view_menu_t - dt / VIEW_MENU_CLOSE_S).max(0.0);
                }

                // 6. Settings liquid toggle switch glides (~150ms)
                let rules_target = if self.settings.use_global_rules { 1.0 } else { 0.0 };
                let dns_target = if self.settings.override_dns { 1.0 } else { 0.0 };
                let ipv6_target = if self.settings.ipv6 { 1.0 } else { 0.0 };
                let auto_upd_target = if self.settings.auto_check_updates { 1.0 } else { 0.0 };
                let startup_target = if self.settings.startup_silent { 1.0 } else { 0.0 };
                step_exp_toward(&mut self.toggle_rules_t, rules_target, 22.0, dt);
                step_exp_toward(&mut self.toggle_dns_t, dns_target, 22.0, dt);
                step_exp_toward(&mut self.toggle_ipv6_t, ipv6_target, 22.0, dt);
                step_exp_toward(&mut self.toggle_auto_update_t, auto_upd_target, 22.0, dt);
                step_exp_toward(&mut self.toggle_startup_t, startup_target, 22.0, dt);

                Task::none()
            }
            Message::TrafficPollTick => {
                if !self.is_connected() {
                    return Task::none();
                }
                let engine = self.engine.clone();
                Task::perform(
                    async move {
                        let sample = engine.read_one_traffic_sample().await;
                        let alive = if sample.is_some() {
                            true
                        } else {
                            engine.is_core_alive().await
                        };
                        (sample, alive)
                    },
                    |(sample, alive)| Message::TrafficSampleReady(sample, alive),
                )
            }
            Message::TrafficSampleReady(maybe_sample, alive) => {
                if !self.is_connected() {
                    return Task::none();
                }
                if let Some(sample) = maybe_sample {
                    self.traffic_miss_count = 0;
                    self.speed_down_bps = sample.down_bytes_per_sec;
                    self.speed_up_bps = sample.up_bytes_per_sec;
                    self.total_down_bytes =
                        self.total_down_bytes.saturating_add(sample.down_bytes_per_sec);
                    self.total_up_bytes =
                        self.total_up_bytes.saturating_add(sample.up_bytes_per_sec);
                    if self.speed_history.len() >= 24 {
                        self.speed_history.pop_front();
                    }
                    self.speed_history.push_back(sample.down_bytes_per_sec);
                    self.sparkline_cache.clear();
                    self.donut_cache.clear();
                    self.mini_wave_cache.clear();
                } else if !alive {
                    self.traffic_miss_count += 1;
                    if self.traffic_miss_count >= 3 {
                        self.connect_gen = self.connect_gen.wrapping_add(1);
                        self.conn =
                            ConnState::Error("Mihomo 内核意外退出，已清理并释放 TUN 网卡".to_string());
                        self.speed_down_bps = 0;
                        self.speed_up_bps = 0;
                        for v in self.speed_history.iter_mut() {
                            *v = 0;
                        }
                        self.anim_last_tick = Instant::now();
                        self.clear_hero_caches();
                        let _ = self.sync_tray();
                        // Actively tear down any hung core/Wintun & flush Windows DNS cache!
                        let engine = self.engine.clone();
                        return Task::perform(
                            async move {
                                engine.stop_tun().await;
                            },
                            |_| Message::DisconnectDone,
                        );
                    }
                }
                Task::none()
            }

            #[cfg(windows)]
            Message::Tray(cmd) => match cmd {
                TrayCommand::LeftClick => {
                    // Tokline rule: clicking tray while mini bar is active expands back to main window
                    if self.is_mini_active() {
                        return self.update(Message::ExitMiniMode);
                    }
                    if let Some(h) = self.main_hwnd {
                        let visible = window_win::toggle_window_visibility(h);
                        self.window_focused = visible;
                        if visible {
                            self.anim_last_tick = Instant::now();
                        } else {
                            self.earth_hovered = false;
                            self.earth_hover_t = 0.0;
                            self.earth_cache.clear();
                            window_win::trim_working_set();
                        }
                    }
                    Task::none()
                }
                TrayCommand::ShowWindow => {
                    if self.is_mini_active() {
                        return self.update(Message::ExitMiniMode);
                    }
                    if let Some(h) = self.main_hwnd {
                        window_win::show_and_focus_window(h);
                        self.window_focused = true;
                    }
                    Task::none()
                }
                TrayCommand::ToggleConnect => self.update(Message::ToggleConnect),
                TrayCommand::SetMode(m) => self.update(Message::SelectMode(m)),
                TrayCommand::Quit => {
                    let close_mini = self
                        .mini_window_id
                        .take()
                        .map(window::close)
                        .unwrap_or_else(Task::none);
                    self.mini_hwnd = None;
                    let engine = self.engine.clone();
                    let stop_and_exit = Task::perform(
                        async move {
                            engine.stop_tun().await;
                        },
                        |_| Message::GracefulExitDone,
                    );
                    Task::batch([close_mini, stop_and_exit])
                }
            },
            Message::ListScrolled(area, vp) => {
                let above = vp.absolute_offset().y.max(0.0);
                let max_y = (vp.content_bounds().height - vp.bounds().height).max(0.0);
                let below = (max_y - above).max(0.0);
                self.scroll_edges[area as usize] = Some((above, below));
                Task::none()
            }
            Message::Noop => Task::none(),
        }
    }

    fn start_connect(&mut self, raw_yaml: String) -> Task<Message> {
        self.connect_gen = self.connect_gen.wrapping_add(1);
        self.auto_failover_misses = 0;
        self.auto_failover_in_flight = false;
        let gen_id = self.connect_gen;
        self.system_proxy_warning = detect_system_proxy_warning();
        self.conn = ConnState::Connecting;
        self.banner_msg = None;
        self.speed_down_bps = 0;
        self.speed_up_bps = 0;
        self.total_down_bytes = 0;
        self.total_up_bytes = 0;
        self.anim_last_tick = Instant::now();
        self.clear_hero_caches();

        let engine = self.engine.clone();
        let settings = self.settings.clone();
        Task::perform(
            async move {
                engine
                    .start_tun(&raw_yaml, &settings)
                    .await
                    .map(|s| s.core_version)
            },
            move |result| Message::ConnectDone { gen_id, result },
        )
    }

    fn start_disconnect(&mut self) -> Task<Message> {
        self.connect_gen = self.connect_gen.wrapping_add(1);
        self.auto_failover_misses = 0;
        self.auto_failover_in_flight = false;
        self.conn = ConnState::Disconnected;
        self.settings.connect_on_startup = false;
        self.save_settings_quiet();
        self.speed_down_bps = 0;
        self.speed_up_bps = 0;
        for v in self.speed_history.iter_mut() {
            *v = 0;
        }
        self.anim_last_tick = Instant::now();
        let _ = self.sync_tray();
        self.clear_hero_caches();
        let engine = self.engine.clone();
        Task::perform(
            async move {
                engine.stop_tun().await;
            },
            |_| Message::DisconnectDone,
        )
    }

    fn commit_imported_profile(
        &mut self,
        existing_id: Option<String>,
        name: String,
        source: ProfileSource,
        raw_content: &str,
    ) -> Task<Message> {
        let parsed = match parse_subscription_content(raw_content) {
            Ok(p) => p,
            Err(e) => {
                self.banner_msg = Some((true, e));
                return Task::none();
            }
        };

        let id = existing_id.unwrap_or_else(new_profile_id);
        if let Err(e) = self.paths.save_profile_yaml(&id, &parsed.normalized_yaml) {
            self.banner_msg = Some((true, e));
            return Task::none();
        }

        let meta = ProfileMeta {
            id: id.clone(),
            name: name.clone(),
            source,
            node_count: parsed.nodes.len(),
            primary_group: parsed.primary_group,
            updated_at_secs: now_epoch_secs(),
        };

        if let Some(slot) = self.profiles.iter_mut().find(|p| p.id == id) {
            *slot = meta;
        } else {
            self.profiles.insert(0, meta);
        }
        let _ = self.paths.save_profiles_index(&self.profiles);

        let was_connected = self.is_connected() || self.is_connecting();
        self.settings.active_profile_id = Some(id);
        let prev_sel = self.settings.selected_node.clone();
        self.settings.selected_node = prev_sel
            .filter(|n| parsed.nodes.iter().any(|item| &item.name == n))
            .or_else(|| parsed.nodes.first().map(|n| n.name.clone()));
        self.nodes = parsed.nodes;
        let fresh_yaml = parsed.normalized_yaml;
        self.active_raw_yaml = Some(fresh_yaml.clone());
        self.node_query.clear();
        self.sort_by_delay = false;
        self.save_settings_quiet();

        self.url_draft.clear();
        self.pane = ActivePane::Nodes;
        self.clear_hero_caches();
        let _ = self.sync_tray();

        // If TUN is already running, immediately reload Mihomo with the updated subscription so
        // new/updated nodes take effect seamlessly instead of throwing stale HTTP 404 errors.
        if was_connected {
            let task = self.start_connect(fresh_yaml);
            self.banner_msg = Some((
                false,
                format!("已更新「{}」（{} 个节点），正在重载连接…", name, self.nodes.len()),
            ));
            return task;
        }

        self.banner_msg = Some((
            false,
            format!("已导入「{}」，共 {} 个节点", name, self.nodes.len()),
        ));
        Task::none()
    }

    /* =========================================================================
       VIEW (Exact 388 x 416 px Compact Flat Layout · Sarasa UI SC)
       ========================================================================= */

    pub fn view(&self, window_id: window::Id) -> Element<'_, Message> {
        let pal = OrbsiPalette::for_mode(self.settings.theme);

        if Some(window_id) == self.mini_window_id {
            return self.view_mini_strip(pal);
        }

        let body: Element<'_, Message> = match self.pane {
            ActivePane::Nodes => self.view_nodes_pane(pal),
            ActivePane::Import => self.view_import_pane(pal),
            ActivePane::Settings => self.view_settings_pane(pal),
            ActivePane::About => self.view_about_pane(pal),
        };

        let root = column![
            self.view_titlebar(window_id, pal),
            self.view_hero(pal),
            container(body).width(Length::Fill).height(Length::Fixed(328.0)),
            self.view_footer(pal),
        ]
        .width(Length::Fill)
        .height(Length::Fill);

        let base = container(root)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| container::Style {
                background: Some(Background::Color(pal.window_bg)),
                text_color: Some(pal.text_primary),
                border: Border {
                    width: 1.0,
                    color: pal.border,
                    radius: Radius::from(0.0),
                },
                ..Default::default()
            });

        if !self.settings.disclaimer_accepted || self.disclaimer_preview_open {
            stack![base, opaque(self.view_disclaimer_dialog(pal))]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else if let Some(step) = self.tutorial_step {
            stack![base, opaque(self.view_tutorial_overlay(step, pal))]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else if self.view_menu_open || self.view_menu_t > 0.0 {
            stack![base, self.view_view_menu_overlay(pal)]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            base.into()
        }
    }

    /// Clean, mandatory first-launch disclaimer modal (also viewable read-only from About).
    /// Keeps `Shadow::default()` (2-layer crisp border) for 100% artifact-free `tiny-skia` rendering.
    fn view_disclaimer_dialog(&self, pal: OrbsiPalette) -> Element<'_, Message> {
        let eff = self.display_plan.effective_scale();
        let preview_only = self.settings.disclaimer_accepted;
        let backdrop_col = if pal.is_dark {
            Color::from_rgba(0.0, 0.0, 0.0, 0.62)
        } else {
            Color::from_rgba(15.0 / 255.0, 23.0 / 255.0, 42.0 / 255.0, 0.38)
        };
        let card_bg = if pal.is_dark {
            Color::from_rgb8(26, 30, 40)
        } else {
            Color::WHITE
        };
        let card_border = if pal.is_dark {
            Color::from_rgb8(56, 65, 84)
        } else {
            Color::from_rgb8(212, 220, 234)
        };
        let outer_rim = if pal.is_dark {
            Color::from_rgba(0.0, 0.0, 0.0, 0.42)
        } else {
            Color::from_rgba(15.0 / 255.0, 23.0 / 255.0, 42.0 / 255.0, 0.10)
        };

        let title_row = row![
            phosphor(PhosphorIcon::ShieldCheckDuotone, 18.0, eff, pal.accent),
            text("免责声明")
                .font(FONT_SEMIBOLD)
                .size(16)
                .line_height(text::LineHeight::Relative(1.4))
                .color(pal.text_primary),
        ]
        .spacing(8)
        .align_y(Vertical::Center);

        let body_copy = column![
            text("本软件仅供学习交流、科研等非商业性质的用途，严禁将本软件用于商业目的。如有任何商业行为，均与本软件无关。")
                .font(FONT_REGULAR)
                .size(12.5)
                .line_height(text::LineHeight::Relative(1.6))
                .color(pal.text_primary),
            text("本软件本身不提供任何网络代理节点或订阅服务，使用过程中请严格遵守所在国家及地区的法律法规。")
                .font(FONT_REGULAR)
                .size(12)
                .line_height(text::LineHeight::Relative(1.55))
                .color(pal.text_secondary),
        ]
        .spacing(10)
        .width(Length::Fill);

        let actions: Element<'_, Message> = if preview_only {
            let close_btn = button(
                container(
                    text("我知道了")
                        .font(FONT_SEMIBOLD)
                        .size(12)
                        .line_height(text::LineHeight::Relative(1.5))
                        .color(Color::WHITE),
                )
                .height(Length::Fill)
                .align_y(Vertical::Center),
            )
            .height(Length::Fixed(30.0))
            .padding([0, 16])
            .style(move |_, status| primary_btn_style(pal, status))
            .on_press(Message::CloseDisclaimerPreview);

            row![Space::new().width(Length::Fill), close_btn]
                .align_y(Vertical::Center)
                .into()
        } else {
            let exit_btn = button(
                container(
                    text("退出")
                        .font(FONT_SEMIBOLD)
                        .size(12)
                        .line_height(text::LineHeight::Relative(1.5))
                        .color(pal.text_secondary),
                )
                .height(Length::Fill)
                .align_y(Vertical::Center),
            )
            .height(Length::Fixed(30.0))
            .padding([0, 16])
            .style(move |_, status| secondary_btn_style(pal, status))
            .on_press(Message::DeclineDisclaimer);

            let accept_btn = button(
                container(
                    text("同意")
                        .font(FONT_SEMIBOLD)
                        .size(12)
                        .line_height(text::LineHeight::Relative(1.5))
                        .color(Color::WHITE),
                )
                .height(Length::Fill)
                .align_y(Vertical::Center),
            )
            .height(Length::Fixed(30.0))
            .padding([0, 18])
            .style(move |_, status| primary_btn_style(pal, status))
            .on_press(Message::AcceptDisclaimer);

            row![Space::new().width(Length::Fill), exit_btn, accept_btn]
                .spacing(8)
                .align_y(Vertical::Center)
                .into()
        };

        let inner_card = container(
            column![title_row, body_copy, actions]
                .spacing(16)
                .width(Length::Fill),
        )
        .width(Length::Fixed(336.0))
        .padding([18, 20])
        .style(move |_| container::Style {
            background: Some(Background::Color(card_bg)),
            border: Border {
                width: 1.0,
                color: card_border,
                radius: Radius::from(11.0),
            },
            shadow: Shadow::default(),
            ..Default::default()
        });

        let modal_box = mouse_area(
            container(inner_card)
                .padding(1)
                .style(move |_| container::Style {
                    background: Some(Background::Color(outer_rim)),
                    border: Border {
                        radius: Radius::from(12.0),
                        ..Default::default()
                    },
                    shadow: Shadow::default(),
                    ..Default::default()
                }),
        )
        .on_press(Message::Noop);

        let backdrop = mouse_area(
            container(Space::new().width(Length::Fill).height(Length::Fill))
                .width(Length::Fill)
                .height(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(Background::Color(backdrop_col)),
                    ..Default::default()
                }),
        )
        .on_press(if preview_only {
            Message::CloseDisclaimerPreview
        } else {
            Message::Noop
        });

        let centered = container(modal_box)
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center);

        stack![backdrop, centered]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    /// 2-step interactive spotlight onboarding tutorial (Step 1: Import & Mode, Step 2: Click 3D Earth to connect).
    fn view_tutorial_overlay(&self, step: u8, pal: OrbsiPalette) -> Element<'_, Message> {
        let is_step2 = step >= 1;
        let cutout = if !is_step2 {
            // Symmetric 3px halo around bottom-left Tokline ViewSwitcher (x=10..140, y=506..534)
            Rectangle {
                x: 7.0,
                y: 503.0,
                width: 136.0,
                height: 34.0,
            }
        } else {
            // Highlights right-side 3D Earth switch centered at (314, 108)
            Rectangle {
                x: 260.0,
                y: 54.0,
                width: 108.0,
                height: 108.0,
            }
        };

        let spotlight = canvas(TutorialSpotlightCanvas {
            cache: &self.tutorial_cache,
            cutout,
            is_dark: pal.is_dark,
            accent: pal.accent,
            is_circle: is_step2,
        })
        .width(Length::Fill)
        .height(Length::Fill);

        let bar1 = container(Space::new().width(22).height(4)).style(move |_| container::Style {
            background: Some(Background::Color(pal.accent)),
            border: Border {
                radius: Radius::from(99.0),
                ..Default::default()
            },
            ..Default::default()
        });
        let bar2 = container(Space::new().width(22).height(4)).style(move |_| container::Style {
            background: Some(Background::Color(if is_step2 {
                pal.accent
            } else {
                pal.border
            })),
            border: Border {
                radius: Radius::from(99.0),
                ..Default::default()
            },
            ..Default::default()
        });

        let skip_btn = button(
            text("跳过")
                .font(FONT_REGULAR)
                .size(12)
                .color(pal.text_muted),
        )
        .padding([2, 6])
        .style(move |_, status| flat_icon_btn_style(pal, status, false))
        .on_press(Message::TutorialSkip);

        let (step_tag, title, desc) = if !is_step2 {
            (
                "1 / 2",
                "导入订阅链接或 YAML",
                "点左下角切换至「订阅」导入，默认「规则」模式即可。",
            )
        } else {
            (
                "2 / 2",
                "点地球，一键开关梯子",
                "选节点后点右上角地球即可连接，首次需一次 UAC 授权。",
            )
        };

        let mut actions = row![].spacing(8).align_y(Vertical::Center);
        if is_step2 {
            actions = actions.push(
                button(
                    container(
                        text("上一步")
                            .font(FONT_SEMIBOLD)
                            .size(12)
                            .color(pal.text_primary),
                    )
                    .height(Length::Fill)
                    .align_x(iced::alignment::Horizontal::Center)
                    .align_y(Vertical::Center),
                )
                .height(28)
                .padding([0, 12])
                .style(move |_, status| secondary_btn_style(pal, status))
                .on_press(Message::TutorialPrev),
            );
        }
        actions = actions.push(Space::new().width(Length::Fill));
        actions = actions.push(
            button(
                container(
                    text(if is_step2 { "开始使用" } else { "下一步" })
                        .font(FONT_SEMIBOLD)
                        .size(12)
                        .color(Color::WHITE),
                )
                .height(Length::Fill)
                .align_x(iced::alignment::Horizontal::Center)
                .align_y(Vertical::Center),
            )
            .height(28)
            .padding([0, 16])
            .style(move |_, status| primary_btn_style(pal, status))
            .on_press(Message::TutorialNext),
        );

        let eff = self.display_plan.effective_scale();
        let step_icon = if is_step2 {
            PhosphorIcon::GlobeHemisphereEastFill
        } else {
            PhosphorIcon::CloudArrowDownDuotone
        };
        let card = container(
            column![
                row![
                    text(step_tag)
                        .font(FONT_SEMIBOLD)
                        .size(12)
                        .color(pal.accent),
                    bar1,
                    bar2,
                    Space::new().width(Length::Fill),
                    skip_btn,
                ]
                .spacing(6)
                .align_y(Vertical::Center),
                row![
                    phosphor(step_icon, 16.0, eff, pal.accent),
                    text(title)
                        .font(FONT_SEMIBOLD)
                        .size(14)
                        .color(pal.text_primary),
                ]
                .spacing(6)
                .align_y(Vertical::Center),
                text(desc)
                    .font(FONT_REGULAR)
                    .size(12)
                    .color(pal.text_secondary)
                    .wrapping(text::Wrapping::WordOrGlyph),
                actions,
            ]
            .spacing(8),
        )
        .padding([12, 14])
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(pal.window_bg)),
            border: Border {
                width: 1.5,
                color: pal.accent,
                radius: Radius::from(10.0),
            },
            shadow: Shadow::default(),
            ..Default::default()
        });

        let positioned = if !is_step2 {
            container(card)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(Padding {
                    top: 0.0,
                    right: 16.0,
                    bottom: 48.0,
                    left: 16.0,
                })
                .align_y(Vertical::Bottom)
        } else {
            container(card)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(Padding {
                    top: 212.0,
                    right: 16.0,
                    bottom: 0.0,
                    left: 16.0,
                })
                .align_y(Vertical::Top)
        };

        // Swallow background clicks while tutorial is open so dimmed buttons cannot fire accidentally
        let blocker = mouse_area(positioned).on_press(Message::Noop);

        stack![spotlight, blocker]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    /// Tokline-grade ultra-compact floating always-on-top speed strip (`Compact 166x31` & `Meter 118x42`).
    /// Whole strip drags smoothly; scroll wheel toggles style; expand button overlays right edge on hover only.
    fn view_mini_strip(&self, pal: OrbsiPalette) -> Element<'_, Message> {
        let eff = self.display_plan.effective_scale();
        let connected = self.is_connected();
        let (down_bps, up_bps, samples): (u64, u64, Vec<u64>) = if connected {
            (
                self.speed_down_bps,
                self.speed_up_bps,
                self.speed_history.iter().copied().collect(),
            )
        } else {
            (
                self.mini_down_bps,
                self.mini_up_bps,
                self.mini_history.iter().copied().collect(),
            )
        };

        let any_traffic = down_bps > 0 || up_bps > 0;
        let dot_col = if connected {
            pal.success
        } else if self.is_connecting() || any_traffic {
            pal.accent
        } else {
            pal.text_muted
        };
        let dot_glow = connected || self.is_connecting() || any_traffic;

        let bar_bg = if pal.is_dark {
            Color::from_rgb8(27, 30, 36)
        } else {
            Color::WHITE
        };
        let bar_border = if pal.is_dark {
            Color::from_rgb8(54, 60, 72)
        } else {
            Color::from_rgb8(208, 216, 228)
        };
        let inner_div = if pal.is_dark {
            Color::from_rgba(1.0, 1.0, 1.0, 0.08)
        } else {
            pal.border_subtle
        };

        let down_icon_col = if connected {
            pal.success
        } else if down_bps > 0 {
            pal.accent
        } else {
            pal.text_muted
        };
        let up_icon_col = if connected {
            pal.accent
        } else if up_bps > 0 {
            pal.text_secondary
        } else {
            pal.text_muted
        };
        let down_num_col = if connected || down_bps > 0 {
            pal.text_primary
        } else {
            pal.text_muted
        };
        let up_num_col = if connected || up_bps > 0 {
            pal.text_primary
        } else {
            pal.text_muted
        };

        let (down_num, down_unit) = format_speed_parts(down_bps);
        let (up_num, up_unit) = format_speed_parts(up_bps);

        let status_dot = canvas(GlowingDotCanvas {
            color: dot_col,
            glow: dot_glow,
        })
        .width(11)
        .height(11);

        let content: Element<'_, Message> = match self.settings.mini_style {
            MiniStyle::Compact => {
                let down_cell = container(
                    row![
                        phosphor(PhosphorIcon::ArrowDownFill, 10.0, eff, down_icon_col),
                        Space::new().width(2),
                        text(down_num)
                            .font(FONT_SEMIBOLD)
                            .size(12)
                            .color(down_num_col)
                            .wrapping(text::Wrapping::None),
                        Space::new().width(2),
                        text(down_unit)
                            .font(FONT_REGULAR)
                            .size(12)
                            .color(pal.text_muted)
                            .wrapping(text::Wrapping::None),
                    ]
                    .align_y(Vertical::Center),
                )
                .width(Length::Fixed(62.0))
                .align_y(Vertical::Center);

                let up_cell = container(
                    row![
                        phosphor(PhosphorIcon::ArrowUpFill, 10.0, eff, up_icon_col),
                        Space::new().width(2),
                        text(up_num)
                            .font(FONT_SEMIBOLD)
                            .size(12)
                            .color(up_num_col)
                            .wrapping(text::Wrapping::None),
                        Space::new().width(2),
                        text(up_unit)
                            .font(FONT_REGULAR)
                            .size(12)
                            .color(pal.text_muted)
                            .wrapping(text::Wrapping::None),
                    ]
                    .align_y(Vertical::Center),
                )
                .width(Length::Fixed(62.0))
                .align_x(Horizontal::Right)
                .align_y(Vertical::Center);

                mouse_area(
                    row![
                        status_dot,
                        Space::new().width(5),
                        down_cell,
                        Space::new().width(Length::Fill),
                        up_cell,
                    ]
                    .align_y(Vertical::Center)
                    .padding(Padding {
                        top: 0.0,
                        right: 9.0,
                        bottom: 0.0,
                        left: 8.0,
                    })
                    .width(Length::Fill)
                    .height(Length::Fill),
                )
                .on_press(Message::DragMiniWindow)
                .into()
            }
            MiniStyle::Meter => {
                let eq_col = if connected {
                    pal.success
                } else if any_traffic {
                    pal.accent
                } else {
                    pal.text_muted
                };
                let bar = |h: f32| {
                    container(Space::new().width(2.0).height(h)).style(move |_| container::Style {
                        background: Some(Background::Color(eq_col)),
                        border: Border {
                            radius: Radius::from(1.0),
                            ..Default::default()
                        },
                        ..Default::default()
                    })
                };
                let eq_bars = row![bar(4.0), bar(7.5), bar(5.5)]
                    .spacing(1.5)
                    .align_y(Vertical::Bottom)
                    .height(Length::Fixed(8.0));

                let left_block = container(
                    column![status_dot, eq_bars]
                        .spacing(4)
                        .align_x(Horizontal::Center),
                )
                .width(Length::Fixed(24.0))
                .height(Length::Fill)
                .align_x(Horizontal::Center)
                .align_y(Vertical::Center);

                let wave_bg = container(
                    canvas(MiniWaveCanvas {
                        cache: &self.mini_wave_cache,
                        samples,
                        color: if connected { pal.success } else { pal.accent },
                        active: connected || any_traffic,
                    })
                    .width(Length::Fill)
                    .height(Length::Fixed(24.0)),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .align_y(Vertical::Bottom);

                let stacked_speeds = container(
                    column![
                        row![
                            phosphor(PhosphorIcon::ArrowDownFill, 10.0, eff, down_icon_col),
                            Space::new().width(3),
                            text(down_num)
                                .font(FONT_SEMIBOLD)
                                .size(12)
                                .color(down_num_col)
                                .wrapping(text::Wrapping::None),
                            Space::new().width(2),
                            text(down_unit)
                                .font(FONT_REGULAR)
                                .size(12)
                                .color(pal.text_muted)
                                .wrapping(text::Wrapping::None),
                        ]
                        .align_y(Vertical::Center),
                        row![
                            phosphor(PhosphorIcon::ArrowUpFill, 10.0, eff, up_icon_col),
                            Space::new().width(3),
                            text(up_num)
                                .font(FONT_SEMIBOLD)
                                .size(12)
                                .color(up_num_col)
                                .wrapping(text::Wrapping::None),
                            Space::new().width(2),
                            text(up_unit)
                                .font(FONT_REGULAR)
                                .size(12)
                                .color(pal.text_muted)
                                .wrapping(text::Wrapping::None),
                        ]
                        .align_y(Vertical::Center),
                    ]
                    .spacing(1),
                )
                .padding(Padding {
                    top: 0.0,
                    right: 7.0,
                    bottom: 0.0,
                    left: 8.0,
                })
                .width(Length::Fill)
                .height(Length::Fill)
                .align_y(Vertical::Center);

                let right_block = stack![wave_bg, stacked_speeds]
                    .width(Length::Fill)
                    .height(Length::Fill);

                mouse_area(
                    row![left_block, vline(inner_div), right_block]
                        .width(Length::Fill)
                        .height(Length::Fill),
                )
                .on_press(Message::DragMiniWindow)
                .into()
            }
        };

        // Top 1px subtle glass highlight in dark mode (Tokline window_frame::top_edge)
        let top_sheen = container(Space::new().width(Length::Fill).height(1.0)).style(move |_| {
            container::Style {
                background: if pal.is_dark {
                    Some(Background::Color(Color::from_rgba(1.0, 1.0, 1.0, 0.06)))
                } else {
                    None
                },
                ..Default::default()
            }
        });

        let body: Element<'_, Message> = if self.mini_hovered {
            // Tokline hover-only right-edge overlay expand button: zero layout width at rest,
            // smooth horizontal fade mask from transparent -> solid bar surface on hover.
            let is_meter = self.settings.mini_style == MiniStyle::Meter;
            let (ov_w, ov_h, pad_r, icon_sz, bl_radius) = if is_meter {
                (28.0_f32, Length::Fixed(20.0), 6.0_f32, 12.0_f32, 7.0_f32)
            } else {
                (38.0_f32, Length::Fill, 8.0_f32, 14.0_f32, 0.0_f32)
            };
            let fade_bg = Gradient::Linear(
                Linear::new(std::f32::consts::FRAC_PI_2)
                    .add_stop(0.0, Color { a: 0.0, ..bar_bg })
                    .add_stop(0.45, bar_bg)
                    .add_stop(1.0, bar_bg),
            );
            let expand_btn = button(
                container(phosphor(
                    PhosphorIcon::ArrowsOutSimpleFill,
                    icon_sz,
                    eff,
                    pal.text_primary,
                ))
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(Padding {
                    top: 0.0,
                    right: pad_r,
                    bottom: 0.0,
                    left: 0.0,
                })
                .align_x(Horizontal::Right)
                .align_y(Vertical::Center),
            )
            .width(Length::Fixed(ov_w))
            .height(ov_h)
            .padding(0)
            .style(move |_, status| {
                let hover_tint = match status {
                    button::Status::Hovered | button::Status::Pressed => {
                        let solid = if pal.is_dark {
                            Color::from_rgb8(42, 47, 57)
                        } else {
                            Color::from_rgb8(239, 244, 250)
                        };
                        Background::Gradient(Gradient::Linear(
                            Linear::new(std::f32::consts::FRAC_PI_2)
                                .add_stop(0.0, Color { a: 0.0, ..solid })
                                .add_stop(0.42, solid)
                                .add_stop(1.0, solid),
                        ))
                    }
                    _ => Background::Gradient(fade_bg),
                };
                button::Style {
                    background: Some(hover_tint),
                    text_color: pal.text_primary,
                    border: Border {
                        radius: Radius {
                            top_left: 0.0,
                            top_right: 0.0,
                            bottom_right: 0.0,
                            bottom_left: bl_radius,
                        },
                        ..Default::default()
                    },
                    shadow: Shadow::default(),
                    snap: true,
                }
            })
            .on_press(Message::ExitMiniMode);

            let expand_layer = container(opaque(expand_btn))
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(Padding {
                    top: 1.0,
                    right: 1.0,
                    bottom: if is_meter { 0.0 } else { 1.0 },
                    left: 0.0,
                })
                .align_x(Horizontal::Right)
                .align_y(Vertical::Top);

            stack![content, top_sheen, expand_layer]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            stack![content, top_sheen]
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        };

        container(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| container::Style {
                background: Some(Background::Color(bar_bg)),
                text_color: Some(pal.text_primary),
                border: Border {
                    width: 1.0,
                    color: bar_border,
                    radius: Radius::from(0.0),
                },
                ..Default::default()
            })
            .into()
    }

    /// 48px frameless custom titlebar with even pixel dimensions (32x32 brand logo, 18px title,
    /// 32x32 square controls, 18px/16px icons).
    /// Hovering the Settings gear glides quick tools (官网 / 引导 / 关于) leftward in an isolated
    /// overlay layer with 180ms leave grace and zero sibling re-layout.
    fn view_titlebar(&self, window_id: window::Id, pal: OrbsiPalette) -> Element<'_, Message> {
        const TITLE_TRAY_W: f32 = 114.0;

        let logo_mark = canvas(OrbsiLogoCanvas {
            cache: &self.logo_cache,
            is_dark: pal.is_dark,
            connected: self.is_connected(),
        })
        .width(32)
        .height(32);

        let drag_area = mouse_area(
            row![
                logo_mark,
                text("Orbsi")
                    .font(FONT_SEMIBOLD)
                    .size(18)
                    .color(pal.text_primary)
                    .wrapping(text::Wrapping::None),
                Space::new().width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Vertical::Center)
            .height(Length::Fill)
            .width(Length::Fill),
        )
        .on_press(Message::DragMainWindow);

        let eff = self.display_plan.effective_scale();
        let t = self.title_tools_t.clamp(0.0, 1.0);
        let ease_t = 1.0 - (1.0 - t).powi(3);
        let gear_pane_active =
            self.pane == ActivePane::Settings || self.pane == ActivePane::About;
        let gear_icon_col = if gear_pane_active || self.title_tools_open || t > 0.15 {
            pal.accent
        } else {
            pal.text_secondary
        };

        let has_update_badge = self.has_unskipped_update();
        let gear_icon_el: Element<'_, Message> = if has_update_badge {
            let dot = container(Space::new().width(6.0).height(6.0)).style(move |_| {
                container::Style {
                    background: Some(Background::Color(pal.accent)),
                    border: Border {
                        radius: Radius::from(3.0),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            });
            stack![
                container(phosphor(
                    if gear_pane_active {
                        PhosphorIcon::GearSixFill
                    } else {
                        PhosphorIcon::GearSixDuotone
                    },
                    18.0,
                    eff,
                    gear_icon_col,
                ))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Horizontal::Center)
                .align_y(Vertical::Center),
                container(dot)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .padding(Padding {
                        top: 5.0,
                        right: 5.0,
                        bottom: 0.0,
                        left: 0.0,
                    })
                    .align_x(Horizontal::Right)
                    .align_y(Vertical::Top),
            ]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
        } else {
            container(phosphor(
                if gear_pane_active {
                    PhosphorIcon::GearSixFill
                } else {
                    PhosphorIcon::GearSixDuotone
                },
                18.0,
                eff,
                gear_icon_col,
            ))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .into()
        };

        let show_shell = t > 0.001;
        let gear_btn = button(gear_icon_el)
            .width(32)
            .height(32)
            .padding(0)
            .style(move |_, status| {
                // Inside the expanded capsule, give `gear_btn` a seamless inner hover highlight
                // (never a conflicting dark square sticking out over the capsule rim!).
                let (bg, fg) = match status {
                    button::Status::Pressed => (Some(Background::Color(pal.accent_soft)), pal.accent),
                    button::Status::Hovered => (
                        Some(Background::Color(if show_shell {
                            if pal.is_dark {
                                Color::from_rgb8(42, 51, 70)
                            } else {
                                Color::WHITE
                            }
                        } else {
                            pal.surface_hover
                        })),
                        pal.text_primary,
                    ),
                    _ => (None, pal.text_secondary),
                };
                button::Style {
                    background: bg,
                    text_color: fg,
                    border: Border {
                        radius: if show_shell {
                            Radius {
                                top_left: 6.0,
                                top_right: 7.0,
                                bottom_right: 7.0,
                                bottom_left: 6.0,
                            }
                        } else {
                            Radius::from(6.0)
                        },
                        ..Default::default()
                    },
                    shadow: Shadow::default(),
                    snap: true,
                }
            })
            .on_press(Message::OpenPane(ActivePane::Settings));

        // Rigid-layout `SlideClip`: always lays out `tray_inner` at fixed `TITLE_TRAY_W` so pills
        // NEVER squish, reflow, or jitter during expand/collapse, sliding cleanly on integer pixels.
        let tray_slot: Element<'_, Message> = if show_shell {
            let make_pill = |label: &'static str, active: bool, msg: Message| {
                button(
                    container(
                        text(label)
                            .font(FONT_SEMIBOLD)
                            .size(12)
                            .line_height(text::LineHeight::Relative(1.5))
                            .wrapping(text::Wrapping::None),
                    )
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Horizontal::Center)
                    .align_y(Vertical::Center),
                )
                .width(Length::Fixed(34.0))
                .height(Length::Fixed(26.0))
                .padding(0)
                .style(move |_, status| {
                    let (bg, bcol, fg) = match status {
                        button::Status::Pressed => (
                            Some(Background::Color(pal.accent_soft)),
                            Color { a: 0.55, ..pal.accent },
                            pal.accent,
                        ),
                        button::Status::Hovered => (
                            Some(Background::Color(if pal.is_dark {
                                Color::from_rgb8(42, 51, 70)
                            } else {
                                Color::WHITE
                            })),
                            if pal.is_dark {
                                Color::from_rgb8(68, 80, 108)
                            } else {
                                Color::from_rgb8(196, 208, 228)
                            },
                            pal.text_primary,
                        ),
                        _ if active => (
                            Some(Background::Color(pal.accent_soft)),
                            Color::TRANSPARENT,
                            pal.accent,
                        ),
                        _ => (None, Color::TRANSPARENT, pal.text_secondary),
                    };
                    button::Style {
                        background: bg,
                        text_color: fg,
                        border: Border {
                            width: if bcol.a > 0.0 { 1.0 } else { 0.0 },
                            color: bcol,
                            radius: Radius::from(6.0),
                        },
                        shadow: Shadow::default(),
                        snap: true,
                    }
                })
                .on_press(msg)
            };

            let site_pill = make_pill("官网", false, Message::OpenExternalUrl(SITE_URL));
            let guide_pill = make_pill("引导", false, Message::OpenTutorial);
            let about_pill = make_pill(
                "关于",
                self.pane == ActivePane::About || has_update_badge,
                Message::OpenPane(ActivePane::About),
            );
            let inner_div = container(Space::new().width(1.0).height(14.0)).style(move |_| {
                container::Style {
                    background: Some(Background::Color(pal.footer_btn_div)),
                    ..Default::default()
                }
            });

            // 2 + 2 + 34 + 2 + 34 + 2 + 34 + 2 + 1 = 113px (+1px right air = 114px exact)
            let tray_inner = row![
                Space::new().width(2.0),
                site_pill,
                guide_pill,
                about_pill,
                inner_div,
            ]
            .spacing(2)
            .align_y(Vertical::Center)
            .width(Length::Fixed(TITLE_TRAY_W))
            .height(Length::Fixed(32.0));

            slide_clip(tray_inner, TITLE_TRAY_W, 32.0, t)
        } else {
            Space::new().width(0.0).height(32.0).into()
        };

        let capsule_bg = Color {
            a: ease_t * if pal.is_dark { 0.98 } else { 0.98 },
            ..if pal.is_dark {
                Color::from_rgb8(24, 29, 40)
            } else {
                Color::from_rgb8(237, 242, 249)
            }
        };
        let capsule_border = Color {
            a: ease_t,
            ..pal.footer_btn_border
        };

        let tools_capsule = container(
            row![tray_slot, gear_btn]
                .spacing(0)
                .align_y(Vertical::Center),
        )
        .padding(1)
        .height(Length::Fixed(34.0))
        .style(move |_| container::Style {
            background: show_shell.then_some(Background::Color(capsule_bg)),
            border: Border {
                width: 1.0,
                color: capsule_border,
                radius: Radius::from(8.0),
            },
            ..Default::default()
        });

        // Full 47px-tall hover corridor prevents vertical jitter when moving between gear & pills;
        // `opaque(tools_capsule)` stops clicks/hover on expanded pills from passing through to `drag_area`.
        let title_tools = mouse_area(
            container(opaque(tools_capsule))
                .height(Length::Fixed(47.0))
                .align_y(Vertical::Center),
        )
        .on_enter(Message::TitleToolsHoverChanged(true))
        .on_exit(Message::TitleToolsHoverChanged(false));

        let mini_btn = button(
            container(phosphor(
                PhosphorIcon::PictureInPictureDuotone,
                18.0,
                eff,
                pal.text_secondary,
            ))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center),
        )
        .width(32)
        .height(32)
        .padding(0)
        .style(move |_, status| flat_icon_btn_style(pal, status, false))
        .on_press(Message::EnterMiniMode(true));

        let min_btn = button(
            container(phosphor(
                PhosphorIcon::MinusRegular,
                16.0,
                eff,
                pal.text_secondary,
            ))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center),
        )
        .width(32)
        .height(32)
        .padding(0)
        .style(move |_, status| flat_icon_btn_style(pal, status, false))
        .on_press(Message::MinimizeWindow);

        let close_btn = button(
            container(phosphor(
                PhosphorIcon::XRegular,
                16.0,
                eff,
                pal.text_secondary,
            ))
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center),
        )
        .width(32)
        .height(32)
        .padding(0)
        .style(move |_, status| flat_icon_btn_style(pal, status, true))
        .on_press(Message::CloseRequested(window_id));

        // Base titlebar row holds stable-width placeholders; `title_tools` sits in an isolated
        // overlay layer so gliding leftward never re-layouts `drag_area` or shifts any sibling.
        let base_row = row![
            drag_area,
            Space::new().width(34.0),
            mini_btn,
            min_btn,
            close_btn,
        ]
        .spacing(2)
        .align_y(Vertical::Center)
        .height(Length::Fixed(47.0))
        .padding(Padding {
            top: 0.0,
            right: 6.0,
            bottom: 0.0,
            left: 10.0,
        });

        // Right offset aligns the overlay gear_btn exactly over the 34px slot:
        // right pad 6 + close 32 + gap 2 + min 32 + gap 2 + mini 32 + gap 2 = 108px
        let tools_overlay = container(title_tools)
            .width(Length::Fill)
            .height(Length::Fixed(47.0))
            .padding(Padding {
                top: 0.0,
                right: 108.0,
                bottom: 0.0,
                left: 0.0,
            })
            .align_x(Horizontal::Right)
            .align_y(Vertical::Center);

        let bar_content = stack![base_row, tools_overlay]
            .width(Length::Fill)
            .height(Length::Fixed(47.0));

        column![
            container(bar_content)
                .width(Length::Fill)
                .height(Length::Fixed(47.0))
                .style(move |_| container::Style {
                    background: Some(Background::Color(pal.titlebar_bg)),
                    ..Default::default()
                }),
            hairline(pal.border_subtle),
        ]
        .height(Length::Fixed(48.0))
        .into()
    }

    /// 120px unified fixed-height Hero: left 56x20 World Map + 4-line telemetry + right 100x100 3D Earth.
    fn view_hero(&self, pal: OrbsiPalette) -> Element<'_, Message> {
        let connected = self.is_connected();
        let connecting = self.is_connecting();
        let active_node = self.active_node();

        let node_title = active_node
            .map(|n| truncate_visual(&n.name, 23))
            .unwrap_or_else(|| "尚未导入订阅配置".to_string());
        let proto = active_node
            .map(|n| n.protocol.as_str())
            .unwrap_or("TUN");
        let region_code = active_node
            .map(|n| n.region_code.clone())
            .unwrap_or_else(|| "JP".to_string());
        let (delay_text, hero_delay_col, hero_delay_font) = match active_node.and_then(|n| n.delay_ms) {
            Some(d) => (format!("{d}ms"), delay_color(d, pal), FONT_SEMIBOLD),
            None if active_node.map(|n| n.delay_failed).unwrap_or(false) => {
                ("超时".to_string(), pal.text_muted, FONT_REGULAR)
            }
            None => ("—".to_string(), pal.text_muted, FONT_REGULAR),
        };

        let (dot_col, status_text, status_col) = match &self.conn {
            ConnState::Connected { .. } => (pal.success, "已连接".to_string(), pal.success),
            ConnState::Connecting => (pal.accent, "连接中…".to_string(), pal.accent),
            ConnState::Error(_) => (pal.danger, "连接失败".to_string(), pal.danger),
            ConnState::Disconnected => {
                if self.nodes.is_empty() {
                    (pal.text_muted, "未导入配置".to_string(), pal.text_muted)
                } else {
                    (pal.text_muted, "点击地球连接".to_string(), pal.text_secondary)
                }
            }
        };

        let map_layer = canvas(WorldMapCanvas {
            cache: &self.world_map_cache,
            palette: pal,
            connected,
            region_code,
            phase: self.anim_phase,
        })
        .width(Length::Fill)
        .height(Length::Fill);

        let samples: Vec<u64> = self.speed_history.iter().copied().collect();
        let down_spd = format_speed(self.speed_down_bps);
        let up_spd = format_speed(self.speed_up_bps);
        let down_tot = format_bytes(self.total_down_bytes);
        let up_tot = format_bytes(self.total_up_bytes);

        let eff = self.display_plan.effective_scale();
        let down_col = if connected { pal.success } else { pal.text_muted };
        let up_col = if connected { pal.accent } else { pal.text_muted };

        let hero_title_el: Element<'_, Message> = {
            let label = container(
                text(node_title.clone())
                    .font(FONT_SEMIBOLD)
                    .size(16)
                    .color(pal.text_primary)
                    .wrapping(text::Wrapping::None),
            )
            .width(Length::Fill)
            .clip(true);
            if let Some(full) = active_node.map(|n| n.name.as_str()) {
                if full != node_title {
                    node_name_tooltip(label, full.to_string(), pal)
                } else {
                    label.into()
                }
            } else {
                label.into()
            }
        };

        let left_stack = container(
            column![
                // Line 1: Status dot + Node Title (16px even SemiBold, strictly clipped inside left_stack)
                row![
                    container(Space::new().width(8).height(8)).style(move |_| container::Style {
                        background: Some(Background::Color(dot_col)),
                        border: Border {
                            radius: Radius::from(99.0),
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
                    hero_title_el,
                ]
                .spacing(6)
                .align_y(Vertical::Center),
                // Line 2: Delay · Proto · Status (12px even)
                row![
                    text(delay_text)
                        .font(hero_delay_font)
                        .size(12)
                        .color(hero_delay_col),
                    text("·").size(12).color(pal.text_muted),
                    text(proto)
                        .font(FONT_REGULAR)
                        .size(12)
                        .color(pal.text_secondary),
                    text("·").size(12).color(pal.text_muted),
                    text(status_text)
                        .font(FONT_SEMIBOLD)
                        .size(12)
                        .color(status_col)
                        .wrapping(text::Wrapping::None),
                ]
                .spacing(4)
                .align_y(Vertical::Center),
                // Full-width subtle telemetry divider
                container(Space::new().width(Length::Fill).height(1.0)).style(move |_| {
                    container::Style {
                        background: Some(Background::Color(pal.border)),
                        ..Default::default()
                    }
                }),
                // Line 3: 3-column precision grid [44px Sparkline | 76px ↓ Download | Fill ↑ Upload]
                row![
                    container(
                        canvas(SparklineCanvas {
                            cache: &self.sparkline_cache,
                            samples,
                            connected,
                            accent: pal.accent,
                            muted: pal.text_muted,
                        })
                        .width(40)
                        .height(12),
                    )
                    .width(Length::Fixed(44.0))
                    .align_y(Vertical::Center),
                    container(
                        row![
                            phosphor(PhosphorIcon::ArrowDownFill, 12.0, eff, down_col),
                            text(down_spd)
                                .font(FONT_SEMIBOLD)
                                .size(12)
                                .color(down_col)
                                .wrapping(text::Wrapping::None),
                        ]
                        .spacing(3)
                        .align_y(Vertical::Center),
                    )
                    .width(Length::Fixed(76.0))
                    .align_y(Vertical::Center),
                    container(
                        row![
                            phosphor(PhosphorIcon::ArrowUpFill, 12.0, eff, up_col),
                            text(up_spd)
                                .font(FONT_SEMIBOLD)
                                .size(12)
                                .color(up_col)
                                .wrapping(text::Wrapping::None),
                        ]
                        .spacing(3)
                        .align_y(Vertical::Center),
                    )
                    .width(Length::Fill)
                    .align_y(Vertical::Center),
                ]
                .spacing(6)
                .align_y(Vertical::Center),
                // Line 4: 3-column precision grid [44px Donut+流量 | 76px ↓ Download | Fill ↑ Upload]
                row![
                    container(
                        row![
                            canvas(DonutCanvas {
                                cache: &self.donut_cache,
                                down_total: self.total_down_bytes,
                                up_total: self.total_up_bytes,
                                connected,
                                accent: pal.accent,
                                track: pal.border,
                            })
                            .width(12)
                            .height(12),
                            text("流量")
                                .size(12)
                                .color(pal.text_muted)
                                .wrapping(text::Wrapping::None),
                        ]
                        .spacing(4)
                        .align_y(Vertical::Center),
                    )
                    .width(Length::Fixed(44.0))
                    .align_y(Vertical::Center),
                    container(
                        row![
                            phosphor(
                                PhosphorIcon::ArrowDownFill,
                                12.0,
                                eff,
                                if connected { pal.success } else { pal.text_muted },
                            ),
                            text(down_tot)
                                .font(FONT_SEMIBOLD)
                                .size(12)
                                .color(pal.text_secondary)
                                .wrapping(text::Wrapping::None),
                        ]
                        .spacing(3)
                        .align_y(Vertical::Center),
                    )
                    .width(Length::Fixed(76.0))
                    .align_y(Vertical::Center),
                    container(
                        row![
                            phosphor(
                                PhosphorIcon::ArrowUpFill,
                                12.0,
                                eff,
                                if connected { pal.accent } else { pal.text_muted },
                            ),
                            text(up_tot)
                                .font(FONT_SEMIBOLD)
                                .size(12)
                                .color(pal.text_secondary)
                                .wrapping(text::Wrapping::None),
                        ]
                        .spacing(3)
                        .align_y(Vertical::Center),
                    )
                    .width(Length::Fill)
                    .align_y(Vertical::Center),
                ]
                .spacing(6)
                .align_y(Vertical::Center),
            ]
            .spacing(4),
        )
        .padding([5, 7])
        .width(Length::Fill)
        .style(move |_| container::Style {
            background: Some(Background::Color(Color {
                a: if pal.is_dark { 0.44 } else { 0.58 },
                ..pal.hero_bg
            })),
            border: Border {
                radius: Radius::from(8.0),
                ..Default::default()
            },
            ..Default::default()
        });

        let earth_switch = canvas(EarthSwitchCanvas {
            cache: &self.earth_cache,
            is_dark: pal.is_dark,
            connected,
            connecting,
            hovered: self.earth_hovered,
            phase: self.anim_phase,
            hover_t: self.earth_hover_t,
            conn_morph_t: self.conn_morph_t,
            on_click: Message::ToggleConnect,
            on_hover_enter: Message::EarthHoverChanged(true),
            on_hover_leave: Message::EarthHoverChanged(false),
        })
        .width(100)
        .height(100);

        let fg_row = container(
            row![left_stack, earth_switch]
                .spacing(6)
                .align_y(Vertical::Center)
                .padding([0, 12]),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .align_y(Vertical::Center);

        column![
            container(stack![map_layer, fg_row])
                .width(Length::Fill)
                .height(Length::Fixed(119.0))
                .style(move |_| container::Style {
                    background: Some(Background::Color(pal.hero_bg)),
                    ..Default::default()
                }),
            hairline(pal.border),
        ]
        .height(Length::Fixed(120.0))
        .into()
    }

    /// 336px Main Nodes Pane: 40px Mode Row + 32px Subheader + 264px Dominant Node Workspace (6x44 rows).
    fn view_nodes_pane(&self, pal: OrbsiPalette) -> Element<'_, Message> {
        let mode = self.settings.mode;
        let selected_name = self.active_node().map(|n| n.name.as_str());
        let profile_label = self
            .active_profile()
            .map(|p| truncate_visual(&p.name, 16))
            .unwrap_or_else(|| "未导入配置".to_string());

        // 1. Mode segmented row (40px) with smooth gliding active pill (`ModeSliderCanvas`)
        let seg_buttons = [ProxyMode::Rule, ProxyMode::Global, ProxyMode::Direct]
            .into_iter()
            .fold(row![].spacing(2), |r, m| {
                let active = m == mode;
                let btn = button(
                    container(
                        text(m.label_zh())
                            .font(if active { FONT_SEMIBOLD } else { FONT_REGULAR })
                            .size(12),
                    )
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(iced::alignment::Horizontal::Center)
                    .align_y(Vertical::Center),
                )
                .width(42)
                .height(24)
                .padding(0)
                .style(move |_, status| mode_slider_btn_style(pal, active, status))
                .on_press(Message::SelectMode(m));
                r.push(btn)
            });

        // 3 * 42px buttons + 2 * 2px gaps + 4px padding = 134px x 28px
        let seg_slider_bg = canvas(ModeSliderCanvas {
            cache: &self.mode_slider_cache,
            palette: pal,
            pill_pos: self.mode_pill_t,
        })
        .width(Length::Fixed(134.0))
        .height(Length::Fixed(28.0));

        let seg_track = stack![
            seg_slider_bg,
            container(seg_buttons)
                .padding(2)
                .width(Length::Fixed(134.0))
                .height(Length::Fixed(28.0)),
        ]
        .width(Length::Fixed(134.0))
        .height(Length::Fixed(28.0));

        let mode_row = column![
            container(
                row![
                    seg_track,
                    Space::new().width(Length::Fill),
                    text(mode.hint_zh())
                        .font(FONT_REGULAR)
                        .size(12)
                        .color(pal.text_muted)
                        .wrapping(text::Wrapping::None),
                ]
                .align_y(Vertical::Center)
                .padding([0, 12])
                .height(Length::Fill),
            )
            .width(Length::Fill)
            .height(Length::Fixed(39.0))
            .style(move |_| container::Style {
                background: Some(Background::Color(pal.mode_bar_bg)),
                ..Default::default()
            }),
            hairline(pal.border_subtle),
        ]
        .height(Length::Fixed(40.0));

        // 2. Subheader (32px): Profile title + Mihomo badge + optional Sort toggle + Delay test button
        let eff = self.display_plan.effective_scale();
        let can_test = !self.nodes.is_empty() && !self.testing_delays;
        let bolt_col = if self.testing_delays {
            pal.accent
        } else if can_test {
            pal.warning
        } else {
            pal.text_muted
        };
        let test_btn = button(
            container(
                row![
                    phosphor(PhosphorIcon::LightningFill, 12.0, eff, bolt_col),
                    text(if self.testing_delays { "测速中…" } else { "测速" })
                        .font(FONT_SEMIBOLD)
                        .size(12),
                ]
                .spacing(3)
                .align_y(Vertical::Center),
            )
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center)
            .align_y(Vertical::Center),
        )
        .height(24)
        .padding([0, 8])
        .style(move |_, status| small_outline_btn_style(pal, status, self.testing_delays))
        .on_press_maybe(can_test.then_some(Message::StartDelayTest));

        let has_delays = self.nodes.iter().any(|n| n.delay_ms.is_some());
        let mut subhead_row = row![
            container(
                text(format!("{} ({})", profile_label, self.nodes.len()))
                    .font(FONT_SEMIBOLD)
                    .size(12)
                    .color(pal.text_secondary)
                    .wrapping(text::Wrapping::None),
            )
            .width(Length::Fill)
            .clip(true),
        ]
        .spacing(6)
        .align_y(Vertical::Center)
        .padding([0, 12])
        .height(Length::Fill);

        if has_delays {
            let sort_icon = if self.sort_by_delay {
                PhosphorIcon::SortAscendingFill
            } else {
                PhosphorIcon::SortAscendingDuotone
            };
            let sort_col = if self.sort_by_delay {
                pal.accent
            } else {
                pal.text_secondary
            };
            let sort_btn = button(
                container(
                    row![
                        phosphor(sort_icon, 12.0, eff, sort_col),
                        text(if self.sort_by_delay { "按延迟" } else { "排序" })
                            .font(FONT_SEMIBOLD)
                            .size(12),
                    ]
                    .spacing(3)
                    .align_y(Vertical::Center),
                )
                .height(Length::Fill)
                .align_x(iced::alignment::Horizontal::Center)
                .align_y(Vertical::Center),
            )
            .height(24)
            .padding([0, 7])
            .style(move |_, status| small_outline_btn_style(pal, status, self.sort_by_delay))
            .on_press(Message::ToggleSortByDelay);
            subhead_row = subhead_row.push(sort_btn);
        }
        subhead_row = subhead_row.push(test_btn);

        let subhead = column![
            container(subhead_row)
                .width(Length::Fill)
                .height(Length::Fixed(31.0)),
            hairline(pal.border_subtle),
        ]
        .height(Length::Fixed(32.0));

        // 3. Dominant scrollable node workspace (fills exact remaining height of 336px pane)
        let list_area: Element<'_, Message> = if self.nodes.is_empty() {
            let import_url_btn = button(
                container(
                    row![
                        phosphor(PhosphorIcon::CloudArrowDownFill, 14.0, eff, Color::WHITE),
                        text("导入订阅链接")
                            .font(FONT_SEMIBOLD)
                            .size(12)
                            .color(Color::WHITE),
                    ]
                    .spacing(5)
                    .align_y(Vertical::Center),
                )
                .height(Length::Fill)
                .align_x(iced::alignment::Horizontal::Center)
                .align_y(Vertical::Center),
            )
            .height(32)
            .padding([0, 14])
            .style(move |_, status| primary_btn_style(pal, status))
            .on_press(Message::OpenPane(ActivePane::Import));

            let import_yaml_btn = button(
                container(
                    row![
                        phosphor(PhosphorIcon::FileCodeDuotone, 14.0, eff, pal.text_secondary),
                        text("导入本地 YAML")
                            .font(FONT_SEMIBOLD)
                            .size(12)
                            .color(pal.text_primary),
                    ]
                    .spacing(5)
                    .align_y(Vertical::Center),
                )
                .height(Length::Fill)
                .align_x(iced::alignment::Horizontal::Center)
                .align_y(Vertical::Center),
            )
            .height(32)
            .padding([0, 12])
            .style(move |_, status| secondary_btn_style(pal, status))
            .on_press(Message::PickLocalYaml);

            container(
                column![
                    text("先导入订阅或本地 YAML")
                        .font(FONT_SEMIBOLD)
                        .size(14)
                        .color(pal.text_primary),
                    text("纯 TUN 虚拟网卡 · 不改系统代理")
                        .font(FONT_REGULAR)
                        .size(12)
                        .color(pal.text_muted),
                    Space::new().height(4),
                    row![import_url_btn, import_yaml_btn].spacing(8),
                ]
                .spacing(8)
                .align_x(iced::alignment::Horizontal::Center),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center)
            .align_y(Vertical::Center)
            .into()
        } else {
            let query_lower = self.node_query.trim().to_lowercase();
            let mut visible_nodes: Vec<&NodeItem> = self
                .nodes
                .iter()
                .filter(|n| {
                    if query_lower.is_empty() {
                        true
                    } else {
                        n.name.to_lowercase().contains(&query_lower)
                            || n.region_code.to_lowercase().contains(&query_lower)
                            || n.protocol.to_lowercase().contains(&query_lower)
                    }
                })
                .collect();

            if self.sort_by_delay {
                visible_nodes.sort_by_key(|n| match n.delay_ms {
                    Some(ms) => (0u8, ms),
                    None if n.delay_failed => (2u8, u32::MAX),
                    None => (1u8, u32::MAX),
                });
            }

            let mut list_stack = column![].width(Length::Fill).height(Length::Fill);

            // Sleek search bar appears automatically only for larger subscriptions (> 8 nodes)
            if self.nodes.len() > 8 {
                let search_input = text_input("筛选节点（名称 / 地区 / 协议）…", &self.node_query)
                    .on_input(Message::NodeSearchChanged)
                    .font(FONT_REGULAR)
                    .size(12)
                    .padding([4, 8])
                    .width(Length::Fill)
                    .style(move |_, status| custom_input_style(pal, status));

                let mut search_row = row![
                    phosphor(PhosphorIcon::MagnifyingGlassDuotone, 14.0, eff, pal.text_muted),
                    search_input,
                ]
                .spacing(6)
                .align_y(Vertical::Center)
                .padding([4, 12]);
                if !self.node_query.is_empty() {
                    search_row = search_row.push(
                        button(
                            container(phosphor(
                                PhosphorIcon::XCircleFill,
                                14.0,
                                eff,
                                pal.text_muted,
                            ))
                            .width(Length::Fill)
                            .height(Length::Fill)
                            .align_x(iced::alignment::Horizontal::Center)
                            .align_y(Vertical::Center),
                        )
                        .width(24)
                        .height(24)
                        .padding(0)
                        .style(move |_, status| flat_icon_btn_style(pal, status, false))
                        .on_press(Message::ClearNodeSearch),
                    );
                }
                list_stack = list_stack.push(search_row).push(hairline(pal.border_subtle));
            }

            if visible_nodes.is_empty() {
                list_stack = list_stack.push(
                    container(
                        text("无匹配节点")
                            .font(FONT_REGULAR)
                            .size(12)
                            .color(pal.text_muted),
                    )
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(iced::alignment::Horizontal::Center)
                    .align_y(Vertical::Center),
                );
            } else {
                let mut rows_col = column![].spacing(0).width(Length::Fill);
                let visible_len = visible_nodes.len();
                for (idx, node) in visible_nodes.into_iter().enumerate() {
                    let active = selected_name == Some(node.name.as_str());
                    let name_owned = node.name.clone();
                    let geo_code = if node.region_code == "GLOBAL" {
                        "GL".to_string()
                    } else {
                        node.region_code.clone()
                    };
                    let (delay_str, delay_col, delay_font) = if let Some(ms) = node.delay_ms {
                        (format!("{ms}ms"), delay_color(ms, pal), FONT_SEMIBOLD)
                    } else if node.delay_failed {
                        ("超时".to_string(), pal.text_muted, FONT_REGULAR)
                    } else {
                        ("—".to_string(), pal.text_muted, FONT_REGULAR)
                    };

                    let accent_bar = container(Space::new().width(3.0).height(Length::Fill)).style(
                        move |_| container::Style {
                            background: Some(Background::Color(if active {
                                pal.accent
                            } else {
                                Color::TRANSPARENT
                            })),
                            ..Default::default()
                        },
                    );

                    let geo_badge = container(
                        text(geo_code)
                            .font(FONT_SEMIBOLD)
                            .size(11)
                            .color(if active {
                                pal.geo_active_text
                            } else {
                                pal.geo_text
                            }),
                    )
                    .width(28)
                    .height(19)
                    .align_x(iced::alignment::Horizontal::Center)
                    .align_y(Vertical::Center)
                    .style(move |_| container::Style {
                        background: Some(Background::Color(if active {
                            pal.geo_active_bg
                        } else {
                            pal.geo_bg
                        })),
                        border: Border {
                            radius: Radius::from(4.0),
                            ..Default::default()
                        },
                        ..Default::default()
                    });

                    let proto_badge = container(
                        text(node.protocol.as_str())
                            .font(FONT_REGULAR)
                            .size(10.5)
                            .line_height(text::LineHeight::Relative(1.4))
                            .color(pal.text_muted),
                    )
                    .padding([1, 5])
                    .style(move |_| container::Style {
                        background: Some(Background::Color(pal.pill_bg)),
                        border: Border {
                            radius: Radius::from(4.0),
                            ..Default::default()
                        },
                        ..Default::default()
                    });

                    let display_name = truncate_visual(&node.name, 30);
                    let is_truncated = display_name != node.name;
                    let full_name_for_tip = is_truncated.then(|| node.name.clone());

                    let row_inner = row![
                        accent_bar,
                        Space::new().width(9),
                        geo_badge,
                        Space::new().width(8),
                        container(
                            text(display_name)
                                .font(if active { FONT_SEMIBOLD } else { FONT_REGULAR })
                                .size(12.5)
                                .line_height(text::LineHeight::Relative(1.4))
                                .color(if active {
                                    pal.text_primary
                                } else {
                                    pal.text_secondary
                                })
                                .wrapping(text::Wrapping::None),
                        )
                        .width(Length::Fill)
                        .clip(true),
                        Space::new().width(6),
                        proto_badge,
                        Space::new().width(6),
                        container(
                            text(delay_str)
                                .font(delay_font)
                                .size(12)
                                .color(delay_col)
                        )
                        .width(44)
                        .align_x(iced::alignment::Horizontal::Right),
                        Space::new().width(14),
                    ]
                    .align_y(Vertical::Center)
                    .height(Length::Fixed(43.0))
                    .width(Length::Fill);

                    let row_btn = button(row_inner)
                        .padding(0)
                        .width(Length::Fill)
                        .height(Length::Fixed(43.0))
                        .style(move |_, status| node_row_style(pal, active, status))
                        .on_press(Message::SelectNode(name_owned));

                    let row_el: Element<'_, Message> = if let Some(full) = full_name_for_tip {
                        node_name_tooltip(row_btn, full, pal)
                    } else {
                        row_btn.into()
                    };

                    rows_col = rows_col.push(row_el);
                    if idx + 1 < visible_len {
                        rows_col = rows_col.push(hairline(pal.border_subtle));
                    }
                }

                let (top_s, bot_s) = self.scroll_fade_strengths(
                    ScrollArea::Nodes,
                    (visible_len as f32 * 44.0 - 264.0).max(0.0),
                );
                let nodes_scroll = scrollable(rows_col)
                    .id(iced::widget::Id::new("orbsi-node-list"))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .direction(thin_v_scroll())
                    .style(move |_, _| thin_scrollbar_style(pal))
                    .on_scroll(|vp| Message::ListScrolled(ScrollArea::Nodes, vp));
                list_stack = list_stack.push(
                    stack![
                        nodes_scroll,
                        scroll_fade_overlay(pal.window_bg, top_s, bot_s),
                    ]
                    .width(Length::Fill)
                    .height(Length::Fill),
                );
            }

            list_stack.into()
        };

        let mut pane_col = column![mode_row, subhead]
            .width(Length::Fill)
            .height(Length::Fixed(328.0));
        if let Some((is_err, msg)) = &self.banner_msg {
            pane_col = pane_col.push(
                container(banner_box(
                    *is_err,
                    msg.as_str(),
                    pal,
                    eff,
                    Some(Message::DismissBanner),
                ))
                .padding([4, 12])
                .width(Length::Fill),
            );
        } else if let Some(auto_alert) = self.active_node_timeout_banner() {
            pane_col = pane_col.push(
                container(banner_box(true, auto_alert, pal, eff, None))
                    .padding([4, 12])
                    .width(Length::Fill),
            );
        }
        pane_col.push(list_area).into()
    }

    /// Reactive alert derived purely from the currently selected node:
    /// automatically appears when the selected node timed out, and disappears as soon as
    /// the user selects an available/untested node (or switches to Direct mode).
    fn active_node_timeout_banner(&self) -> Option<String> {
        if self.settings.mode == ProxyMode::Direct {
            return None;
        }
        let active = self.active_node()?;
        if active.delay_ms.is_some() || !active.delay_failed {
            return None;
        }
        let total = self.nodes.len();
        let alive = self.nodes.iter().filter(|n| n.delay_ms.is_some()).count();
        if alive > 0 {
            Some(format!("{alive}/{total} 可用 · 当前节点超时，可点选下方可用节点"))
        } else if total > 0 && self.nodes.iter().all(|n| n.delay_failed) {
            Some("所有节点均超时，请检查网络或更新订阅".to_string())
        } else {
            Some("当前节点超时，可切换其他节点或点击测速".to_string())
        }
    }

    /// 336px Import & Profiles Drawer (URL subscription + Local YAML + saved profile list).
    fn view_import_pane(&self, pal: OrbsiPalette) -> Element<'_, Message> {
        let header = self.view_drawer_header("配置导入与管理", pal);
        let eff = self.display_plan.effective_scale();
        let active_id = self.settings.active_profile_id.as_deref();

        let mut body = column![].spacing(8).padding([8, 12]).width(Length::Fill);

        if let Some((is_err, msg)) = &self.banner_msg {
            body = body.push(banner_box(
                *is_err,
                msg,
                pal,
                eff,
                Some(Message::DismissBanner),
            ));
        }

        // 1. URL Subscription / Direct URI Import Card
        let url_field = text_input("粘贴订阅链接或节点 URI…", &self.url_draft)
            .on_input(Message::UrlInputChanged)
            .on_submit(Message::SubmitUrlImport)
            .font(FONT_REGULAR)
            .size(12)
            .padding([6, 8])
            .width(Length::Fill)
            .style(move |_, status| custom_input_style(pal, status));

        let url_btn = button(
            container(
                text(if self.importing_busy { "导入中" } else { "导入" })
                    .font(FONT_SEMIBOLD)
                    .size(12)
                    .color(Color::WHITE),
            )
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center)
            .align_y(Vertical::Center),
        )
        .height(30)
        .padding([0, 14])
        .style(move |_, status| primary_btn_style(pal, status))
        .on_press_maybe((!self.importing_busy).then_some(Message::SubmitUrlImport));

        let url_card = container(
            column![
                row![
                    phosphor(PhosphorIcon::LinkSimpleDuotone, 16.0, eff, pal.accent),
                    text("订阅链接 / 节点 URI")
                        .font(FONT_SEMIBOLD)
                        .size(14)
                        .color(pal.text_primary),
                ]
                .spacing(6)
                .align_y(Vertical::Center),
                row![url_field, url_btn].spacing(6).align_y(Vertical::Center),
            ]
            .spacing(6),
        )
        .padding([8, 10])
        .width(Length::Fill)
        .style(move |_| card_style(pal));

        body = body.push(url_card);

        // 2. Local YAML File Import Card
        let pick_btn = button(
            container(
                text("选择文件…")
                    .font(FONT_SEMIBOLD)
                    .size(12)
                    .color(pal.text_primary),
            )
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center)
            .align_y(Vertical::Center),
        )
        .height(28)
        .padding([0, 10])
        .style(move |_, status| secondary_btn_style(pal, status))
        .on_press_maybe((!self.importing_busy).then_some(Message::PickLocalYaml));

        let local_card = container(
            row![
                column![
                    row![
                        phosphor(PhosphorIcon::FolderOpenDuotone, 16.0, eff, pal.accent),
                        text("导入本地 YAML 配置文件")
                            .font(FONT_SEMIBOLD)
                            .size(14)
                            .color(pal.text_primary),
                    ]
                    .spacing(6)
                    .align_y(Vertical::Center),
                    text("支持 Clash / Mihomo .yaml 与 .yml 文件")
                        .font(FONT_REGULAR)
                        .size(12)
                        .color(pal.text_muted),
                ]
                .spacing(2)
                .width(Length::Fill),
                pick_btn,
            ]
            .spacing(8)
            .align_y(Vertical::Center),
        )
        .padding([8, 10])
        .width(Length::Fill)
        .style(move |_| card_style(pal));

        body = body.push(local_card);

        // 3. Saved Profiles List
        if !self.profiles.is_empty() {
            body = body.push(
                text(format!("已保存配置 ({})", self.profiles.len()))
                    .font(FONT_SEMIBOLD)
                    .size(12)
                    .color(pal.text_secondary),
            );
            for prof in &self.profiles {
                let is_act = active_id == Some(prof.id.as_str());
                let kind_tag = match &prof.source {
                    ProfileSource::Url { .. } => "订阅",
                    ProfileSource::LocalFile { .. } => "本地",
                };
                let has_refresh = matches!(prof.source, ProfileSource::Url { .. });
                let name_budget = if has_refresh { 17 } else { 22 };
                let activate_btn = button(
                    column![
                        container(
                            text(truncate_visual(&prof.name, name_budget))
                                .font(FONT_SEMIBOLD)
                                .size(14)
                                .color(pal.text_primary)
                                .wrapping(text::Wrapping::None),
                        )
                        .width(Length::Fill)
                        .clip(true),
                        text(format!("{kind_tag} · {} 个节点", prof.node_count))
                            .font(FONT_REGULAR)
                            .size(12)
                            .color(pal.text_muted),
                    ]
                    .spacing(1),
                )
                .padding([2, 4])
                .width(Length::Fill)
                .style(move |_, status| {
                    let bg = if !is_act
                        && matches!(status, button::Status::Hovered | button::Status::Pressed)
                    {
                        Some(Background::Color(pal.surface_hover))
                    } else {
                        None
                    };
                    button::Style {
                        background: bg,
                        text_color: pal.text_primary,
                        border: Border {
                            radius: Radius::from(5.0),
                            ..Default::default()
                        },
                        shadow: Shadow::default(),
                        snap: true,
                    }
                })
                .on_press(Message::ActivateProfile(prof.id.clone()));

                let mut actions = row![].spacing(6).align_y(Vertical::Center);
                if let ProfileSource::Url { url } = &prof.source {
                    actions = actions.push(
                        button(
                            container(
                                row![
                                    phosphor(
                                        PhosphorIcon::ArrowsClockwiseDuotone,
                                        12.0,
                                        eff,
                                        pal.accent,
                                    ),
                                    text("更新").font(FONT_SEMIBOLD).size(12).color(pal.accent),
                                ]
                                .spacing(3)
                                .align_y(Vertical::Center),
                            )
                            .height(Length::Fill)
                            .align_y(Vertical::Center),
                        )
                        .height(24)
                        .padding([0, 7])
                        .style(move |_, status| secondary_btn_style(pal, status))
                        .on_press(Message::RefreshUrlProfile(prof.id.clone(), url.clone())),
                    );
                }
                actions = actions.push(
                    button(
                        container(
                            row![
                                phosphor(PhosphorIcon::TrashDuotone, 12.0, eff, pal.danger),
                                text("删除").font(FONT_SEMIBOLD).size(12).color(pal.danger),
                            ]
                            .spacing(3)
                            .align_y(Vertical::Center),
                        )
                        .height(Length::Fill)
                        .align_y(Vertical::Center),
                    )
                    .height(24)
                    .padding([0, 7])
                    .style(move |_, status| secondary_btn_style(pal, status))
                    .on_press(Message::DeleteProfile(prof.id.clone())),
                );

                let prof_card = container(
                    row![activate_btn, actions]
                        .spacing(8)
                        .align_y(Vertical::Center),
                )
                .padding([7, 10])
                .width(Length::Fill)
                .style(move |_| container::Style {
                    background: Some(Background::Color(if is_act {
                        pal.row_selected_bg
                    } else {
                        pal.surface_card
                    })),
                    border: Border {
                        width: 1.0,
                        color: if is_act { pal.accent } else { pal.border },
                        radius: Radius::from(8.0),
                    },
                    ..Default::default()
                });
                body = body.push(prof_card);
            }
        }

        let (top_s, bot_s) = self.scroll_fade_strengths(
            ScrollArea::Subs,
            (self.profiles.len() as f32 * 64.0 + 116.0 - 300.0).max(0.0),
        );
        let subs_scroll = scrollable(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .direction(thin_v_scroll())
            .style(move |_, _| thin_scrollbar_style(pal))
            .on_scroll(|vp| Message::ListScrolled(ScrollArea::Subs, vp));

        column![
            header,
            stack![
                subs_scroll,
                scroll_fade_overlay(pal.window_bg, top_s, bot_s),
            ]
            .width(Length::Fill)
            .height(Length::Fixed(292.0)),
        ]
        .width(Length::Fill)
        .height(Length::Fixed(328.0))
        .into()
    }

    /// 336px Settings Drawer (scrollable preference cards with even sizing and clean bottom breath).
    fn view_settings_pane(&self, pal: OrbsiPalette) -> Element<'_, Message> {
        let header = self.view_drawer_header("偏好设置", pal);
        let theme = self.settings.theme;
        let ui_scale_pref = self.settings.ui_scale_percent;

        let helper_text = match self.helper_state {
            HelperServiceState::Running { port } => format!("运行中 (:{port})"),
            HelperServiceState::InstalledStopped => "已安装未启动".to_string(),
            HelperServiceState::NotInstalled => {
                if is_process_elevated() {
                    "管理员模式".to_string()
                } else {
                    "未安装（首次 UAC）".to_string()
                }
            }
        };

        let eff = self.display_plan.effective_scale();
        let mut body = column![]
            .spacing(6)
            .padding(Padding {
                top: 8.0,
                right: 12.0,
                bottom: 12.0,
                left: 12.0,
            })
            .width(Length::Fill);

        if let Some((is_err, msg)) = &self.banner_msg {
            body = body.push(banner_box(
                *is_err,
                msg,
                pal,
                eff,
                Some(Message::DismissBanner),
            ));
        }

        // 0. Built-in Global Routing Rules (ON default — users only need to import nodes;
        //    power users can edit `<data_dir>/global-rules.yaml` externally)
        body = body.push(toggle_card(
            if self.settings.use_global_rules {
                PhosphorIcon::SlidersHorizontalFill
            } else {
                PhosphorIcon::SlidersHorizontalDuotone
            },
            "全局分流规则",
            "默认开 · 国内直连、海外与 AI 防风控自动分流",
            self.settings.use_global_rules,
            self.toggle_rules_t,
            pal,
            eff,
            Message::ToggleGlobalRules,
        ));
        if self.settings.use_global_rules {
            let open_rules_btn = button(
                container(
                    row![
                        phosphor(PhosphorIcon::FileCodeDuotone, 12.0, eff, pal.text_secondary),
                        text("打开规则文件")
                            .font(FONT_REGULAR)
                            .size(11.5)
                            .line_height(text::LineHeight::Relative(1.4)),
                    ]
                    .spacing(4)
                    .align_y(Vertical::Center),
                )
                .height(Length::Fill)
                .align_x(iced::alignment::Horizontal::Center)
                .align_y(Vertical::Center),
            )
            .height(24)
            .padding([0, 8])
            .style(move |_, status| small_outline_btn_style(pal, status, false))
            .on_press(Message::OpenGlobalRulesFile);

            let reset_rules_btn = button(
                container(
                    text("恢复默认")
                        .font(FONT_REGULAR)
                        .size(11.5)
                        .line_height(text::LineHeight::Relative(1.4)),
                )
                .height(Length::Fill)
                .align_x(iced::alignment::Horizontal::Center)
                .align_y(Vertical::Center),
            )
            .height(24)
            .padding([0, 8])
            .style(move |_, status| small_outline_btn_style(pal, status, false))
            .on_press(Message::ResetGlobalRulesFile);

            body = body.push(
                container(
                    row![
                        text("支持外部编辑 global-rules.yaml")
                            .font(FONT_REGULAR)
                            .size(11.5)
                            .color(pal.text_muted),
                        Space::new().width(Length::Fill),
                        open_rules_btn,
                        reset_rules_btn,
                    ]
                    .spacing(6)
                    .align_y(Vertical::Center),
                )
                .width(Length::Fill)
                .padding([6, 10])
                .style(move |_| card_style(pal)),
            );
        }

        // 1. Override DNS (OFF default: duotone -> fill when enabled)
        body = body.push(toggle_card(
            if self.settings.override_dns {
                PhosphorIcon::ShieldCheckFill
            } else {
                PhosphorIcon::ShieldCheckDuotone
            },
            "覆写 DNS",
            "默认关 · 开启加密 DoH（默认已防 Fake-IP 抽风）",
            self.settings.override_dns,
            self.toggle_dns_t,
            pal,
            eff,
            Message::ToggleOverrideDns,
        ));

        // 2. IPv6 (OFF default: duotone -> fill when enabled)
        body = body.push(toggle_card(
            if self.settings.ipv6 {
                PhosphorIcon::GlobeSimpleFill
            } else {
                PhosphorIcon::GlobeSimpleDuotone
            },
            "启用 IPv6",
            "默认关 · 仅走 IPv4 防解析超时",
            self.settings.ipv6,
            self.toggle_ipv6_t,
            pal,
            eff,
            Message::ToggleIpv6,
        ));

        // 3. Day / Night Theme Switch (创意 3 瓷白钴蓝 vs 创意 1 赤曜红陆)
        let is_light = theme == ThemeMode::Light;
        let light_fg = if is_light {
            pal.seg_active_text
        } else {
            pal.text_secondary
        };
        let dark_fg = if !is_light {
            pal.seg_active_text
        } else {
            pal.text_secondary
        };
        let light_btn = button(
            container(
                row![
                    phosphor(
                        if is_light {
                            PhosphorIcon::SunFill
                        } else {
                            PhosphorIcon::SunDuotone
                        },
                        14.0,
                        eff,
                        light_fg,
                    ),
                    text("瓷白 · 浅色")
                        .font(if is_light { FONT_SEMIBOLD } else { FONT_REGULAR })
                        .size(12),
                ]
                .spacing(4)
                .align_y(Vertical::Center),
            )
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center)
            .align_y(Vertical::Center),
        )
        .height(24)
        .padding([0, 8])
        .style(move |_, status| seg_btn_style(pal, is_light, status))
        .on_press(Message::SetTheme(ThemeMode::Light));

        let dark_btn = button(
            container(
                row![
                    phosphor(
                        if !is_light {
                            PhosphorIcon::MoonStarsFill
                        } else {
                            PhosphorIcon::MoonStarsDuotone
                        },
                        14.0,
                        eff,
                        dark_fg,
                    ),
                    text("赤曜 · 暗色")
                        .font(if !is_light { FONT_SEMIBOLD } else { FONT_REGULAR })
                        .size(12),
                ]
                .spacing(4)
                .align_y(Vertical::Center),
            )
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center)
            .align_y(Vertical::Center),
        )
        .height(24)
        .padding([0, 8])
        .style(move |_, status| seg_btn_style(pal, !is_light, status))
        .on_press(Message::SetTheme(ThemeMode::Dark));

        let theme_card = container(
            row![
                column![
                    row![
                        phosphor(
                            if is_light {
                                PhosphorIcon::SunDuotone
                            } else {
                                PhosphorIcon::MoonStarsDuotone
                            },
                            16.0,
                            eff,
                            pal.accent,
                        ),
                        text("昼 / 夜主题")
                            .font(FONT_SEMIBOLD)
                            .size(14)
                            .color(pal.text_primary),
                    ]
                    .spacing(6)
                    .align_y(Vertical::Center),
                    text("瓷白钴蓝 · 赤曜红陆")
                        .font(FONT_REGULAR)
                        .size(12)
                        .color(pal.text_muted),
                ]
                .spacing(1)
                .width(Length::Fill),
                container(row![light_btn, dark_btn].spacing(2))
                    .padding(2)
                    .style(move |_| container::Style {
                        background: Some(Background::Color(pal.seg_track)),
                        border: Border {
                            radius: Radius::from(6.0),
                            width: if pal.is_dark { 1.0 } else { 0.0 },
                            color: pal.border,
                        },
                        ..Default::default()
                    }),
            ]
            .spacing(6)
            .align_y(Vertical::Center),
        )
        .padding([5, 10])
        .width(Length::Fill)
        .style(move |_| card_style(pal));

        body = body.push(theme_card);

        // 4. Adaptive Resolution / DPI / Text Scale Card
        let scale_options: [(Option<u16>, &str); 4] = [
            (None, "自动"),
            (Some(90), "90%"),
            (Some(100), "100%"),
            (Some(125), "125%"),
        ];
        let scale_btns = scale_options.into_iter().fold(row![].spacing(2), |r, (opt, lbl)| {
            let active = ui_scale_pref == opt;
            let b = button(
                container(
                    text(lbl)
                        .font(if active { FONT_SEMIBOLD } else { FONT_REGULAR })
                        .size(12),
                )
                .height(Length::Fill)
                .align_x(iced::alignment::Horizontal::Center)
                .align_y(Vertical::Center),
            )
            .height(24)
            .padding([0, 7])
            .style(move |_, status| seg_btn_style(pal, active, status))
            .on_press(Message::SetUiScale(opt));
            r.push(b)
        });

        let scale_card = container(
            column![
                row![
                    phosphor(
                        PhosphorIcon::SlidersHorizontalDuotone,
                        16.0,
                        eff,
                        pal.text_secondary,
                    ),
                    text("界面缩放")
                        .font(FONT_SEMIBOLD)
                        .size(14)
                        .color(pal.text_primary),
                    Space::new().width(Length::Fill),
                    container(scale_btns).padding(2).style(move |_| container::Style {
                        background: Some(Background::Color(pal.seg_track)),
                        border: Border {
                            radius: Radius::from(6.0),
                            width: if pal.is_dark { 1.0 } else { 0.0 },
                            color: pal.border,
                        },
                        ..Default::default()
                    }),
                ]
                .spacing(6)
                .align_y(Vertical::Center),
                text(self.display_plan.summary_zh())
                    .font(FONT_REGULAR)
                    .size(12)
                    .color(pal.text_muted),
            ]
            .spacing(2),
        )
        .padding([5, 10])
        .width(Length::Fill)
        .style(move |_| card_style(pal));

        body = body.push(scale_card);

        // 4b. Auto check updates toggle (Win顺-compatible 拾穗发布服务)
        body = body.push(toggle_card(
            if self.settings.auto_check_updates {
                PhosphorIcon::CloudArrowDownFill
            } else {
                PhosphorIcon::ArrowsClockwiseDuotone
            },
            "自动检查更新",
            "启动时静默检查新版本 · 校验 SHA-256 后更新",
            self.settings.auto_check_updates,
            self.toggle_auto_update_t,
            pal,
            eff,
            Message::ToggleAutoCheckUpdates,
        ));

        body = body.push(toggle_card(
            if self.settings.startup_silent {
                PhosphorIcon::PlugsConnectedFill
            } else {
                PhosphorIcon::PlugsConnectedDuotone
            },
            "开机后台静默启动",
            "登录 Windows 后在后台启动 Orbsi，可从系统托盘打开",
            self.settings.startup_silent,
            self.toggle_startup_t,
            pal,
            eff,
            Message::ToggleStartupSilent,
        ));

        // 5. TUN Helper Service Card
        let helper_running = matches!(self.helper_state, HelperServiceState::Running { .. });
        let install_btn = button(
            container(
                text(if self.helper_busy {
                    "处理中…"
                } else {
                    "安装 / 修复服务"
                })
                .font(FONT_SEMIBOLD)
                .size(12)
                .color(pal.accent),
            )
            .height(Length::Fill)
            .align_y(Vertical::Center),
        )
        .height(24)
        .padding([0, 9])
        .style(move |_, status| secondary_btn_style(pal, status))
        .on_press_maybe((!self.helper_busy).then_some(Message::InstallHelper));

        let uninstall_btn = button(
            container(
                text("卸载服务")
                    .font(FONT_SEMIBOLD)
                    .size(12)
                    .color(pal.danger),
            )
            .height(Length::Fill)
            .align_y(Vertical::Center),
        )
        .height(24)
        .padding([0, 9])
        .style(move |_, status| secondary_btn_style(pal, status))
        .on_press_maybe((!self.helper_busy).then_some(Message::UninstallHelper));

        let helper_card = container(
            column![
                row![
                    phosphor(
                        if helper_running {
                            PhosphorIcon::PlugsConnectedFill
                        } else {
                            PhosphorIcon::PlugsConnectedDuotone
                        },
                        16.0,
                        eff,
                        if helper_running {
                            pal.success
                        } else {
                            pal.text_secondary
                        },
                    ),
                    text("TUN 权限服务")
                        .font(FONT_SEMIBOLD)
                        .size(14)
                        .color(pal.text_primary),
                    Space::new().width(Length::Fill),
                    text(helper_text)
                        .font(FONT_SEMIBOLD)
                        .size(12)
                        .color(if helper_running {
                            pal.success
                        } else {
                            pal.text_muted
                        }),
                ]
                .spacing(5)
                .align_y(Vertical::Center),
                text("纯 TUN 虚拟网卡 · 永不写系统代理")
                    .font(FONT_REGULAR)
                    .size(12)
                    .color(pal.text_muted)
                    .wrapping(text::Wrapping::WordOrGlyph),
                row![install_btn, uninstall_btn].spacing(6),
            ]
            .spacing(3),
        )
        .padding([6, 10])
        .width(Length::Fill)
        .style(move |_| card_style(pal));

        body = body.push(helper_card);

        if let Some(warn) = &self.system_proxy_warning {
            body = body.push(banner_box(true, warn, pal, eff, None));
        }

        let (top_s, bot_s) = self.scroll_fade_strengths(ScrollArea::Settings, SCROLL_FADE_HEIGHT);
        let settings_scroll = scrollable(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .direction(thin_v_scroll())
            .style(move |_, _| thin_scrollbar_style(pal))
            .on_scroll(|vp| Message::ListScrolled(ScrollArea::Settings, vp));

        column![
            header,
            stack![
                settings_scroll,
                scroll_fade_overlay(pal.window_bg, top_s, bot_s),
            ]
            .width(Length::Fill)
            .height(Length::Fixed(292.0)),
        ]
        .width(Length::Fill)
        .height(Length::Fixed(328.0))
        .into()
    }

    /// 336px About Drawer: clean Orbsi maintainer card + technical architecture overview.
    fn view_about_pane(&self, pal: OrbsiPalette) -> Element<'_, Message> {
        let header = self.view_drawer_header("关于 Orbsi", pal);
        let eff = self.display_plan.effective_scale();

        let make_chip = |icon: PhosphorIcon, label: &'static str, msg: Message| {
            button(
                container(
                    row![
                        phosphor(icon, 12.0, eff, pal.text_secondary),
                        text(label)
                            .font(FONT_REGULAR)
                            .size(12)
                            .line_height(text::LineHeight::Relative(1.4))
                            .wrapping(text::Wrapping::None),
                    ]
                    .spacing(4)
                    .align_y(Vertical::Center),
                )
                .height(Length::Fill)
                .align_y(Vertical::Center),
            )
            .height(24)
            .padding([0, 9])
            .style(move |_, status| small_outline_btn_style(pal, status, false))
            .on_press(msg)
        };

        let edition_label = self.install_kind.label_zh();
        let check_btn_label = if self.update_checking {
            "检查中…"
        } else {
            "检查更新"
        };
        let check_btn = button(
            container(
                row![
                    phosphor(PhosphorIcon::ArrowsClockwiseDuotone, 12.0, eff, pal.accent),
                    text(check_btn_label)
                        .font(FONT_SEMIBOLD)
                        .size(12)
                        .line_height(text::LineHeight::Relative(1.4))
                        .color(pal.accent)
                        .wrapping(text::Wrapping::None),
                ]
                .spacing(4)
                .align_y(Vertical::Center),
            )
            .height(Length::Fill)
            .align_y(Vertical::Center),
        )
        .height(24)
        .padding([0, 9])
        .style(move |_, status| small_outline_btn_style(pal, status, true))
        .on_press_maybe(
            (!self.update_checking && self.update_stage == UpdateStage::Idle)
                .then_some(Message::CheckForUpdates(true)),
        );

        let logo_tile = container(
            canvas(OrbsiLogoCanvas {
                cache: &self.logo_cache,
                is_dark: pal.is_dark,
                connected: self.is_connected(),
            })
            .width(34)
            .height(34),
        )
        .width(40)
        .height(40)
        .align_x(Horizontal::Center)
        .align_y(Vertical::Center)
        .style(move |_| container::Style {
            background: Some(Background::Color(pal.window_bg)),
            border: Border {
                width: 1.0,
                color: pal.border_subtle,
                radius: Radius::from(10.0),
            },
            ..Default::default()
        });

        let author_card = container(
            column![
                row![
                    logo_tile,
                    column![
                        row![
                            text("Orbsi")
                                .font(FONT_SEMIBOLD)
                                .size(15)
                                .color(pal.text_primary),
                            Space::new().width(Length::Fill),
                            text(format!("v{APP_VERSION} · {edition_label}"))
                                .font(FONT_REGULAR)
                                .size(12)
                                .color(pal.text_muted),
                        ]
                        .spacing(6)
                        .align_y(Vertical::Center),
                        row![
                            text("维护者：LingCore")
                                .font(FONT_REGULAR)
                                .size(12)
                                .color(pal.text_secondary),
                            Space::new().width(Length::Fill),
                            text(self.core_version_label.as_str())
                                .font(FONT_REGULAR)
                                .size(11.5)
                                .color(pal.text_muted),
                        ]
                        .spacing(6)
                        .align_y(Vertical::Center),
                    ]
                    .spacing(3)
                    .width(Length::Fill),
                ]
                .spacing(10)
                .align_y(Vertical::Center),
                row![
                    make_chip(
                        PhosphorIcon::GlobeSimpleDuotone,
                        "官网",
                        Message::OpenExternalUrl(SITE_URL),
                    ),
                    make_chip(
                        PhosphorIcon::ShieldCheckDuotone,
                        "免责声明",
                        Message::OpenDisclaimerPreview,
                    ),
                    Space::new().width(Length::Fill),
                    check_btn,
                ]
                .spacing(6)
                .align_y(Vertical::Center),
            ]
            .spacing(9),
        )
        .padding([10, 11])
        .width(Length::Fill)
        .style(move |_| card_style(pal));

        // Optional inline Update Card (visible when a newer release, progress, or status exists)
        let update_section: Option<Element<'_, Message>> = if let Some((release, maybe_asset)) =
            &self.update_available
        {
            let can_auto = self.install_kind.can_self_update() && maybe_asset.is_some();
            let mut card_col = column![].spacing(5);

            let mut head_row = row![
                phosphor(PhosphorIcon::CloudArrowDownFill, 14.0, eff, pal.accent),
                text(format!("发现新版本 v{}", release.version))
                    .font(FONT_SEMIBOLD)
                    .size(14)
                    .color(pal.text_primary),
            ]
            .spacing(6)
            .align_y(Vertical::Center);
            if release.urgent {
                head_row = head_row.push(
                    container(
                        text("重要")
                            .font(FONT_SEMIBOLD)
                            .size(12)
                            .color(pal.danger),
                    )
                    .padding([0, 6])
                    .style(move |_| container::Style {
                        background: Some(Background::Color(Color {
                            a: 0.14,
                            ..pal.danger
                        })),
                        border: Border {
                            radius: Radius::from(10.0),
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
                );
            }
            if let Some(asset) = maybe_asset {
                let mb = asset.size as f64 / 1_048_576.0;
                head_row = head_row.push(Space::new().width(Length::Fill)).push(
                    text(format!("{mb:.1} MB"))
                        .font(FONT_REGULAR)
                        .size(12)
                        .color(pal.text_muted),
                );
            }
            card_col = card_col.push(head_row);

            if !release.summary.is_empty() {
                card_col = card_col.push(
                    text(release.summary.as_str())
                        .font(FONT_REGULAR)
                        .size(12)
                        .color(pal.text_secondary)
                        .wrapping(text::Wrapping::WordOrGlyph),
                );
            }
            for item in release.highlights.iter().take(2) {
                card_col = card_col.push(
                    text(format!("· {item}"))
                        .font(FONT_REGULAR)
                        .size(12)
                        .color(pal.text_muted)
                        .wrapping(text::Wrapping::WordOrGlyph),
                );
            }

            match self.update_stage {
                UpdateStage::Downloading { received, total } => {
                    let frac = if total > 0 {
                        (received as f32 / total as f32).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                    let rec_mb = received as f64 / 1_048_576.0;
                    let tot_mb = total as f64 / 1_048_576.0;
                    let pct = (frac * 100.0).round() as u32;
                    let fill_portion = ((frac * 1000.0).round() as u16).max(1);
                    let rest_portion = 1000u16.saturating_sub(fill_portion);
                    let bar_row = if rest_portion > 0 {
                        row![
                            container(Space::new().width(Length::Fill).height(4.0))
                                .width(Length::FillPortion(fill_portion))
                                .style(move |_| container::Style {
                                    background: Some(Background::Color(pal.accent)),
                                    border: Border {
                                        radius: Radius::from(2.0),
                                        ..Default::default()
                                    },
                                    ..Default::default()
                                }),
                            Space::new().width(Length::FillPortion(rest_portion)),
                        ]
                    } else {
                        row![container(Space::new().width(Length::Fill).height(4.0))
                            .width(Length::Fill)
                            .style(move |_| container::Style {
                                background: Some(Background::Color(pal.accent)),
                                border: Border {
                                    radius: Radius::from(2.0),
                                    ..Default::default()
                                },
                                ..Default::default()
                            })]
                    };
                    let progress_track = container(bar_row)
                        .width(Length::Fill)
                        .height(4.0)
                        .style(move |_| container::Style {
                            background: Some(Background::Color(pal.pill_bg)),
                            border: Border {
                                radius: Radius::from(2.0),
                                ..Default::default()
                            },
                            ..Default::default()
                        });
                    card_col = card_col.push(progress_track).push(
                        row![
                            text(format!("下载中 {rec_mb:.1} / {tot_mb:.1} MB ({pct}%)"))
                                .font(FONT_REGULAR)
                                .size(12)
                                .color(pal.text_secondary),
                            Space::new().width(Length::Fill),
                            button(
                                text("取消")
                                    .font(FONT_SEMIBOLD)
                                    .size(12)
                                    .color(pal.text_secondary),
                            )
                            .height(22)
                            .padding([2, 8])
                            .style(move |_, status| secondary_btn_style(pal, status))
                            .on_press(Message::CancelUpdateDownload),
                        ]
                        .align_y(Vertical::Center),
                    );
                }
                UpdateStage::Installing => {
                    card_col = card_col.push(
                        text(
                            self.update_status_msg
                                .as_deref()
                                .unwrap_or("正在校验并启动更新…"),
                        )
                        .font(FONT_SEMIBOLD)
                        .size(12)
                        .color(pal.accent),
                    );
                }
                UpdateStage::Idle => {
                    if let Some(err) = &self.update_error {
                        card_col = card_col.push(
                            text(err.as_str())
                                .font(FONT_REGULAR)
                                .size(12)
                                .color(pal.danger)
                                .wrapping(text::Wrapping::WordOrGlyph),
                        );
                    }
                    let primary_label = if can_auto {
                        if self.install_kind.is_portable() {
                            "下载并更新"
                        } else {
                            "下载并安装"
                        }
                    } else {
                        "前往官网下载"
                    };
                    let act_row = row![
                        button(
                            container(
                                text(primary_label)
                                    .font(FONT_SEMIBOLD)
                                    .size(12)
                                    .color(Color::WHITE),
                            )
                            .height(Length::Fill)
                            .align_y(Vertical::Center),
                        )
                        .height(24)
                        .padding([0, 10])
                        .style(move |_, status| primary_btn_style(pal, status))
                        .on_press(Message::StartUpdateDownload),
                        button(
                            container(
                                text("手动下载")
                                    .font(FONT_SEMIBOLD)
                                    .size(12)
                                    .color(pal.text_secondary),
                            )
                            .height(Length::Fill)
                            .align_y(Vertical::Center),
                        )
                        .height(24)
                        .padding([0, 8])
                        .style(move |_, status| secondary_btn_style(pal, status))
                        .on_press(Message::OpenExternalUrl(DOWNLOADS_PAGE_URL)),
                        Space::new().width(Length::Fill),
                        button(
                            container(
                                text("跳过")
                                    .font(FONT_REGULAR)
                                    .size(12)
                                    .color(pal.text_muted),
                            )
                            .height(Length::Fill)
                            .align_y(Vertical::Center),
                        )
                        .height(24)
                        .padding([0, 6])
                        .style(move |_, status| flat_icon_btn_style(pal, status, false))
                        .on_press(Message::SkipAvailableUpdate),
                    ]
                    .spacing(6)
                    .align_y(Vertical::Center);
                    card_col = card_col.push(act_row);
                }
            }

            Some(
                container(card_col)
                    .padding([8, 10])
                    .width(Length::Fill)
                    .style(move |_| container::Style {
                        background: Some(Background::Color(pal.surface_card)),
                        border: Border {
                            width: 1.0,
                            color: pal.accent,
                            radius: Radius::from(8.0),
                        },
                        ..Default::default()
                    })
                    .into(),
            )
        } else if let Some(err) = &self.update_error {
            Some(banner_box(true, err, pal, eff, None))
        } else if let Some(msg) = &self.update_status_msg {
            Some(banner_box(false, msg, pal, eff, None))
        } else {
            None
        };

        let make_tech_card = |icon: PhosphorIcon,
                              title: &'static str,
                              tag: &'static str,
                              highlight: bool,
                              summary: &'static str|
         -> Element<'_, Message> {
            let tile = container(phosphor(
                icon,
                16.0,
                eff,
                if highlight {
                    pal.accent
                } else {
                    pal.text_secondary
                },
            ))
            .width(30)
            .height(30)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center)
            .style(move |_| container::Style {
                background: Some(Background::Color(if highlight {
                    pal.accent_soft
                } else {
                    pal.pill_bg
                })),
                border: Border {
                    width: 1.0,
                    color: pal.border_subtle,
                    radius: Radius::from(7.0),
                },
                ..Default::default()
            });

            let badge = container(
                text(tag)
                    .font(FONT_REGULAR)
                    .size(10.5)
                    .line_height(text::LineHeight::Relative(1.4))
                    .color(if highlight {
                        pal.accent
                    } else {
                        pal.pill_text
                    })
                    .wrapping(text::Wrapping::None),
            )
            .padding([1, 6])
            .style(move |_| container::Style {
                background: Some(Background::Color(if highlight {
                    pal.accent_soft
                } else {
                    pal.pill_bg
                })),
                border: Border {
                    radius: Radius::from(10.0),
                    ..Default::default()
                },
                ..Default::default()
            });

            let row_content = row![
                tile,
                column![
                    row![
                        text(title)
                            .font(FONT_SEMIBOLD)
                            .size(13)
                            .color(pal.text_primary),
                        badge,
                    ]
                    .spacing(6)
                    .align_y(Vertical::Center),
                    text(summary)
                        .font(FONT_REGULAR)
                        .size(11.5)
                        .line_height(text::LineHeight::Relative(1.45))
                        .color(pal.text_muted),
                ]
                .spacing(2)
                .width(Length::Fill),
            ]
            .spacing(9)
            .align_y(Vertical::Center);

            container(row_content)
                .width(Length::Fill)
                .padding([7, 10])
                .style(move |_| card_style(pal))
                .into()
        };

        let section_head = row![
            text("技术架构")
                .font(FONT_SEMIBOLD)
                .size(12)
                .color(pal.text_secondary),
            Space::new().width(Length::Fill),
            text("纯 TUN · 原生桌面")
                .font(FONT_REGULAR)
                .size(11.5)
                .color(pal.text_muted),
        ]
        .align_y(Vertical::Center);

        let mut body = column![author_card]
            .spacing(6)
            .padding([7, 12])
            .width(Length::Fill);
        if let Some(upd) = update_section {
            body = body.push(upd);
        }
        body = body
            .push(section_head)
            .push(
                column![
                    make_tech_card(
                        PhosphorIcon::PlugsConnectedDuotone,
                        "Mihomo 内核",
                        "纯 TUN 网卡",
                        true,
                        "透明接管流量、不改系统代理，内核经 SHA-256 校验",
                    ),
                    make_tech_card(
                        PhosphorIcon::FileCodeDuotone,
                        "Rust + iced",
                        "原生渲染",
                        false,
                        "tiny-skia 矢量引擎与微软雅黑原生排版，静息零占用",
                    ),
                    make_tech_card(
                        PhosphorIcon::SlidersHorizontalDuotone,
                        "全局分流规则",
                        "MRS 规则集",
                        false,
                        "内置 global-rules.yaml，国内外与 AI 防风控自动分流",
                    ),
                    make_tech_card(
                        PhosphorIcon::ShieldCheckDuotone,
                        "安全与隔离",
                        "零残留退出",
                        false,
                        "独立 Helper 按需提权，断开与退出自动回收虚拟网卡",
                    ),
                ]
                .spacing(5),
            )
            .push(
                container(
                    text("仅供学习交流与科研用途 · 请遵守当地法律法规")
                        .font(FONT_REGULAR)
                        .size(11.5)
                        .color(pal.text_muted),
                )
                .width(Length::Fill)
                .padding([2, 0])
                .align_x(Horizontal::Center),
            );

        let about_overflow = SCROLL_FADE_HEIGHT;
        let (top_s, bot_s) = self.scroll_fade_strengths(ScrollArea::About, about_overflow);
        let about_scroll = scrollable(body)
            .width(Length::Fill)
            .height(Length::Fill)
            .direction(thin_v_scroll())
            .style(move |_, _| thin_scrollbar_style(pal))
            .on_scroll(|vp| Message::ListScrolled(ScrollArea::About, vp));

        column![
            header,
            stack![
                about_scroll,
                scroll_fade_overlay(pal.window_bg, top_s, bot_s),
            ]
            .width(Length::Fill)
            .height(Length::Fixed(292.0)),
        ]
        .width(Length::Fill)
        .height(Length::Fixed(328.0))
        .into()
    }

    fn view_drawer_header<'a>(&self, title: &'a str, pal: OrbsiPalette) -> Element<'a, Message> {
        let eff = self.display_plan.effective_scale();
        let back_btn = button(
            container(
                row![
                    phosphor(PhosphorIcon::ArrowLeftDuotone, 14.0, eff, pal.accent),
                    text("返回节点")
                        .font(FONT_SEMIBOLD)
                        .size(12)
                        .color(pal.accent),
                ]
                .spacing(4)
                .align_y(Vertical::Center),
            )
            .height(Length::Fill)
            .align_y(Vertical::Center),
        )
        .height(26)
        .padding([0, 6])
        .style(move |_, status| {
            let bg = match status {
                button::Status::Pressed => Some(Background::Color(Color { a: 0.18, ..pal.accent })),
                button::Status::Hovered => Some(Background::Color(pal.accent_soft)),
                _ => None,
            };
            button::Style {
                background: bg,
                text_color: pal.accent,
                border: Border {
                    radius: Radius::from(6.0),
                    ..Default::default()
                },
                shadow: Shadow::default(),
                snap: true,
            }
        })
        .on_press(Message::OpenPane(ActivePane::Nodes));

        let centered_title = container(
            text(title)
                .font(FONT_SEMIBOLD)
                .size(14)
                .color(pal.text_primary)
                .wrapping(text::Wrapping::None),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Horizontal::Center)
        .align_y(Vertical::Center);

        let left_action = container(back_btn)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding([0, 8])
            .align_x(Horizontal::Left)
            .align_y(Vertical::Center);

        column![
            container(
                stack![centered_title, left_action]
                    .width(Length::Fill)
                    .height(Length::Fill),
            )
            .width(Length::Fill)
            .height(Length::Fixed(35.0)),
            hairline(pal.border_subtle),
        ]
        .height(Length::Fixed(36.0))
        .into()
    }

    /// Tokline-style floating upward ViewMenu popover anchored directly over the footer ViewSwitcher
    /// (`width = 103px`, aligning left with Segment 1 and right with the divider between `∨` and `<`).
    fn view_view_menu_overlay(&self, pal: OrbsiPalette) -> Element<'_, Message> {
        let eff = self.display_plan.effective_scale();
        let has_update = self.has_unskipped_update();

        let panel_bg = if pal.is_dark {
            Color::from_rgb8(24, 28, 38)
        } else {
            Color::WHITE
        };
        let panel_border = if pal.is_dark {
            Color::from_rgb8(50, 58, 74)
        } else {
            Color::from_rgb8(212, 219, 232)
        };
        let outer_rim = if pal.is_dark {
            Color::from_rgba(0.0, 0.0, 0.0, 0.36)
        } else {
            Color::from_rgba(15.0 / 255.0, 23.0 / 255.0, 42.0 / 255.0, 0.08)
        };

        let mut items = column![].spacing(2).width(Length::Fill);
        for view in ActivePane::ALL {
            let is_current = view == self.pane;
            let fg = if is_current {
                pal.accent
            } else {
                pal.text_secondary
            };
            let show_dot = view == ActivePane::About && has_update && !is_current;

            let mut row_el = row![
                phosphor(view.icon(is_current), 14.0, eff, fg),
                text(view.label_zh())
                    .font(FONT_SEMIBOLD)
                    .size(12)
                    .line_height(text::LineHeight::Relative(1.5))
                    .wrapping(text::Wrapping::None),
            ]
            .spacing(7)
            .align_y(Vertical::Center);

            if show_dot {
                row_el = row_el.push(
                    container(Space::new().width(5.0).height(5.0)).style(move |_| {
                        container::Style {
                            background: Some(Background::Color(pal.accent)),
                            border: Border {
                                radius: Radius::from(3.0),
                                ..Default::default()
                            },
                            ..Default::default()
                        }
                    }),
                );
            }

            let btn = button(
                container(row_el)
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Horizontal::Center)
                    .align_y(Vertical::Center),
            )
            .width(Length::Fill)
            .height(Length::Fixed(28.0))
            .padding([0, 7])
            .style(move |_, status| {
                let (bg, txt) = if is_current {
                    (Some(Background::Color(pal.accent_soft)), pal.accent)
                } else {
                    match status {
                        button::Status::Hovered | button::Status::Pressed => {
                            (Some(Background::Color(pal.surface_hover)), pal.text_primary)
                        }
                        _ => (None, pal.text_secondary),
                    }
                };
                button::Style {
                    background: bg,
                    text_color: txt,
                    border: Border {
                        radius: Radius::from(6.0),
                        ..Default::default()
                    },
                    shadow: Shadow::default(),
                    snap: true,
                }
            })
            .on_press(Message::SelectPane(view));

            items = items.push(btn);
        }

        // IMPORTANT: Keep `shadow: Shadow::default()` on all iced_tiny_skia overlays!
        // `iced_tiny_skia 0.14` renders non-empty `Shadow` with an unclipped `draw_pixmap(..., None)`
        // outside partial damage rects, causing alpha to stack into a solid black halo on hover.
        // Instead, a crisp 2-layer bordered elevation frame is 100% clipped & artifact-free.
        // 4 items * 28px + 3 * 2px spacing + 8px padding = 126px exact; + 2px outer rim = 128px.
        const VIEW_MENU_W: f32 = 105.0;
        const VIEW_MENU_H: f32 = 128.0;
        const VIEW_MENU_LIFT_GAP: f32 = 4.0;

        let inner_card = container(items)
            .width(Length::Fixed(103.0))
            .height(Length::Fixed(126.0))
            .padding(4)
            .style(move |_| container::Style {
                background: Some(Background::Color(panel_bg)),
                border: Border {
                    width: 1.0,
                    color: panel_border,
                    radius: Radius::from(8.0),
                },
                shadow: Shadow::default(),
                ..Default::default()
            });

        let menu_card_box = container(inner_card)
            .width(Length::Fixed(VIEW_MENU_W))
            .height(Length::Fixed(VIEW_MENU_H))
            .padding(1)
            .style(move |_| container::Style {
                background: Some(Background::Color(outer_rim)),
                border: Border {
                    radius: Radius::from(9.0),
                    ..Default::default()
                },
                shadow: Shadow::default(),
                ..Default::default()
            });

        // Rigid-layout upward clip reveal anchored flush on the footer hairline (`bottom: 0.0`):
        // glides cleanly up out of the footer dock on open and tucks smoothly back down on close.
        let t = self.view_menu_t.clamp(0.0, 1.0);
        let clipped_menu = slide_up_clip(
            menu_card_box,
            VIEW_MENU_W,
            VIEW_MENU_H,
            VIEW_MENU_LIFT_GAP,
            t,
            self.view_menu_open,
        );
        // While open, wrapping `clipped_menu` in `mouse_area` covers the 4px resting air gap too
        // so moving the cursor up from `∨` into the menu never drops hover; while closing, omit it
        // so pointer input passes straight through to the underlying pane immediately.
        let interactive_menu: Element<'_, Message> = if self.view_menu_open {
            opaque(
                mouse_area(clipped_menu)
                    .on_enter(Message::ViewMenuHoverChanged(true))
                    .on_exit(Message::ViewMenuHoverChanged(false)),
            )
            .into()
        } else {
            clipped_menu
        };

        let anchored_menu = container(interactive_menu)
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(Padding {
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
                left: 9.0,
            })
            .align_x(Horizontal::Left)
            .align_y(Vertical::Bottom);

        // Click-away covers ONLY the region above the 48px footer and ONLY while open, so the
        // footer switcher stays interactive and clicks pass through immediately during close glide.
        // Wrapping `upper_layer` in `opaque(...)` blocks hover, tooltips, wheel & clicks from
        // penetrating into the node list / hero underneath!
        let upper_layer: Element<'_, Message> = if self.view_menu_open {
            let backdrop = mouse_area(Space::new().width(Length::Fill).height(Length::Fill))
                .on_press(Message::CloseViewMenu);
            opaque(
                stack![backdrop, anchored_menu]
                    .width(Length::Fill)
                    .height(Length::Fill),
            )
            .into()
        } else {
            anchored_menu.into()
        };

        column![upper_layer, Space::new().width(Length::Fill).height(48.0)]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    /// 40px Tokline-inspired bottom bar:
    /// Left: 3-segment joined ViewSwitcher (`[icon 节点 | ∨ | <]`, 28px tall) + upward ViewMenu popover;
    /// Right: matching 28px Theme pill + cute interactive Donate capsule (toggleable in Settings).
    fn view_footer(&self, pal: OrbsiPalette) -> Element<'_, Message> {
        let eff = self.display_plan.effective_scale();
        let is_dark = self.settings.theme == ThemeMode::Dark;
        let theme_label = if is_dark { "浅色" } else { "暗色" };
        let can_go_back = !self.pane_history.is_empty();
        let menu_open = self.view_menu_open;
        let has_update = self.has_unskipped_update();

        let ctrl_bg = pal.footer_btn_bg;
        let ctrl_border = pal.footer_btn_border;
        let ctrl_div = pal.footer_btn_div;

        // Segment 1: current view (accent icon + crisp primary label for clear hierarchy on footer dock)
        let mut cur_row = row![
            phosphor(self.pane.icon(true), 14.0, eff, pal.accent),
            text(self.pane.label_zh())
                .font(FONT_SEMIBOLD)
                .size(12)
                .line_height(text::LineHeight::Relative(1.5))
                .wrapping(text::Wrapping::None),
        ]
        .spacing(6)
        .align_y(Vertical::Center);
        if has_update && self.pane != ActivePane::About {
            cur_row = cur_row.push(
                container(Space::new().width(5.0).height(5.0)).style(move |_| container::Style {
                    background: Some(Background::Color(pal.accent)),
                    border: Border {
                        radius: Radius::from(3.0),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
            );
        }

        let seg_current = button(
            container(cur_row)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Horizontal::Center)
                .align_y(Vertical::Center),
        )
        .width(Length::Fixed(76.0))
        .height(Length::Fill)
        .padding(0)
        .style(move |_, status| {
            tokline_segment_style(
                pal,
                Radius {
                    top_left: 7.0,
                    top_right: 0.0,
                    bottom_right: 0.0,
                    bottom_left: 7.0,
                },
                false,
                true,
                status,
            )
        })
        .on_press(Message::NextPane);

        // Segment 2: caret `∨` (hover OR click opens upward ViewMenu popover)
        let caret_fg = if menu_open {
            pal.accent
        } else {
            pal.text_secondary
        };
        let seg_caret = mouse_area(
            button(
                container(phosphor(PhosphorIcon::CaretDownRegular, 12.0, eff, caret_fg))
                    .width(Length::Fill)
                    .height(Length::Fill)
                    .align_x(Horizontal::Center)
                    .align_y(Vertical::Center),
            )
            .width(Length::Fixed(24.0))
            .height(Length::Fill)
            .padding(0)
            .style(move |_, status| {
                tokline_segment_style(pal, Radius::from(0.0), menu_open, true, status)
            })
            .on_press(Message::ToggleViewMenu),
        )
        .on_enter(Message::ViewCaretHoverChanged(true))
        .on_exit(Message::ViewCaretHoverChanged(false));

        // Segment 3: back `<` (dimmed when history is empty, pops history when available)
        let back_fg = if can_go_back {
            pal.text_primary
        } else {
            Color {
                a: if is_dark { 0.36 } else { 0.45 },
                ..pal.text_muted
            }
        };
        let seg_back = button(
            container(phosphor(PhosphorIcon::CaretLeftRegular, 12.0, eff, back_fg))
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(Horizontal::Center)
                .align_y(Vertical::Center),
        )
        .width(Length::Fixed(26.0))
        .height(Length::Fill)
        .padding(0)
        .style(move |_, status| {
            tokline_segment_style(
                pal,
                Radius {
                    top_left: 0.0,
                    top_right: 7.0,
                    bottom_right: 7.0,
                    bottom_left: 0.0,
                },
                false,
                can_go_back,
                status,
            )
        })
        .on_press_maybe(can_go_back.then_some(Message::GoBackPane));

        let view_switcher = mouse_area(
            container(
                row![
                    seg_current,
                    vline(ctrl_div),
                    seg_caret,
                    vline(ctrl_div),
                    seg_back,
                ]
                .height(Length::Fill)
                .align_y(Vertical::Center),
            )
            .padding(1)
            .height(Length::Fixed(28.0))
            .style(move |_| container::Style {
                background: Some(Background::Color(ctrl_bg)),
                border: Border {
                    width: 1.0,
                    color: if menu_open { pal.accent } else { ctrl_border },
                    radius: Radius::from(8.0),
                },
                ..Default::default()
            }),
        )
        .on_enter(Message::ViewSwitcherHoverChanged(true))
        .on_exit(Message::ViewSwitcherHoverChanged(false));

        // Right-side Theme pill (crisp elevated control with intentional indigo-moon / solar-sun accent)
        let theme_icon_col = if is_dark {
            Color::from_rgb8(251, 191, 36) // warm solar amber sun
        } else {
            Color::from_rgb8(79, 70, 229) // crisp deep indigo moon
        };
        let btn_theme = button(
            container(
                row![
                    phosphor(
                        if is_dark {
                            PhosphorIcon::SunFill
                        } else {
                            PhosphorIcon::MoonStarsDuotone
                        },
                        14.0,
                        eff,
                        theme_icon_col,
                    ),
                    text(theme_label)
                        .font(FONT_SEMIBOLD)
                        .size(12)
                        .line_height(text::LineHeight::Relative(1.5))
                        .wrapping(text::Wrapping::None),
                ]
                .spacing(5)
                .align_y(Vertical::Center),
            )
            .height(Length::Fill)
            .align_x(Horizontal::Center)
            .align_y(Vertical::Center),
        )
        .height(Length::Fixed(28.0))
        .padding([0, 10])
        .style(move |_, status| {
            let (bg, border_c, fg) = match status {
                button::Status::Pressed => (
                    if is_dark {
                        Color::from_rgb8(42, 50, 68)
                    } else {
                        Color::from_rgb8(219, 231, 250)
                    },
                    pal.accent,
                    pal.text_primary,
                ),
                button::Status::Hovered => (
                    if is_dark {
                        Color::from_rgb8(36, 44, 60)
                    } else {
                        Color::from_rgb8(232, 240, 252)
                    },
                    pal.accent,
                    pal.text_primary,
                ),
                _ => (ctrl_bg, ctrl_border, pal.text_primary),
            };
            button::Style {
                background: Some(Background::Color(bg)),
                text_color: fg,
                border: Border {
                    width: 1.0,
                    color: border_c,
                    radius: Radius::from(8.0),
                },
                shadow: Shadow::default(),
                snap: true,
            }
        })
        .on_press(Message::ToggleThemeQuick);

        let right_group = row![btn_theme].spacing(6).align_y(Vertical::Center);

        let footer_row = row![
            view_switcher,
            Space::new().width(Length::Fill),
            right_group,
        ]
        .padding([0, 10])
        .align_y(Vertical::Center)
        .height(Length::Fill)
        .width(Length::Fill);

        column![
            hairline(pal.footer_border),
            container(footer_row)
                .width(Length::Fill)
                .height(Length::Fixed(47.0))
                .style(move |_| container::Style {
                    background: Some(Background::Color(pal.footer_bg)),
                    ..Default::default()
                }),
        ]
        .height(Length::Fixed(48.0))
        .into()
    }
}

/* ============================================================================
   BACKGROUND STREAMS & PROFILE STATE HELPERS
   ============================================================================ */

/// Hardware-compositor VSync 60 FPS animation ticker.
///
/// Uses Windows `DwmFlush()` (kernel-blocked vertical blank, zero 15.6ms timer jitter)
/// with a `15.5ms` frame floor so high-refresh (120/165/240Hz) screens stay locked to
/// silky 60 FPS without wasting 3x-4x CPU/GPU, and locked desktops never busy-spin.
fn vsync_60fps_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(
        2,
        async |mut output: iced::futures::channel::mpsc::Sender<Message>| {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<Instant>(2);
            std::thread::Builder::new()
                .name("orbsi-vsync".to_string())
                .spawn(move || {
                    // 13.5ms floor: solid 60 FPS on 60/120/240Hz without skipping occasional 60Hz frames,
                    // and exact 1:2 integer cadence (72 FPS, zero judder) on 144Hz monitors.
                    let min_frame = Duration::from_micros(13_500);
                    let mut last_emit = Instant::now() - min_frame;
                    while !tx.is_closed() {
                        #[cfg(windows)]
                        let flushed = window_win::wait_dwm_vsync();
                        #[cfg(not(windows))]
                        let flushed = false;

                        let now = Instant::now();
                        let elapsed = now.saturating_duration_since(last_emit);
                        if !flushed || elapsed < Duration::from_micros(1_500) {
                            // Locked desktop or non-DWM fallback: sleep cleanly to ~60 FPS
                            std::thread::sleep(Duration::from_millis(16));
                        } else if elapsed < min_frame {
                            // High-refresh monitor (120/144/165/240Hz): skip intermediate VSyncs cleanly
                            continue;
                        }
                        let emit_at = Instant::now();
                        last_emit = emit_at;
                        if tx.blocking_send(emit_at).is_err() {
                            break;
                        }
                    }
                })
                .ok();

            while let Some(ts) = rx.recv().await {
                if output.try_send(Message::AnimTick(ts)).is_err() {
                    // Backpressure: drop frame if UI hasn't consumed previous one, or exit if closed
                    if output.is_closed() {
                        break;
                    }
                }
            }
        },
    )
}

#[cfg(windows)]
fn tray_event_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(32, async |mut output: iced::futures::channel::mpsc::Sender<Message>| {
        let Some(mut rx) = take_tray_receiver() else {
            return;
        };
        while let Some(cmd) = rx.recv().await {
            let _ = output.try_send(Message::Tray(cmd));
        }
    })
}

/// Kernel-blocked listener for `orbsi.exe --quit` (0% CPU until signaled by Setup/updater).
#[cfg(windows)]
fn quit_event_stream() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(2, async |mut output: iced::futures::channel::mpsc::Sender<Message>| {
        let (tx, mut rx) = tokio::sync::mpsc::channel::<()>(1);
        std::thread::Builder::new()
            .name("orbsi-quit-wait".to_string())
            .spawn(move || {
                if window_win::wait_for_quit_event_blocking() {
                    let _ = tx.blocking_send(());
                }
            })
            .ok();
        if rx.recv().await.is_some() {
            let _ = output.try_send(Message::ForceQuit);
        }
    })
}

fn load_active_profile_state(
    paths: &AppPaths,
    profiles: &[ProfileMeta],
    settings: &mut AppSettings,
) -> (Option<String>, Vec<NodeItem>) {
    let target_id = settings
        .active_profile_id
        .clone()
        .filter(|id| profiles.iter().any(|p| &p.id == id))
        .or_else(|| profiles.first().map(|p| p.id.clone()));

    settings.active_profile_id = target_id.clone();

    let Some(id) = target_id else {
        settings.selected_node = None;
        return (None, Vec::new());
    };

    let Ok(raw) = paths.load_profile_yaml(&id) else {
        return (None, Vec::new());
    };
    match parse_subscription_content(&raw) {
        Ok(parsed) => {
            let valid_sel = settings
                .selected_node
                .as_ref()
                .filter(|s| parsed.nodes.iter().any(|n| &n.name == *s))
                .cloned()
                .or_else(|| parsed.nodes.first().map(|n| n.name.clone()));
            settings.selected_node = valid_sel;
            (Some(raw), parsed.nodes)
        }
        Err(_) => (None, Vec::new()),
    }
}

fn mode_to_pill_pos(mode: ProxyMode) -> f32 {
    match mode {
        ProxyMode::Rule => 0.0,
        ProxyMode::Global => 1.0,
        ProxyMode::Direct => 2.0,
    }
}

/// Critically-damped exponential approach (`0.004` settle snap so finite animations drop to 0% CPU).
/// Returns `true` if `val` changed during this frame.
fn node_name_tooltip<'a>(
    content: impl Into<Element<'a, Message>>,
    full_name: String,
    pal: OrbsiPalette,
) -> Element<'a, Message> {
    let tip_bg = if pal.is_dark {
        Color::from_rgb8(26, 31, 42)
    } else {
        Color::WHITE
    };
    let tip_border = if pal.is_dark {
        Color::from_rgb8(64, 74, 94)
    } else {
        Color::from_rgb8(206, 214, 228)
    };
    let tip_card = container(
        text(full_name)
            .font(FONT_REGULAR)
            .size(12)
            .line_height(text::LineHeight::Relative(1.45))
            .color(pal.text_primary)
            .wrapping(text::Wrapping::WordOrGlyph),
    )
    .max_width(332.0)
    .padding([5, 9])
    .style(move |_| container::Style {
        background: Some(Background::Color(tip_bg)),
        border: Border {
            width: 1.0,
            color: tip_border,
            radius: Radius::from(7.0),
        },
        shadow: Shadow::default(),
        ..Default::default()
    });
    tooltip(content, tip_card, tooltip::Position::Top)
        .delay(Duration::from_millis(450))
        .gap(4.0)
        .padding(8.0)
        .into()
}

/// Calibrated HTTP-204 URL-test latency color thresholds (matching Clash Verge / FlClash):
/// - `<= 300ms`: green (fast — HK/JP/SG/TW & low-latency US)
/// - `301..=600ms`: amber/yellow (usable — standard US/EU TLS+HTTP round-trip)
/// - `> 600ms`: soft muted coral (slow / congested, calmer than alarm danger red)
fn delay_color(ms: u32, pal: OrbsiPalette) -> Color {
    if ms <= 300 {
        pal.success
    } else if ms <= 600 {
        pal.warning
    } else {
        pal.delay_slow
    }
}

fn step_exp_toward(val: &mut f32, target: f32, rate: f32, dt: f32) -> bool {
    if (target - *val).abs() == 0.0 {
        return false;
    }
    let factor = 1.0 - (-rate * dt).exp();
    let next = *val + (target - *val) * factor;
    *val = if (target - next).abs() < 0.004 {
        target
    } else {
        next
    };
    true
}

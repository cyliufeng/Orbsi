use orbsi_core::config::ProxyMode;
use std::sync::Mutex;
use tokio::sync::mpsc::{unbounded_channel, UnboundedReceiver};
#[cfg(windows)]
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
#[cfg(windows)]
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

#[cfg(windows)]
const TRAY_ON_RGBA: &[u8] = include_bytes!("../../../assets/tray-on-32.rgba");
#[cfg(windows)]
const TRAY_OFF_RGBA: &[u8] = include_bytes!("../../../assets/tray-off-32.rgba");

const ID_SHOW: &str = "orbsi_show";
const ID_TOGGLE: &str = "orbsi_toggle";
const ID_MODE_RULE: &str = "orbsi_mode_rule";
const ID_MODE_GLOBAL: &str = "orbsi_mode_global";
const ID_MODE_DIRECT: &str = "orbsi_mode_direct";
const ID_QUIT: &str = "orbsi_quit";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayCommand {
    LeftClick,
    ShowWindow,
    ToggleConnect,
    SetMode(ProxyMode),
    Quit,
}

static TRAY_RX: Mutex<Option<UnboundedReceiver<TrayCommand>>> = Mutex::new(None);

pub fn take_tray_receiver() -> Option<UnboundedReceiver<TrayCommand>> {
    TRAY_RX.lock().ok()?.take()
}

#[cfg(windows)]
pub struct OrbsiTray {
    tray: TrayIcon,
    icon_on: Icon,
    icon_off: Icon,
    toggle_item: MenuItem,
    mode_rule_item: MenuItem,
    mode_global_item: MenuItem,
    mode_direct_item: MenuItem,
}

#[cfg(windows)]
impl OrbsiTray {
    pub fn create() -> Result<Self, String> {
        let (tx, rx) = unbounded_channel::<TrayCommand>();
        if let Ok(mut slot) = TRAY_RX.lock() {
            *slot = Some(rx);
        }

        let icon_on = Icon::from_rgba(TRAY_ON_RGBA.to_vec(), 32, 32)
            .map_err(|e| format!("加载开启态托盘图标失败: {e}"))?;
        let icon_off = Icon::from_rgba(TRAY_OFF_RGBA.to_vec(), 32, 32)
            .map_err(|e| format!("加载休眠态托盘图标失败: {e}"))?;

        let show_item = MenuItem::with_id(ID_SHOW, "显示 Orbsi 窗口", true, None);
        let toggle_item = MenuItem::with_id(ID_TOGGLE, "开启 TUN 连接", true, None);
        let mode_rule_item = MenuItem::with_id(ID_MODE_RULE, "● 规则模式", true, None);
        let mode_global_item = MenuItem::with_id(ID_MODE_GLOBAL, "  全局模式", true, None);
        let mode_direct_item = MenuItem::with_id(ID_MODE_DIRECT, "  直连模式", true, None);
        let quit_item = MenuItem::with_id(ID_QUIT, "退出 Orbsi", true, None);

        let menu = Menu::new();
        let _ = menu.append(&show_item);
        let _ = menu.append(&toggle_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&mode_rule_item);
        let _ = menu.append(&mode_global_item);
        let _ = menu.append(&mode_direct_item);
        let _ = menu.append(&PredefinedMenuItem::separator());
        let _ = menu.append(&quit_item);

        let tray = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .with_tooltip("Orbsi · 未连接 (纯 TUN 模式)")
            .with_icon(icon_off.clone())
            .build()
            .map_err(|e| format!("创建系统托盘失败: {e}"))?;

        let tx_click = tx.clone();
        TrayIconEvent::set_event_handler(Some(move |ev: TrayIconEvent| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = ev
            {
                let _ = tx_click.send(TrayCommand::LeftClick);
            }
        }));

        MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
            let cmd = match ev.id.0.as_str() {
                ID_SHOW => Some(TrayCommand::ShowWindow),
                ID_TOGGLE => Some(TrayCommand::ToggleConnect),
                ID_MODE_RULE => Some(TrayCommand::SetMode(ProxyMode::Rule)),
                ID_MODE_GLOBAL => Some(TrayCommand::SetMode(ProxyMode::Global)),
                ID_MODE_DIRECT => Some(TrayCommand::SetMode(ProxyMode::Direct)),
                ID_QUIT => Some(TrayCommand::Quit),
                _ => None,
            };
            if let Some(c) = cmd {
                let _ = tx.send(c);
            }
        }));

        Ok(Self {
            tray,
            icon_on,
            icon_off,
            toggle_item,
            mode_rule_item,
            mode_global_item,
            mode_direct_item,
        })
    }

    pub fn update_state(
        &self,
        connected: bool,
        node_label: &str,
        mode: ProxyMode,
    ) -> Result<(), String> {
        self.tray.set_icon(Some(if connected {
            self.icon_on.clone()
        } else {
            self.icon_off.clone()
        }))
        .map_err(|e| format!("Windows 未能更新 Orbsi 托盘图标: {e}"))?;
        self.toggle_item.set_text(if connected {
            "断开 TUN 连接"
        } else {
            "开启 TUN 连接"
        });
        self.mode_rule_item.set_text(if mode == ProxyMode::Rule {
            "● 规则模式"
        } else {
            "  规则模式"
        });
        self.mode_global_item.set_text(if mode == ProxyMode::Global {
            "● 全局模式"
        } else {
            "  全局模式"
        });
        self.mode_direct_item.set_text(if mode == ProxyMode::Direct {
            "● 直连模式"
        } else {
            "  直连模式"
        });
        let tip = if connected {
            format!("Orbsi · 已连接 ({} · {})", node_label, mode.label_zh())
        } else {
            format!("Orbsi · 未连接 ({})", mode.label_zh())
        };
        self.tray
            .set_tooltip(Some(tip))
            .map_err(|e| format!("Windows 未能更新 Orbsi 托盘提示: {e}"))?;
        Ok(())
    }
}

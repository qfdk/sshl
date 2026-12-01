//! 设置（旧 SettingsDialog.tsx + GroupTree.tsx）：终端字号 / 字体 / 配色、外观、快捷键（实时预览，点保存才写盘），分组管理（改完要点保存），
//! 关于（版本、检查更新、赞助商）。

use std::collections::HashSet;

use gpui::{
    AnyElement, AppContext, Context, DragMoveEvent, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    HighlightStyle, InteractiveElement, IntoElement, KeyDownEvent, Keystroke, ParentElement, Render, Role, SharedString,
    StatefulInteractiveElement, StyledText, Styled, Subscription, Toggled, Window, deferred, div, img, prelude::FluentBuilder, px,
};
use gpui_base::FocusTrapElement;
use gpui_base::input::{InputEvent, InputState};
use sshl_core::config_store::{self, ConnectionLayoutInput, StoredConnection};

use crate::assets::{ABOUT_ICON, ABOUT_ICON_DARK, ABOUT_ICON_SIZE, Icon, VOILA_BANNER, VOILA_BANNER_SIZE};
use crate::backend;
use crate::groups::{self, Side};
use crate::keymap::{self, COMMANDS, Command, Group, Recorded};
use crate::launchers;
use crate::prompts::{self, Options};
use crate::settings::{self, ConnectionIcons, DEFAULT_FONT_FAMILY, DEFAULT_FONT_SIZE, Language, Settings};
use crate::sidebar::{DragPreview, connection_icon};
use crate::terminal::frame::Rgb;
use crate::theme::term::{self, Theme};
use crate::theme::Appearance;
use crate::theme::{self, ui};
use crate::ui::{self as kit, Variant};
use crate::system_panel::{RING_TRACK, SEGMENT_TINT, readable};
use crate::update;

const REPOSITORY: &str = "https://github.com/qfdk/sshl";
const ISSUES: &str = "https://github.com/qfdk/sshl/issues";
const RELEASES: &str = "https://github.com/qfdk/sshl/releases";
/// 设置对话框主体（标题栏下面）的高度：每一页一样高，最高的「终端」页刚好放下不滚动。
const SETTINGS_BODY_HEIGHT: f32 = 600.;
/// 「关于」页状态段悬停时底色比平常深这么多（能点）。
const SEGMENT_HOVER: f32 = 0.05;
/// 「关于」页状态段的圆形图标位：比系统页的（58pt）小得多（用户：「卡片过于大了」），一排放三段。
const ABOUT_GAUGE: f32 = 24.;
const LICENSE: &str = "https://github.com/qfdk/sshl/blob/main/LICENSE";
/// 「特别感谢」的 Voilà Pro。ref 和 README 里的（github-sshl）分开，看得出是从应用里点过去的。
const THANKS: &str = "https://voilapro.app/?ref=sshl-app";

/// 只列非 Mono 版：Mono 版把图标压成一格宽，和正常字符大小不一样（用户不要）。
const NERD_CANDIDATES: &[&str] = &[
    "JetBrainsMono Nerd Font", "FiraCode Nerd Font", "Hack Nerd Font", "MesloLGM Nerd Font", "Iosevka Nerd Font",
    "CaskaydiaCove Nerd Font", "Symbols Nerd Font",
];
const MONO_CANDIDATES: &[&str] = &[
    "Menlo", "Monaco", "SF Mono", "JetBrains Mono", "Fira Code", "Cascadia Code", "Cascadia Mono", "Hack", "Iosevka",
    "Source Code Pro", "IBM Plex Mono", "Roboto Mono", "Inconsolata", "Ubuntu Mono", "Anonymous Pro", "PT Mono",
    "Noto Sans Mono", "Courier New", "Consolas",
];

#[derive(Clone)]
struct Preset {
    family: String,
    /// 带图标的（Nerd Font）一组，其余是普通等宽字体。
    icons: bool,
}

impl Preset {
    fn label(&self) -> SharedString {
        if self.family == DEFAULT_FONT_FAMILY {
            tr!("JetBrainsMono Nerd Font (内置·含图标)").into()
        } else if self.icons {
            tr!("{} (含图标)", self.family).into()
        } else {
            self.family.clone().into()
        }
    }
}

fn presets(installed: &[String]) -> Vec<Preset> {
    let has = |name: &str| installed.iter().any(|f| f == name);
    let mut out = vec![Preset { family: DEFAULT_FONT_FAMILY.into(), icons: true }];
    for name in NERD_CANDIDATES.iter().filter(|n| has(n) && **n != DEFAULT_FONT_FAMILY) {
        out.push(Preset { family: (*name).into(), icons: true });
    }
    for name in MONO_CANDIDATES.iter().filter(|n| has(n)) {
        out.push(Preset { family: (*name).into(), icons: false });
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Font,
    Appearance,
    Shortcuts,
    Integration,
    Groups,
    About,
}

pub enum SettingsDialogEvent {
    Close,
}

#[derive(Clone)]
struct DraggedMember {
    id: String,
    name: SharedString,
}

#[derive(Clone)]
struct DraggedGroup {
    name: String,
}

#[derive(Clone, PartialEq)]
enum GroupDrop {
    /// 落进分组（末尾）。
    Into(String),
    /// 放在同组某一项的前面 / 后面。
    Beside { group: String, item: String, side: Side, before: Option<String> },
    /// 分组排序：放在某个分组前面 / 后面。
    Order { target: String, side: Side },
}

pub struct SettingsDialog {
    tab: Tab,
    /// 打开时的设置：关掉不保存就换回去（预览会改到所有终端）。
    snapshot: Settings,
    presets: Vec<Preset>,
    family_open: bool,
    custom: Entity<InputState>,
    custom_mode: bool,
    connections: Vec<StoredConnection>,
    groups: Vec<String>,
    saved: (Vec<(String, String)>, Vec<String>),
    new_group: Entity<InputState>,
    renames: Vec<(String, Entity<InputState>)>,
    /// 这次改过的分组名（旧名, 新名），按先后：保存时侧栏里收起的分组跟着改名（`collapsed_after_renames`）。
    group_renames: Vec<(String, String)>,
    expanded: HashSet<String>,
    drop: Option<GroupDrop>,
    /// 正在录哪条命令的快捷键（「快捷键」页里点了那一格）。
    recording: Option<&'static str>,
    /// 录的时候按了不带 ⌘ / ⌃ / ⌥ 的键：格子里提示要带修饰键。
    record_hint: bool,
    /// 录的时候截住所有按键（先于快捷键生效，⌘Q / ⌘W 也录得进来）；不录了就丢掉。
    recorder: Option<Subscription>,
    /// 「关于」页刚点了「复制版本信息」：按钮写「已复制」，一会儿变回来。
    version_copied: bool,
    /// 「集成」页两个入口装上了没有（后台读，读到之前是 None）。
    launchers: Option<launchers::Status>,
    /// 「集成」页正在装 / 去掉（可能在等管理员授权框、在重启访达）：这时按钮不响应。
    launcher_busy: bool,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SettingsDialogEvent> for SettingsDialog {}

impl Focusable for SettingsDialog {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SettingsDialog {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut this = Self::unloaded(window, cx);
        this.load_groups(window, cx);
        this.refresh_launchers(cx);
        // 枚举系统字体约 100ms，放后台
        let fonts = backend::spawn(async { sshl_core::system_fonts::list_system_fonts().await.unwrap_or_default() });
        cx.spawn(async move |this, cx| {
            let installed = fonts.await.unwrap_or_default();
            let _ = this.update(cx, |this, cx| {
                this.presets = presets(&installed);
                let family = settings::get(cx).font_family.clone();
                this.custom_mode = !this.presets.iter().any(|p| p.family == family);
                cx.notify();
            });
        })
        .detach();
        window.focus(&this.focus, cx);
        this
    }

    /// 不读分组、入口状态和系统字体的那部分：`new` 接着去读，测试里直接用（不碰数据库和后端）。
    fn unloaded(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let snapshot = settings::get(cx).clone();
        let custom = cx.new(|cx| InputState::new(window, cx).placeholder("Cascadia Code").default_value(snapshot.font_family.clone()));
        let new_group = kit::input(|| tr!("新分组名称"), window, cx);
        let subscriptions = vec![
            cx.subscribe_in(&custom, window, |this, input, event: &InputEvent, _, cx| {
                if let InputEvent::Change = event
                    && this.custom_mode {
                        let family = input.read(cx).value().to_string();
                        settings::preview(cx, |s| s.font_family = if family.trim().is_empty() { DEFAULT_FONT_FAMILY.into() } else { family });
                    }
            }),
            cx.subscribe_in(&new_group, window, |this, _, event: &InputEvent, window, cx| {
                if let InputEvent::PressEnter { .. } = event {
                    this.add_group(window, cx);
                }
            }),
        ];
        let mut this = Self {
            tab: Tab::Font,
            snapshot,
            presets: presets(&[]),
            family_open: false,
            custom,
            custom_mode: false,
            connections: Vec::new(),
            groups: Vec::new(),
            saved: (Vec::new(), Vec::new()),
            new_group,
            renames: Vec::new(),
            group_renames: Vec::new(),
            expanded: HashSet::new(),
            drop: None,
            recording: None,
            record_hint: false,
            recorder: None,
            version_copied: false,
            launchers: None,
            launcher_busy: false,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        this.custom_mode = !this.presets.iter().any(|p| p.family == this.snapshot.font_family);
        this
    }

    fn layout_of(connections: &[StoredConnection], groups: &[String]) -> (Vec<(String, String)>, Vec<String>) {
        (connections.iter().map(|c| (c.id.clone(), groups::normalize(&c.group).to_string())).collect(), groups.to_vec())
    }

    fn load_groups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.connections = config_store::connections().unwrap_or_default();
        self.groups = config_store::groups().unwrap_or_default().into_iter().map(|g| g.trim().to_string()).filter(|g| !g.is_empty()).collect();
        self.saved = Self::layout_of(&self.connections, &self.groups);
        self.rebuild_renames(window, cx);
    }

    fn rebuild_renames(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let mut renames = Vec::new();
        for name in &self.groups {
            let input = cx.new(|cx| InputState::new(window, cx).default_value(name.clone()));
            let old = name.clone();
            self._subscriptions.push(cx.subscribe_in(&input, window, move |this, input, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Blur | InputEvent::PressEnter { .. }) {
                    let value = input.read(cx).value().to_string();
                    this.rename_group(&old, &value, window, cx);
                }
            }));
            renames.push((name.clone(), input));
        }
        self.renames = renames;
    }

    fn dirty(&self) -> bool {
        Self::layout_of(&self.connections, &self.groups) != self.saved
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        // 预览过的字体 / 字号 / 配色没保存就换回去
        let current = settings::get(cx).clone();
        let restored = unsaved_reverted(&self.snapshot, &current);
        if restored != current {
            settings::replace(cx, restored);
        }
        cx.emit(SettingsDialogEvent::Close);
    }

    fn save_font(&mut self, cx: &mut Context<Self>) {
        settings::persist(cx);
        self.snapshot = settings::get(cx).clone();
        cx.emit(SettingsDialogEvent::Close);
    }

    fn step_size(&mut self, delta: f32, cx: &mut Context<Self>) {
        settings::preview(cx, |s| s.font_size = (s.font_size + delta).round());
        cx.notify();
    }

    fn pick_family(&mut self, family: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.family_open = false;
        match family {
            Some(family) => {
                self.custom_mode = false;
                settings::preview(cx, |s| s.font_family = family);
            }
            None => {
                self.custom_mode = true;
                let current = settings::get(cx).font_family.clone();
                self.custom.update(cx, |input, cx| input.set_value(current, window, cx));
                let focus = self.custom.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            }
        }
        cx.notify();
    }

    fn reset_font(&mut self, cx: &mut Context<Self>) {
        // 只回到默认值并刷新预览，不落盘：和其他改动一样要按保存才生效，误点还能直接关掉
        self.custom_mode = false;
        settings::preview(cx, |s| {
            let defaults = Settings::default();
            s.font_size = DEFAULT_FONT_SIZE;
            s.font_family = DEFAULT_FONT_FAMILY.into();
            s.copy_on_select = defaults.copy_on_select;
            s.right_click_paste = defaults.right_click_paste;
            s.open_terminal_on_launch = defaults.open_terminal_on_launch;
            s.terminal_theme = defaults.terminal_theme;
        });
        cx.notify();
    }

    fn pick_theme(&mut self, id: &'static str, cx: &mut Context<Self>) {
        settings::preview(cx, |s| s.terminal_theme = id.into());
        cx.notify();
    }

    /// 点了某条命令的快捷键格子：开始录（再点一下同一格 = 不录了）。
    fn toggle_recording(&mut self, id: &'static str, cx: &mut Context<Self>) {
        if self.recording == Some(id) {
            self.stop_recording(cx);
            return;
        }
        self.recording = Some(id);
        self.record_hint = false;
        let this = cx.entity().downgrade();
        self.recorder = Some(cx.intercept_keystrokes(move |event, window, cx| {
            let _ = this.update(cx, |this, cx| this.recorded(&event.keystroke, window, cx));
        }));
        cx.notify();
    }

    /// 菜单栏「关于 SSHL」：打开（或切到）「关于」这一页。
    pub fn show_about(&mut self, cx: &mut Context<Self>) {
        self.tab = Tab::About;
        self.family_open = false;
        self.stop_recording(cx);
        cx.notify();
    }

    fn stop_recording(&mut self, cx: &mut Context<Self>) {
        self.recording = None;
        self.record_hint = false;
        self.recorder = None;
        cx.notify();
    }

    fn recorded(&mut self, stroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.recording else { return };
        let Some(command) = keymap::find(id) else { return };
        match keymap::record(stroke) {
            // 单按修饰键（松开时也报一次）：放过去，接着等
            Recorded::Ignore => return,
            Recorded::Cancel => self.stop_recording(cx),
            Recorded::NeedsModifier => {
                self.record_hint = true;
                cx.notify();
            }
            Recorded::Clear => {
                self.stop_recording(cx);
                self.set_keys(id, Vec::new(), cx);
            }
            Recorded::Set(keys) => {
                self.stop_recording(cx);
                let others = keymap::conflicts(id, &keys, keymap::active(cx));
                if others.is_empty() {
                    self.set_keys(id, vec![keys], cx);
                } else {
                    self.confirm_takeover(command, others, vec![keys], window, cx);
                }
            }
        }
        // 这一下是录快捷键用的：不再当快捷键、也不给对话框（Esc 不关对话框）
        cx.stop_propagation();
    }

    /// 改快捷键先预览（键位表马上换），点保存才写盘，关掉不保存会还原。
    fn set_keys(&mut self, id: &str, keys: Vec<String>, cx: &mut Context<Self>) {
        let mut overrides = settings::get(cx).key_bindings.clone();
        keymap::assign_in(cx, &mut overrides, id, keys);
        settings::preview(cx, |s| s.key_bindings = overrides);
        cx.notify();
    }

    /// 要给 `command` 的键（录的那一个，或者「恢复默认」的默认键）已经给了别的命令（可能不止一条：⌘A 是终端和文件管理
    /// 各自的「全选」）：问一下，改用的话那些命令都去掉这些键（还有别的键就留着别的）。
    fn confirm_takeover(&mut self, command: &'static Command, others: Vec<&'static Command>, keys: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        let mut other_labels: Vec<String> = Vec::new();
        for other in &others {
            let label = other.label();
            if !other_labels.contains(&label) {
                other_labels.push(label);
            }
        }
        // 标题里只写撞上的那几个键（下一个标签的默认键有两个，可能只有一个被占着）
        let active = keymap::active(cx);
        let taken: Vec<String> =
            keys.iter().filter(|k| others.iter().any(|other| active.get(other.id).is_some_and(|set| set.contains(k)))).map(|k| keymap::display(k)).collect();
        let (label, other_label) = (command.label(), other_labels.join(" / "));
        let options = prompts::Options::new(tr!("{} 已经是「{}」的快捷键", taken.join(" / "), other_label))
            .message(tr!("改给「{}」后，「{}」就不再用这个快捷键。", label, other_label))
            .confirm(tr!("改用"));
        let answer = prompts::confirm(window, cx, options);
        cx.spawn(async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let _ = this.update(cx, |_, cx| {
                let mut overrides = settings::get(cx).key_bindings.clone();
                keymap::take_over_in(cx, &mut overrides, command.id, keys, &others);
                settings::preview(cx, |s| s.key_bindings = overrides);
                cx.notify();
            });
        })
        .detach();
    }

    /// 某一条的「恢复默认」：默认键这时可能已经改给了别的命令，那样先问（同录快捷键撞上时），不然两条命令绑着同一个键。
    fn reset_command(&mut self, command: &'static Command, window: &mut Window, cx: &mut Context<Self>) {
        self.stop_recording(cx);
        let mut overrides = settings::get(cx).key_bindings.clone();
        match keymap::reset_in(cx, &mut overrides, command.id) {
            Ok(()) => settings::preview(cx, |s| s.key_bindings = overrides),
            Err(others) => {
                let defaults = keymap::defaults_in(cx, command);
                self.confirm_takeover(command, others, defaults, window, cx);
            }
        }
    }

    fn reset_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.stop_recording(cx);
        settings::preview(cx, |s| s.key_bindings.clear());
    }

    fn add_group(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.new_group.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        if self.groups.contains(&name) {
            prompts::alert_later(window, cx, Options::new(tr!("无法保存分组")).message(tr!("分组名称已存在。")));
            return;
        }
        self.groups.push(name);
        self.new_group.update(cx, |input, cx| input.set_value("", window, cx));
        self.rebuild_renames(window, cx);
        cx.notify();
    }

    fn rename_group(&mut self, old: &str, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        let new = value.trim();
        if new.is_empty() || new == old || self.groups.iter().any(|g| g == new) {
            return;
        }
        for g in &mut self.groups {
            if g == old {
                *g = new.to_string();
            }
        }
        for c in &mut self.connections {
            if groups::normalize(&c.group) == old {
                c.group = new.to_string();
            }
        }
        self.group_renames.push((old.to_string(), new.to_string()));
        self.rebuild_renames(window, cx);
        cx.notify();
    }

    fn remove_group(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.groups.retain(|g| g != name);
        for c in &mut self.connections {
            if groups::normalize(&c.group) == name {
                c.group.clear();
            }
        }
        self.rebuild_renames(window, cx);
        cx.notify();
    }

    fn save_groups(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let layout = self.connections.iter().map(|c| ConnectionLayoutInput { id: c.id.clone(), group: groups::normalize(&c.group).to_string() }).collect();
        match config_store::apply_connection_layout(&backend::get().events, layout, Some(self.groups.clone())) {
            Ok(()) => self.groups_saved(cx),
            Err(error) => prompts::alert_later(window, cx, Options::new(tr!("保存分组失败")).message(error.to_string())),
        }
    }

    /// 分组存好了：侧栏里收起的分组跟着改名，再关掉对话框。关的时候同「不保存就关」，别的页预览着没保存的
    /// （配色、语言、字号…）换回去：以前直接关，预览的配色留着，下次打开设置时又成了打开时的样子，哪一页点保存都会写进磁盘。
    fn groups_saved(&mut self, cx: &mut Context<Self>) {
        self.saved = Self::layout_of(&self.connections, &self.groups);
        let renames = std::mem::take(&mut self.group_renames);
        if !renames.is_empty() {
            settings::update(cx, |s| s.collapsed_groups = collapsed_after_renames(&s.collapsed_groups, &renames));
        }
        self.close(cx);
    }

    fn apply_drop(&mut self, dragged_member: Option<&str>, dragged_group: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(drop) = self.drop.take() else { return };
        match (drop, dragged_member, dragged_group) {
            (GroupDrop::Into(group), Some(id), _) => {
                self.connections = groups::move_connection(&self.connections, &self.groups, id, &group, None);
            }
            (GroupDrop::Beside { group, before, .. }, Some(id), _) => {
                self.connections = groups::move_connection(&self.connections, &self.groups, id, &group, before.as_deref());
            }
            (GroupDrop::Order { target, side }, _, Some(name)) => {
                self.groups = groups::reorder_groups(&self.groups, name, &target, side == Side::After);
                self.rebuild_renames(window, cx);
            }
            _ => {}
        }
        cx.notify();
    }
}

impl Render for SettingsDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !cx.has_active_drag() {
            self.drop = None;
        }
        let tab_button = |id: &'static str, tab: Tab, glyph: Icon, label: &'static str, active: bool, cx: &mut Context<Self>| {
            div()
                .id(id)
                .role(Role::Tab)
                .aria_label(label)
                .h(px(32.))
                .px(px(10.))
                .flex()
                .items_center()
                .gap_2()
                .rounded(px(8.))
                .border_1()
                .cursor_pointer()
                .map(|b| if active { b.bg(theme::color(ui::CARD)).border_color(theme::color(ui::BORDER)) } else { b.border_color(gpui::transparent_black()).hover(|s| s.bg(theme::color(ui::CARD))) })
                .child(kit::icon(glyph))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.tab = tab;
                    this.stop_recording(cx);
                }))
        };
        // 每一页一样高（用户：「关于」那页「高度太低」「窗口被压扁了」，切页时也不再忽高忽低）：按最高的「终端」页放得下定，
        // 窗口矮时按窗口收（标题栏 52 + 上下留白），放不下的页在右边滚动；各页最外层撑满、底下那一栏贴底
        let body_height = px(SETTINGS_BODY_HEIGHT).min(window.viewport_size().height - px(96.));
        let panel = match self.tab {
            Tab::Font => self.font_panel(window, cx),
            Tab::Appearance => self.appearance_panel(cx),
            Tab::Shortcuts => self.shortcuts_panel(window, cx),
            Tab::Integration => self.integration_panel(cx),
            Tab::Groups => self.groups_panel(window, cx),
            Tab::About => self.about_panel(cx),
        };
        let body = div()
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    if this.family_open {
                        this.family_open = false;
                        cx.notify();
                    } else {
                        this.close(cx);
                    }
                    cx.stop_propagation();
                }
            }))
            .child(
                div()
                    .py(px(10.))
                    .pl_5()
                    .pr_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme::color(ui::BORDER))
                    .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(tr!("设置")))
                    .child(kit::icon_button("settings-close", Variant::Ghost, Icon::X, tr!("关闭")).w(px(32.)).h(px(32.)).on_click(cx.listener(|this, _, _, cx| this.close(cx)))),
            )
            .child(
                div()
                    .flex()
                    .h(body_height)
                    .child(
                        div()
                            .w(px(144.))
                            .flex_shrink_0()
                            .p_2()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .bg(theme::color(ui::SHELL))
                            .rounded_bl(px(15.))
                            .border_r_1()
                            .border_color(theme::color(ui::BORDER))
                            .child(tab_button("settings-tab-font", Tab::Font, Icon::Type, tr!("终端"), self.tab == Tab::Font, cx))
                            .child(tab_button("settings-tab-appearance", Tab::Appearance, Icon::Moon, tr!("外观"), self.tab == Tab::Appearance, cx))
                            .child(tab_button("settings-tab-shortcuts", Tab::Shortcuts, Icon::Keyboard, tr!("快捷键"), self.tab == Tab::Shortcuts, cx))
                            .child(tab_button("settings-tab-integration", Tab::Integration, Icon::SquareTerminal, tr!("集成"), self.tab == Tab::Integration, cx))
                            .child(tab_button("settings-tab-groups", Tab::Groups, Icon::Folder, tr!("分组管理"), self.tab == Tab::Groups, cx))
                            .child(tab_button("settings-tab-about", Tab::About, Icon::Info, tr!("关于"), self.tab == Tab::About, cx)),
                    )
                    // 窗口矮（最小 600）时放不下：右边这块自己滚动，标题栏和保存按钮不会被挤出窗口
                    .child(
                        div()
                            .id("settings-panel")
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .overflow_y_scroll()
                            .p_5()
                            .child(panel),
                    ),
            )
            .focus_trap("settings-trap", &self.focus);
        kit::modal("settings-dialog", 768., body)
    }
}

impl SettingsDialog {
    fn font_panel(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let current = settings::get(cx).clone();
        let selected = self.presets.iter().find(|p| p.family == current.font_family && !self.custom_mode).map(Preset::label).unwrap_or_else(|| tr!("自定义…").into());
        let family_list = self.family_open.then(|| {
            let mut rows: Vec<AnyElement> = Vec::new();
            for (icons, group) in [(true, tr!("图标字体（Nerd Font）")), (false, tr!("等宽字体"))] {
                rows.push(div().px_2().pt_2().pb_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme::color(ui::MUTED_FOREGROUND)).child(group).into_any_element());
                for (i, preset) in self.presets.iter().enumerate().filter(|(_, p)| p.icons == icons) {
                    let family = preset.family.clone();
                    let active = !self.custom_mode && preset.family == current.font_family;
                    rows.push(
                        div()
                            .id(("font-preset", i))
                            .role(Role::ListBoxOption)
                            .aria_label(preset.label())
                            .px_2()
                            .py(px(6.))
                            .flex()
                            .items_center()
                            .gap_2()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .hover(|s| s.bg(theme::color(ui::ACCENT)))
                            .child(div().w(px(14.)).when(active, |d| d.child(kit::icon_sized(Icon::Check, 14.))))
                            .child(preset.label())
                            .on_click(cx.listener(move |this, _, window, cx| this.pick_family(Some(family.clone()), window, cx)))
                            .into_any_element(),
                    );
                }
            }
            rows.push(div().px_2().pt_2().pb_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme::color(ui::MUTED_FOREGROUND)).child(tr!("其他")).into_any_element());
            rows.push(
                div()
                    .id("font-custom")
                    .role(Role::ListBoxOption)
                    .px_2()
                    .py(px(6.))
                    .flex()
                    .gap_2()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::color(ui::ACCENT)))
                    .child(div().w(px(14.)).when(self.custom_mode, |d| d.child(kit::icon_sized(Icon::Check, 14.))))
                    .child(tr!("自定义…"))
                    .on_click(cx.listener(|this, _, window, cx| this.pick_family(None, window, cx)))
                    .into_any_element(),
            );
            Self::font_list(rows)
        });
        let palette = current.terminal_theme();
        let preview_line = |text: SharedString, color: Rgb| div().text_color(term::hsla(color)).child(text);
        div()
            .flex()
            .flex_col()
            .gap_4()
            .flex_grow(1.)
            .flex_shrink_0()
            .child(
                div()
                    .relative()
                    .flex()
                    .gap_4()
                    .child(
                        div().w(px(112.)).flex().flex_col().gap_2().child(kit::field_label(tr!("字号"))).child(
                            div()
                                .h(px(40.))
                                .flex()
                                .items_center()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(theme::color(ui::BORDER))
                                .overflow_hidden()
                                .child(kit::button("size-down", Variant::Ghost).w(px(32.)).h_full().px_0().rounded_none().aria_label(tr!("减小")).child("−").on_click(cx.listener(|this, _, _, cx| this.step_size(-1., cx))))
                                .child(div().flex_1().text_center().child(format!("{}", current.font_size as i32)))
                                .child(kit::button("size-up", Variant::Ghost).w(px(32.)).h_full().px_0().rounded_none().aria_label(tr!("增大")).child("+").on_click(cx.listener(|this, _, _, cx| this.step_size(1., cx)))),
                        ),
                    )
                    .child(
                        div().flex_1().min_w_0().flex().flex_col().gap_2().child(kit::field_label(tr!("字体"))).child(
                            div()
                                .id("font-family")
                                .role(Role::ComboBox)
                                .aria_label(tr!("字体"))
                                .min_h(px(40.))
                                .px_3()
                                .py(px(8.))
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap_2()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(theme::color(if self.family_open { ui::RING } else { ui::BORDER }))
                                .cursor_pointer()
                                .child(div().min_w_0().child(selected))
                                .child(kit::icon_sized(Icon::ChevronDown, 14.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.family_open = !this.family_open;
                                    cx.notify();
                                })),
                        ),
                    )
                    // 延后到最上层画：下拉列表按顺序先画，会被后面的预览卡片、保存按钮压住
                    .when_some(family_list, |d, list| d.child(deferred(list).with_priority(1))),
            )
            .when(self.custom_mode, |d| {
                d.child(div().flex().flex_col().gap_2().child(kit::field_label(tr!("自定义字体"))).child(kit::text_field(&self.custom, false).h(px(40.))))
            })
            .child(
                div()
                    // 预览只留四行、行距收紧：这一页按固定高度排，预览随字号长高，大字号时会把底下的开关挤出去、整页出滚动条
                    .px_4()
                    .py(px(10.))
                    .rounded(px(12.))
                    .bg(term::hsla(palette.background))
                    .shadow_md()
                    .font_family(current.font_family.clone())
                    .text_size(px(current.font_size))
                    .line_height(px(current.font_size * 1.4))
                    .child(preview_line("user@host:~$ ls -la /etc".into(), palette.foreground))
                    .child(preview_line("The quick brown fox 0123456789 → ✓".into(), palette.foreground))
                    .child(preview_line("Emoji: 😀 😃 🚀 🐱 ❤️ 🌈 🍎 ✅ ⚡ 中文".into(), palette.foreground))
                    .child(preview_line(format!("{} \u{e0b0} \u{f07b} \u{f015} \u{f120} \u{e0a0} \u{f09b} \u{f135}", tr!("Nerd Font 图标:")).into(), palette.foreground)),
            )
            .child(div().flex().flex_col().gap_2().child(kit::field_label(tr!("配色"))).child(self.theme_cards(palette, cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(self.toggle_row("copy-on-select", tr!("选中即复制"), tr!("拖选文字后自动复制到剪贴板"), current.copy_on_select, |s| &mut s.copy_on_select, cx))
                    .child(self.toggle_row("right-click-paste", tr!("右键粘贴"), tr!("在终端里点右键直接粘贴（程序接收鼠标时除外）"), current.right_click_paste, |s| &mut s.right_click_paste, cx))
                    .child(self.toggle_row(
                        "open-terminal-on-launch",
                        tr!("打开时新建本机终端"),
                        tr!("打开 SSHL 时没有标签就先开一个本机终端"),
                        current.open_terminal_on_launch,
                        |s| &mut s.open_terminal_on_launch,
                        cx,
                    )),
            )
            .child(
                div()
                    .pt_3()
                    .mt_auto()
                    .flex()
                    .justify_between()
                    .border_t_1()
                    .border_color(theme::color(ui::BORDER))
                    .child(kit::labeled_button("settings-reset", Variant::Outline, None, tr!("还原默认")).on_click(cx.listener(|this, _, _, cx| this.reset_font(cx))))
                    .child(kit::labeled_button("settings-save", Variant::Primary, None, tr!("保存")).on_click(cx.listener(|this, _, _, cx| this.save_font(cx)))),
            )
            .into_any_element()
    }

    /// 字体下拉列表的卡片，在字号、字体两栏下面展开。字色自己设：列表经 `deferred` 画，paint 时不带对话框的字色，
    /// 当前字体前的 ✓ 不传颜色、paint 时才取，会画成默认的黑色。
    fn font_list(rows: impl IntoIterator<Item = impl IntoElement>) -> gpui::Stateful<gpui::Div> {
        div()
            .id("font-list")
            .absolute()
            .top(px(64.))
            .left_0()
            .right_0()
            .max_h(px(260.))
            .overflow_y_scroll()
            .p_1()
            .rounded(px(10.))
            .border_1()
            .border_color(theme::color(ui::BORDER))
            .bg(theme::color(ui::CARD))
            .shadow_lg()
            .text_sm()
            .text_color(theme::color(ui::FOREGROUND))
            .occlude()
            .children(rows)
    }

    /// 配色：每套一张小卡片，主题的底色上用它的前景和两个 ANSI 色写一行提示符 + 命令，下面是名字；
    /// 选中的描主色蓝边。点了先预览（所有终端跟着换），保存才写盘。
    fn theme_cards(&self, current: &'static Theme, cx: &mut Context<Self>) -> impl IntoElement {
        // 目录蓝（4 号）、提示符绿（2 号）、命令是前景色
        const SAMPLE: &str = "~/app $ ls -la";
        let cards = term::THEMES.iter().enumerate().map(|(i, t)| {
            let active = t.id == current.id;
            let id = t.id;
            let color = |c: Rgb| HighlightStyle { color: Some(term::hsla(c)), ..Default::default() };
            let sample = StyledText::new(SAMPLE).with_highlights([(0..5, color(t.ansi[4])), (6..7, color(t.ansi[2]))]);
            div()
                .id(("terminal-theme", i))
                .role(Role::RadioButton)
                .aria_label(t.name)
                .aria_toggled(if active { Toggled::True } else { Toggled::False })
                .min_w_0()
                .px(px(8.))
                .py(px(4.))
                .rounded(px(8.))
                .border_2()
                .border_color(theme::color(if active { ui::PRIMARY } else { ui::BORDER }))
                .when(!active, |card| card.hover(|s| s.border_color(theme::color(ui::RING))))
                .bg(term::hsla(t.background))
                .text_color(term::hsla(t.foreground))
                .line_height(px(16.))
                .cursor_pointer()
                .child(div().font_family(DEFAULT_FONT_FAMILY).text_size(px(11.)).child(sample))
                .child(div().text_xs().child(t.name))
                .on_click(cx.listener(move |this, _, _, cx| this.pick_theme(id, cx)))
        });
        div().id("terminal-themes").role(Role::RadioGroup).aria_label(tr!("配色")).grid().grid_cols(4).gap(px(6.)).children(cards)
    }

    /// 「集成」页：从 SSHL 外面开终端的两个入口（`launchers`），访达工具栏按钮和命令行 sshl，都是一键装上、一键去掉，不用保存。
    /// 每项一行：名字 + ⓘ（说明在悬停提示里，用户：「不要写这么多字」）、右边是按钮。开发版（`cargo run`，没打包）没有这两样，只说一句；
    /// 系统隔离出来的临时副本（`launchers::translocated`，从「下载」里直接打开的）装了也是指向一个下次就没了的路径，同样不给装，说先移到「应用程序」。
    fn integration_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let button = launchers::finder_button();
        let script = launchers::cli_script();
        if button.is_none() && script.is_none() {
            let note = match launchers::bundle() {
                Some(app) if launchers::translocated(&app) => tr!("SSHL 现在在系统给的临时位置运行：先把它移到「应用程序」文件夹，再打开它"),
                _ => tr!("开发版没有打包，这两样只在装好的 SSHL 里有"),
            };
            return div().text_sm().text_color(theme::color(ui::MUTED_FOREGROUND)).child(note).into_any_element();
        }
        let status = self.launchers;
        let row = |id: &'static str, title: &'static str, tip: &'static str, installed: Option<bool>, done: &'static str, install: AnyElement, remove: AnyElement| {
            let tip = SharedString::from(tip);
            let action = match installed {
                Some(true) => div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().text_sm().text_color(theme::color(ui::MUTED_FOREGROUND)).child(done))
                    .child(remove)
                    .into_any_element(),
                Some(false) => install,
                None => div().into_any_element(),
            };
            div()
                .min_h(px(36.))
                .flex()
                .items_center()
                .justify_between()
                .gap_4()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(kit::field_label(title))
                        .child(
                            div()
                                .id((id, 0usize))
                                .text_color(theme::color(ui::MUTED_FOREGROUND))
                                .child(kit::icon_sized(Icon::Info, 14.))
                                .tooltip(move |window, cx| kit::tooltip(tip.clone(), window, cx)),
                        ),
                )
                .child(action)
        };
        let busy = self.launcher_busy;
        let finder = button.map(|button| {
            let add = button.clone();
            row(
                "finder-toolbar",
                tr!("访达工具栏按钮"),
                tr!("点工具栏上的「>_」按钮，就在访达当前的目录开一个本机终端。添加、移除时访达会重新打开一次。"),
                status.and_then(|s| s.finder),
                tr!("已添加"),
                kit::labeled_button("finder-toolbar-add", Variant::Outline, None, tr!("添加"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let button = add.clone();
                        this.launcher_job(move || launchers::add_to_finder(&button).map(|_| true), tr!("添加到访达工具栏失败"), window, cx)
                    }))
                    .into_any_element(),
                kit::labeled_button("finder-toolbar-remove", Variant::DestructiveGhost, None, tr!("移除"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let button = button.clone();
                        this.launcher_job(move || launchers::remove_from_finder(&button).map(|_| true), tr!("从访达工具栏移除失败"), window, cx)
                    }))
                    .into_any_element(),
            )
        });
        let cli = script.map(|script| {
            row(
                "cli",
                tr!("命令行"),
                tr!("在终端里敲 sshl 目录，就在 SSHL 里从那个目录开一个本机终端；不写目录就是当前目录。装在 /usr/local/bin/sshl。"),
                status.and_then(|s| s.cli),
                tr!("已安装"),
                kit::labeled_button("cli-install", Variant::Outline, None, tr!("安装"))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let script = script.clone();
                        this.launcher_job(move || launchers::install_cli(&script), tr!("安装命令行失败"), window, cx)
                    }))
                    .into_any_element(),
                kit::labeled_button("cli-remove", Variant::DestructiveGhost, None, tr!("移除"))
                    .on_click(cx.listener(|this, _, window, cx| this.launcher_job(launchers::remove_cli, tr!("移除命令行失败"), window, cx)))
                    .into_any_element(),
            )
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .flex_grow(1.)
            .flex_shrink_0()
            .when(busy, |d| d.opacity(0.6))
            .children(finder)
            .children(cli)
            .into_any_element()
    }

    /// 读一次「集成」页两个入口的状态（起 osascript 读访达配置，放在后台）。
    fn refresh_launchers(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let status = cx.background_spawn(async { launchers::Status::read() }).await;
            let _ = this.update(cx, |this, cx| {
                this.launchers = Some(status);
                cx.notify();
            });
        })
        .detach();
    }

    /// 「集成」页的装上 / 去掉：可能弹系统的管理员授权框、要重启访达，在后台线程上做，做完重读状态（按钮跟着换）。
    /// `job` 返回 Ok(false) = 授权框点了取消，不算失败。
    fn launcher_job(&mut self, job: impl FnOnce() -> Result<bool, String> + Send + 'static, failure: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        if self.launcher_busy {
            return;
        }
        self.launcher_busy = true;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let (result, status) = cx.background_spawn(async move { (job(), launchers::Status::read()) }).await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.launcher_busy = false;
                this.launchers = Some(status);
                if let Err(error) = result {
                    prompts::alert_later(window, cx, Options::new(failure).message(error));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// 一行开关：勾选框 + 名称 + 灰色说明。和字体一样先预览，保存才写盘。
    fn toggle_row(
        &self,
        id: &'static str,
        label: &'static str,
        hint: &'static str,
        checked: bool,
        field: fn(&mut Settings) -> &mut bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .role(Role::CheckBox)
            .aria_label(label)
            .child(kit::checkbox((id, 0usize), checked).flex_shrink_0())
            .child(div().flex_shrink_0().text_sm().child(label))
            .child(div().min_w_0().text_xs().text_color(theme::color(ui::MUTED_FOREGROUND)).child(hint))
            .on_click(cx.listener(move |_, _, _, cx| {
                settings::preview(cx, |s| {
                    let value = field(s);
                    *value = !*value;
                });
                cx.notify();
            }))
    }

    /// 界面外观：点了立刻换（预览），保存才记住；和「终端」页共用一套保存 / 不保存还原。
    fn appearance_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let current = settings::get(cx).appearance;
        let language = settings::get(cx).language;
        let connection_icons = settings::get(cx).connection_icons;
        let compact_title_bar = settings::get(cx).compact_title_bar;
        let entity = cx.entity();
        let language_entity = entity.clone();
        let icons_entity = entity.clone();
        let icon_options = [
            (ConnectionIcons::System, None, SharedString::from(tr!("服务器的系统"))),
            (ConnectionIcons::Generic, None, tr!("通用图标").into()),
        ];
        // 语言名用它自己的文字写，不跟着界面语言变：换错了也认得出哪个是自己的
        let languages = [(Language::System, None, SharedString::from(tr!("跟随系统"))), (Language::Zh, None, "简体中文".into()), (Language::En, None, "English".into())];
        let options = [
            (Appearance::System, None, SharedString::from(tr!("跟随系统"))),
            (Appearance::Light, None, tr!("浅色").into()),
            (Appearance::Dark, None, tr!("深色").into()),
        ];
        div()
            .flex()
            .flex_col()
            .gap_4()
            .flex_grow(1.)
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(kit::field_label(tr!("界面外观")))
                    .child(div().w(px(300.)).child(kit::segmented("appearance", &options, current, move |value, _, cx| {
                        settings::preview(cx, |s| s.appearance = value);
                        entity.update(cx, |_, cx| cx.notify());
                    })))
                    .child(div().text_xs().text_color(theme::color(ui::MUTED_FOREGROUND)).child(tr!("终端里的颜色不跟着变，在「终端」页的配色里选"))),
            )
            .child(div().flex().flex_col().gap_2().child(kit::field_label(tr!("语言"))).child(div().w(px(300.)).child(kit::segmented(
                "language",
                &languages,
                language,
                move |value, _, cx| {
                    settings::preview(cx, |s| s.language = value);
                    language_entity.update(cx, |_, cx| cx.notify());
                },
            ))))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(kit::field_label(tr!("连接图标")))
                    .child(div().w(px(300.)).child(kit::segmented("connection-icons", &icon_options, connection_icons, move |value, _, cx| {
                        settings::preview(cx, |s| s.connection_icons = value);
                        icons_entity.update(cx, |_, cx| cx.notify());
                    })))
                    .child(div().text_xs().text_color(theme::color(ui::MUTED_FOREGROUND)).child(tr!("连上时认出服务器的系统（Ubuntu、Debian…），画它的标志"))),
            )
            .child(div().flex().flex_col().gap_2().child(kit::field_label(tr!("标题栏"))).child(self.toggle_row(
                "compact-title-bar",
                tr!("紧凑（同 Ghostty）"),
                tr!("侧栏收起时，标签和按钮缩成和红绿灯同一行的细条，在终端上时用终端的底色"),
                compact_title_bar,
                |s| &mut s.compact_title_bar,
                cx,
            )))
            .child(
                div()
                    .pt_3()
                    .mt_auto()
                    .flex()
                    .justify_end()
                    .border_t_1()
                    .border_color(theme::color(ui::BORDER))
                    .child(kit::labeled_button("appearance-save", Variant::Primary, None, tr!("保存")).on_click(cx.listener(|this, _, _, cx| this.save_font(cx)))),
            )
            .into_any_element()
    }

    /// 关于：用 SSHL 自己的设计语言（用户：照搬 termlet「有点抄」，学 macOS 系统设置也不对——「不是 Swift 原生」）。
    /// 主体是一张和系统页指标卡一样的卡片：三段同色浅底，各一个圆形图标位、小标题、大号的值、一行能点的小字——
    /// 版本（复制版本信息）、更新（状态跟着检查结果换颜色，检查更新 / 前往下载）、数据目录（在访达中打开）。
    /// 上面图标、名字、一句介绍；下面打开时检查的开关、一排链接，最底下版权和特别感谢 Voilà Pro（小图标一行字，不放横幅）。
    /// 开关点了就生效、马上写盘（只写这一项，见 `toggle_auto_check`）。
    fn about_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let auto_check = settings::get(cx).auto_check_updates;
        let version = update::current_version();
        let muted = theme::color(ui::MUTED_FOREGROUND);
        let dark = usize::from(theme::is_dark());
        // 分节小标题加粗（画布改法 C；用户：「理论上这里要加粗」）
        let section_title = |text: &'static str| div().text_sm().font_weight(FontWeight::SEMIBOLD).child(text);
        // 同系统页指标卡的一段（小得多：用户嫌「卡片过于大了」）。有动作的整段都能点（悬停底色加深），
        // 最下面一行小字带图标说点了做什么
        let segment = |id: &'static str, color: ui::Token, icon: Icon, title: SharedString, value: SharedString, action: Option<(Icon, SharedString)>| {
            let hover = theme::alpha(color, SEGMENT_TINT[dark] + SEGMENT_HOVER);
            div()
                .id(id)
                .flex_1()
                .min_w(px(150.))
                .flex()
                .items_center()
                .gap(px(10.))
                .px_3()
                .py(px(9.))
                .rounded(px(8.))
                .bg(theme::alpha(color, SEGMENT_TINT[dark]))
                .when_some(action.as_ref(), |d, (_, label)| d.role(Role::Button).aria_label(label.clone()).cursor_pointer().hover(move |s| s.bg(hover)))
                .child(
                    div()
                        .size(px(ABOUT_GAUGE))
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(theme::alpha(color, RING_TRACK[dark]))
                        .text_color(theme::color(readable(color)))
                        .child(kit::icon_sized(icon, 13.)),
                )
                // 两行（用户：上面三张「卡片有点儿过于大了」，原来小标题、值、动作三行）：小标题和值一行，动作一行
                .child(
                    div()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(6.))
                                .child(div().text_xs().text_color(muted).whitespace_nowrap().child(title))
                                .child(div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).whitespace_nowrap().child(value)),
                        )
                        .when_some(action, |d, (glyph, label)| {
                            d.child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::color(readable(color)))
                                    .child(kit::icon_sized(glyph, 12.))
                                    .child(label),
                            )
                        }),
                )
        };

        let header = div()
            .flex()
            .items_center()
            .gap_4()
            .child(img(if theme::is_dark() { ABOUT_ICON_DARK } else { ABOUT_ICON }).size(px(ABOUT_ICON_SIZE)).flex_shrink_0())
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child("SSHL"))
                    .child(div().text_sm().text_color(muted).child(tr!("用 Rust 写的 SSH 客户端：终端、文件管理、系统监控"))),
            );

        let copy_label = if self.version_copied { tr!("已复制") } else { tr!("复制版本信息") };
        // 三段的颜色取系统页指标卡那几种里色相离得最远的（用户：「三个颜色都太靠近了」「根据我们之前的配色风格来」）：
        // 版本蓝、数据目录紫，更新跟着状态（已是最新绿、有新版橙、失败红，还没检查 / 检查中是中性灰，不和另两段撞色）
        let version_segment = segment(
            "about-version",
            ui::PRIMARY,
            Icon::Info,
            tr!("版本").into(),
            version.clone().into(),
            Some((if self.version_copied { Icon::Check } else { Icon::Copy }, copy_label.into())),
        )
        .on_click(cx.listener(|this, _, _, cx| this.copy_version_info(cx)));
        let check = cx.listener(|_, _, window, cx| {
            update::check_now(window, cx, update::Report::Inline);
            cx.notify();
        });
        let update_segment = match (update::is_checking(cx), update::last_outcome(cx)) {
            (true, _) => segment("about-update", ui::MUTED_FOREGROUND, Icon::RefreshCw, tr!("更新").into(), tr!("检查中…").into(), None),
            (false, Some(update::Outcome::Newer(release))) if update::is_installing(cx) => {
                segment("about-update", ui::WARNING, Icon::Download, tr!("更新").into(), release.tag.clone().into(), Some((Icon::RefreshCw, tr!("更新中…").into())))
            }
            (false, None) => segment(
                "about-update",
                ui::MUTED_FOREGROUND,
                Icon::RefreshCw,
                tr!("更新").into(),
                tr!("还没检查").into(),
                Some((Icon::RefreshCw, tr!("检查更新").into())),
            )
            .on_click(check),
            (false, Some(update::Outcome::UpToDate)) => segment(
                "about-update",
                ui::SUCCESS,
                Icon::Check,
                tr!("更新").into(),
                tr!("已是最新").into(),
                Some((Icon::RefreshCw, tr!("再检查一次").into())),
            )
            .on_click(check),
            // 能自己更新就「更新并重启」（开着标签时先问，同提示框，见 update::install_asking），不能就去发布页
            (false, Some(update::Outcome::Newer(release))) => {
                let label = if update::can_install(&release) { tr!("更新并重启") } else { tr!("前往下载") };
                segment("about-update", ui::WARNING, Icon::Download, tr!("更新").into(), release.tag.clone().into(), Some((Icon::Download, label.into())))
                    .on_click(move |_, window, cx| update::install_asking(release.clone(), window, cx))
            }
            (false, Some(update::Outcome::Failed(error))) => segment(
                "about-update",
                ui::DESTRUCTIVE,
                Icon::RefreshCw,
                tr!("更新").into(),
                tr!("检查失败").into(),
                Some((Icon::RefreshCw, tr!("重试").into())),
            )
            .on_click(check)
            .tooltip(move |window, cx| kit::tooltip(error.clone().into(), window, cx)),
        };
        let data_dir = settings::data_dir();
        let shown_dir = data_dir.as_ref().map(|dir| home_relative(dir)).unwrap_or_default();
        let data_segment = segment(
            "about-data",
            ui::VIOLET,
            Icon::HardDrive,
            tr!("数据目录").into(),
            shown_dir.into(),
            Some((Icon::FolderOpen, tr!("在访达中打开").into())),
        )
        .on_click(move |_, _, cx| {
            if let Some(dir) = &data_dir {
                cx.open_with_system(dir);
            }
        });
        // 三段直接并排，不套外框（画布改法 C：框套框太杂）
        let card = div()
            .flex()
            .flex_wrap()
            .gap_2()
            .child(version_segment)
            .child(update_segment)
            .child(data_segment);

        let auto = div()
            .id("auto-check-updates")
            .flex()
            .items_center()
            .gap_2()
            .cursor_pointer()
            .role(Role::CheckBox)
            .aria_label(tr!("打开 SSHL 时检查更新"))
            .child(kit::checkbox(("auto-check-updates", 0usize), auto_check).flex_shrink_0())
            .child(div().text_sm().child(tr!("打开 SSHL 时检查更新")))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_auto_check(cx)));

        // 用到的开源项目：说明 SSHL 建在什么上面（用户：「我们是 Rust 写的」），也是给它们的署名；三列两行，点了开项目主页
        let projects = [
            ("GPUI", tr!("界面框架（来自 Zed）"), "https://github.com/zed-industries/zed/tree/main/crates/gpui"),
            ("libghostty-vt", tr!("终端模拟（Ghostty 内核）"), "https://github.com/ghostty-org/ghostty"),
            ("russh", tr!("SSH 和 SFTP"), "https://github.com/Eugeny/russh"),
            ("JetBrains Mono", tr!("终端字体"), "https://www.jetbrains.com/lp/mono/"),
            ("Lucide", tr!("线条图标"), "https://lucide.dev"),
            ("Simple Icons", tr!("软件和系统的标志"), "https://simpleicons.org"),
        ];
        let project = |index: usize, (name, purpose, url): (&'static str, &'static str, &'static str)| {
            div()
                .id(("about-project", index))
                .role(Role::Link)
                .aria_label(name)
                .flex_1()
                .min_w_0()
                .px_3()
                .py_2()
                .rounded(px(8.))
                .bg(theme::color(ui::MUTED))
                .cursor_pointer()
                .hover(|s| s.bg(theme::color(ui::SECONDARY)))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(px(13.)).font_weight(FontWeight::MEDIUM).child(name))
                .child(div().text_xs().text_color(muted).child(purpose))
                .on_click(move |_, _, cx| cx.open_url(url))
        };
        let mut projects = projects.into_iter().enumerate();
        let mut project_row = || div().flex().gap_2().children(projects.by_ref().take(3).map(|(index, item)| project(index, item)));
        let built_with = div()
            .flex()
            .flex_col()
            .gap(px(10.))
            .child(section_title(tr!("用到的开源项目")))
            .child(div().flex().flex_col().gap_2().child(project_row()).child(project_row()));

        let link = |id: &'static str, icon: Icon, label: SharedString, url: &'static str| {
            div()
                .id(id)
                .role(Role::Link)
                .aria_label(label.clone())
                .flex()
                .items_center()
                .gap(px(6.))
                .cursor_pointer()
                .hover(|s| s.text_color(theme::color(ui::FOREGROUND)))
                .child(kit::icon_sized(icon, 14.))
                .child(label)
                .on_click(move |_, _, cx| cx.open_url(url))
        };
        // 链接和版权一行：左边链接、右边版权，上面一条分隔线（画布改法 C）
        let links = div()
            .pt_3()
            .border_t_1()
            .border_color(theme::color(ui::BORDER))
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(18.))
            .gap_y_2()
            .text_size(px(13.))
            .text_color(muted)
            .child(link("about-source", Icon::CodeXml, tr!("源代码").into(), REPOSITORY))
            .child(link("about-releases", Icon::FileText, tr!("更新日志").into(), RELEASES))
            .child(link("about-issues", Icon::MessageSquare, tr!("反馈问题").into(), ISSUES))
            .child(link("about-license", Icon::Scale, tr!("许可证（GPL-3.0）").into(), LICENSE))
            .child(div().ml_auto().text_xs().child(tr!("版权所有 © 2026 qfdk")));

        // 特别感谢 Voilà Pro：标题 + 它的横幅，放在正文里（用户：从右下角挪进来，「这样的话就显得充满了」；不写介绍文字）
        let (banner_width, banner_height) = VOILA_BANNER_SIZE;
        // 和「用到的开源项目」一样成一节、左对齐（画布改法 C：居中的一行飘在中间，和整页的左边线对不齐）
        let thanks = div()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(10.))
            .child(section_title(tr!("特别感谢 Voilà Pro")))
            .child(
                div()
                    .id("about-thanks")
                    .role(Role::Link)
                    .aria_label("Voilà Pro")
                    .w(px(banner_width))
                    .h(px(banner_height))
                    .cursor_pointer()
                    .child(img(VOILA_BANNER).w(px(banner_width)).h(px(banner_height)).rounded(px(8.)))
                    .on_click(|_, _, cx| cx.open_url(THANKS)),
            );

        // 撑满固定的高度，链接和版权贴底；上下相邻的每两块之间一样宽，多出来的高度在这几处平分
        // （用户：开源项目「下面的空白有些大了」——原来全堆在那一处；复选框「上下间距要一样」）。
        // 最小 12pt：窗口高度不动（用户：「不要调整窗口高度了，减小内部间距」），整页在固定高度里放得下、不滚动
        let gap = || div().flex_grow(1.).min_h(px(12.));
        div()
            .flex_grow(1.)
            .flex_shrink_0()
            .pt_1()
            .pb_2()
            .flex()
            .flex_col()
            .child(header)
            .child(gap())
            .child(card)
            .child(gap())
            .child(auto)
            .child(gap())
            .child(built_with)
            .child(gap())
            .child(thanks)
            .child(gap())
            .child(links)
            .into_any_element()
    }

    /// 「复制版本信息」：版本、系统版本、芯片架构一行进剪贴板，按钮写一会儿「已复制」。
    fn copy_version_info(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(update::version_info()));
        self.version_copied = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(1500)).await;
            let _ = this.update(cx, |this, cx| {
                this.version_copied = false;
                cx.notify();
            });
        })
        .detach();
    }

    /// 「关于」页的「打开 SSHL 时检查更新」：点了就生效、马上写盘（`settings::update` 只写这一项，别的页预览着没保存的不跟着写）。
    /// 也记进打开时的设置（`snapshot`）：关掉对话框时不再把它还原回去。
    fn toggle_auto_check(&mut self, cx: &mut Context<Self>) {
        let on = !settings::get(cx).auto_check_updates;
        settings::update(cx, |s| s.auto_check_updates = on);
        self.snapshot.auto_check_updates = on;
        cx.notify();
    }

    /// 快捷键：按分组列出能改的命令。点格子再按新的组合键（录的是这个键盘布局下实际按出来的键）；
    /// 改过的那一行多一个「恢复默认」。和「终端」「外观」页一样先预览，点保存才写盘。
    /// 列表很长：自己滚动，底下的「还原默认 / 保存」一直看得见（同「分组管理」页）。
    fn shortcuts_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let changed: HashSet<&str> = settings::get(cx).key_bindings.keys().filter_map(|id| keymap::find(id)).map(|c| c.id).collect();
        let active = keymap::active(cx).clone();
        let sections: Vec<AnyElement> = Group::ALL
            .into_iter()
            .map(|group| {
                let rows: Vec<AnyElement> = COMMANDS
                    .iter()
                    .enumerate()
                    .filter(|(_, command)| command.group == group)
                    .map(|(index, command)| self.shortcut_row(index, command, active.get(command.id).map_or(&[][..], Vec::as_slice), changed.contains(command.id), cx))
                    .collect();
                div()
                    .flex()
                    .flex_col()
                    .child(div().pb_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme::color(ui::MUTED_FOREGROUND)).child(group.label()))
                    .children(rows)
                    .into_any_element()
            })
            .collect();
        // 对话框最高是窗口高减 96（见 render），再除去标题栏、说明、底栏和内边距
        let list_height = (window.viewport_size().height - px(250.)).clamp(px(240.), px(440.));
        div()
            .flex()
            .flex_col()
            .gap_4()
            .flex_grow(1.)
            .flex_shrink_0()
            .child(div().text_xs().text_color(theme::color(ui::MUTED_FOREGROUND)).child(tr!("点快捷键后按新的组合键：Esc 取消，⌫ 去掉")))
            .child(div().id("shortcut-list").max_h(list_height).overflow_y_scroll().pr_2().flex().flex_col().gap_4().children(sections))
            .child(
                div()
                    .pt_3()
                    .mt_auto()
                    .flex()
                    .justify_between()
                    .border_t_1()
                    .border_color(theme::color(ui::BORDER))
                    .child(kit::labeled_button("shortcuts-reset", Variant::Outline, None, tr!("还原默认")).on_click(cx.listener(|this, _, _, cx| this.reset_shortcuts(cx))))
                    .child(kit::labeled_button("shortcuts-save", Variant::Primary, None, tr!("保存")).on_click(cx.listener(|this, _, _, cx| this.save_font(cx)))),
            )
            .into_any_element()
    }

    fn shortcut_row(&self, index: usize, command: &'static Command, keys: &[String], changed: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = command.id;
        let label = command.label();
        let recording = self.recording == Some(id);
        let text: SharedString = if recording {
            if self.record_hint { tr!("要带 ⌘、⌃ 或 ⌥").into() } else { tr!("按下新的快捷键…").into() }
        } else if keys.is_empty() {
            tr!("无").into()
        } else {
            keys.iter().map(|keys| keymap::display(keys)).collect::<Vec<_>>().join("  ").into()
        };
        let muted = recording || keys.is_empty();
        div()
            .min_h(px(34.))
            .flex()
            .items_center()
            .gap_2()
            .child(div().flex_1().min_w_0().text_sm().child(label.clone()))
            .when(changed && !recording, |row| {
                row.child(
                    kit::mini_button(("shortcut-reset", index), Icon::RotateCcw, tr!("恢复默认"), ui::MUTED_FOREGROUND)
                        .on_click(cx.listener(move |this, _, window, cx| this.reset_command(command, window, cx))),
                )
            })
            .child(
                div()
                    .id(("shortcut", index))
                    .role(Role::Button)
                    .aria_label(tr!("{} 的快捷键", label))
                    .flex_shrink_0()
                    .min_w(px(132.))
                    .h(px(28.))
                    .px_2()
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme::color(if recording { ui::RING } else { ui::CONTROL_BORDER }))
                    .bg(theme::color(ui::CONTROL))
                    .text_sm()
                    .text_color(theme::color(if muted { ui::MUTED_FOREGROUND } else { ui::FOREGROUND }))
                    .cursor_pointer()
                    .when(!recording, |b| b.hover(|s| s.border_color(theme::color(ui::RING))))
                    .child(text)
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_recording(id, cx))),
            )
            .into_any_element()
    }

    fn groups_panel(&mut self, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let dirty = self.dirty();
        let refs: Vec<&StoredConnection> = self.connections.iter().collect();
        let ungrouped: Vec<StoredConnection> = groups::ungrouped(&refs).into_iter().cloned().collect();
        let mut sections: Vec<AnyElement> = vec![self.group_section(tr!("未分组"), "", ungrouped, None, cx)];
        let names = self.groups.clone();
        for name in names {
            let members: Vec<StoredConnection> = self.connections.iter().filter(|c| groups::normalize(&c.group) == name).cloned().collect();
            let rename = self.renames.iter().find(|(n, _)| *n == name).map(|(_, input)| input.clone());
            sections.push(self.group_section(&name.clone(), &name, members, rename, cx));
        }
        div()
            .flex()
            .flex_col()
            .gap_4()
            .flex_grow(1.)
            .flex_shrink_0()
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(div().flex_1().child(kit::text_field(&self.new_group, false)))
                    .child(kit::labeled_button("group-add", Variant::Primary, Some(Icon::Plus), tr!("添加分组")).on_click(cx.listener(|this, _, window, cx| this.add_group(window, cx)))),
            )
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(tr!("分组与机器")))
                    .child(div().text_xs().text_color(theme::color(ui::MUTED_FOREGROUND)).child(tr!("拖动机器归组，拖动把手排序分组"))),
            )
            .child(div().id("group-tree").max_h(px(300.)).overflow_y_scroll().flex().flex_col().gap_1().children(sections))
            .child(
                div()
                    .pt_3()
                    .mt_auto()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_t_1()
                    .border_color(theme::color(ui::BORDER))
                    .child(div().text_xs().text_color(theme::color(ui::MUTED_FOREGROUND)).when(dirty, |d| d.child(tr!("有未保存的改动"))))
                    .child(
                        kit::labeled_button("group-save", Variant::Primary, None, tr!("保存"))
                            .when(!dirty, |b| b.opacity(0.5).cursor_default())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                if this.dirty() {
                                    this.save_groups(window, cx);
                                }
                            })),
                    ),
            )
            .into_any_element()
    }

    fn group_section(&self, label: &str, group: &str, members: Vec<StoredConnection>, rename: Option<Entity<InputState>>, cx: &mut Context<Self>) -> AnyElement {
        let group = group.to_string();
        let is_named = !group.is_empty();
        // 默认全部折叠：整棵树就是一列分组，拖起来最好排；展开某个分组后才排它的机器
        let expanded = self.expanded.contains(&group) || !is_named;
        let into_here = self.drop == Some(GroupDrop::Into(group.clone()));
        let order_mark = match &self.drop {
            Some(GroupDrop::Order { target, side }) if *target == group => Some(*side),
            _ => None,
        };
        let count = members.len();
        let icons = settings::get(cx).connection_icons;
        let (toggle_group, drop_group, move_group, remove_group, drag_group) = (group.clone(), group.clone(), group.clone(), group.clone(), group.clone());
        let header = div()
            .id(SharedString::from(format!("tree-group-{label}")))
            .relative()
            .h(px(36.))
            .px_2()
            .flex()
            .items_center()
            .gap_1()
            .rounded(px(8.))
            .border_1()
            .border_color(theme::color(if into_here { ui::PRIMARY } else { ui::BORDER }))
            .bg(theme::color(if into_here { ui::ACCENT } else { ui::CARD }))
            .when_some(order_mark, |h, side| {
                h.child(
                    div()
                        .absolute()
                        .left(px(4.))
                        .right(px(4.))
                        .h(px(2.))
                        .rounded_full()
                        .bg(theme::color(ui::PRIMARY))
                        .map(|l| if side == Side::Before { l.top(px(-4.)) } else { l.bottom(px(-4.)) }),
                )
            })
            .when(is_named, |h| {
                h.child(
                    div()
                        .id(SharedString::from(format!("grip-{label}")))
                        .cursor_grab()
                        .text_color(theme::color(ui::MUTED_FOREGROUND))
                        .child(kit::icon_sized(Icon::GripVertical, 14.))
                        .on_drag(DraggedGroup { name: drag_group.clone() }, |dragged, _, _, cx| {
                            let name = dragged.name.clone();
                            cx.new(|_| DragPreview(name.into()))
                        }),
                )
                .child(
                    div()
                        .id(SharedString::from(format!("toggle-{label}")))
                        .cursor_pointer()
                        .child(kit::icon_sized(if expanded { Icon::ChevronDown } else { Icon::ChevronRight }, 14.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.expanded.remove(&toggle_group) {
                                this.expanded.insert(toggle_group.clone());
                            }
                            cx.notify();
                        })),
                )
            })
            .map(|h| match rename {
                Some(input) => h.child(div().flex_1().min_w_0().h(px(28.)).px_1().text_sm().child(gpui_base::input::Input::new(&input))),
                None => h.child(div().flex_1().px_1().text_sm().font_weight(FontWeight::MEDIUM).text_color(theme::color(ui::MUTED_FOREGROUND)).child(label.to_string())),
            })
            .child(div().text_xs().text_color(theme::color(ui::MUTED_FOREGROUND)).child(count.to_string()))
            .when(is_named, |h| {
                h.child(kit::mini_button(SharedString::from(format!("remove-{label}")), Icon::Trash, tr!("删除分组（机器移到未分组）"), ui::DESTRUCTIVE).on_click(cx.listener(move |this, _, window, cx| this.remove_group(&remove_group, window, cx))))
            })
            .on_drag_move::<DraggedMember>(cx.listener(move |this, event: &DragMoveEvent<DraggedMember>, _, cx| {
                if event.bounds.contains(&event.event.position) && this.drop != Some(GroupDrop::Into(drop_group.clone())) {
                    this.drop = Some(GroupDrop::Into(drop_group.clone()));
                    cx.notify();
                }
            }))
            .on_drag_move::<DraggedGroup>(cx.listener(move |this, event: &DragMoveEvent<DraggedGroup>, _, cx| {
                if !event.bounds.contains(&event.event.position) || !is_named || event.drag(cx).name == move_group {
                    return;
                }
                let side = if event.event.position.y < event.bounds.center().y { Side::Before } else { Side::After };
                let target = Some(GroupDrop::Order { target: move_group.clone(), side });
                if this.drop != target {
                    this.drop = target;
                    cx.notify();
                }
            }))
            .on_drop(cx.listener(|this, dragged: &DraggedMember, window, cx| this.apply_drop(Some(&dragged.id), None, window, cx)))
            .on_drop(cx.listener(|this, dragged: &DraggedGroup, window, cx| this.apply_drop(None, Some(&dragged.name), window, cx)));
        let member_rows: Vec<AnyElement> = if expanded {
            members
                .iter()
                .map(|m| {
                    let (id, item_group, drag_id) = (m.id.clone(), group.clone(), m.id.clone());
                    let mark = match &self.drop {
                        Some(GroupDrop::Beside { item, side, .. }) if *item == m.id => Some(*side),
                        _ => None,
                    };
                    let next_in_group: Option<String> = members.iter().skip_while(|o| o.id != m.id).nth(1).map(|o| o.id.clone());
                    let name: SharedString = m.name.clone().into();
                    div()
                        .id(SharedString::from(format!("tree-item-{}", m.id)))
                        .relative()
                        .ml_6()
                        .px_2()
                        .py(px(6.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .rounded(px(6.))
                        .cursor_grab()
                        .hover(|s| s.bg(theme::color(ui::MUTED)))
                        .text_sm()
                        .when_some(mark, |row, side| {
                            row.child(
                                div()
                                    .absolute()
                                    .left(px(4.))
                                    .right(px(4.))
                                    .h(px(2.))
                                    .rounded_full()
                                    .bg(theme::color(ui::PRIMARY))
                                    .map(|l| if side == Side::Before { l.top(px(-2.)) } else { l.bottom(px(-2.)) }),
                            )
                        })
                        .child(connection_icon(&m.os, icons, 14., &[ui::CARD, ui::MUTED]))
                        // 名字长了折行；地址短，整段一行写，不从中间断开
                        .child(div().min_w_0().child(name.clone()))
                        .child(div().flex_shrink_0().whitespace_nowrap().text_xs().text_color(theme::color(ui::MUTED_FOREGROUND)).child(format!("{}@{}", m.username, m.host)))
                        .on_drag(DraggedMember { id: drag_id, name: name.clone() }, |dragged, _, _, cx| {
                            let name = dragged.name.clone();
                            cx.new(|_| DragPreview(name))
                        })
                        .on_drag_move::<DraggedMember>(cx.listener(move |this, event: &DragMoveEvent<DraggedMember>, _, cx| {
                            if !event.bounds.contains(&event.event.position) || event.drag(cx).id == id {
                                return;
                            }
                            let before_half = event.event.position.y < event.bounds.center().y;
                            let target = Some(GroupDrop::Beside {
                                group: item_group.clone(),
                                item: id.clone(),
                                side: if before_half { Side::Before } else { Side::After },
                                before: if before_half { Some(id.clone()) } else { next_in_group.clone() },
                            });
                            if this.drop != target {
                                this.drop = target;
                                cx.notify();
                            }
                        }))
                        .on_drop(cx.listener(|this, dragged: &DraggedMember, window, cx| this.apply_drop(Some(&dragged.id), None, window, cx)))
                        .into_any_element()
                })
                .collect()
        } else {
            Vec::new()
        };
        div().flex().flex_col().gap_1().child(header).children(member_rows).into_any_element()
    }
}

/// 侧栏里收起的分组（按名字记）跟着这次的改名走：`renames` 是按先后的（旧名, 新名），改了几次就接着改。
fn collapsed_after_renames(collapsed: &[String], renames: &[(String, String)]) -> Vec<String> {
    collapsed
        .iter()
        .map(|name| renames.iter().fold(name.clone(), |name, (old, new)| if name == *old { new.clone() } else { name }))
        .collect()
}

/// 关掉不保存：「终端」「外观」「快捷键」「关于」几页预览过的换回打开时的（`snapshot`），别的（侧栏收起、收起的分组）照当前的。
fn unsaved_reverted(snapshot: &Settings, current: &Settings) -> Settings {
    Settings {
        font_size: snapshot.font_size,
        font_family: snapshot.font_family.clone(),
        copy_on_select: snapshot.copy_on_select,
        right_click_paste: snapshot.right_click_paste,
        open_terminal_on_launch: snapshot.open_terminal_on_launch,
        terminal_theme: snapshot.terminal_theme.clone(),
        appearance: snapshot.appearance,
        language: snapshot.language,
        connection_icons: snapshot.connection_icons,
        compact_title_bar: snapshot.compact_title_bar,
        auto_check_updates: snapshot.auto_check_updates,
        key_bindings: snapshot.key_bindings.clone(),
        ..current.clone()
    }
}

/// 家目录下的路径写成 `~/…`（「关于」页的数据目录），别处的原样。
fn home_relative(path: &std::path::Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(std::path::Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 字体下拉延后到最上层画（deferred），paint 时不带挂载处的文字样式；当前字体前的 ✓ 不传颜色、paint 时才取色，
    /// 以前深色外观下画成默认的黑色，压在深色卡片上看不见。
    #[gpui::test]
    fn the_font_list_uses_the_ui_text_color(cx: &mut gpui::TestAppContext) {
        let seen = kit::inherited_text_color(cx, |probe| {
            let list = deferred(SettingsDialog::font_list([probe])).with_priority(1);
            div().size_full().text_color(theme::color(ui::FOREGROUND)).child(div().relative().child(list)).into_any_element()
        });
        assert_eq!(seen, [Some(theme::color(ui::FOREGROUND)); 2]);
    }

    /// 分组改了名：侧栏里收起的分组跟着改名（收起的记的是名字）。以前改名后那个分组在侧栏里又展开了，
    /// 以后新建一个叫旧名字的分组却是收起的。几次改名按先后接着改。
    #[test]
    fn collapsed_groups_follow_renames() {
        let collapsed = vec!["k3s".to_string(), "seo".to_string(), "未分组".to_string()];
        let renames = vec![("k3s".to_string(), "cluster".to_string()), ("cluster".to_string(), "prod".to_string()), ("old".to_string(), "new".to_string())];
        assert_eq!(collapsed_after_renames(&collapsed, &renames), ["prod", "seo", "未分组"]);
        assert_eq!(collapsed_after_renames(&collapsed, &[]), collapsed);
    }

    /// 关掉不保存：几页里预览过的都换回打开时的（语言以前漏了：点了 English 再关掉，界面还是英文，下次存设置时写进磁盘）；
    /// 不归这几页管的（侧栏收起、收起的分组）照当前的。
    #[test]
    fn closing_without_saving_reverts_every_previewed_setting() {
        let snapshot = Settings::default();
        let current = Settings {
            font_size: 20.,
            font_family: "Menlo".into(),
            copy_on_select: true,
            right_click_paste: true,
            open_terminal_on_launch: false,
            terminal_theme: "nord".into(),
            appearance: Appearance::Dark,
            language: Language::En,
            connection_icons: ConnectionIcons::Generic,
            compact_title_bar: false,
            auto_check_updates: false,
            sidebar_collapsed: true,
            collapsed_groups: vec!["k3s".into()],
            ..Settings::default()
        };
        let mut previewed = current.clone();
        previewed.key_bindings.insert("quick-connect".into(), Vec::new());
        let reverted = unsaved_reverted(&snapshot, &previewed);
        assert_eq!(
            reverted,
            Settings { sidebar_collapsed: true, collapsed_groups: vec!["k3s".into()], ..Settings::default() }
        );
    }

    /// 「分组」页点保存会关掉对话框，关的时候同不保存就关：别的页预览着没保存的换回去。以前直接关：在「终端」页预览了
    /// 一个配色没保存，去「分组」页改了点东西点保存，配色留着；下次打开设置时它成了打开时的样子，哪一页点保存都会写进磁盘。
    #[gpui::test]
    fn saving_the_groups_page_drops_previews_from_other_pages(cx: &mut gpui::TestAppContext) {
        use std::cell::Cell;
        use std::rc::Rc;

        struct Holder;
        impl Render for Holder {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                div()
            }
        }

        // 语言写死成中文：换回去时按它设全局语言，跟随系统的话可能把并行跑的测试换成英文
        let opened = Settings { language: Language::Zh, ..Settings::default() };
        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(opened.clone());
        });
        let (_, cx) = cx.add_window_view(|_, _| Holder);
        let dialog = cx.update(|window, cx| cx.new(|cx| SettingsDialog::unloaded(window, cx)));
        let closed = Rc::new(Cell::new(false));
        let seen = closed.clone();
        cx.update(|_, cx| cx.subscribe(&dialog, move |_, _: &SettingsDialogEvent, _| seen.set(true)).detach());

        cx.update(|_, cx| settings::preview(cx, |s| s.terminal_theme = "nord".into()));
        // 分组没改名：不写 settings.json
        cx.update(|_, cx| dialog.update(cx, |dialog, cx| dialog.groups_saved(cx)));
        assert!(closed.get(), "存好就关");
        assert_eq!(cx.update(|_, cx| settings::get(cx).clone()), opened, "预览的配色换回去");
    }

    #[test]
    fn nerd_font_mono_variants_are_never_offered() {
        // Mono 版把图标压成一格宽，和正常字符大小不一样：装了也不列出来
        let installed: Vec<String> =
            ["JetBrainsMono Nerd Font Mono", "JetBrainsMono Nerd Font", "Hack Nerd Font Mono", "Hack Nerd Font", "Menlo"].map(String::from).to_vec();
        let families: Vec<String> = presets(&installed).into_iter().map(|p| p.family).collect();
        assert!(families.iter().all(|f| !f.ends_with("Nerd Font Mono")), "{families:?}");
        assert!(families.contains(&"Hack Nerd Font".to_string()));
        assert!(families.contains(&"Menlo".to_string()));
        assert_eq!(families.iter().filter(|f| *f == DEFAULT_FONT_FAMILY).count(), 1);
    }
}

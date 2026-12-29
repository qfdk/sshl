//! 主窗口：左侧连接列表，右侧会话标签 + 终端 / 文件管理 / 编辑器 / 系统。
//! 这里是工作区的状态、整体布局、标签和视图的切换、窗口和退出；别的按功能分在 `workspace/` 下：
//! `tabs.rs` 标签栏的规则，`overlays.rs` 对话框、浮层和焦点，`connect.rs` 连接、重连、断开。

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    AnyElement, AnyView, App, AppContext, Bounds, Context, DragMoveEvent, Entity, ExternalPaths, FocusHandle, Focusable, InteractiveElement, IntoElement,
    KeyDownEvent, Modifiers, ModifiersChangedEvent, MouseButton, MouseMoveEvent, ParentElement, Pixels, PlatformInput, Point, Render, SharedString,
    StatefulInteractiveElement, StyleRefinement, Styled, Subscription, Task, Window, actions, canvas, div, point, prelude::FluentBuilder, px,
};
use gpui_base::input::{InputEvent, InputState};
use sshl_core::config_store::{self, AuthKind, SaveConnectionInput, StoredConnection};
use sshl_core::crypto_store;
use sshl_core::events::CoreEvent;
use sshl_core::server_info::{self, Machine};
use sshl_core::sftp;
use sshl_core::ssh::{self, ConnectionDetails};

use crate::backend;
use crate::cached_part::{self, CachedPart};
use crate::favorites::{self, FavoritePanel, FavoritePanelEvent};
use crate::connection_dialog::{ConnectionDialog, ConnectionDialogEvent, ConnectionForm};
use crate::editor::{EditorEvent, EditorPage};
use crate::import_dialog::{ImportDialog, ImportDialogEvent};
use crate::files::{FileManager, FileManagerEvent, FileSession};
use crate::system_panel::{SystemPanel, SystemPanelEvent};
use crate::groups::{self, Side};
use crate::prompts::{self, Options, PasswordAnswer};
use crate::quick_connect::{self, QuickConnect, QuickConnectEvent};
use crate::settings;
use crate::settings_dialog::{SettingsDialog, SettingsDialogEvent};
use crate::sidebar::SIDEBAR_WIDTH;
use crate::snippets::{SnippetDialog, SnippetDialogEvent, SnippetPanel, SnippetPanelEvent};
use crate::terminal::{Metrics, Status, TerminalEvent, TerminalView};
use crate::theme::{self, ui};
use crate::ui as kit;

mod connect;
mod overlays;
mod tabs;

use connect::{LATENCY_INTERVAL, Pending, new_connection_id};
pub(crate) use overlays::{ConnectionMenu, Overlays, Popup, TopPanel};
use tabs::{Closed, Tab, Tabs};

actions!(
    workspace,
    [CloseTab, Minimize, ToggleFullScreen, ShowTerminal, ShowFiles, ShowEditor, ShowSystem, ShowSnippets, ShowFavorites, NewConnection, NewLocalTerminal, NextTab, PrevTab, OpenSettings, ToggleSidebar, OpenQuickConnect]
);

/// ⌘1 … ⌘9：切到第 n 个标签（从 1 数，标签栏从左到右，本机标签也算）。快捷键都在 `keymap.rs`。
#[derive(Clone, PartialEq, Debug, gpui::Action)]
#[action(namespace = workspace, no_json)]
pub struct SelectTab(pub usize);

/// 按住 ⌘ 多久后浮出快捷键角标：太短则 ⌘C / ⌘V 这类快捷键会让角标一闪。
const HINT_DELAY: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MainTab {
    Terminal,
    Files,
    /// 文件管理里双击打开的服务器文件（`editor`）。这个连接开着文件时才有。
    Editor,
    /// 进程、端口、负载。
    System,
}

/// 顶栏能切的页：本机标签没有文件管理，只有 终端 / 系统（系统页看的是这台 Mac）；远程标签在编辑器里开着文件时多一个「编辑器」，
/// 排在文件管理后面（文件是从那儿打开的）。
pub(crate) fn main_tabs_for(local: bool, editing: bool) -> &'static [MainTab] {
    match (local, editing) {
        (true, _) => &[MainTab::Terminal, MainTab::System],
        (false, false) => &[MainTab::Terminal, MainTab::Files, MainTab::System],
        (false, true) => &[MainTab::Terminal, MainTab::Files, MainTab::Editor, MainTab::System],
    }
}

pub struct Session {
    /// 标签 id：本机终端 `local:<n>`，远程 `ssh:<n>`。同一个连接可以开几个标签（每次连接都开一个新的），各是一条 SSH 连接：
    /// 各自的 shell、文件管理身份（sudo -i 之后是 root），一个掉线、重连、刷屏不拖累别的。
    pub id: String,
    /// 保存的连接 id；本机终端同标签 id。
    pub connection_id: String,
    /// 会话建立时的名称（连接被删后标签仍用它）。本机标签不用它，名字按 `number` 在显示时取。
    pub name: SharedString,
    /// 标签的自定义名字（双击标签 / 右键「重命名」）；None 用默认名字。只跟着这个打开的标签，不存库、重启不留。
    pub custom_title: Option<SharedString>,
    pub view: Entity<TerminalView>,
    /// 本机终端（没有文件管理、填充密码；系统页看的是这台 Mac）。
    pub local: bool,
    /// 第几个：本机标签在本机标签之间数（「本机」「本机 2」…），远程标签在同一个连接的标签之间数（「web」「web 2」…）。
    pub number: usize,
    _subscription: Subscription,
    /// 顶栏的标签画了终端断没断开、在不在问密码（`tab_state`），顶栏是缓存的：这两样变了通知工作区。
    _tab_state: Subscription,
}

impl Tab for Session {
    fn id(&self) -> &str {
        &self.id
    }
    fn connection_id(&self) -> &str {
        &self.connection_id
    }
    fn local(&self) -> bool {
        self.local
    }
    fn number(&self) -> usize {
        self.number
    }
}

/// 顶栏的标签画到的终端状态：断开了（灰点）、光标行在问密码（填充密码按钮）。
fn tab_state(view: &TerminalView) -> (bool, bool) {
    (view.is_disconnected(), view.password_prompt())
}

/// 命令片段里「本机」的归属、本机的目录收藏：所有本机标签共用（标签 id 每次都不同）。
pub(crate) const LOCAL_SCOPE: &str = "local";

#[derive(Clone, PartialEq)]
pub enum DropTarget {
    Item { item: String, side: Side, group: String, before: Option<String> },
    Group(String),
    Ungrouped,
}

/// 拖动中的连接（GPUI drag 值）。
#[derive(Clone)]
pub struct DraggedConnection {
    pub id: String,
    pub name: SharedString,
}

/// 拖动中的会话标签。
#[derive(Clone)]
pub struct DraggedTab {
    /// 标签 id。
    pub id: String,
    pub name: SharedString,
}

pub struct Workspace {
    pub(crate) connections: Vec<StoredConnection>,
    pub(crate) group_order: Vec<String>,
    /// 开着的标签和当前是哪个（`workspace/tabs.rs`）。
    pub(crate) tabs: Tabs<Session>,
    pending: Option<Pending>,
    pub(crate) main_tab: MainTab,
    pub(crate) search: Entity<InputState>,
    pub(crate) search_focused: bool,
    terminal_area: Option<Bounds<Pixels>>,
    /// 开着的对话框和浮层（`workspace/overlays.rs`）。
    pub(crate) overlays: Overlays,
    pub(crate) drop_target: Option<DropTarget>,
    /// 正在拖动的连接 / 标签（连接 id / 标签 id），拖动中半透明。
    pub(crate) dragging: Option<String>,
    pub(crate) tab_drop: Option<(String, Side)>,
    /// 正在原地重命名的标签（`topbar.rs`）。
    pub(crate) renaming: Option<crate::topbar::TabRename>,
    pub(crate) hint_visible: bool,
    hint_task: Option<Task<()>>,
    /// 鼠标在填充密码的 ▾ 上：按它是开关菜单，菜单的「按在外面就收」让给它。
    pub(crate) fill_menu_hovered: bool,
    pub(crate) fill_feedback: bool,
    fill_feedback_task: Option<Task<()>>,
    /// 终端界面右下角显示的传输进度（0–100，说明，是否还在传）。
    transfer_shown: Option<(u32, String, bool)>,
    /// 后台探活中的会话：会话 id → 标签 id。用户在探活期间主动断开会移除它，借此区分「连接失效该重连」和「用户自己断开」。
    revalidating: HashMap<String, String>,
    prompts: Entity<prompts::PromptHost>,
    pub(crate) file_manager: Entity<FileManager>,
    /// 编辑器页：文件管理里双击打开的服务器文件。
    pub(crate) editor: Entity<EditorPage>,
    system_panel: Entity<SystemPanel>,
    pub(crate) snippet_panel: Entity<SnippetPanel>,
    pub(crate) favorite_panel: Entity<FavoritePanel>,
    /// 鼠标在哪个面板按钮上：点按钮关面板时，「点到面板外面」先关了它，按钮的点击别再把它打开。
    pub(crate) top_panel_hovered: Option<TopPanel>,
    quick_connect: Entity<QuickConnect>,
    pub(crate) focus: FocusHandle,
    /// 当前会话的往返延迟（标签 id，None = 超时）；切会话时清掉，量到再显示。
    pub(crate) latency: Option<(String, Option<std::time::Duration>)>,
    /// 退出的确认框正开着：按住 ⌘Q 会连发，后面几次不能再叠一个框，更不能当成确认。
    quit_asking: bool,
    /// 红绿灯现在的位置（`traffic_light_position`）：紧凑标题栏开关、侧栏收起展开时跟着挪，没变不重设。
    traffic_lights: Point<Pixels>,
    /// 侧栏、顶栏各自单独缓存（`cached_part.rs`）：终端出字时工作区每帧重画，它俩照抄上一帧，工作区 notify 时才重画。
    sidebar_part: Entity<CachedPart<Workspace>>,
    top_bar_part: Entity<CachedPart<Workspace>>,
    /// 顶栏内容量出来的高度：页面排在它下面（`cached_part::Stacked`）。
    pub(crate) top_bar_height: Rc<Cell<Pixels>>,
    /// 关过窗口（`close_window`）、还没回来：下次窗口被激活就算重新打开 SSHL（`reopened`）。
    closed: bool,
    /// 窗口挪了、改了大小就记进设置，下次打开照这样摆（`screen.rs`）。
    _frame_memory: Entity<crate::screen::FrameMemory>,
    _latency_task: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Workspace {
    pub fn new(prompts: Entity<prompts::PromptHost>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = kit::input(|| tr!("搜索连接..."), window, cx);
        let file_manager = cx.new(|cx| FileManager::new(window, cx));
        let editor = cx.new(|cx| EditorPage::new(&file_manager, window, cx));
        let system_panel = cx.new(|cx| SystemPanel::new(window, cx));
        let snippet_panel = cx.new(|cx| SnippetPanel::new(window, cx));
        let favorite_panel = cx.new(|cx| FavoritePanel::new(window, cx));
        let quick_connect = cx.new(|cx| QuickConnect::new(window, cx));
        sync_appearance(window, cx);
        let subscriptions = vec![
            // 界面外观：设置里改了（预览、保存、不保存还原）或者系统在浅色 / 深色之间切了，都重新定一次
            cx.observe_global_in::<settings::Settings>(window, |_, window, cx| sync_appearance(window, cx)),
            cx.observe_window_appearance(window, |_, window, cx| sync_appearance(window, cx)),
            // 窗口退到后台（⌘ 点链接后浏览器抢了前台）：之后松开 ⌘ 我们收不到，角标不能一直挂着
            cx.observe_window_activation(window, |this, window, cx| {
                if window.is_window_active() && std::mem::take(&mut this.closed) {
                    this.reopened(window, cx);
                }
                // 切回 SSHL 的这一刻：自动检查查到的新版本这时候弹（正敲着字时弹框会抢走回车，见 update.rs）
                if window.is_window_active() {
                    crate::update::show_pending(this.tabs.len(), window, cx);
                }
                if !window.is_window_active() {
                    this.hint_task = None;
                    if this.hint_visible {
                        this.hint_visible = false;
                        cx.notify();
                    }
                }
            }),
            // 焦点所在的东西没了（关掉的标签的终端、收起的面板里的输入框）：交回当前内容区，不然按键谁也收不到
            cx.on_focus_lost(window, |this, window, cx| this.refocus(window, cx)),
            cx.subscribe_in(&snippet_panel, window, Self::snippet_panel_event),
            cx.subscribe_in(&favorite_panel, window, Self::favorite_panel_event),
            cx.subscribe_in(&quick_connect, window, Self::quick_connect_event),
            // 系统页：没权限时的 sudo 命令、看服务日志，都发到终端
            cx.subscribe_in(&system_panel, window, |this, _, event: &SystemPanelEvent, window, cx| match event {
                SystemPanelEvent::RunInTerminal(command) => this.run_in_terminal(command, true, window, cx),
                // 先让文件管理去那个目录再切过去：切过去时它从当前路径接着列，不会先跳到别处
                SystemPanelEvent::OpenInFiles(path) => {
                    this.file_manager.update(cx, |files, cx| files.open_bookmark(path.clone(), window, cx));
                    this.set_main_tab(MainTab::Files, window, cx);
                }
            }),
            cx.subscribe_in(&file_manager, window, |this, _, event: &FileManagerEvent, window, cx| match event {
                // 断开的远程栏里点了「重新连接」：重连的是正在看的这个标签（同一台服务器可能开着几个）
                FileManagerEvent::Reconnect(id) => {
                    if this.pending.is_none() {
                        this.resume_tab(id, window, cx);
                    }
                }
                FileManagerEvent::Edit(request) => this.editor.update(cx, |editor, cx| editor.open(request.clone(), window, cx)),
            }),
            cx.subscribe_in(&editor, window, |this, _, event: &EditorEvent, window, cx| match event {
                EditorEvent::Changed => this.editor_changed(window, cx),
                // 双击打开的文件读好了（或者本来就开着）：还停在那个标签上就切到编辑器页
                EditorEvent::Show(connection_id) => {
                    if this.active_connection() == Some(connection_id.as_str()) {
                        this.set_main_tab(MainTab::Editor, window, cx);
                        this.editor.update(cx, |editor, cx| editor.focus_current(window, cx));
                    }
                    cx.notify();
                }
            }),
            cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::Focus => {
                    this.search_focused = true;
                    cx.notify();
                }
                InputEvent::Blur => {
                    this.search_focused = false;
                    cx.notify();
                }
                _ => {}
            }),
            cx.observe(&prompts, |_, _, cx| cx.notify()),
            // 在终端界面时也显示传输进度（从终端拖文件上传）：只在进度真有变化时重画
            cx.observe(&file_manager, |this: &mut Self, files, cx| {
                let files = files.read(cx);
                let shown = files.transfer_status().map(|s| (s.progress, s.info.clone(), files.is_transferring()));
                if shown != this.transfer_shown {
                    this.transfer_shown = shown;
                    if this.main_tab == MainTab::Terminal {
                        cx.notify();
                    }
                }
            }),
        ];
        let workspace = cx.entity();
        let sidebar_part = cx.new(|cx| CachedPart::new(&workspace, Self::sidebar, cx));
        let top_bar_part = cx.new(|cx| CachedPart::new(&workspace, Self::top_bar, cx));
        let mut this = Self {
            connections: Vec::new(),
            group_order: Vec::new(),
            tabs: Tabs::new(),
            pending: None,
            main_tab: MainTab::Terminal,
            search,
            search_focused: false,
            quit_asking: false,
            terminal_area: None,
            overlays: Overlays::default(),
            drop_target: None,
            dragging: None,
            tab_drop: None,
            renaming: None,
            hint_visible: false,
            hint_task: None,
            fill_menu_hovered: false,
            fill_feedback: false,
            fill_feedback_task: None,
            transfer_shown: None,
            revalidating: HashMap::new(),
            prompts,
            file_manager,
            editor,
            system_panel,
            snippet_panel,
            favorite_panel,
            top_panel_hovered: None,
            quick_connect,
            focus: cx.focus_handle(),
            latency: None,
            traffic_lights: traffic_light_position(settings::get(cx).compact_bar()),
            sidebar_part,
            top_bar_part,
            top_bar_height: Rc::default(),
            closed: false,
            _frame_memory: cx.new(|cx| crate::screen::FrameMemory::new(window, cx)),
            _latency_task: cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(LATENCY_INTERVAL).await;
                    if this.update(cx, |this, cx| this.measure_latency(cx)).is_err() {
                        break;
                    }
                }
            }),
            _subscriptions: subscriptions,
        };
        this.reload_connections();
        // 启动时就有焦点：否则 ⌘N、⌘, 等工作区快捷键要先随便点一下才生效
        window.focus(&this.focus, cx);
        this
    }

    pub(crate) fn reload_connections(&mut self) {
        match config_store::connections() {
            Ok(connections) => self.connections = connections,
            Err(error) => tracing::warn!("load connections: {error}"),
        }
        match config_store::groups() {
            Ok(groups) => self.group_order = groups,
            Err(error) => tracing::warn!("load groups: {error}"),
        }
    }

    pub fn core_event(&mut self, event: CoreEvent, cx: &mut Context<Self>) {
        self.file_manager.update(cx, |files, cx| files.core_event(&event, cx));
        if let CoreEvent::ConnectionsUpdated = event {
            self.reload_connections();
            cx.notify();
        }
    }

    /// 当前标签的连接 id（本机标签是它自己的标签 id）。
    pub(crate) fn active_connection(&self) -> Option<&str> {
        self.tabs.active().map(|s| s.connection_id.as_str())
    }

    pub(crate) fn connection(&self, id: &str) -> Option<&StoredConnection> {
        self.connections.iter().find(|c| c.id == id)
    }

    /// 标签的默认名字：保存的连接名（连接被删了用会话建立时的名字），同一个连接的第二个标签起带序号（「web 2」）；
    /// 本机标签是「本机」「本机 2」…。
    pub(crate) fn default_tab_name(&self, session: &Session) -> SharedString {
        if session.local {
            return groups::local_tab_name(session.number).into();
        }
        let name = self.connection(&session.connection_id).map_or(session.name.as_ref(), |c| c.name.as_str());
        groups::numbered_tab_name(name, session.number).into()
    }

    /// 标签上显示的名字：改过名的用自定义名，否则默认名字。确认框里说「断开 / 关闭『某某』」也用它。
    pub(crate) fn tab_name(&self, session: &Session) -> SharedString {
        let default = self.default_tab_name(session);
        groups::tab_title(session.custom_title.as_deref(), &default).to_string().into()
    }

    // ---------- 窗口、本机终端 ----------

    /// 关窗口（红点、没有标签时 ⌘W）：只把应用藏起来，会话、预热连接、界面都留着；记下来，回来时当作重新打开（`reopened`）。
    /// 在原生全屏里先退出全屏、退完再藏（系统不藏全屏里的应用，见 `fullscreen.rs`）。
    pub(crate) fn close_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.closed = true;
        if window.is_fullscreen() {
            crate::fullscreen::hide_after_exit(window);
        } else {
            cx.hide();
        }
    }

    /// 关过窗口之后又回来了（点程序坞、⌘Tab、再 open 一次）：同打开 SSHL——没有标签就开本机终端，检查更新。
    /// 不靠 GPUI 的 `on_reopen`：它只在没有可见窗口时才调，藏起来的窗口系统照样算可见，从程序坞点回来时并不会调。
    fn reopened(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_terminal_on_launch(window, cx);
        crate::update::check_on_open(cx);
    }

    /// 打开 SSHL 时（启动、关窗口后回来）没有标签就先开一个本机终端（用户 2026-11-22：「每次也会先打开一个本地终端」），
    /// 设置 →「终端」里能关。开着测试口时不开：自动化测试一遍遍起进程，都从没有标签开始。
    /// 是被叫来打开文件夹的（`open_request`）就只开那几个目录，不再多开一个主目录的。
    pub(crate) fn open_terminal_on_launch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open_requested(window, cx) {
            return;
        }
        if settings::get(cx).open_terminal_on_launch && self.tabs.is_empty() && self.pending.is_none() && !crate::test_hook_on() {
            self.new_local_terminal(window, cx);
        }
    }

    /// 系统叫 SSHL 打开文件夹（访达工具栏按钮、`open -a SSHL 目录`、拖到程序坞图标上）：每个目录开一个本机终端标签，
    /// 切到终端页、窗口拿到前面。返回有没有要开的。对话框开着时也开（标签在框后面，焦点不动，见 `activate`）；
    /// 文件管理自己的框（改权限、新建文件夹）只在文件管理页上，切到终端页时收掉（`FileManager::set_active`）。
    pub(crate) fn open_requested(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let dirs = crate::open_request::take();
        if dirs.is_empty() {
            return false;
        }
        // 先回终端页：本机标签停在系统页时，新标签也会停在那（用户要的是「打开终端」）
        self.set_main_tab(MainTab::Terminal, window, cx);
        for dir in dirs {
            self.open_local_terminal(Some(dir), window, cx);
        }
        // 关窗口后藏起来、最小化了的窗口都拿出来（`closed` 留着：之后的窗口激活照样算重新打开，查一次更新；已经有标签，不会再开主目录的）
        cx.activate(true);
        window.activate_window();
        true
    }

    /// ⌘T：开一个本机终端标签。当前是本机标签时从它的目录开始（同 Ghostty）。
    pub(crate) fn new_local_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 对话框 / 提示框开着时 ⌘T 不在背后开标签
        if self.modal_open(cx) {
            return;
        }
        let cwd = self.tabs.active().filter(|s| s.local).and_then(|s| s.view.read(cx).local_cwd());
        self.open_local_terminal(cwd, window, cx);
    }

    /// 开一个本机终端标签，从 `cwd` 开始（None = 主目录），切过去。
    fn open_local_terminal(&mut self, cwd: Option<std::path::PathBuf>, window: &mut Window, cx: &mut Context<Self>) {
        let metrics = Metrics::measure(window, cx);
        let area = self.terminal_area.map(|b| b.size).unwrap_or_else(|| window.viewport_size());
        let view = cx.new(|cx| TerminalView::local(cwd, metrics.grid(area), window, cx));
        if let Status::Failed(error) = view.read(cx).status.clone() {
            prompts::alert_later(window, cx, Options::new(tr!("打开本机终端失败")).message(error));
            return;
        }
        let id = self.tabs.next_id("local");
        let subscription = cx.subscribe_in(&view, window, Self::terminal_event);
        let tab_state = cached_part::notify_when_changed(&view, tab_state, cx);
        let session = Session {
            id: id.clone(),
            connection_id: id.clone(),
            name: SharedString::default(),
            custom_title: None,
            view,
            local: true,
            number: self.tabs.next_local_number(),
            _subscription: subscription,
            _tab_state: tab_state,
        };
        self.tabs.insert(session);
        self.activate(&id, window, cx);
    }

    /// 切到一个已打开的标签：点标签、⌘1 … ⌘9、⌘⇧] / ⌘⇧[ 都走这里。连着的乐观切换、后台探活，会话已失效时接着原地重连；
    /// 已断开的标签只切过去看（终端里提示按 Enter 重连），不自动重连。
    pub(crate) fn select_tab(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_active(id) {
            self.switch_to(id, window, cx);
        }
    }

    /// ⌘⇧] / ⌘⇧[：切到右 / 左边的标签（两头绕回）。
    fn cycle_tab(&mut self, step: isize, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dismiss_panels_for_shortcut(cx) {
            return;
        }
        if let Some(next) = self.tabs.cycle(step) {
            self.select_tab(&next, window, cx);
        }
        // 已经在那个标签上（select_tab 不动）时，收掉面板后焦点也回内容区
        self.refocus(window, cx);
        cx.notify();
    }

    /// ⌘1 … ⌘9：切到第 n 个标签；没有那么多标签时什么都不做。
    fn select_nth_tab(&mut self, action: &SelectTab, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dismiss_panels_for_shortcut(cx) {
            return;
        }
        if let Some(id) = self.tabs.nth(action.0) {
            self.select_tab(&id, window, cx);
        }
        self.refocus(window, cx);
        cx.notify();
    }

    /// 标签右键「关闭其他标签」：一次确认，断开除它以外的所有会话，停在它上面。
    pub(crate) fn close_other_tabs(&mut self, keep: &str, window: &mut Window, cx: &mut Context<Self>) {
        let others = self.tabs.others(keep);
        if others.is_empty() {
            return;
        }
        let confirm = Options::new(tr!("关闭其他标签"))
            .message(tr!("确定要关闭其他 {} 个标签吗？连着的会话会断开。", others.len()))
            .confirm(tr!("关闭"));
        let consequence = tr!("其他 {} 个标签会关闭，连着的会话会断开。", others.len());
        self.close_tabs(others, confirm, consequence, Some(keep.to_string()), window, cx);
    }

    pub(crate) fn activate(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tabs.is_active(id) {
            self.latency = None;
        }
        self.tabs.set_active(id);
        self.measure_latency(cx);
        self.overlays.close_tab_popups();
        let files_dialog = self.file_manager.read(cx).dialog_open();
        let file_session = self.file_session(id, cx);
        let disconnected = self.tabs.get(id).is_some_and(|s| s.view.read(cx).is_disconnected());
        let local = self.tabs.get(id).is_some_and(|s| s.local);
        let connection_id = self.tabs.get(id).map_or_else(|| id.to_string(), |s| s.connection_id.clone());
        // 编辑器按连接分：同一台服务器的几个标签看到的是同一批文件
        self.editor.update(cx, |editor, cx| editor.set_connection(Some(connection_id.clone()), cx));
        // 本机标签没有文件管理、没在编辑文件的标签没有编辑器：停在那一页时切回终端（停在系统页的接着看这台机器）
        if !main_tabs_for(local, self.editing(&connection_id, cx)).contains(&self.main_tab) {
            self.main_tab = MainTab::Terminal;
            self.file_manager.update(cx, |files, cx| files.set_active(false, window, cx));
            self.system_panel.update(cx, |panel, cx| panel.set_active(false, cx));
        }
        let tab = id.to_string();
        let machine = if local { Some(Machine::Local) } else { file_session.as_ref().map(|s| Machine::Remote(s.session_id.clone())) };
        // 系统页把登录用户的进程标出来：本机是 SSHL 自己的用户，远程是连接里的用户名
        let me = if local { std::env::var("USER").ok() } else { self.connection(&connection_id).map(|c| c.username.clone()) };
        self.system_panel.update(cx, |panel, cx| panel.set_machine(machine, me, cx));
        self.file_manager.update(cx, |files, cx| {
            files.set_session(file_session, window, cx);
            if disconnected {
                files.show_disconnected(Some(tab), window, cx);
            }
        });
        if self.main_tab == MainTab::Terminal
            && !self.dialog_holds_focus(cx)
            && let Some(session) = self.tabs.get(id) {
                let focus = session.view.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
            } else if self.main_tab == MainTab::Editor && !self.dialog_holds_focus(cx) {
                self.editor.update(cx, |editor, cx| editor.focus_current(window, cx));
            } else if files_dialog && !self.file_manager.read(cx).dialog_open() {
                // 文件管理的框跟着旧会话收掉了（焦点在框里）：交回内容区
                self.refocus(window, cx);
            }
        cx.notify();
    }

    /// 这个连接在编辑器里开着文件（顶栏有「编辑器」）。
    pub(crate) fn editing(&self, connection_id: &str, cx: &App) -> bool {
        self.editor.read(cx).has_docs(connection_id)
    }

    /// 当前标签的连接在编辑器里开着文件。
    pub(crate) fn active_editing(&self, cx: &App) -> bool {
        self.active_connection().is_some_and(|connection_id| self.editing(connection_id, cx))
    }

    /// 编辑器里开的文件多了、少了：顶栏跟着变；当前标签的最后一个关了，停在编辑器页的回文件管理。
    fn editor_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.main_tab == MainTab::Editor && !self.active_editing(cx) {
            if self.tabs.active_id().is_some() {
                self.set_main_tab(MainTab::Files, window, cx);
            } else {
                self.main_tab = MainTab::Terminal;
            }
        }
        cx.notify();
    }

    /// 文件管理用的会话：连着的远程标签才有。
    fn file_session(&self, id: &str, cx: &App) -> Option<FileSession> {
        let session = self.tabs.get(id)?;
        let session_id = session.view.read(cx).session_id()?.to_string();
        Some(FileSession { session_id, connection_id: session.connection_id.clone(), name: session.name.clone() })
    }

    /// 关标签、退出之前编辑器里还有没保存的文件：文件所在的连接都连着时问「保存 / 不保存 / 取消」（`ask`；保存 = 全存上了才接着做，
    /// 有一个没存上就不做）；有的断开了存不了，只能丢掉修改接着做（`lost`，按钮写 `go`），或者不做。返回的任务给出要不要接着做。
    fn ask_to_save(&mut self, unsaved: Vec<u64>, ask: String, lost: String, go: SharedString, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        let title = unsaved_title(&self.editor.read(cx).names(&unsaved));
        if !self.editor.read(cx).connected(&unsaved) {
            let mut options = Options::new(title).message(lost).confirm(go);
            options.destructive = true;
            let answer = prompts::confirm(window, cx, options);
            return cx.spawn(async move |_, _| answer.await.unwrap_or(false));
        }
        let options = Options::new(title).message(ask).confirm(tr!("保存")).alternative(tr!("不保存"));
        let answer = prompts::choose(window, cx, options);
        cx.spawn_in(window, async move |this, cx| match answer.await.unwrap_or(prompts::Answer::Cancel) {
            prompts::Answer::Cancel => false,
            prompts::Answer::Alternative => true,
            prompts::Answer::Confirm => match this.update_in(cx, |this, window, cx| this.editor.update(cx, |editor, cx| editor.save_docs(unsaved, window, cx))) {
                Ok(saved) => saved.await,
                Err(_) => false,
            },
        })
    }

    pub(crate) fn delete_connection(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let answer = prompts::confirm(window, cx, Options::new(tr!("删除连接")).message(tr!("确定要删除这个连接吗？")).confirm(tr!("删除")));
        let id = id.to_string();
        cx.spawn_in(window, async move |this, cx| {
            if !answer.await.unwrap_or(false) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                if let Err(error) = config_store::delete_connection(&backend::get().events, id) {
                    tracing::warn!("delete connection: {error}");
                }
                this.reload_connections();
                cx.notify();
            });
        })
        .detach();
    }

    /// 侧栏拖动松手：移到目标分组 / 位置，立即写库。
    pub(crate) fn move_connection(&mut self, id: &str, target: &DropTarget, cx: &mut Context<Self>) {
        let (group, before) = match target {
            DropTarget::Ungrouped => (String::new(), None),
            DropTarget::Group(group) => (group.clone(), None),
            DropTarget::Item { group, before, .. } => (group.clone(), before.clone()),
        };
        self.connections = groups::move_connection(&self.connections, &self.group_order, id, &group, before.as_deref());
        let layout = self
            .connections
            .iter()
            .map(|c| config_store::ConnectionLayoutInput { id: c.id.clone(), group: c.group.trim().to_string() })
            .collect();
        if let Err(error) = config_store::apply_connection_layout(&backend::get().events, layout, None) {
            tracing::warn!("save layout: {error}");
        }
        cx.notify();
    }

    pub(crate) fn move_tab(&mut self, dragged: &str, target: &str, side: Side, cx: &mut Context<Self>) {
        self.tabs.move_to(dragged, target, side);
        cx.notify();
    }

    /// ⌘I / ⌘O / ⌘P：切视图。
    fn show_main_tab(&mut self, tab: MainTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.dismiss_panels_for_shortcut(cx) {
            self.set_main_tab(tab, window, cx);
            // 视图没变（已经在这一页）时 set_main_tab 不动：面板收掉后焦点也要回内容区
            self.refocus(window, cx);
            cx.notify();
        }
    }

    // ---------- 快捷键 ----------

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        // 框开着时不动：再按 ⌘W（或按住连发）会再排一个一样的确认框，回车只关掉第一个，看着像回车不管用
        if self.modal_open(cx) {
            return;
        }
        // 正在改名：先收掉。不然断开的确认框会记着「关掉后把焦点还给改名输入框」，取消时输入框已经没了，
        // 焦点落空，键盘什么都按不动
        self.finish_rename(true, window, cx);
        // 编辑器页上：关的是正在看的文件（同编辑器里的 ⌘W），不是整个标签
        if self.main_tab == MainTab::Editor && self.active_editing(cx) {
            self.editor.update(cx, |editor, cx| editor.close_current(window, cx));
            return;
        }
        match self.tabs.active_id().map(str::to_string) {
            Some(id) => self.disconnect(&id, window, cx),
            None => self.close_window(window, cx),
        }
    }

    /// ⌘Q / 菜单「退出 SSHL」：开着标签就先问（手滑按到 ⌘Q 会把所有会话一起关掉），没有标签直接退。
    pub fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(message) = quit_question(self.tabs.len()) else {
            cx.quit();
            return;
        };
        // 已经有提示框开着（关标签的确认、或者上一次 ⌘Q 的）：不再排一个「退出」在它后面，
        // 不然 Esc 掉眼前这个，后面那个又冒出来，看着像键盘不管用
        if self.quit_asking || prompts::is_open(cx) {
            return;
        }
        self.quit_asking = true;
        self.finish_rename(true, window, cx);
        let unsaved = self.editor.read(cx).unsaved(None);
        if !unsaved.is_empty() {
            return self.quit_with_unsaved(unsaved, message, window, cx);
        }
        let answer = prompts::confirm(window, cx, Options::new(tr!("退出 SSHL？")).message(message).confirm(tr!("退出")));
        cx.spawn_in(window, async move |this, cx| {
            let quit = answer.await.unwrap_or(false);
            let _ = this.update(cx, |this, cx| {
                this.quit_asking = false;
                if quit {
                    cx.quit();
                }
            });
        })
        .detach();
    }

    /// 退出时编辑器里还有没保存的文件：问要不要存（保存 = 全存上了再退，有一个没存上就不退）。有的连接断开了存不了：
    /// 只能丢掉修改退出，或者不退。
    fn quit_with_unsaved(&mut self, unsaved: Vec<u64>, tabs: String, window: &mut Window, cx: &mut Context<Self>) {
        let ask = format!("{}\n{}", tr!("退出之前要保存吗？不保存的话，这些修改会丢掉。"), tabs);
        let lost = format!("{}\n{}", tr!("有的连接已断开，现在存不了。退出会丢掉这些修改。"), tabs);
        let answer = self.ask_to_save(unsaved, ask, lost, tr!("退出").into(), window, cx);
        cx.spawn(async move |this, cx| {
            let quit = answer.await;
            let _ = this.update(cx, |this, cx| {
                this.quit_asking = false;
                if quit {
                    cx.quit();
                }
            });
        })
        .detach();
    }

    fn minimize(&mut self, _: &Minimize, window: &mut Window, _: &mut Context<Self>) {
        window.minimize_window();
    }

    /// 🌐F / ⌃⌘F / 菜单「窗口 → 进入 / 退出全屏」：同绿色按钮，原生全屏。
    fn toggle_full_screen(&mut self, _: &ToggleFullScreen, window: &mut Window, _: &mut Context<Self>) {
        window.toggle_fullscreen();
    }

    pub(crate) fn set_main_tab(&mut self, tab: MainTab, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.active_id().is_none() || self.main_tab == tab {
            return;
        }
        // 本机标签没有文件管理（⌘O 不动），没开着文件的没有编辑器（⌘E 不动）
        if !main_tabs_for(self.tabs.active().is_some_and(|s| s.local), self.active_editing(cx)).contains(&tab) {
            return;
        }
        self.main_tab = tab;
        self.overlays.close_fill_menu();
        self.file_manager.update(cx, |files, cx| files.set_active(tab == MainTab::Files, window, cx));
        // 系统页的远程命令、编辑器的保存以文件管理当前身份跑：先跟上终端此刻的用户（sudo -i 之后是 root）；本机标签没有文件管理会话，不动
        if matches!(tab, MainTab::System | MainTab::Editor) {
            self.file_manager.update(cx, |files, cx| files.sync_identity_quietly(window, cx));
        }
        self.system_panel.update(cx, |panel, cx| panel.set_active(tab == MainTab::System, cx));
        self.refocus(window, cx);
        cx.notify();
    }

    fn modifiers_changed(&mut self, event: &ModifiersChangedEvent, window: &mut Window, cx: &mut Context<Self>) {
        let m = &event.modifiers;
        let only_cmd = m.platform && !m.shift && !m.alt && !m.control;
        // 有对话框 / 提示框时不浮角标：那些快捷键这时不管用，角标还会盖在遮罩上
        if only_cmd && self.tabs.active_id().is_some() && !self.modal_open(cx) {
            if !self.hint_visible && self.hint_task.is_none() {
                self.hint_task = Some(cx.spawn_in(window, async move |this, cx| {
                    cx.background_executor().timer(HINT_DELAY).await;
                    let _ = this.update(cx, |this, cx| {
                        this.hint_task = None;
                        this.hint_visible = true;
                        cx.notify();
                    });
                }));
            }
        } else {
            self.hint_task = None;
            if self.hint_visible {
                self.hint_visible = false;
                cx.notify();
            }
        }
    }

    /// 捕获阶段：延时内按了别的键（⌘C 等）就不浮出角标；连接中按 Esc 取消（有提示框时 Esc 归提示框）。
    fn capture_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.hint_task = None;
        if event.keystroke.key == "escape" && self.pending.is_some() && !prompts::is_open(cx) {
            self.cancel_connect(cx);
            cx.stop_propagation();
        }
    }
}

/// 终端界面右下角的传输进度（从终端拖文件上传时，不用切到文件管理也看得到）。
fn transfer_toast(progress: u32, info: String, running: bool, cx: &mut Context<Workspace>) -> impl IntoElement {
    div()
        .absolute()
        .right(px(12.))
        .bottom(px(12.))
        .w(px(360.))
        .px_3()
        .py(px(10.))
        .flex()
        .flex_col()
        .gap(px(8.))
        .rounded(px(10.))
        .border_1()
        .border_color(theme::color(ui::BORDER))
        .bg(theme::color(ui::CARD))
        .shadow_lg()
        .text_size(px(12.))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(info))
                .when(running, |row| {
                    row.child(
                        kit::mini_button("toast-stop", crate::assets::Icon::X, tr!("停止传输"), ui::MUTED_FOREGROUND)
                            .size(px(20.))
                            .on_click(cx.listener(|this, _, _, cx| this.file_manager.update(cx, |files, cx| files.stop_transfers(cx)))),
                    )
                }),
        )
        .child(
            div()
                .h(px(4.))
                .rounded_full()
                .overflow_hidden()
                .bg(theme::alpha(ui::PRIMARY, 0.2))
                .child(div().h_full().w(gpui::relative(progress.min(100) as f32 / 100.)).bg(theme::color(ui::PRIMARY))),
        )
}

/// 红绿灯（`traffic_light_position`）连同右边留白占的宽度：侧栏收起时顶栏从这里往右排。
pub(crate) const TRAFFIC_LIGHTS_WIDTH: f32 = 84.;
/// 紧凑标题栏（设置 →「外观」，仿 Ghostty）的高度：同 Ghostty 的标题栏，标签、按钮 24pt 高，上下各留 4pt。
pub(crate) const COMPACT_BAR_HEIGHT: f32 = 32.;
/// 紧凑标题栏时红绿灯（左移到 9pt）连同右边留白占的宽度。
pub(crate) const COMPACT_TRAFFIC_LIGHTS_WIDTH: f32 = 76.;
/// 红绿灯按钮的高度（AppKit 的标准按钮）：算它竖直居中用。
const TRAFFIC_LIGHT_HEIGHT: f32 = 14.;

/// 红绿灯左上角的位置。平常在侧栏顶上那一行（侧栏收起时和 34pt 高的顶栏竖直居中）；
/// 紧凑标题栏时同 Ghostty：离左、离顶各 9pt，在 32pt 高的细条里竖直居中。开窗时（`main.rs`）和换顶栏时（`render`）用。
pub(crate) fn traffic_light_position(compact: bool) -> Point<Pixels> {
    if compact { point(px(9.), px((COMPACT_BAR_HEIGHT - TRAFFIC_LIGHT_HEIGHT) / 2.)) } else { point(px(16.), px(17.)) }
}
/// 侧栏收起时右栏的上边距：让 34px 高的顶栏和红绿灯竖直居中对齐。
pub(crate) const TOPBAR_TOP_BESIDE_TRAFFIC_LIGHTS: f32 = 7.;
/// 顶栏两边的留白；侧栏展开时文件管理 / 系统页到窗口右边、下边也留这么多（左边紧挨侧栏只留 4px）。
/// 终端页（和没有会话时的空页面）任何时候都贴满：左边贴侧栏 / 窗口，右边、下边贴窗口，同 Ghostty；
/// 侧栏收起时文件管理 / 系统页也贴满。
pub(crate) const CONTENT_EDGE: f32 = 6.;

/// 拖动区里的控件（标签、按钮）包一层：在它们上面按下不把事件冒泡给拖动区，
/// 否则拖标签排序时整个窗口跟着走，点按钮时手一抖窗口也会挪。控件自己的点击、拖动不受影响（子元素先收到按下）。
pub fn controls(id: impl Into<gpui::ElementId>) -> gpui::Stateful<gpui::Div> {
    div().id(id).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// 透明标题栏下的拖动区：按住拖动窗口，双击缩放（同系统标题栏）。
pub fn drag_region(id: impl Into<gpui::ElementId>) -> gpui::Stateful<gpui::Div> {
    div().id(id).on_mouse_down(MouseButton::Left, |event, window, _| {
        if event.click_count >= 2 {
            window.titlebar_double_click();
        } else {
            window.start_window_move();
        }
    })
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let terminal = self.tabs.active().map(|s| s.view.clone());
        let entity = cx.entity();
        let overlay = self.pending.as_ref().filter(|p| p.show_overlay).map(|_| self.connecting_overlay(cx));
        let menu = self.connection_menu_overlay(window, cx);
        let sidebar_collapsed = settings::get(cx).sidebar_collapsed;
        let compact = settings::get(cx).compact_bar();
        let lights = traffic_light_position(compact);
        if self.traffic_lights != lights {
            self.traffic_lights = lights;
            window.set_traffic_light_position(lights);
        }
        // 没会话时的空页面看着像个空终端：底色跟着配色，提示字在浅底上换成深灰
        let palette = settings::get(cx).terminal_theme();
        let empty_hint: u32 = if palette.is_light() { 0x5b6270 } else { 0xcbd5e1 };
        let page = div()
            .flex_1()
            .min_h_0()
            .relative()
            .when(!sidebar_collapsed && terminal.is_some() && !matches!(self.main_tab, MainTab::Terminal | MainTab::Editor), |area| {
                area.ml_1().mr(px(CONTENT_EDGE)).mb(px(CONTENT_EDGE))
            })
            .child(
                canvas(
                    move |bounds, _, cx| {
                        entity.update(cx, |this, _| this.terminal_area = Some(bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .map(|area| match (terminal, self.main_tab) {
                (Some(view), MainTab::Terminal) => area
                    .child(div().absolute().size_full().child(view))
                    .when_some(self.transfer_shown.clone(), |area, (progress, info, running)| {
                        area.child(transfer_toast(progress, info, running, cx))
                    }),
                (Some(_), MainTab::Files) => area.child(div().absolute().size_full().child(self.file_manager.clone())),
                (Some(_), MainTab::Editor) => area.child(div().absolute().size_full().child(self.editor.clone())),
                (Some(_), MainTab::System) => area.child(div().absolute().size_full().child(self.system_panel.clone())),
                (None, _) => area.child(
                    div()
                        .absolute()
                        .size_full()
                        .bg(theme::term::hsla(palette.background))
                        .flex()
                        .items_center()
                        .justify_center()
                        .flex_col()
                        .gap_4()
                        .child(div().text_sm().text_color(theme::color(empty_hint)).child(empty_page_hint(sidebar_collapsed, crate::keymap::shortcut(cx, "quick-connect"))))
                        .child(
                            div()
                                .flex()
                                .gap_3()
                                .child(
                                    kit::labeled_button("empty-new-connection", kit::Variant::Primary, Some(crate::assets::Icon::Plus), tr!("新建连接"))
                                        .h(px(32.))
                                        .text_size(px(13.))
                                        .on_click(cx.listener(|this, _, window, cx| this.open_connection_dialog(None, window, cx))),
                                )
                                .child(
                                    kit::labeled_button("empty-local-terminal", kit::Variant::Outline, Some(crate::assets::Icon::SquareTerminal), crate::keymap::with_shortcut(cx, tr!("本机终端"), "new-local-terminal"))
                                        .h(px(32.))
                                        .text_size(px(13.))
                                        .on_click(cx.listener(|this, _, window, cx| this.new_local_terminal(window, cx))),
                                ),
                        ),
                ),
            });
        // 侧栏是缓存视图，大小写在样式里（同 `sidebar` 画的那一层）
        let sidebar = AnyView::from(self.sidebar_part.clone()).cached(StyleRefinement::default().w(px(SIDEBAR_WIDTH)).h_full().flex_shrink_0());
        div()
            .size_full()
            .relative()
            .flex()
            .flex_col()
            .bg(theme::color(ui::SHELL))
            .text_color(theme::color(ui::FOREGROUND))
            .text_size(px(14.))
            .key_context("Workspace")
            .track_focus(&self.focus)
            // GPUI 在最后一次输入是键盘时把所有元素都当作没被悬停，而 Finder 的拖放事件不会切回鼠标：
            // 刚在终端敲完 cd、或按 ⌘O 切到文件管理，再从 Finder 拖文件进来，松手什么都不会发生。
            // 拖进窗口时补一个鼠标移动，把输入方式切回鼠标，终端和文件管理的 on_drop 才收得到。
            .on_drag_move::<ExternalPaths>(|event: &DragMoveEvent<ExternalPaths>, window, cx| {
                if window.last_input_was_keyboard() {
                    let position = event.event.position;
                    window.defer(cx, move |window, cx| {
                        window.dispatch_event(
                            PlatformInput::MouseMove(MouseMoveEvent { position, pressed_button: None, modifiers: Modifiers::default() }),
                            cx,
                        );
                    });
                }
            })
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(|this, _: &crate::Quit, window, cx| this.request_quit(window, cx)))
            .on_action(cx.listener(Self::minimize))
            .on_action(cx.listener(Self::toggle_full_screen))
            .on_action(cx.listener(|this, _: &ShowTerminal, window, cx| this.show_main_tab(MainTab::Terminal, window, cx)))
            .on_action(cx.listener(|this, _: &ShowFiles, window, cx| this.show_main_tab(MainTab::Files, window, cx)))
            .on_action(cx.listener(|this, _: &ShowEditor, window, cx| this.show_main_tab(MainTab::Editor, window, cx)))
            .on_action(cx.listener(|this, _: &ShowSystem, window, cx| this.show_main_tab(MainTab::System, window, cx)))
            .on_action(cx.listener(|this, _: &ShowSnippets, window, cx| this.toggle_top_panel(TopPanel::Snippets, window, cx)))
            .on_action(cx.listener(|this, _: &ShowFavorites, window, cx| this.toggle_top_panel(TopPanel::Favorites, window, cx)))
            // 框开着时 ⌘N / ⌘, 不再叠一个框上去（⌘N 还会把正在填的新建连接整个换掉）
            .on_action(cx.listener(|this, _: &NewConnection, window, cx| {
                if !this.modal_open(cx) {
                    this.open_connection_dialog(None, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &NewLocalTerminal, window, cx| this.new_local_terminal(window, cx)))
            .on_action(cx.listener(Self::select_nth_tab))
            .on_action(cx.listener(|this, _: &NextTab, window, cx| this.cycle_tab(1, window, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, window, cx| this.cycle_tab(-1, window, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, window, cx| {
                if !this.modal_open(cx) {
                    this.open_settings(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleSidebar, window, cx| this.toggle_sidebar(window, cx)))
            .on_action(cx.listener(|this, _: &OpenQuickConnect, window, cx| this.toggle_quick_connect(window, cx)))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed))
            .capture_key_down(cx.listener(Self::capture_key))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    // 收起 = 整个侧栏不画，展开按钮挪到顶栏红绿灯右边（`top_bar`）
                    .when(!sidebar_collapsed, |row| row.child(sidebar))
                    .child(cached_part::stacked(
                        // 上边距算在顶栏里（顶栏是拖动区，窗口最上面那条也要能拖），见 `top_bar`
                        AnyView::from(self.top_bar_part.clone()).cached(StyleRefinement::default().size_full()).into_any_element(),
                        self.top_bar_height.clone(),
                        // 紧凑标题栏和下面的页面连成一片（在终端上时底色同终端），不隔开
                        px(if compact { 0. } else { 10. }),
                        div().size_full().flex().flex_col().child(page).into_any_element(),
                    )),
            )
            .when_some(overlay, |root, overlay| root.child(overlay))
            .when_some(menu, |root, menu| root.child(menu))
            // 快速连接：浮在中间偏上，点面板外面关掉
            .when(self.overlays.quick_connect(), |root| {
                root.child(
                    div()
                        .id("quick-connect-layer")
                        .absolute()
                        .inset_0()
                        .occlude()
                        .flex()
                        .justify_center()
                        // 不让下面那层拦截点击的 div 被拉成整列高：面板正下方也算「外面」
                        .items_start()
                        .pt(px(quick_connect::top_offset(f32::from(window.viewport_size().height))))
                        .on_mouse_down(MouseButton::Left, cx.listener(|this, _, window, cx| this.close_quick_connect(window, cx)))
                        .child(div().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(self.quick_connect.clone())),
                )
            })
            .when_some(self.overlays.dialog_view(), |root, dialog| root.child(dialog))
            .child(self.prompts.clone())
    }
}

/// 没会话时页面中间的提示：侧栏收起时没有连接列表可点，提快速连接（它有快捷键才提）。
fn empty_page_hint(sidebar_collapsed: bool, quick_connect: Option<String>) -> String {
    match (sidebar_collapsed, quick_connect) {
        (false, _) => tr!("点击左侧连接或创建新连接开始使用").into(),
        (true, Some(keys)) => tr!("按 {} 快速连接，或新建连接开始使用", keys),
        (true, None) => tr!("新建连接开始使用").into(),
    }
}

/// 主窗口里开着几个标签（「更新并重启」的提示框里说会关掉几个）。别在工作区自己更新的时候调（会去读它）。
pub(crate) fn tab_count(window: &Window, cx: &App) -> usize {
    workspace_of(window, cx).map_or(0, |workspace| workspace.read(cx).tabs.len())
}

/// 编辑器里没保存的文件个数：更新会重启 SSHL，先存或关掉它们。
pub(crate) fn unsaved_files(window: &Window, cx: &App) -> usize {
    workspace_of(window, cx).map_or(0, |workspace| workspace.read(cx).editor.read(cx).unsaved(None).len())
}

/// 窗口里的工作区（在不经过工作区的地方用：全局的菜单动作、检查更新、测试口）。
fn workspace_of(window: &Window, cx: &App) -> Option<Entity<Workspace>> {
    window.root::<gpui_base::Root>().flatten().and_then(|root| root.read(cx).view().clone().downcast::<Workspace>().ok())
}

/// 测试口的 `edit <路径>`：同在文件管理里双击当前标签那台服务器上的这个文件。
#[cfg(any(debug_assertions, feature = "devhook"))]
pub(crate) fn edit_remote(path: &str, window: &mut Window, cx: &mut App) -> Result<(), String> {
    let workspace = workspace_of(window, cx).ok_or("no workspace")?;
    workspace.update(cx, |workspace, cx| {
        let id = workspace.tabs.active_id().map(str::to_string).ok_or("no tab")?;
        if workspace.tabs.get(&id).is_none_or(|session| session.local) {
            return Err("not a remote tab".into());
        }
        let session = workspace.file_session(&id, cx).ok_or("not connected")?;
        let name = path.rsplit('/').next().unwrap_or(path).to_string();
        workspace.editor.update(cx, |editor, cx| editor.open(crate::files::EditRequest { session, path: path.to_string(), name }, window, cx));
        Ok(())
    })
}

/// 关标签、退出时问「要保存吗」的标题：一个文件写它的名字，几个写个数。
fn unsaved_title(names: &[String]) -> String {
    match names {
        [name] => tr!("要保存对「{}」的修改吗？", name),
        names => tr!("有 {} 个文件还没保存", names.len()),
    }
}

/// 退出前要不要问：开着标签时问（返回要说的话），没有标签不问。
fn quit_question(tabs: usize) -> Option<String> {
    (tabs > 0).then(|| tr!("开着的 {} 个标签会关闭，连着的会话会断开。", tabs))
}

/// 按设置和系统外观定界面是浅色还是深色。变了才动：换掉 gpui-base 的颜色（输入框的字、光标）并重画。
fn sync_appearance(window: &Window, cx: &mut App) {
    // 访达工具栏按钮的图标跟系统外观（访达跟的是系统，不是 SSHL 设置里的外观；SSHL 不改窗口外观，这里拿到的就是系统的）
    crate::launchers::follow_system_appearance(matches!(window.appearance(), gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark));
    let dark = settings::get(cx).appearance.is_dark(window.appearance());
    if theme::set_dark(dark) {
        gpui_base::Theme::global_mut(cx).tokens = theme::base_tokens(dark);
        cx.refresh_windows();
    }
}

#[cfg(test)]
mod tests {
    use gpui::{Action, KeyContext, Keymap, Keystroke};

    use super::*;

    /// 红绿灯和顶栏竖直居中对齐：平常对 7pt 上边距 + 34pt 高的顶栏，紧凑标题栏对 32pt 高的细条（同 Ghostty 离左、离顶 9pt）。
    #[test]
    fn traffic_lights_sit_in_the_middle_of_the_top_bar() {
        let center = |compact| f32::from(traffic_light_position(compact).y) + TRAFFIC_LIGHT_HEIGHT / 2.;
        assert_eq!(center(false), TOPBAR_TOP_BESIDE_TRAFFIC_LIGHTS + 34. / 2.);
        assert_eq!(center(true), COMPACT_BAR_HEIGHT / 2.);
        assert_eq!(traffic_light_position(true), point(px(9.), px(9.)));
        assert_eq!(traffic_light_position(false), point(px(16.), px(17.)), "平常的位置不变（侧栏顶上那一行按它排）");
        // 顶栏从红绿灯右边开始排：留出三个按钮（各 14pt，间隔 9pt）再加一点空
        let lights_right = |compact| f32::from(traffic_light_position(compact).x) + 3. * TRAFFIC_LIGHT_HEIGHT + 2. * 9.;
        assert!(COMPACT_TRAFFIC_LIGHTS_WIDTH > lights_right(true));
        assert!(TRAFFIC_LIGHTS_WIDTH > lights_right(false));
    }

    #[test]
    fn unsaved_files_are_named_when_there_is_only_one() {
        assert_eq!(unsaved_title(&["nginx.conf".into()]), "要保存对「nginx.conf」的修改吗？");
        assert_eq!(unsaved_title(&["a.conf".into(), "b.conf".into()]), "有 2 个文件还没保存");
    }

    #[test]
    fn quitting_asks_only_when_tabs_are_open() {
        assert_eq!(quit_question(0), None, "没有标签：直接退");
        assert_eq!(quit_question(3).as_deref(), Some("开着的 3 个标签会关闭，连着的会话会断开。"));
        assert!(quit_question(1).is_some());
    }

    #[test]
    fn local_tabs_switch_between_terminal_and_system_only() {
        assert_eq!(main_tabs_for(true, false), [MainTab::Terminal, MainTab::System], "本机没有文件管理");
        assert_eq!(main_tabs_for(true, true), [MainTab::Terminal, MainTab::System], "本机也没有编辑器");
        assert_eq!(main_tabs_for(false, false), [MainTab::Terminal, MainTab::Files, MainTab::System]);
        assert_eq!(
            main_tabs_for(false, true),
            [MainTab::Terminal, MainTab::Files, MainTab::Editor, MainTab::System],
            "开着文件时多一个编辑器，排在文件管理后面"
        );
    }

    #[test]
    fn empty_page_mentions_quick_connect_only_when_it_has_a_shortcut() {
        assert_eq!(empty_page_hint(false, Some("⌘K".into())), "点击左侧连接或创建新连接开始使用", "侧栏开着：点左边的连接");
        assert_eq!(empty_page_hint(true, Some("⌃⌥K".into())), "按 ⌃⌥K 快速连接，或新建连接开始使用", "写的是设置里改过的键");
        assert_eq!(empty_page_hint(true, None), "新建连接开始使用", "快速连接没有快捷键就不提");
    }

    #[test]
    fn cmd_numbers_switch_tabs_and_cmd_letters_switch_views() {
        // 终端自己的 ⌘ 键（⌘C / ⌘F / ⌘0 …）不能把这些抢走
        let keymap = Keymap::new(crate::keymap::default_bindings());
        let stack: Vec<KeyContext> = ["Root", "Workspace", "Terminal"].iter().map(|c| KeyContext::parse(c).unwrap()).collect();
        let first = |key: &'static str| -> Option<Box<dyn Action>> {
            let bindings = keymap.bindings_for_input(&[Keystroke::parse(key).unwrap()], &stack).0;
            bindings.first().map(|b| b.action().boxed_clone())
        };
        for (key, n) in ["cmd-1", "cmd-2", "cmd-3", "cmd-4", "cmd-5", "cmd-6", "cmd-7", "cmd-8", "cmd-9"].into_iter().zip(1..) {
            let action = first(key).unwrap_or_else(|| panic!("{key} 没有绑定"));
            assert!(action.partial_eq(&SelectTab(n)), "{key} 应切到第 {n} 个标签，实际是 {}", action.name());
        }
        let name = |key: &'static str| first(key).map(|a| a.name());
        assert_eq!(name("cmd-i"), Some("workspace::ShowTerminal"));
        assert_eq!(name("cmd-o"), Some("workspace::ShowFiles"));
        assert_eq!(name("cmd-p"), Some("workspace::ShowSystem"));
        assert_eq!(name("cmd-shift-p"), Some("workspace::ShowSnippets"));
        assert_eq!(name("cmd-shift-d"), Some("workspace::ShowFavorites"));
        assert_eq!(name("cmd-t"), Some("workspace::NewLocalTerminal"), "⌘T 新标签 = 本机终端（打开 SSHL 默认就是一个本机终端标签）");
        assert_eq!(name("cmd-n"), Some("workspace::NewConnection"), "⌘N 是新建连接");
        assert_eq!(name("cmd-0"), Some("terminal::ZoomReset"), "⌘0 还是终端的字号复原，不是标签");
    }
}

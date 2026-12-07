//! 终端视图：铺满内容区的直角卡片（颜色跟着设置里的配色），四边 4px 内边距。左、右、上的内边距用边缘格子的底色延伸
//! （全屏 TUI 的 cursorline 贴到卡片边）；底边那 4px 不延伸，是卡片的底色。

use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::StreamExt;
use futures::channel::mpsc::{UnboundedSender, unbounded};
use futures::channel::oneshot;
use gpui::{
    AccessibleAction, AnyElement, App, AppContext, AvailableSpace, BorderStyle, BorrowAppContext, Bounds, ClipboardEntry, ClipboardItem, Context, Corners, DispatchPhase, Element, ElementId, ElementInputHandler,
    DragMoveEvent, Entity, EntityInputHandler, EventEmitter, ExternalPaths, FocusHandle, Focusable, GlobalElementId, Hitbox, HitboxBehavior, Hsla,
    InspectorElementId, InteractiveElement, IntoElement, KeyBinding, KeyDownEvent, LayoutId, LineLayout, ModifiersChangedEvent, MouseButton, PathBuilder,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, NoAction, ParentElement, Pixels, Point, Render, ScrollEvent, ShapedLine, ShapedRun, SharedString,
    Role, StatefulInteractiveElement, StrikethroughStyle, Style, StyleRefinement, Styled, Subscription, Task, TextAlign, TextRun, TextStyleRefinement, UTF16Selection, UnderlineStyle, Window, WindowTextSystem, actions, div,
    fill, font, point, prelude::FluentBuilder, px, quad, relative, size,
};
use gpui_base::input::{Input as TextInput, InputEvent, InputState};
use libghostty_vt::{key, mouse};
use sshl_core::error::AppError;
use sshl_core::known_hosts::{HostKeyCheck, HostKeyPrompt, HostKeyQuestion};
use sshl_core::local_shell::{self, LocalOptions, LocalShell};
use sshl_core::ssh::{self, ConnectionDetails, ShellHandle, TerminalSink};

use super::blocks::{self, Block};
use super::box_drawing::{self, BoxChar};
use super::engine::{self, GridSize, Input, MouseAction, MouseInput, TerminalHandle};
use super::frame::{Cell, Frame, Link, LinkClick, MatchSpan, Rgb, Row, SearchInfo, flags, link_at, link_click, openable};
use super::glyphs::{self, Fonts, GlyphCache, Shaped};
use super::keys;
use super::local_path;
use crate::assets::Icon;
use crate::backend;
use crate::prompts::{self, Options};
use crate::settings::{self, Settings};
use crate::theme::term::{Theme, hsla};
use crate::theme::{self, TERMINAL_PADDING};
use crate::ui as kit;

actions!(terminal, [Copy, Paste, SelectAll, Find, FindNext, FindPrev, FindClose, ZoomIn, ZoomOut, ZoomReset]);

pub(crate) const CONTEXT: &str = "Terminal";
/// 搜索条（⌘F）。它和终端是并排的兄弟，不在终端的上下文里：在里面敲的字不会被终端的按键处理发给远端。
pub(crate) const SEARCH_CONTEXT: &str = "TerminalSearch";

/// 终端里写死的按键绑定（拷贝、查找、字号这些能在设置里改，在 `keymap.rs`）。Tab / Shift-Tab 被 gpui-base 的 Root 绑去切换焦点，
/// 在终端里压掉，让它们落到 key_down 编码给远端（补全、反向补全）。
pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        // 绑在比 gpui-base 输入框更深的上下文里，压过它自己的回车 / Esc
        KeyBinding::new("enter", FindNext, Some("TerminalSearch > Input")),
        KeyBinding::new("shift-enter", FindPrev, Some("TerminalSearch > Input")),
        KeyBinding::new("escape", FindClose, Some("TerminalSearch > Input")),
        // 搜索条里 Tab 同回车（下一个 / 上一个）：不让 Root 把焦点切到别处（搜索条还开着，敲的字却进了侧栏搜索框），
        // 也不能绑 NoAction——那样 Tab 落进输入框，搜的词里多出一个制表符
        KeyBinding::new("tab", FindNext, Some("TerminalSearch > Input")),
        KeyBinding::new("shift-tab", FindPrev, Some("TerminalSearch > Input")),
        KeyBinding::new("tab", NoAction, Some(CONTEXT)),
        KeyBinding::new("shift-tab", NoAction, Some(CONTEXT)),
    ]
}

// 测试口用：把选中文字打进日志（不碰系统剪贴板）。
#[cfg(any(debug_assertions, feature = "devhook"))]
actions!(terminal, [LogSelection]);

const BLINK_INTERVAL: Duration = Duration::from_millis(530);

/// 清掉命令行上敲了一半的字：^E 移到行尾、^U 删到行首（同 ⌘→ ⌘⌫，`keys::text_shortcut`）。zsh、bash、fish 的默认键位都认，
/// 没有行编辑的 sh 里 ^U 是终端驱动的「删整行」，^E 跟着一起删掉。
const CLEAR_LINE: &str = "\x05\x15";

/// 终端字体度量：一格多宽、一行多高。按设备像素取整，相邻格子的底色之间不留发丝缝。
#[derive(Clone, Debug, PartialEq)]
pub struct Metrics {
    pub font_size: Pixels,
    pub cell_width: Pixels,
    pub line_height: Pixels,
    pub scale: f32,
}

impl Metrics {
    pub fn measure(window: &mut Window, cx: &App) -> Self {
        let settings = crate::settings::get(cx);
        let scale = window.scale_factor();
        let size = px(settings.font_size);
        let text = window.text_system();
        let id = text.resolve_font(&font(settings.font_family.clone()));
        let advance = text.advance(id, size, 'm').map(|s| s.width).unwrap_or(size * 0.6);
        let height = text.ascent(id, size) + text.descent(id, size).abs();
        let snap = |v: Pixels| px((f32::from(v) * scale).round().max(1.0) / scale);
        Self { font_size: size, cell_width: snap(advance), line_height: snap(height), scale }
    }

    /// 在 `available` 大小的区域里能排下的网格（四边扣掉内边距）。
    pub fn grid(&self, available: gpui::Size<Pixels>) -> GridSize {
        let pad = px(TERMINAL_PADDING) * 2.;
        let cols = ((available.width - pad) / self.cell_width).floor().max(1.0) as u16;
        let rows = ((available.height - pad) / self.line_height).floor().max(1.0) as u16;
        GridSize {
            cols,
            rows,
            cell_width: (f32::from(self.cell_width) * self.scale).round() as u32,
            cell_height: (f32::from(self.line_height) * self.scale).round() as u32,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Connected { session_id: String },
    /// 本机 shell 在跑。
    Local,
    Failed(String),
    Closed,
}

pub enum TerminalEvent {
    Connected,
    Failed(String),
    /// 用户在主机身份确认框里取消了：不连，也不用再报错。
    Declined,
    /// 从 Finder 拖到终端上的文件（本地路径），由工作区传到终端当前目录。
    FilesDropped(Vec<String>),
    /// 断开后在终端里按了回车：请工作区在这个标签里重连。
    ReconnectRequested,
    /// 本机 shell 退出了（exit、^D）：工作区关掉标签。
    Closed,
    /// 连着的 SSH 会话没了，带着它的 id：远端关了 / 掉线，或者原地重连换上了新会话（旧的到此为止）。
    /// 工作区据此让文件管理、系统页忘掉它；终端变成 Closed 之后自己的 `session_id()` 已经是 None 了。
    SessionEnded(String),
    /// 光标行出现 / 离开密码提示（当前状态见 `password_prompt()`）。
    PasswordPrompt,
}

enum UiMsg {
    Engine(engine::Event),
    /// 第几个连接（`Sink::connection`）的通道结束了。
    Closed(u64),
}

/// shell 输出的去处，一个连接一个（原地重连换新的）。旧连接的事不能算到新连接头上：旧通道卡在写一大段粘贴上
/// （断网时等不到 SSH 窗口），重连好了它才报错结束，不能把好好的新会话标成断开；它晚到的输出也不能画在新 shell 的屏幕上
/// （复位过的模式又被打开，终端对它的应答写给了新 shell）。
struct Sink {
    output: std::sync::mpsc::Sender<Input>,
    ui: UnboundedSender<UiMsg>,
    /// 第几个连接。
    connection: u64,
    /// 已经换成新连接了（`retire`）：之后的输出丢掉。和发 `Input::Rebind` 在同一把锁里改，
    /// 之前交出去的输出一定排在 Rebind 前面（终端线程先把它们解析完再换通道）。
    retired: Mutex<bool>,
}

impl Sink {
    fn new(output: std::sync::mpsc::Sender<Input>, ui: UnboundedSender<UiMsg>, connection: u64) -> Self {
        Self { output, ui, connection, retired: Mutex::new(false) }
    }

    /// 换新连接：把 `rebind` 交给终端线程，这个连接之后的输出不再交过去。
    fn retire(&self, rebind: Input) {
        let mut retired = self.retired.lock().unwrap();
        *retired = true;
        let _ = self.output.send(rebind);
    }
}

impl TerminalSink for Sink {
    fn data(&self, bytes: &[u8]) {
        let retired = self.retired.lock().unwrap();
        if !*retired {
            let _ = self.output.send(Input::Output(bytes.to_vec()));
        }
    }

    fn closed(&self, code: Option<u32>, reason: String) {
        tracing::info!("terminal closed code={code:?} reason={reason}");
        let _ = self.ui.unbounded_send(UiMsg::Closed(self.connection));
    }
}

static NEXT_ATTEMPT: AtomicU64 = AtomicU64::new(1);

/// 拖文件到终端上时盖在上面的提示。
fn drop_hint() -> impl IntoElement {
    div()
        .absolute()
        .inset_0()
        .border_2()
        .border_color(theme::color(theme::ui::PRIMARY))
        .bg(theme::alpha(theme::ui::PRIMARY, 0.12))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .px_4()
                .py_2()
                .rounded(px(10.))
                .bg(theme::color(theme::ui::CARD))
                .text_color(theme::color(theme::ui::FOREGROUND))
                .text_size(px(14.))
                .shadow_md()
                .child(tr!("松开上传到终端当前目录")),
        )
}

/// 主机身份确认：后端握手时问到这里，在界面线程弹应用内确认框，答案送回去。
fn host_key_prompt(window: &mut Window, cx: &mut Context<TerminalView>) -> HostKeyPrompt {
    let (tx, mut rx) = unbounded::<(HostKeyQuestion, oneshot::Sender<bool>)>();
    cx.spawn_in(window, async move |_, cx| {
        while let Some((question, reply)) = rx.next().await {
            let answer = cx.update(|window, cx| prompts::confirm(window, cx, host_key_options(&question)));
            let trusted = match answer {
                Ok(answer) => answer.await.unwrap_or(false),
                Err(_) => false,
            };
            let _ = reply.send(trusted);
        }
    })
    .detach();
    Arc::new(move |question| {
        let tx = tx.clone();
        Box::pin(async move {
            let (reply, answer) = oneshot::channel();
            if tx.unbounded_send((question, reply)).is_err() {
                return false;
            }
            answer.await.unwrap_or(false)
        })
    })
}

fn host_key_options(question: &HostKeyQuestion) -> Options {
    let host = if question.port == 22 { question.host.clone() } else { format!("{}:{}", question.host, question.port) };
    let fingerprint = tr!("{} 密钥指纹\n{}", question.key_type, question.fingerprint);
    if question.changed {
        let mut options = Options::new(tr!("{} 的主机密钥变了", host))
            .message(tr!("和上次记录的不一样。可能是服务器重装或换了密钥，也可能有人在冒充它（中间人攻击）。不确定就取消，先问问服务器管理员。\n\n{}", fingerprint))
            .confirm(tr!("信任新密钥"));
        options.destructive = true;
        options
    } else {
        Options::new(tr!("第一次连接 {}", host))
            .message(tr!("请核对服务器的密钥指纹，确认无误再连接。\n\n{}", fingerprint))
            .confirm(tr!("信任并连接"))
    }
}

pub struct TerminalView {
    handle: TerminalHandle,
    shell: ShellHandle,
    /// 本机终端（不是 SSH）。
    local: Option<LocalShell>,
    /// shell 输出的去处（终端线程 + 界面消息），重连时接到新通道上。
    sink: Arc<Sink>,
    connect_task: Option<Task<()>>,
    frame: Arc<Frame>,
    focus: FocusHandle,
    pub status: Status,
    pub attempt_id: String,
    grid: GridSize,
    /// 网格左上角在窗口里的位置（上一帧），鼠标坐标据此换算。
    grid_origin: Point<Pixels>,
    metrics: Option<Metrics>,
    /// `metrics` 量的是哪个字体（设置里的字体名）。字体、字号、缩放都没变就不重量：每帧量要查字体、量字宽。
    family: SharedString,
    blink_on: bool,
    blink_reset: Instant,
    /// 上次渲染时终端有没有焦点（窗口在前台）。没焦点时光标画成不闪的细线，闪烁定时器不用再触发重绘。
    focused: bool,
    /// 输入法正在组的字（还没上屏）。
    marked: Option<String>,
    password_prompt: bool,
    /// 正从 Finder 拖文件到终端上方（画「松开上传」的提示）。
    drop_hover: bool,
    scroll_remainder: f32,
    /// 搜索条（⌘F）的输入框；`search_open` 时显示在右上角。
    search: Entity<InputState>,
    search_open: bool,
    _subscriptions: Vec<Subscription>,
    /// 按住 ⌘ 时鼠标下的纯文本网址（画下划线、手形光标）。
    hover_link: Option<Link>,
    /// 鼠标最近一次在终端上的位置（窗口坐标）；移出终端是 None。按下 / 松开 ⌘ 时据此重新找链接。
    pointer: Option<Point<Pixels>>,
    /// ⌘ 按着。
    cmd_down: bool,
    /// 这次左键按下是 ⌘ 点链接（按下的位置）：之后的拖动和松开都不交给选区、也不上报给程序，松开时打开。
    link_press: Option<Point<Pixels>>,
    /// 在终端里按下、交给了终端线程（选区或程序）还没松开的键：拖出终端之后的移动和松开也交过去。
    drag_button: Option<MouseButton>,
    /// 终端线程现在用的配色。
    theme: &'static Theme,
    /// 屏幕上的字，`BAND_ROWS` 行一块（`TextBand`）；帧换了由 `sync_bands` 分下去。
    bands: Vec<Entity<TextBand>>,
    _tasks: Vec<Task<()>>,
}

impl EventEmitter<TerminalEvent> for TerminalView {}

impl Focusable for TerminalView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalView {
    pub fn connect(details: ConnectionDetails, grid: GridSize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (mut view, shell_rx) = Self::new(grid, window, cx);
        view.start_connection(details, shell_rx, window, cx);
        view
    }

    /// 本机终端：起登录 shell（`cwd` 为 None 时在主目录）。起不来时状态是 Failed。
    pub fn local(cwd: Option<std::path::PathBuf>, grid: GridSize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (mut view, shell_rx) = Self::new(grid, window, cx);
        let options = LocalOptions { cwd, cols: grid.cols, rows: grid.rows, program: None };
        match local_shell::spawn(options, shell_rx, view.sink.clone()) {
            Ok(shell) => {
                view.local = Some(shell);
                view.status = Status::Local;
            }
            Err(error) => view.status = Status::Failed(error.to_string()),
        }
        view
    }

    fn new(grid: GridSize, window: &mut Window, cx: &mut Context<Self>) -> (Self, ssh::ShellReceiver) {
        let (shell, shell_rx) = ssh::shell_channel();
        let (ui_tx, mut ui_rx) = unbounded::<UiMsg>();
        let notify_tx = ui_tx.clone();
        let theme = settings::get(cx).terminal_theme();
        let handle = engine::spawn(grid, shell.clone(), theme, move |event| {
            let _ = notify_tx.unbounded_send(UiMsg::Engine(event));
        });
        let sink = Arc::new(Sink::new(handle.sender(), ui_tx, 0));

        let events_task = cx.spawn(async move |this, cx| {
            while let Some(msg) = ui_rx.next().await {
                let alive = this.update(cx, |view, cx| match msg {
                    UiMsg::Engine(engine::Event::Frame) => {
                        let frame = view.handle.take_frame();
                        if frame.cursor != view.frame.cursor {
                            view.show_cursor();
                        }
                        view.frame = frame;
                        view.sync_bands(cx);
                        // 内容滚动了，链接可能不在原处
                        if view.hover_link.is_some() {
                            view.update_hover_link(cx);
                        }
                        if view.frame.password_prompt != view.password_prompt {
                            view.password_prompt = view.frame.password_prompt;
                            cx.emit(TerminalEvent::PasswordPrompt);
                        }
                        cx.notify();
                    }
                    UiMsg::Engine(engine::Event::Bell) => {}
                    // 程序往剪贴板写（OSC 52）；测试口开着时只记日志、不碰系统剪贴板（同点链接）
                    UiMsg::Engine(engine::Event::Clipboard(text)) => {
                        if crate::test_hook_on() {
                            tracing::info!("clipboard write: {text}");
                        } else {
                            cx.write_to_clipboard(ClipboardItem::new_string(text));
                        }
                    }
                    // 已经换掉的连接结束了：不关新连接的事
                    UiMsg::Closed(connection) if connection != view.sink.connection => {}
                    UiMsg::Closed(_) => {
                        if view.status == Status::Local {
                            // 本机 shell 退出了：工作区直接关掉标签（同 Ghostty / Terminal）
                            view.status = Status::Closed;
                            cx.emit(TerminalEvent::Closed);
                        } else if let Status::Connected { session_id } = &view.status {
                            let ended = session_id.clone();
                            view.status = Status::Closed;
                            view.notice(tr!("连接已断开 · 按 Enter 重新连接"));
                            cx.emit(TerminalEvent::SessionEnded(ended));
                            cx.notify();
                        }
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });

        let blink_task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK_INTERVAL).await;
                let alive = this.update(cx, |view, cx| {
                    if !view.focused {
                        // 没焦点：光标不闪，不白白重绘整个窗口（焦点回来时本来就会重绘，闪烁接着来）
                        view.blink_on = true;
                    } else if view.blink_reset.elapsed() < BLINK_INTERVAL {
                        // 刚按过键 / 光标刚动过：这一拍不熄，移动中的光标一直看得见
                    } else if view.frame.cursor.is_some_and(|c| c.visible && c.blinking) {
                        view.blink_on = !view.blink_on;
                        cx.notify();
                    } else if !view.blink_on {
                        view.blink_on = true;
                        cx.notify();
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });

        let focus = cx.focus_handle();
        cx.on_focus(&focus, window, |view, _, cx| {
            view.handle.send(Input::Focus(true));
            view.show_cursor();
            cx.notify();
        })
        .detach();
        cx.on_blur(&focus, window, |view, _, cx| {
            view.handle.send(Input::Focus(false));
            // 组字到一半焦点走了（⌘F、切标签、点了别处）：这次组字作废。GPUI 不替我们收掉，留着的话回来后它一直当作
            // 还在组字，回车、^C、方向键先交给输入法、再被 key_down 丢掉，直到敲一个能上屏的字
            view.marked = None;
            cx.notify();
        })
        .detach();

        let search = crate::ui::input(|| tr!("查找"), window, cx);
        let search_subscription = cx.subscribe(&search, |view, search, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && view.search_open {
                view.handle.send(Input::Search(search.read(cx).value().to_string()));
            }
        });

        // 窗口退到后台（⌘ 点链接后浏览器抢了前台）：之后松开 ⌘ 我们收不到，回来时下划线不能还留着
        let activation = cx.observe_window_activation(window, |view, window, cx| {
            if !window.is_window_active() {
                view.cmd_down = false;
                view.link_press = None;
                view.update_hover_link(cx);
            }
        });

        // 换了配色（设置对话框里预览、保存、关掉还原）：每个终端都换，不在前台的标签也换，切过去时已经是新颜色
        let theme_watch = cx.observe_global::<Settings>(|view, cx| {
            let theme = settings::get(cx).terminal_theme();
            if theme.id != view.theme.id {
                view.theme = theme;
                view.handle.send(Input::Theme(theme));
                cx.notify();
            }
        });

        let view = Self {
            handle,
            shell,
            local: None,
            sink,
            connect_task: None,
            frame: Arc::new(Frame::default()),
            focus,
            status: Status::Connecting,
            attempt_id: String::new(),
            grid,
            grid_origin: Point::default(),
            metrics: None,
            family: SharedString::default(),
            blink_on: true,
            blink_reset: Instant::now(),
            focused: false,
            marked: None,
            password_prompt: false,
            drop_hover: false,
            scroll_remainder: 0.0,
            search,
            search_open: false,
            _subscriptions: vec![search_subscription, activation, theme_watch],
            hover_link: None,
            pointer: None,
            cmd_down: false,
            link_press: None,
            drag_button: None,
            theme,
            bands: Vec::new(),
            _tasks: vec![events_task, blink_task],
        };
        (view, shell_rx)
    }

    /// 帧换了：每块字（`TextBand`，`BAND_ROWS` 行）换上自己那几行和搜索高亮，真变了的才通知它重画。
    fn sync_bands(&mut self, cx: &mut Context<Self>) {
        let frame = self.frame.clone();
        let spans: &[MatchSpan] = frame.search.as_ref().map_or(&[], |search| &search.spans);
        self.bands.truncate(frame.rows.len().div_ceil(BAND_ROWS));
        for (index, rows) in frame.rows.chunks(BAND_ROWS).enumerate() {
            let spans = band_spans(spans, index * BAND_ROWS, rows.len());
            match self.bands.get(index) {
                Some(band) => band.update(cx, |band, cx| {
                    if band.set(rows, spans) {
                        cx.notify();
                    }
                }),
                None => {
                    let mut band = TextBand::default();
                    band.set(rows, spans);
                    self.bands.push(cx.new(|_| band));
                }
            }
        }
    }

    /// 发起连接（首次 / 重连），结果更新状态并通知工作区。
    fn start_connection(&mut self, details: ConnectionDetails, shell_rx: ssh::ShellReceiver, window: &mut Window, cx: &mut Context<Self>) {
        let mut details = details;
        details.cols = u32::from(self.grid.cols);
        details.rows = u32::from(self.grid.rows);
        self.attempt_id = format!("connect-{}", NEXT_ATTEMPT.fetch_add(1, Ordering::Relaxed));
        self.status = Status::Connecting;
        let attempt = self.attempt_id.clone();
        let shell = self.shell.clone();
        let sink = self.sink.clone();
        let host_key = HostKeyCheck::user(Some(host_key_prompt(window, cx)));
        let connecting = backend::spawn(async move {
            ssh::connect(&backend::get().state, details, &attempt, shell, shell_rx, sink, host_key).await
        });
        self.connect_task = Some(cx.spawn(async move |this, cx| {
            let result = connecting.await;
            let _ = this.update(cx, |view, cx| {
                match result {
                    Some(Ok(session_id)) => {
                        view.status = Status::Connected { session_id };
                        cx.emit(TerminalEvent::Connected);
                    }
                    Some(Err(AppError::HostKeyDeclined)) => {
                        view.status = Status::Failed(tr!("未信任主机").into());
                        view.notice(tr!("没有信任主机密钥 · 按 Enter 重试"));
                        cx.emit(TerminalEvent::Declined);
                    }
                    Some(Err(error)) => {
                        let message = error.to_string();
                        view.notice(&failure_notice(&error));
                        view.status = Status::Failed(message.clone());
                        cx.emit(TerminalEvent::Failed(message));
                    }
                    None => {
                        view.status = Status::Failed(tr!("后台任务异常退出").into());
                        cx.emit(TerminalEvent::Failed(tr!("后台任务异常退出").into()));
                    }
                }
                cx.notify();
            });
        }));
    }

    /// 断开之后在原来的终端里重连：屏幕和回滚历史都留着，新连接的输出接在下面。
    pub fn reconnect(&mut self, details: ConnectionDetails, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.status, Status::Connecting) {
            return;
        }
        let shell_rx = self.rebind(cx);
        self.notice(tr!("正在重新连接…"));
        self.start_connection(details, shell_rx, window, cx);
        cx.notify();
    }

    /// 换上新的 shell 通道和输出去处：终端复位模式，之后的输入、应答写到新通道；旧连接晚到的输出、断开都不再算数。
    /// 还连着的旧会话到此为止（关掉它的终端通道，整条连接跟着断）：报 `SessionEnded`——它的断开不会再报上来了
    /// （探活失败后原地重连、标签右键「重新连接」时，旧连接的结束晚到、被当成换掉的连接丢掉）。
    fn rebind(&mut self, cx: &mut Context<Self>) -> ssh::ShellReceiver {
        if let Status::Connected { session_id } = &self.status {
            cx.emit(TerminalEvent::SessionEnded(session_id.clone()));
        }
        let (shell, shell_rx) = ssh::shell_channel();
        self.shell.close();
        self.shell = shell.clone();
        self.sink.retire(Input::Rebind(shell));
        self.sink = Arc::new(Sink::new(self.handle.sender(), self.sink.ui.clone(), self.sink.connection + 1));
        shell_rx
    }

    /// 是否已断开（远端关闭、重连失败、没信任主机）：标签还在，按回车可重连。
    pub fn is_disconnected(&self) -> bool {
        matches!(self.status, Status::Closed | Status::Failed(_))
    }

    /// 命令片段、收藏的 `cd`、系统页的 sudo 命令发到终端：按粘贴发（多行命令不会一行一行地先执行），`execute` 时再补一个回车。断开时不发。
    /// 先清掉命令行上敲了一半的字（`CLEAR_LINE`），不然和命令拼在一起：敲了 `ls` 没回车，再点收藏就成了 `lscd …`。
    /// 命令片段的「只填入」（`execute` 为假）也一样，命令行上就是这条命令（用户 2026-12-05：命令片段也要无视之前输入的内容）；
    /// 多行的、程序又没开括号粘贴时先问：换行会被当成回车，除了最后一行都会马上执行。
    pub fn send_command(&mut self, command: &str, execute: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_disconnected() || (self.session_id().is_none() && !self.is_local()) {
            return;
        }
        if send_needs_confirmation(command, execute, self.frame.bracketed_paste) {
            self.paste_text(command.to_string(), true, window, cx);
            return;
        }
        self.input(Input::Text(CLEAR_LINE.into()));
        self.input(Input::Paste(command.to_string()));
        if execute {
            self.input(Input::Text("\r".into()));
        }
    }

    /// 在终端里另起一行写一句灰色的提示（不经过远端）。
    fn notice(&mut self, text: &str) {
        self.handle.send(Input::Notice(text.into()));
    }

    pub fn session_id(&self) -> Option<&str> {
        match &self.status {
            Status::Connected { session_id } => Some(session_id),
            _ => None,
        }
    }

    pub fn password_prompt(&self) -> bool {
        self.password_prompt
    }

    pub fn is_local(&self) -> bool {
        self.local.is_some()
    }

    /// 本机终端前台在跑的程序（不是 shell 自己时）：关标签前问一声。
    pub fn local_busy(&self) -> Option<String> {
        self.local.as_ref().filter(|_| self.status == Status::Local)?.foreground_program()
    }

    /// 本机终端此刻的目录：新开的本机标签从这里开始。
    pub fn local_cwd(&self) -> Option<std::path::PathBuf> {
        self.local.as_ref()?.cwd()
    }

    /// 关闭：结束终端通道（远端会话随之断开）。
    pub fn close(&self) {
        self.shell.close();
    }

    /// 光标亮起来，并且闪烁从头计时。
    fn show_cursor(&mut self) {
        self.blink_on = true;
        self.blink_reset = Instant::now();
    }

    fn input(&mut self, input: Input) {
        self.show_cursor();
        self.handle.send(input);
    }

    fn resize(&mut self, grid: GridSize, origin: Point<Pixels>) {
        self.grid_origin = origin;
        if grid != self.grid {
            self.grid = grid;
            self.handle.send(Input::Resize(grid));
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.marked.is_some() {
            return;
        }
        // 断开了：回车重连，其他键不往已经关掉的通道里送
        if self.is_disconnected() {
            if event.keystroke.key == "enter" && !event.keystroke.modifiers.modified() {
                cx.emit(TerminalEvent::ReconnectRequested);
            }
            if !event.keystroke.modifiers.platform {
                cx.stop_propagation();
            }
            return;
        }
        if let Some(text) = keys::text_shortcut(&event.keystroke) {
            self.input(Input::Text(text.into()));
            cx.stop_propagation();
            cx.notify();
            return;
        }
        if let Some(input) = keys::encode(&event.keystroke, event.is_held) {
            self.input(Input::Key(input));
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        self.paste_clipboard(window, cx);
    }

    /// 贴剪贴板里的字。程序没开括号粘贴、字里又有换行时先问（`paste_needs_confirmation`）。
    fn paste_clipboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = clipboard_paste(cx.read_from_clipboard().as_ref()) else { return };
        self.paste_text(text, false, window, cx);
    }

    /// 按粘贴发进终端（`clear_line` 时先清掉命令行，见 `send_command`）；程序没开括号粘贴、字里又有换行时先问（`paste_needs_confirmation`），
    /// 答应了才清、才贴。
    fn paste_text(&mut self, text: String, clear_line: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !paste_needs_confirmation(&text, self.frame.bracketed_paste) {
            self.paste_now(text, clear_line);
            return;
        }
        let options = Options::new(tr!("粘贴的内容会马上执行"))
            .message(tr!("这里的程序没有开括号粘贴，文字里的换行会被当成回车，每一行都会马上执行。"))
            .confirm(tr!("粘贴"));
        let answer = prompts::confirm(window, cx, options);
        cx.spawn(async move |this, cx| {
            if answer.await.unwrap_or(false) {
                let _ = this.update(cx, |view, cx| {
                    view.paste_now(text, clear_line);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn paste_now(&mut self, text: String, clear_line: bool) {
        if clear_line {
            self.input(Input::Text(CLEAR_LINE.into()));
        }
        self.input(Input::Paste(text));
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        self.copy_selection(cx);
    }

    /// 选中的文字放进剪贴板；没选中就不动剪贴板。
    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        self.handle.send(Input::Copy(tx));
        cx.spawn(async move |_, cx| {
            if let Ok(Some(text)) = rx.await {
                cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(text)));
            }
        })
        .detach();
    }

    #[cfg(any(debug_assertions, feature = "devhook"))]
    fn log_selection(&mut self, _: &LogSelection, _: &mut Window, cx: &mut Context<Self>) {
        let (tx, rx) = futures::channel::oneshot::channel();
        self.handle.send(Input::Copy(tx));
        cx.spawn(async move |_, _| tracing::info!("devhook selection: {:?}", rx.await.ok().flatten())).detach();
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, _: &mut Context<Self>) {
        self.handle.send(Input::SelectAll);
    }

    /// ⌘F：打开搜索条（已经开着就回到输入框），上次搜的词留着并全选，直接敲新词就替换。
    fn find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = true;
        let needle = self.search.read(cx).value().to_string();
        self.handle.send(Input::Search(needle));
        self.search.update(cx, |search, cx| {
            search.focus(window, cx);
            search.select_all(window, cx);
        });
        cx.notify();
    }

    fn find_next(&mut self, _: &FindNext, _: &mut Window, _: &mut Context<Self>) {
        self.find_step(true);
    }

    fn find_prev(&mut self, _: &FindPrev, _: &mut Window, _: &mut Context<Self>) {
        self.find_step(false);
    }

    fn find_step(&mut self, older: bool) {
        if self.search_open {
            self.handle.send(Input::SearchStep { older });
        }
    }

    /// 关掉搜索条：高亮去掉，焦点回终端（屏幕停在找到的地方，敲键才回到底部）。
    fn find_close(&mut self, _: &FindClose, window: &mut Window, cx: &mut Context<Self>) {
        self.search_open = false;
        self.handle.send(Input::Search(String::new()));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// ⌘+ / ⌘- / ⌘0：改全局字号并存盘（所有终端一起变，上下限由 settings 管）。
    fn zoom_in(&mut self, _: &ZoomIn, _: &mut Window, cx: &mut Context<Self>) {
        crate::settings::update(cx, |s| s.font_size = (s.font_size + 1.).round());
    }

    fn zoom_out(&mut self, _: &ZoomOut, _: &mut Window, cx: &mut Context<Self>) {
        crate::settings::update(cx, |s| s.font_size = (s.font_size - 1.).round());
    }

    fn zoom_reset(&mut self, _: &ZoomReset, _: &mut Window, cx: &mut Context<Self>) {
        crate::settings::update(cx, |s| s.font_size = crate::settings::DEFAULT_FONT_SIZE);
    }

    /// 窗口坐标落在哪一格（列, 行）；在网格外是 None。
    fn cell_at(&self, position: Point<Pixels>) -> Option<(usize, usize)> {
        let m = self.metrics.as_ref()?;
        grid_cell(position, self.grid_origin, size(m.cell_width, m.line_height), self.grid)
    }

    /// 按住 ⌘ 时找鼠标下的网址（本机终端里也找路径）；变了才重绘。
    fn update_hover_link(&mut self, cx: &mut Context<Self>) {
        let link = if self.cmd_down {
            self.pointer.and_then(|p| self.cell_at(p)).and_then(|(x, y)| link_at(&self.frame.rows, x, y, self.is_local()))
        } else {
            None
        };
        if link != self.hover_link {
            self.hover_link = link;
            cx.notify();
        }
    }

    fn modifiers_changed(&mut self, event: &ModifiersChangedEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.cmd_down != event.modifiers.platform {
            self.cmd_down = event.modifiers.platform;
            self.update_hover_link(cx);
        }
    }

    /// ⌘ 点击：先问终端线程那一格有没有 OSC 8 超链接，再按屏幕上的字定打开哪个（`frame::link_click`）。
    /// 网址只开 http / https / mailto；本机终端里的路径交给 `open_path`。
    fn open_link_at(&mut self, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((col, row)) = self.cell_at(position) else { return };
        let rows = self.frame.rows.clone();
        let paths = self.is_local();
        // 相对路径按终端此刻的目录找（在跑 Claude Code 时是它的目录）
        let cwd = if paths { self.local_cwd() } else { None };
        let (x, y) = self.mouse_position(position);
        let (reply, answer) = oneshot::channel();
        self.handle.send(Input::LinkAt { x, y, reply });
        cx.spawn_in(window, async move |_, cx| {
            let url = match link_click(&rows, col, row, answer.await.ok().flatten(), paths) {
                None => return,
                Some(LinkClick::Path(text)) => return open_path(text, cwd, cx).await,
                Some(LinkClick::Open(url)) => url,
                Some(LinkClick::Confirm { shown, target }) => {
                    let options = Options::new(tr!("这个链接指向别处"))
                        .message(tr!("显示的是\n{}\n\n实际要打开的是\n{}", shown, target))
                        .confirm(tr!("仍然打开"));
                    let Ok(asked) = cx.update(|window, cx| prompts::confirm(window, cx, options)) else { return };
                    if !asked.await.unwrap_or(false) {
                        return;
                    }
                    target
                }
            };
            let _ = cx.update(|_, cx| open_link(&url, cx));
        })
        .detach();
    }

    fn search_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let label = search_label(&self.search.read(cx).value(), self.frame.search.as_deref());
        div()
            .id("terminal-search")
            .key_context(SEARCH_CONTEXT)
            .role(Role::Search)
            .aria_label(tr!("在终端里查找"))
            .absolute()
            .top(px(8.))
            .right(px(12.))
            .occlude()
            .h(px(34.))
            .pl(px(10.))
            .pr(px(4.))
            .flex()
            .items_center()
            .gap(px(2.))
            .rounded(px(9.))
            .border_1()
            .border_color(theme::color(theme::ui::BORDER))
            .bg(theme::color(theme::ui::CARD))
            .text_color(theme::color(theme::ui::FOREGROUND))
            .text_size(px(13.))
            .shadow_md()
            .on_action(cx.listener(Self::find))
            .on_action(cx.listener(Self::find_next))
            .on_action(cx.listener(Self::find_prev))
            .on_action(cx.listener(Self::find_close))
            .child(div().w(px(170.)).child(TextInput::new(&self.search)))
            .child(
                div()
                    .min_w(px(44.))
                    .px(px(6.))
                    .flex_shrink_0()
                    .text_size(px(12.))
                    .text_color(theme::color(theme::ui::MUTED_FOREGROUND))
                    .child(label),
            )
            .child(
                kit::mini_button("terminal-search-prev", Icon::ChevronUp, tr!("上一个（↵）"), theme::ui::MUTED_FOREGROUND)
                    .on_click(cx.listener(|this, _, _, _| this.find_step(true))),
            )
            .child(
                kit::mini_button("terminal-search-next", Icon::ChevronDown, tr!("下一个（⇧↵）"), theme::ui::MUTED_FOREGROUND)
                    .on_click(cx.listener(|this, _, _, _| this.find_step(false))),
            )
            .child(
                kit::mini_button("terminal-search-close", Icon::X, tr!("关闭（Esc）"), theme::ui::MUTED_FOREGROUND)
                    .on_click(cx.listener(|this, _, window, cx| this.find_close(&FindClose, window, cx))),
            )
    }

    fn mouse_position(&self, position: Point<Pixels>) -> (f32, f32) {
        let scale = self.metrics.as_ref().map_or(2.0, |m| m.scale);
        (
            f32::from(position.x - self.grid_origin.x) * scale,
            f32::from(position.y - self.grid_origin.y) * scale,
        )
    }

    fn mods(m: &gpui::Modifiers) -> key::Mods {
        let mut mods = key::Mods::empty();
        if m.shift {
            mods |= key::Mods::SHIFT;
        }
        if m.alt {
            mods |= key::Mods::ALT;
        }
        if m.control {
            mods |= key::Mods::CTRL;
        }
        mods
    }

    fn button(button: MouseButton) -> Option<mouse::Button> {
        match button {
            MouseButton::Left => Some(mouse::Button::Left),
            MouseButton::Right => Some(mouse::Button::Right),
            MouseButton::Middle => Some(mouse::Button::Middle),
            _ => None,
        }
    }

    /// 程序开了鼠标上报、且没按 Shift（按住 Shift 留给本地选择）。
    fn reports_mouse(&self, m: &gpui::Modifiers) -> bool {
        self.frame.mouse_tracking && !m.shift
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        // ⌘ 点击开链接：这次按下不做选区、也不上报给程序。每次左键按下都重设标记：
        // 上一次在终端外松开（收不到 mouse_up）时不会卡住，把之后正常的松开也吞掉
        if event.button == MouseButton::Left {
            self.link_press = event.modifiers.platform.then_some(event.position);
            if self.link_press.is_some() {
                return;
            }
        }
        // 右键粘贴（Xshell / PuTTY 习惯）；程序在接收鼠标时右键还是交给它
        if event.button == MouseButton::Right && !self.reports_mouse(&event.modifiers) && crate::settings::get(cx).right_click_paste {
            self.paste_clipboard(window, cx);
            return;
        }
        if event.button != MouseButton::Left && !self.reports_mouse(&event.modifiers) {
            return;
        }
        if let Some(button) = Self::button(event.button) {
            let (x, y) = self.mouse_position(event.position);
            self.drag_button = Some(event.button);
            self.input(Input::Mouse(MouseInput { action: MouseAction::Press(button), x, y, mods: Self::mods(&event.modifiers) }));
        }
    }

    fn mouse_up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        // ⌘ 点链接那次的松开：不交给选区 / 程序，也不「选中即复制」。松开时才打开（按下就开的话浏览器抢走前台，
        // 这次松开收不到）；按下后拖开了不算点击
        if event.button == MouseButton::Left
            && let Some(pressed) = self.link_press.take()
        {
            let moved = event.position - pressed;
            if moved.x.abs() <= px(4.) && moved.y.abs() <= px(4.) {
                self.open_link_at(event.position, window, cx);
            }
            return;
        }
        self.release(event, cx);
    }

    /// 拖出了终端（顶栏、侧栏、搜索条、窗口外）：GPUI 不再把移动发给终端，在这里接着交给选区 / 程序。
    /// 位置在网格外也照发：选区按最近的格子算（拖到上面选到第一行，拖到右边选到行尾），程序收到的鼠标上报由 libghostty 按规矩截到边上。
    fn drag_outside(&mut self, event: &MouseMoveEvent) {
        let Some(button) = self.drag_button.filter(|button| event.pressed_button == Some(*button)) else { return };
        let (x, y) = self.mouse_position(event.position);
        let pressed = Self::button(button);
        self.handle.send(Input::Mouse(MouseInput { action: MouseAction::Motion { pressed }, x, y, mods: Self::mods(&event.modifiers) }));
    }

    /// 在终端外松开：在终端里按下的那个键照常算松开（选区定下来、「选中即复制」、程序收到松开）。⌘ 点链接拖出去了不算点击。
    fn release_outside(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if event.button == MouseButton::Left && self.link_press.take().is_some() {
            return;
        }
        if self.drag_button == Some(event.button) {
            self.release(event, cx);
        }
    }

    fn release(&mut self, event: &MouseUpEvent, cx: &mut Context<Self>) {
        if self.drag_button == Some(event.button) {
            self.drag_button = None;
        }
        if event.button != MouseButton::Left && !self.reports_mouse(&event.modifiers) {
            return;
        }
        if let Some(button) = Self::button(event.button) {
            let (x, y) = self.mouse_position(event.position);
            self.input(Input::Mouse(MouseInput { action: MouseAction::Release(button), x, y, mods: Self::mods(&event.modifiers) }));
        }
        // 选中即复制：松开时选区已定（终端线程按顺序处理，复制排在松开之后）
        if event.button == MouseButton::Left && !self.reports_mouse(&event.modifiers) && crate::settings::get(cx).copy_on_select {
            self.copy_selection(cx);
        }
    }

    fn mouse_move(&mut self, event: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.pointer = Some(event.position);
        self.cmd_down = event.modifiers.platform;
        self.update_hover_link(cx);
        // 拖到窗口外或取消了拖动：收起「松开上传」提示
        if self.drop_hover && !cx.has_active_drag() {
            self.drop_hover = false;
            cx.notify();
        }
        if self.link_press.is_some() {
            return;
        }
        if !self.reports_mouse(&event.modifiers) && event.pressed_button != Some(MouseButton::Left) {
            return;
        }
        let (x, y) = self.mouse_position(event.position);
        let pressed = event.pressed_button.and_then(Self::button);
        self.handle.send(Input::Mouse(MouseInput {
            action: MouseAction::Motion { pressed },
            x,
            y,
            mods: Self::mods(&event.modifiers),
        }));
    }

    fn scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let line_height = self.metrics.as_ref().map_or(px(20.), |m| m.line_height);
        let delta = event.delta.pixel_delta(line_height).y;
        self.scroll_remainder += f32::from(delta) / f32::from(line_height);
        let lines = self.scroll_remainder.trunc() as isize;
        if lines == 0 {
            return;
        }
        self.scroll_remainder -= lines as f32;
        if self.reports_mouse(&event.modifiers) {
            // 滚轮在鼠标上报里是 4（上）/ 5（下）号键
            let (x, y) = self.mouse_position(event.position);
            let button = if lines > 0 { mouse::Button::Four } else { mouse::Button::Five };
            for _ in 0..lines.unsigned_abs().min(10) {
                self.handle.send(Input::Mouse(MouseInput { action: MouseAction::Press(button), x, y, mods: Self::mods(&event.modifiers) }));
            }
        } else if self.frame.alternate_screen {
            // 备用屏（less、man、没开鼠标的全屏程序）没有回滚：滚轮当方向键
            let key = if lines > 0 { key::Key::ArrowUp } else { key::Key::ArrowDown };
            for _ in 0..lines.unsigned_abs().min(10) {
                self.handle.send(Input::Key(engine::KeyInput {
                    key,
                    mods: key::Mods::empty(),
                    consumed_mods: key::Mods::empty(),
                    text: None,
                    unshifted: '\0',
                    repeat: false,
                }));
            }
        } else {
            self.handle.send(Input::Scroll(-lines));
        }
        cx.notify();
    }
}

impl Render for TerminalView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let settings = crate::settings::get(cx);
        let scale = window.scale_factor();
        let measured = self.metrics.as_ref().is_some_and(|m| m.scale == scale && m.font_size == px(settings.font_size))
            && *self.family == *settings.font_family;
        if !measured {
            self.metrics = Some(Metrics::measure(window, cx));
            self.family = settings.font_family.clone().into();
        }
        let metrics = self.metrics.clone().expect("刚量过");
        let focused = self.focus.is_focused(window) && window.is_window_active();
        self.focused = focused;
        let connected = matches!(self.status, Status::Connected { .. });
        let local = self.status == Status::Local;
        let terminal = div()
            .id("terminal")
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            // 无障碍：有角色，系统看到的焦点才落在终端上（没有的话落在窗口上）。「终端」角色在 macOS 上是文本区域，
            // 带「设置值」动作 = 值可写——按住鼠标说话这类听写工具靠这两点认出这里能输入文字。
            // 不带文本内容：带了就会开放选区范围，听写工具改走无障碍直接写入、写完又核对不了，字就丢了。
            .role(Role::Terminal)
            .aria_label(tr!("终端"))
            .on_a11y_action(AccessibleAction::SetValue, {
                let this = cx.entity().downgrade();
                move |data, _, cx| {
                    let Some(accesskit::ActionData::Value(text)) = data else { return };
                    let text = text.to_string();
                    let _ = this.update(cx, |this, cx| {
                        this.input(Input::Paste(text));
                        cx.notify();
                    });
                }
            })
            .size_full()
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::find))
            .on_action(cx.listener(Self::find_next))
            .on_action(cx.listener(Self::find_prev))
            .on_action(cx.listener(Self::zoom_in))
            .on_action(cx.listener(Self::zoom_out))
            .on_action(cx.listener(Self::zoom_reset))
            .map(|d| {
                #[cfg(any(debug_assertions, feature = "devhook"))]
                let d = d.on_action(cx.listener(Self::log_selection));
                d
            })
            .on_key_down(cx.listener(Self::key_down))
            .on_modifiers_changed(cx.listener(Self::modifiers_changed))
            // 移出终端（到侧栏、搜索条上）：之后按 ⌘ 不再按旧位置找链接
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered {
                    this.pointer = None;
                    this.update_hover_link(cx);
                }
            }))
            .when(self.hover_link.is_some(), |d| d.cursor_pointer())
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Right, cx.listener(Self::mouse_down))
            .on_mouse_down(MouseButton::Middle, cx.listener(Self::mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Right, cx.listener(Self::mouse_up))
            .on_mouse_up(MouseButton::Middle, cx.listener(Self::mouse_up))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_scroll(cx.listener(Self::scroll))
            // 本机：从 Finder 拖进来的文件把路径（转义好）填到命令行，同 Terminal / Ghostty
            .when(local, |d| {
                d.on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                    let text: Vec<String> = paths.paths().iter().map(|p| shell_escape(&p.to_string_lossy())).collect();
                    this.input(Input::Paste(format!("{} ", text.join(" "))));
                    cx.notify();
                }))
            })
            .when(connected, |d| {
                d.on_drag_move::<ExternalPaths>(cx.listener(|this, event: &DragMoveEvent<ExternalPaths>, _, cx| {
                    let inside = event.bounds.contains(&event.event.position);
                    if this.drop_hover != inside {
                        this.drop_hover = inside;
                        cx.notify();
                    }
                }))
                .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                    this.drop_hover = false;
                    let paths = paths.paths().iter().map(|p| p.to_string_lossy().to_string()).collect();
                    cx.emit(TerminalEvent::FilesDropped(paths));
                    cx.notify();
                }))
            })
            .child(TerminalElement {
                view: cx.entity(),
                frame: self.frame.clone(),
                background: self.theme.background,
                metrics,
                family: self.family.clone(),
                focused,
                cursor_on: self.blink_on || !focused,
                marked: self.marked.clone(),
                link: self.hover_link.clone(),
                bands: self.bands.clone(),
            })
            .when(self.drop_hover, |d| d.child(drop_hint()));
        div().relative().size_full().child(terminal).when(self.search_open, |d| d.child(self.search_bar(cx)))
    }
}

impl EntityInputHandler for TerminalView {
    fn text_for_range(&mut self, _: Range<usize>, _: &mut Option<Range<usize>>, _: &mut Window, _: &mut Context<Self>) -> Option<String> {
        None
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        Some(UTF16Selection { range: 0..0, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|text| 0..text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        cx.notify();
    }

    fn replace_text_in_range(&mut self, _: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.marked = None;
        if !text.is_empty() && !self.is_disconnected() {
            self.input(Input::Text(text.to_string()));
        }
        cx.notify();
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        new_text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = (!new_text.is_empty()).then(|| new_text.to_string());
        cx.notify();
    }

    fn bounds_for_range(&mut self, _: Range<usize>, _: Bounds<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<Bounds<Pixels>> {
        // 输入法候选框跟着光标（程序藏起光标时也是）
        let metrics = self.metrics.as_ref()?;
        let cursor = self.frame.cursor?;
        let origin = self.grid_origin
            + point(metrics.cell_width * f32::from(cursor.x), metrics.line_height * f32::from(cursor.y));
        Some(Bounds::new(origin, size(metrics.cell_width, metrics.line_height)))
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}

/// 搜索条里输入框右边那句：没敲词不显示；「第几个/共几个」（1 是最新的）；还没找到时区分在搜和没有。
fn search_label(needle: &str, info: Option<&SearchInfo>) -> String {
    let Some(info) = info.filter(|_| !needle.is_empty()) else { return String::new() };
    match (info.total, info.selected) {
        (0, _) if info.searching => tr!("查找中…").into(),
        (0, _) => tr!("无结果").into(),
        (total, Some(index)) => format!("{}/{total}", index + 1),
        (total, None) => tr!("{} 个", total),
    }
}

/// 输入法组字里有没有要画的字。鼠须管把拼音显示在候选框里时只塞一个占位（全角空格，或去下划线补丁版的零宽空格），
/// 画出来只是光标边上一截下划线。
fn visible_composition(text: &str) -> bool {
    text.chars().any(|c| !c.is_whitespace() && !matches!(c, '\u{200B}'..='\u{200D}' | '\u{2060}' | '\u{FEFF}'))
}

/// 这一格在不在搜索匹配里（`spans` 是这一行的，按列排好）。
fn highlighted(spans: &[MatchSpan], x: usize) -> bool {
    spans.iter().any(|span| usize::from(span.start) <= x && x < usize::from(span.end))
}

/// 网格离卡片左 / 上边的距离（逻辑像素）：固定内边距 + 排不下整格的余量里放在这一边的份额（`share`，0–1），
/// 按设备像素取整（不足一个设备像素的留在另一边）。
fn grid_offset(available: f32, cells: u16, cell: f32, scale: f32, share: f32) -> f32 {
    let leftover = (available - TERMINAL_PADDING * 2. - cell * f32::from(cells)).max(0.);
    TERMINAL_PADDING + (leftover * share * scale).floor() / scale
}

/// 本机终端里 ⌘ 点的路径：在后台找到是哪个文件（`~/`、相对路径、去掉行号的都试），按类型打开（`local_path`）；找不到说一声。
async fn open_path(text: String, cwd: Option<std::path::PathBuf>, cx: &mut gpui::AsyncWindowContext) {
    let candidates = local_path::candidates(&text, dirs::home_dir().as_deref(), cwd.as_deref());
    let shown = candidates.first().map_or_else(|| text.clone(), |path| path.display().to_string());
    match cx.background_executor().spawn(async move { local_path::find(&candidates) }).await {
        Some((path, action)) => local_path::open(&path, action),
        None => {
            let options = Options::new(tr!("找不到这个文件")).message(shown);
            let _ = cx.update(|window, cx| prompts::alert_later(window, cx, options));
        }
    }
}

/// 用默认程序打开链接（只开 `openable` 认的那几种）。
fn open_link(url: &str, cx: &mut App) {
    if !openable(url) {
        return;
    }
    tracing::info!("open link: {url}");
    // 测试口开着（无头测试）：只记日志，不去抢用户的浏览器
    #[cfg(any(debug_assertions, feature = "devhook"))]
    if std::env::var_os("SSHL_DEV_SOCKET").is_some() {
        return;
    }
    cx.open_url(url);
}

/// 窗口坐标落在网格的哪一格（列, 行）：`origin` 是网格左上角，`cell` 是一格的大小；在网格外（内边距、余量里）是 None。
fn grid_cell(position: Point<Pixels>, origin: Point<Pixels>, cell: gpui::Size<Pixels>, grid: GridSize) -> Option<(usize, usize)> {
    let x = (position.x - origin.x) / cell.width;
    let y = (position.y - origin.y) / cell.height;
    if !(x >= 0. && y >= 0.) {
        return None;
    }
    let (x, y) = (x as usize, y as usize);
    (x < usize::from(grid.cols) && y < usize::from(grid.rows)).then_some((x, y))
}

/// 拖进本机终端的路径：shell 特殊字符前加反斜杠（中文等非 ASCII 原样保留）。
fn shell_escape(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if !(c.is_ascii_alphanumeric() || !c.is_ascii() || "/._-+,:@%=^~".contains(c)) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

struct TerminalElement {
    view: Entity<TerminalView>,
    frame: Arc<Frame>,
    /// 配色的底色：终端线程还没出第一帧时铺它。
    background: Rgb,
    metrics: Metrics,
    family: SharedString,
    focused: bool,
    cursor_on: bool,
    marked: Option<String>,
    /// 按住 ⌘ 时鼠标下的网址：每段格子底下画下划线。
    link: Option<Link>,
    bands: Vec<Entity<TextBand>>,
}

impl IntoElement for TerminalElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for TerminalElement {
    type RequestLayoutState = ();
    /// 卡片（铺满整块区域）、网格左上角、看鼠标在不在终端上用的 hitbox（拖出终端时用），和排好的几块字（`TextBand`）。
    type PrepaintState = (Bounds<Pixels>, Point<Pixels>, Hitbox, Vec<AnyElement>);

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) -> Self::PrepaintState {
        let grid = self.metrics.grid(bounds.size);
        let m = &self.metrics;
        // 卡片铺满（同 Ghostty），四边 4px 内边距。排不下一整行的余量全放在上面：最后一行（nvim 状态栏）下面正好只有 4px。
        // 余量放底下的话状态栏下面那条边时宽时窄；上面那条是终端底色，和第一行连成一片看不出来。
        // 左右的余量平分（行的底色左右本来就铺到边）
        let origin = bounds.origin
            + point(
                px(grid_offset(f32::from(bounds.size.width), grid.cols, f32::from(m.cell_width), m.scale, 0.5)),
                px(grid_offset(f32::from(bounds.size.height), grid.rows, f32::from(m.line_height), m.scale, 1.)),
            );
        self.view.update(cx, |view, _| view.resize(grid, origin));
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);

        // 字：每块的边界正好框住它那几行，位置、格子大小变了边界跟着变，GPUI 的缓存自然作废；
        // 字体、字号放进缓存键里的文字样式（改字体格子大小不一定变）
        let family = self.family.clone();
        let key = TextStyleRefinement { font_family: Some(family.clone()), font_size: Some(m.font_size.into()), ..Default::default() };
        let width = m.cell_width * f32::from(self.frame.cols);
        let mut bands = Vec::with_capacity(self.bands.len());
        for (index, rows) in self.frame.rows.chunks(BAND_ROWS).enumerate() {
            let Some(band) = self.bands.get(index) else { break };
            band.update(cx, |band, _| {
                if band.metrics.as_ref() != Some(m) || band.family != family {
                    band.metrics = Some(m.clone());
                    band.family = family.clone();
                }
            });
            let at = point(origin.x, origin.y + m.line_height * (index * BAND_ROWS) as f32);
            let space = size(AvailableSpace::Definite(width), AvailableSpace::Definite(m.line_height * rows.len() as f32));
            let mut element = band.clone().cached(StyleRefinement::default().size_full()).into_any_element();
            window.with_text_style(Some(key.clone()), |window| element.prepaint_as_root(at, space, window, cx));
            bands.push(element);
        }
        (bounds, origin, hitbox, bands)
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), state: &mut Self::PrepaintState, window: &mut Window, cx: &mut App) {
        let (card, origin, ref hitbox, ref mut bands) = *state;
        // 鼠标不在终端上（拖出去了，或者在盖着它的搜索条上）时终端自己的移动、松开收不到，在这里接住。
        // 捕获阶段：鼠标下面的按钮在冒泡阶段吞掉事件也不影响
        window.on_mouse_event({
            let (view, hitbox) = (self.view.clone(), hitbox.clone());
            move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && !hitbox.is_hovered(window) {
                    view.update(cx, |view, _| view.drag_outside(event));
                }
            }
        });
        window.on_mouse_event({
            let (view, hitbox) = (self.view.clone(), hitbox.clone());
            move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture && !hitbox.is_hovered(window) {
                    view.update(cx, |view, cx| view.release_outside(event, cx));
                }
            }
        });
        let frame = self.frame.clone();
        let m = &self.metrics;
        let pad = px(TERMINAL_PADDING);
        // 终端贴满内容区（同 Ghostty）：直角、不画阴影；窗口的圆角由系统裁
        let radius = Corners::all(px(0.));
        let padding_color = if frame.rows.is_empty() { self.background } else { frame.padding };

        let grid_size = size(m.cell_width * frame.cols as f32, m.line_height * frame.rows.len() as f32);
        let grid = Bounds::new(origin, grid_size);
        let cell_x = |x: usize| origin.x + m.cell_width * x as f32;
        let cell_y = |y: usize| origin.y + m.line_height * y as f32;
        let spans: &[MatchSpan] = frame.search.as_ref().map_or(&[], |search| &search.spans);

        // 底色（卡片、内边距延伸、格子底色、搜索高亮）都放在一个绘制层里，字放在它上面的另一层：层里的图元共用层的先后，
        // 不用每块底色、每段字都去和已经画了的图元比重叠（GPUI 的 BoundsTree；整屏重画时几千段，原来占了主线程两成多）。
        // 同一层里同类图元按画的先后叠（后画的在上面），和原来一块块画的结果一样
        window.paint_layer(card, |window| {
            window.paint_quad(quad(card, radius, hsla(padding_color), px(0.), gpui::transparent_black(), BorderStyle::default()));

            // 内边距延伸：边缘整行有底色时铺进内边距。上边只铺固定的内边距那么高（再往上是余量，用卡片底色，
            // 整行往上拉长看着像多了一行）；左右照旧铺到边（cursorline 之类贴边才自然）。下边那 4px 不铺最后一行的颜色，
            // 留卡片的底色：铺下去的话 nvim 的状态栏比别的行高出一截（用户嫌多出 4px），不留又贴着窗口底边太挤
            let ext = &frame.extension;
            if let Some(colors) = ext.top.as_deref().filter(|colors| !colors.is_empty()) {
                // 同色的相邻格子合成一段；两头的铺到卡片边
                let top = origin.y - pad;
                let mut start = 0;
                for x in 1..=colors.len() {
                    if x < colors.len() && colors[x] == colors[start] {
                        continue;
                    }
                    let left = if start == 0 { card.origin.x } else { cell_x(start) };
                    let right = if x == colors.len() { card.right() } else { cell_x(x) };
                    window.paint_quad(fill(Bounds::from_corners(point(left, top), point(right, top + pad)), hsla(colors[start])));
                    start = x;
                }
            }
            for y in 0..frame.rows.len() {
                let row = Bounds::from_corners(point(card.origin.x, cell_y(y)), point(origin.x, cell_y(y + 1)));
                if let Some(Some(left)) = ext.left.get(y) {
                    window.paint_quad(fill(row, hsla(*left)));
                }
                if let Some(Some(right)) = ext.right.get(y) {
                    let b = Bounds::from_corners(point(grid.right(), cell_y(y)), point(card.right(), cell_y(y + 1)));
                    window.paint_quad(fill(b, hsla(*right)));
                }
            }

            // 网格底色：卡片取的是边缘色，默认底色的格子要单独铺回终端默认底色
            if padding_color != frame.background {
                window.paint_quad(fill(grid, hsla(frame.background)));
            }
            for (y, row) in frame.rows.iter().enumerate() {
                let mut x = 0;
                while x < row.cells.len() {
                    let Some(bg) = row.cells[x].bg else {
                        x += 1;
                        continue;
                    };
                    let start = x;
                    while x < row.cells.len() && row.cells[x].bg == Some(bg) {
                        x += 1;
                    }
                    let b = Bounds::from_corners(point(cell_x(start), cell_y(y)), point(cell_x(x), cell_y(y + 1)));
                    window.paint_quad(fill(b, hsla(bg)));
                }
            }

            // 搜索匹配：盖在格子底色上面，字改成黑的
            for span in spans {
                let y = usize::from(span.y);
                let b = Bounds::from_corners(point(cell_x(span.start.into()), cell_y(y)), point(cell_x(span.end.into()), cell_y(y + 1)));
                let color = if span.selected { theme::term::SEARCH_SELECTED_BG } else { theme::term::SEARCH_BG };
                window.paint_quad(fill(b, hsla(color)));
            }
        });

        // 字（每块自己画，没变的块照抄上一帧的），在底色上面、光标下面
        for band in bands {
            band.paint(window, cx);
        }

        let family = self.family.clone();
        cx.update_default_global::<GlyphCache, _>(|cache, cx| {
            cache.prepare(&family, m.font_size, m.cell_width);

            // ⌘ 悬停的链接：每段格子底边画 1px 的线，颜色同那段第一格的字
            for span in self.link.iter().flat_map(|link| &link.spans) {
                let y = usize::from(span.y);
                let Some(cell) = frame.rows.get(y).and_then(|row| row.cells.get(usize::from(span.start))) else { continue };
                let bottom = cell_y(y + 1);
                let b = Bounds::from_corners(point(cell_x(span.start.into()), bottom - px(1.)), point(cell_x(span.end.into()), bottom));
                window.paint_quad(fill(b, hsla(cell.fg)));
            }

            // 光标：程序藏起来的不画，但输入法组字照样画在它的位置上。画在字那一层外面：盖在字上（方块光标里的字再盖在光标上）
            if let Some(cursor) = frame.cursor {
                let (cx0, cy0) = (cell_x(usize::from(cursor.x)), cell_y(usize::from(cursor.y)));
                let cell = frame.rows.get(usize::from(cursor.y)).and_then(|row| row.cells.get(usize::from(cursor.x)));
                let wide = cell.is_some_and(|cell| cell.has(flags::WIDE));
                let width = if wide { m.cell_width * 2. } else { m.cell_width };
                let cell_bounds = Bounds::new(point(cx0, cy0), size(width, m.line_height));
                let color = hsla(cursor.color);
                if !cursor.visible {
                    // 藏起来了：不画
                } else if !self.focused {
                    window.paint_quad(fill(Bounds::new(point(cx0, cy0), size(px(1.), m.line_height)), color));
                } else if self.cursor_on || !cursor.blinking {
                    use super::frame::CursorShape;
                    match cursor.shape {
                        CursorShape::Bar => window.paint_quad(fill(Bounds::new(point(cx0, cy0), size(px(1.), m.line_height)), color)),
                        CursorShape::Underline => window.paint_quad(fill(
                            Bounds::new(point(cx0, cy0 + m.line_height - px(2.)), size(width, px(2.))),
                            color,
                        )),
                        CursorShape::BlockHollow => window.paint_quad(quad(cell_bounds, px(0.), gpui::transparent_black(), px(1.), color, BorderStyle::default())),
                        CursorShape::Block => {
                            window.paint_quad(fill(cell_bounds, color));
                            if let Some(cell) = cell.filter(|cell| cell.ch != ' ' || cell.extra.is_some()) {
                                let text_color = hsla(cursor.text_color);
                                if let Some(drawn) = hand_drawn(cell) {
                                    paint_hand_drawn(window, drawn, cell_bounds, text_color, m);
                                } else if let Some(shaped) = cache.cell(window.text_system(), cell) {
                                    paint_shaped(window, shaped, point(cx0, cy0), text_color, m);
                                } else {
                                    let mut x = 0;
                                    let line = shape_context_run(window.text_system(), std::slice::from_ref(cell), &mut x, &[], cache.fonts(), m, text_color);
                                    let _ = line.paint(point(cx0, cy0), m.line_height, TextAlign::Left, None, window, cx);
                                }
                                // 下划线、删除线再画一遍在光标上面（颜色同原来：格子自己的字色）
                                paint_strokes(window, cache, std::slice::from_ref(cell), cy0, m, &|x| cx0 + m.cell_width * x as f32);
                            }
                        }
                    }
                }

                // 输入法组字：画在光标处，带下划线；用终端的默认前景 / 底色（跟着配色，程序用 OSC 10 / 11 改过就是改后的）
                if let Some(marked) = self.marked.as_ref().filter(|text| visible_composition(text)) {
                    let run = TextRun {
                        len: marked.len(),
                        font: cache.fonts().regular.clone(),
                        color: hsla(frame.foreground),
                        background_color: Some(hsla(frame.background)),
                        underline: Some(UnderlineStyle { thickness: px(1.), color: None, wavy: false }),
                        strikethrough: None,
                    };
                    let line = window.text_system().shape_line(marked.clone().into(), m.font_size, &[run], None);
                    let _ = line.paint(point(cx0, cy0), m.line_height, TextAlign::Left, None, window, cx);
                }
            }
        });

        let focus = self.view.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, self.view.clone()), cx);
    }
}

/// 每块字（`TextBand`）几行。块小，一帧只变一行时重画的就少；块多，每块的固定开销（GPUI 一个视图的排版、复用）就多。
const BAND_ROWS: usize = 4;

/// 屏幕上连着的几行字（`BAND_ROWS` 行一块），单独一个视图：GPUI 把它上一帧画出来的东西原样留着（`Entity::cached`），
/// 这几行的内容和搜索高亮没变就不重画，只把上一帧的图元照抄一遍。整屏是字、一帧只变几行时（Claude Code 转圈、敲字回显、
/// 光标闪烁）别的行不用再一个字一个字地画：每个字的 `paint_glyph` 要查两次缓存、上两次锁。
/// 底色、光标、链接下划线、输入法组字不在这里，`TerminalElement` 每帧照画（底色在字下面，其余在字上面）。
/// 缓存什么时候作废：行、搜索高亮变了由 `TerminalView::sync_bands` 通知；位置、格子大小变了（改尺寸、缩放）这一块的边界跟着变；
/// 字体、字号在缓存键的文字样式里（`TerminalElement::prepaint`）；换了缩放比例的屏幕 GPUI 自己整个重画。
#[derive(Default)]
struct TextBand {
    rows: Vec<Arc<Row>>,
    /// 落在这几行里的搜索匹配，`y` 从这一块的第一行算起。
    spans: Vec<MatchSpan>,
    /// 格子大小和字体：`TerminalElement::prepaint` 在这一块排版之前填上这一帧的。
    metrics: Option<Metrics>,
    family: SharedString,
}

impl TextBand {
    /// 换上新的几行和搜索匹配，返回要不要重画：行是同一个 Arc 或者内容一样、匹配也一样就不用。
    fn set(&mut self, rows: &[Arc<Row>], spans: Vec<MatchSpan>) -> bool {
        if self.rows[..] == *rows && self.spans == spans {
            return false;
        }
        self.rows = rows.to_vec();
        self.spans = spans;
        true
    }
}

impl Render for TextBand {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        BandElement { rows: self.rows.clone(), spans: self.spans.clone(), metrics: self.metrics.clone(), family: self.family.clone() }
    }
}

/// 一块字画出来的样子：铺满这一块的边界（正好是它那几行），一层画完。
struct BandElement {
    rows: Vec<Arc<Row>>,
    spans: Vec<MatchSpan>,
    metrics: Option<Metrics>,
    family: SharedString,
}

impl IntoElement for BandElement {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for BandElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut Window, _: &mut App) {}

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        let Some(m) = self.metrics.as_ref() else { return };
        let (rows, spans, family) = (&self.rows, &self.spans, &self.family);
        cx.update_default_global::<GlyphCache, _>(|cache, cx| {
            cache.prepare(family, m.font_size, m.cell_width);
            window.paint_layer(bounds, |window| paint_text(window, cx, cache, rows, spans, m, bounds.origin));
        });
    }
}

/// 落在第 `first` 行起 `len` 行里的搜索匹配，`y` 改成从 `first` 算起。
fn band_spans(spans: &[MatchSpan], first: usize, len: usize) -> Vec<MatchSpan> {
    spans
        .iter()
        .filter(|span| (first..first + len).contains(&usize::from(span.y)))
        .map(|span| MatchSpan { y: span.y - first as u16, ..*span })
        .collect()
}

const STYLE_FLAGS: u16 = flags::BOLD
    | flags::ITALIC
    | flags::FAINT
    | flags::UNDERLINE
    | flags::UNDERLINE_DOUBLE
    | flags::UNDERLINE_CURLY
    | flags::STRIKE
    | flags::OVERLINE;

fn same_style(a: &Cell, b: &Cell) -> bool {
    a.fg == b.fg && (a.flags & STYLE_FLAGS) == (b.flags & STYLE_FLAGS)
}

/// 格子自己的字色：暗淡（SGR 2）画成半透明。下划线、删除线一直用它（搜索高亮里也是，同原来）。
fn cell_color(cell: &Cell) -> Hsla {
    let mut color = hsla(cell.fg);
    if cell.has(flags::FAINT) {
        color.a = 0.5;
    }
    color
}

/// 一块字（`rows` 是连着的几行，左上角在 `origin`，`spans` 的 `y` 从第一行算起），一层画完，在底色那一层上面：
/// 每格的字按缓存好的字形直接画到自己那一格的左边上（`GlyphCache`，一个字只排一次版）；
/// 方块、框线按格子自己画；要看上下文的字（阿拉伯文、天城文…，`glyphs::needs_context`）照旧整段排版；
/// 下划线、删除线最后按样式相同的连续格子一条条画（`paint_strokes`）。
fn paint_text(window: &mut Window, cx: &mut App, cache: &mut GlyphCache, rows: &[Arc<Row>], spans: &[MatchSpan], m: &Metrics, origin: Point<Pixels>) {
    let cell_x = |x: usize| origin.x + m.cell_width * x as f32;
    let search_fg = hsla(theme::term::SEARCH_FG);
    // 相邻的格子多半同色：记住上一格的，不每格都换算一次
    let mut last: Option<(Rgb, bool, Hsla)> = None;
    let mut span_at = 0;
    for (y, row) in rows.iter().enumerate() {
        // 这一行的匹配（spans 按行、列排好）
        let from = span_at;
        while span_at < spans.len() && usize::from(spans[span_at].y) <= y {
            span_at += 1;
        }
        let row_spans = &spans[from..span_at];
        let top = origin.y + m.line_height * y as f32;
        let cells = &row.cells;
        let mut x = 0;
        while x < cells.len() {
            let cell = &cells[x];
            if cell.flags & (flags::SPACER | flags::INVISIBLE) != 0 || (cell.ch == ' ' && cell.extra.is_none()) {
                x += 1;
                continue;
            }
            let color = if !row_spans.is_empty() && highlighted(row_spans, x) {
                search_fg
            } else {
                let faint = cell.has(flags::FAINT);
                match last {
                    Some((fg, was_faint, color)) if fg == cell.fg && was_faint == faint => color,
                    _ => {
                        let color = cell_color(cell);
                        last = Some((cell.fg, faint, color));
                        color
                    }
                }
            };
            if let Some(drawn) = hand_drawn(cell) {
                let width = if cell.has(flags::WIDE) { 2 } else { 1 };
                let bounds = Bounds::from_corners(point(cell_x(x), top), point(cell_x(x + width), top + m.line_height));
                paint_hand_drawn(window, drawn, bounds, color, m);
                x += 1;
                continue;
            }
            if let Some(shaped) = cache.cell(window.text_system(), cell) {
                paint_shaped(window, shaped, point(cell_x(x), top), color, m);
                x += 1;
                continue;
            }
            let start = x;
            let line = shape_context_run(window.text_system(), cells, &mut x, row_spans, cache.fonts(), m, color);
            let _ = line.paint(point(cell_x(start), top), m.line_height, TextAlign::Left, None, window, cx);
        }
        paint_strokes(window, cache, cells, top, m, &cell_x);
    }
}

/// 把缓存里一格的字形画到这一格（`cell` 是格子的左上角）。位置同 GPUI 画一行字：基线 = 行顶 + 上下留白 + 上伸。
fn paint_shaped(window: &mut Window, shaped: &Shaped, cell: Point<Pixels>, color: Hsla, m: &Metrics) {
    let baseline = cell.y + shaped.baseline(m.line_height);
    for glyph in &shaped.glyphs {
        let at = point(cell.x + glyph.x, baseline + glyph.y);
        let _ = if glyph.emoji {
            window.paint_emoji(at, glyph.font_id, glyph.id, m.font_size)
        } else {
            window.paint_glyph(at, glyph.font_id, glyph.id, m.font_size, color)
        };
    }
}

/// 一行里攒着的一条下划线或删除线：从第几格画到第几格、颜色、波浪线、画在多高。
#[derive(Clone, Copy, Debug, PartialEq)]
struct Stroke {
    start: usize,
    end: usize,
    color: Hsla,
    curly: bool,
    y: Pixels,
}

/// 一行的下划线、删除线：样式一样、首尾相接的格子连成一条（宽字符占两格），先下划线后删除线。粗细、位置同 GPUI 画一行字时的
/// （下划线 1px、在 `underline_y_offset`，删除线 1px、在上伸一半和基线的中间）。隐藏的格子不画，同字一样。
/// `metrics`：这种字重 / 斜体的上伸、下伸。
fn strokes(cells: &[Cell], top: Pixels, line_height: Pixels, mut metrics: impl FnMut(u16) -> (Pixels, Pixels)) -> Vec<(Stroke, bool)> {
    let mut done = Vec::new();
    let mut under: Option<Stroke> = None;
    let mut strike: Option<Stroke> = None;
    let extend = |current: &mut Option<Stroke>, next: Stroke, strikethrough: bool, done: &mut Vec<(Stroke, bool)>| match current {
        Some(stroke) if stroke.end == next.start && stroke.color == next.color && stroke.curly == next.curly && stroke.y == next.y => {
            stroke.end = next.end;
        }
        _ => {
            if let Some(stroke) = current.replace(next) {
                done.push((stroke, strikethrough));
            }
        }
    };
    for (x, cell) in cells.iter().enumerate() {
        if cell.flags & (flags::UNDERLINE | flags::STRIKE) == 0 || cell.flags & (flags::SPACER | flags::INVISIBLE) != 0 {
            continue;
        }
        let end = x + if cell.has(flags::WIDE) { 2 } else { 1 };
        let color = cell_color(cell);
        let (ascent, descent) = metrics(cell.flags);
        if cell.has(flags::UNDERLINE) {
            let y = top + gpui::underline_y_offset(line_height, ascent, descent);
            extend(&mut under, Stroke { start: x, end, color, curly: cell.has(flags::UNDERLINE_CURLY), y }, false, &mut done);
        }
        if cell.has(flags::STRIKE) {
            let baseline = (line_height - ascent - descent) / 2. + ascent;
            extend(&mut strike, Stroke { start: x, end, color, curly: false, y: top + ((ascent * 0.5) + baseline) * 0.5 }, true, &mut done);
        }
    }
    done.extend(under.map(|stroke| (stroke, false)));
    done.extend(strike.map(|stroke| (stroke, true)));
    done
}

fn paint_strokes(window: &mut Window, cache: &mut GlyphCache, cells: &[Cell], top: Pixels, m: &Metrics, cell_x: &dyn Fn(usize) -> Pixels) {
    for (stroke, strikethrough) in strokes(cells, top, m.line_height, |cell_flags| cache.metrics(window.text_system(), cell_flags)) {
        let origin = point(cell_x(stroke.start), stroke.y);
        let width = cell_x(stroke.end) - origin.x;
        if strikethrough {
            window.paint_strikethrough(origin, width, &StrikethroughStyle { thickness: px(1.), color: Some(stroke.color) });
        } else {
            window.paint_underline(origin, width, &UnderlineStyle { thickness: px(1.), color: Some(stroke.color), wavy: stroke.curly });
        }
    }
}

/// 从 `x` 起一段要看上下文才排得对的字（`glyphs::needs_context`：同样式、一格一个；`x` 停在段后）整段排版，
/// 每个字摆回自己的格子（`snap_to_cells`）。下划线、删除线不在这里画（`paint_strokes`）。
fn shape_context_run(text_system: &WindowTextSystem, cells: &[Cell], x: &mut usize, spans: &[MatchSpan], fonts: &Fonts, m: &Metrics, color: Hsla) -> ShapedLine {
    let cell = &cells[*x];
    let matched = highlighted(spans, *x);
    let mut text = String::new();
    while let Some(next) = cells.get(*x) {
        if next.flags & (flags::WIDE | flags::SPACER | flags::INVISIBLE) != 0
            || next.extra.is_some()
            || !glyphs::needs_context(next.ch)
            || !same_style(cell, next)
            || highlighted(spans, *x) != matched
        {
            break;
        }
        text.push(next.ch);
        *x += 1;
    }
    let run = TextRun { len: text.len(), font: fonts.pick(cell.flags).clone(), color, background_color: None, underline: None, strikethrough: None };
    let mut line = text_system.shape_line(SharedString::from(text), m.font_size, &[run], None);
    snap_to_cells(&mut line, m.cell_width);
    line
}

/// 一段一格一个字的排版：第 n 个字画在第 n 格的左边上（一个字排出几个字形的，保持它们之间的相对位置），
/// 整段宽 = 格数 × 格宽（下划线、删除线画到这儿）。不用 GPUI 的 force_width：它只把偏出格子 1px 以上的字拉回去，
/// 格宽又按设备像素取整（2 倍屏 16px：字宽 9.6、格宽 9.5），一段里前十来个字跟着段首偏零点几 px；
/// 选区、搜索高亮改了字的颜色，段在别处断开，字就左右跳（用户 2026-12-05：「选中文字的时候会跳动」）。
fn snap_to_cells(line: &mut ShapedLine, cell_width: Pixels) {
    let text = &line.text;
    let (mut index, mut col) = (0, 0);
    // 当前这个字：（在文字里的位置，第一个字形排出来的 x，摆好的 x）
    let mut base: Option<(usize, Pixels, Pixels)> = None;
    let mut runs = Vec::with_capacity(line.runs.len());
    for run in &line.runs {
        let mut glyphs = Vec::with_capacity(run.glyphs.len());
        for glyph in &run.glyphs {
            let x = match base {
                Some((at, shaped, placed)) if at == glyph.index => placed + glyph.position.x - shaped,
                _ => {
                    if glyph.index < index {
                        (index, col) = (0, 0);
                    }
                    col += text[index..glyph.index].chars().count();
                    index = glyph.index;
                    let placed = cell_width * col as f32;
                    base = Some((glyph.index, glyph.position.x, placed));
                    placed
                }
            };
            let mut glyph = glyph.clone();
            glyph.position.x = x;
            glyphs.push(glyph);
        }
        runs.push(ShapedRun { font_id: run.font_id, glyphs });
    }
    let layout = LineLayout {
        font_size: line.font_size,
        width: cell_width * text.chars().count() as f32,
        ascent: line.ascent,
        descent: line.descent,
        runs,
        len: line.len,
    };
    **line = Arc::new(layout);
}

/// 连接失败时终端里的那一行提示。密钥被吊销（known_hosts 里标了 `@revoked`）的，不改那份记录重试只会再被拒：说先改好再重试。
fn failure_notice(error: &AppError) -> String {
    match error {
        AppError::HostKeyRevoked(revoked) => tr!("{} · 改好 known_hosts 后按 Enter 重试", revoked),
        error => tr!("连接失败：{} · 按 Enter 重试", error),
    }
}

/// 不交给字体、按格子自己画的字符：方块（`blocks`）和框线（`box_drawing`）。
#[derive(Clone, Copy, Debug, PartialEq)]
enum HandDrawn {
    Block(Block),
    Box(BoxChar),
}

fn hand_drawn(cell: &Cell) -> Option<HandDrawn> {
    if cell.extra.is_some() {
        return None;
    }
    blocks::block(cell.ch).map(HandDrawn::Block).or_else(|| box_drawing::box_char(cell.ch).map(HandDrawn::Box))
}

fn paint_hand_drawn(window: &mut Window, drawn: HandDrawn, cell: Bounds<Pixels>, color: Hsla, m: &Metrics) {
    match drawn {
        HandDrawn::Block(block) => paint_block(window, block, cell, color, m.scale),
        HandDrawn::Box(ch) => paint_box(window, ch.shape(cell, m.scale, box_drawing::light_px(m.font_size, m.scale)), color),
    }
}

/// 框线（见 `box_drawing`）：直线涂矩形，圆角描一条（直线 + 四分之一圆 + 直线）。
fn paint_box(window: &mut Window, shape: box_drawing::Shape, color: Hsla) {
    match shape {
        box_drawing::Shape::Rects(rects) => {
            for bounds in rects {
                window.paint_quad(fill(bounds, color));
            }
        }
        box_drawing::Shape::Arc { from, arc_start, arc_end, to, radius, sweep, width } => {
            let mut path = PathBuilder::stroke(width);
            path.move_to(from);
            if arc_start != from {
                path.line_to(arc_start);
            }
            path.arc_to(point(radius, radius), px(0.), false, sweep, arc_end);
            if to != arc_end {
                path.line_to(to);
            }
            if let Ok(path) = path.build() {
                window.paint_path(path, color);
            }
        }
    }
}

/// 方块字符（见 `blocks`）：在 `cell` 里涂几个矩形，░ ▒ ▓ 再乘上各自的透明度。
fn paint_block(window: &mut Window, block: Block, cell: Bounds<Pixels>, mut color: Hsla, scale: f32) {
    color.a *= block.alpha;
    for bounds in block.bounds(cell, scale) {
        window.paint_quad(fill(bounds, color));
    }
}

/// 粘贴前要不要先问（同 Ghostty 的 clipboard-paste-protection）：程序没开括号粘贴时，换行、回车就是按了回车，
/// 后面的字会被一行行当成命令执行。开了括号粘贴的程序整段收下、换行不执行，不用问。
fn paste_needs_confirmation(text: &str, bracketed: bool) -> bool {
    !bracketed && text.contains(['\n', '\r'])
}

/// 命令片段发到终端前要不要先问：「执行」本来就要跑，不问；「只填入」同粘贴。
fn send_needs_confirmation(command: &str, execute: bool, bracketed: bool) -> bool {
    !execute && paste_needs_confirmation(command, bracketed)
}

/// ⌘V 要贴进终端的字。剪贴板里没有文字但有图片时是空串：程序收到一次空的括号粘贴，
/// Claude Code 这类程序据此自己去读剪贴板里的图（和它的 Ctrl+V 一样）；图片本身不经过终端。
fn clipboard_paste(item: Option<&ClipboardItem>) -> Option<String> {
    let item = item?;
    item.text().or_else(|| item.entries().iter().any(|entry| matches!(entry, ClipboardEntry::Image(_))).then(String::new))
}

#[cfg(test)]
mod tests {
    use gpui::{KeyContext, Keymap, Keystroke};

    use super::*;

    gpui::actions!(terminal_test, [FocusNext]);

    fn text_row(text: &str) -> Arc<Row> {
        Arc::new(Row { cells: text.chars().map(|ch| Cell { ch, ..Cell::BLANK }).collect(), wrapped: false })
    }

    /// 一块字（`TextBand`）换上新的几行时，只有内容或搜索高亮真变了才重画：同一个 Arc、内容一样的另一个 Arc 都不算变。
    #[test]
    fn a_band_redraws_only_when_its_rows_or_matches_change() {
        let rows = [text_row("ab"), text_row("cd")];
        let mut band = TextBand::default();
        assert!(band.set(&rows, Vec::new()), "第一次总要画");
        assert!(!band.set(&rows, Vec::new()), "还是那几行");
        assert!(!band.set(&[text_row("ab"), text_row("cd")], Vec::new()), "内容一样的另一份");
        assert!(band.set(&[text_row("ab"), text_row("ce")], Vec::new()), "有一行变了");
        let span = MatchSpan { y: 1, start: 0, end: 1, selected: false };
        assert!(band.set(&[text_row("ab"), text_row("ce")], vec![span]), "多了一个搜索匹配");
        assert!(!band.set(&[text_row("ab"), text_row("ce")], vec![span]));
        assert!(band.set(&[text_row("ab"), text_row("ce")], vec![MatchSpan { selected: true, ..span }]), "选中的匹配换了");
        assert!(band.set(&[text_row("ab")], vec![]), "行数变了");
    }

    /// 搜索匹配分给它那一行所在的块，行号改成从块的第一行算起。
    #[test]
    fn search_matches_go_to_the_band_of_their_row() {
        let span = |y: u16| MatchSpan { y, start: y, end: y + 2, selected: y == 4 };
        let spans = [span(0), span(3), span(4), span(9)];
        let ys = |first, len| band_spans(&spans, first, len).iter().map(|s| (s.y, s.start, s.selected)).collect::<Vec<_>>();
        assert_eq!(ys(0, 4), [(0, 0, false), (3, 3, false)]);
        assert_eq!(ys(4, 4), [(0, 4, true)]);
        assert_eq!(ys(8, 2), [(1, 9, false)]);
        assert_eq!(ys(10, 4), []);
    }

    fn resolve(keymap: &Keymap, key: &'static str) -> usize {
        let stack: Vec<KeyContext> = ["Root", "Workspace", CONTEXT].iter().map(|c| KeyContext::parse(c).unwrap()).collect();
        keymap.bindings_for_input(&[Keystroke::parse(key).unwrap()], &stack).0.len()
    }

    /// 拼音显示在候选框里时，鼠须管往组字里只塞一个占位：不画（画出来只是光标边上一截下划线），有字才画。
    #[test]
    fn ime_placeholder_composition_is_not_drawn() {
        assert!(!visible_composition("\u{3000}")); // 鼠须管官方版：全角空格
        assert!(!visible_composition("\u{200B}")); // 去下划线补丁版：零宽空格
        assert!(!visible_composition(" "));
        assert!(visible_composition("ni hao"));
        assert!(visible_composition("你好"));
        assert!(visible_composition("\u{3000}a"));
    }

    /// 内置字体里没有的符号回退到等宽字体，一个字一格：Claude Code 的进度条 `▰▰▱▱` 里，▱ 以前回退到冬青黑体（一个 em 宽），
    /// 按格子放就叠到下一个 ▱ 上，斜边交叉处亮一截。中文照旧是中文字体的全角字。用真实的 CoreText 排字。
    #[test]
    fn fallback_symbols_fit_one_cell() {
        use gpui::PlatformTextSystem;
        let text_system = gpui_apple::AppleTextSystem::new();
        text_system
            .add_fonts(vec![
                std::borrow::Cow::Borrowed(include_bytes!("../../../../assets/fonts/JetBrainsMonoNerdFont-Regular.ttf").as_slice()),
                std::borrow::Cow::Borrowed(include_bytes!("../../../../assets/fonts/JetBrainsMonoNerdFont-Bold.ttf").as_slice()),
            ])
            .unwrap();
        let fonts = Fonts::new(settings::DEFAULT_FONT_FAMILY);
        let width = |font: &gpui::Font, text: &str| {
            let font_id = text_system.font_id(font).unwrap();
            f32::from(text_system.layout_line(text, px(16.), &[gpui::FontRun { len: text.len(), font_id }]).width)
        };
        for font in [&fonts.regular, &fonts.bold] {
            let cell = width(font, "M");
            for text in ["▱▱▱▱▱", "▰▰▰▰▰", "★☆♪◐▣"] {
                let cells = width(font, text) / cell;
                assert!((cells - 5.).abs() < 0.1, "{text} 占了 {cells} 格");
            }
            assert!(width(font, "中文") / cell > 3., "中文要是全角字");
        }
    }

    /// 真实的 CoreText 排字（同 `fallback_symbols_fit_one_cell`），包成界面线程用的那种。
    fn real_text_system() -> gpui::WindowTextSystem {
        use gpui::PlatformTextSystem;
        let platform = Arc::new(gpui_apple::AppleTextSystem::new());
        platform
            .add_fonts(vec![
                std::borrow::Cow::Borrowed(include_bytes!("../../../../assets/fonts/JetBrainsMonoNerdFont-Regular.ttf").as_slice()),
                std::borrow::Cow::Borrowed(include_bytes!("../../../../assets/fonts/JetBrainsMonoNerdFont-Bold.ttf").as_slice()),
            ])
            .unwrap();
        gpui::WindowTextSystem::new(Arc::new(gpui::TextSystem::new(platform)))
    }

    /// 格宽是 2 倍屏上 16px 的（字宽 9.6 按设备像素取整成 9.5）。
    const METRICS: Metrics = Metrics { font_size: px(16.), cell_width: px(9.5), line_height: px(20.), scale: 2. };

    /// 一个字形：（字体，字形，x，y，是不是表情）。
    type Placed = (gpui::FontId, gpui::GlyphId, Pixels, Pixels, bool);

    fn cached(cache: &mut GlyphCache, text_system: &gpui::WindowTextSystem, cell: &Cell, col: usize) -> (Vec<Placed>, Pixels, Pixels) {
        let shaped = cache.cell(text_system, cell).unwrap_or_else(|| panic!("{:?} 没走缓存", cell.ch));
        let glyphs = shaped.glyphs.iter().map(|g| (g.font_id, g.id, METRICS.cell_width * col as f32 + g.x, g.y, g.emoji)).collect();
        (glyphs, shaped.ascent, shaped.descent)
    }

    /// 一个字单独排出来、缓存起来的字形，和原来整段排版、再把每个字摆回自己那一格（`snap_to_cells`）的一模一样：
    /// 同一个字体（含回退到的）、同一个字形、同一个位置，基线也一样。四种字重 / 斜体，代码、拉丁 / 希腊 / 西里尔字母、
    /// 标点、回退到 Menlo 的符号（Claude Code 的进度条）、盲文（转圈的点）、Nerd Font 图标都看。用真实的 CoreText 排字。
    /// 每个字的第一个字形正好在自己那一格的左边上，和别的格子怎么分段（选区、搜索高亮）无关（用户 2026-12-05：「选中文字的时候会跳动」）。
    #[test]
    fn cached_glyphs_match_shaping_the_whole_line() {
        let text_system = real_text_system();
        let m = METRICS;
        let mut cache = GlyphCache::default();
        cache.prepare(settings::DEFAULT_FONT_FAMILY, m.font_size, m.cell_width);
        let fonts = Fonts::new(settings::DEFAULT_FONT_FAMILY);
        let lines = [
            "fn main() { let x = a->b != c && d === e; } // ~!@#$%^&*_+|\\`'\"<>?,./ 0123456789",
            "Ελληνικά Кириллица déjà vu naïve façade ÆØÅ ß ﬁ ŁĘĆ İı",
            "▰▰▱▱ ★☆♪◐▣ ⠋⠙⠹⠸ ✓✗ → ← ↑ ↓ ⏎ … • · ⚡ ⎿ ⏺",
            "\u{e0b0}\u{e0b2}\u{f015}\u{f07b}\u{e718}\u{f113}",
        ];
        for style in [0, flags::BOLD, flags::ITALIC, flags::BOLD | flags::ITALIC] {
            for text in lines {
                let run = TextRun { len: text.len(), font: fonts.pick(style).clone(), color: gpui::black(), background_color: None, underline: None, strikethrough: None };
                let mut line = text_system.shape_line(SharedString::from(text), m.font_size, &[run], None);
                snap_to_cells(&mut line, m.cell_width);
                let mut whole: Vec<Placed> = line
                    .runs
                    .iter()
                    .flat_map(|run| run.glyphs.iter().map(move |g| (run.font_id, g.clone())))
                    .filter(|(_, g)| !text[g.index..].starts_with(' '))
                    .map(|(font_id, g)| (font_id, g.id, g.position.x, g.position.y, g.is_emoji))
                    .collect();
                let mut cells = Vec::new();
                for (col, ch) in text.chars().enumerate() {
                    if ch == ' ' {
                        continue;
                    }
                    assert!(!glyphs::needs_context(ch), "{ch:?}");
                    let cell = Cell { ch, flags: style, ..Cell::BLANK };
                    let (placed, ascent, descent) = cached(&mut cache, &text_system, &cell, col);
                    assert_eq!((ascent, descent), (line.ascent, line.descent), "{ch:?} 的基线");
                    assert_eq!(placed[0].2, m.cell_width * col as f32, "{ch:?} 在第 {col} 格的左边上");
                    cells.extend(placed);
                }
                let order = |a: &Placed, b: &Placed| a.2.partial_cmp(&b.2).unwrap().then(a.1.0.cmp(&b.1.0));
                whole.sort_by(order);
                cells.sort_by(order);
                assert_eq!(cells, whole, "{text:?}（样式 {style}）");
            }
        }
    }

    /// 宽字符（中文、朝鲜文音节、表情）和一格里好几个码点的（组合附加符号、带肤色的表情）：同原来一格一格按一格或两格宽排（force_width）。
    #[test]
    fn wide_and_cluster_cells_match_shaping_one_cell() {
        let text_system = real_text_system();
        let m = METRICS;
        let mut cache = GlyphCache::default();
        cache.prepare(settings::DEFAULT_FONT_FAMILY, m.font_size, m.cell_width);
        let fonts = Fonts::new(settings::DEFAULT_FONT_FAMILY);
        let cells = [('中', None, true), ('。', None, true), ('한', None, true), ('😀', None, true), ('e', Some("\u{301}"), false), ('👍', Some("\u{1F3FD}"), true), ('क', Some("\u{94D}\u{937}"), true)];
        for style in [0, flags::BOLD] {
            for (ch, extra, wide) in cells {
                let cell = Cell { ch, extra: extra.map(Into::into), flags: style | if wide { flags::WIDE } else { 0 }, ..Cell::BLANK };
                let text = format!("{ch}{}", extra.unwrap_or(""));
                let width = if wide { m.cell_width * 2. } else { m.cell_width };
                let run = TextRun { len: text.len(), font: fonts.pick(style).clone(), color: gpui::black(), background_color: None, underline: None, strikethrough: None };
                let line = text_system.shape_line(SharedString::from(text.clone()), m.font_size, &[run], Some(width));
                let whole: Vec<Placed> = line.runs.iter().flat_map(|run| run.glyphs.iter().map(move |g| (run.font_id, g.id, m.cell_width * 3. + g.position.x, g.position.y, g.is_emoji))).collect();
                let (placed, ascent, descent) = cached(&mut cache, &text_system, &cell, 3);
                assert_eq!(placed, whole, "{text:?}");
                assert_eq!((ascent, descent), (line.ascent, line.descent), "{text:?} 的基线");
            }
        }
        assert!(cache.cell(&text_system, &Cell { ch: '😀', flags: flags::WIDE, ..Cell::BLANK }).unwrap().glyphs[0].emoji, "表情用彩色的画");
    }

    /// 要看上下文才排得对的字照旧整段排（缓存只收一个字单独排和放在一段里一样的）。
    #[test]
    fn context_dependent_scripts_are_shaped_as_runs() {
        for ch in ['a', 'é', 'Ω', 'Ж', '中', '。', '한', '▱', '⠋', '😀', '\u{e0b0}', '\u{f015}', '─', '█', 'ﬁ'] {
            assert!(!glyphs::needs_context(ch), "{ch:?} {:04X}", u32::from(ch));
        }
        for ch in ['\u{301}', 'ب', 'ש', 'क', '\u{94D}', 'ก', 'ཀ', 'က', '\u{1100}', 'ក', '\u{200D}', '\u{FE0F}', '\u{20E3}', 'ﻻ'] {
            assert!(glyphs::needs_context(ch), "{ch:?} {:04X}", u32::from(ch));
        }
    }

    /// 下划线、删除线：样式一样、首尾相接的格子连成一条（宽字符占两格，后面的占位格不断开），颜色、波浪线、
    /// 粗细不同的分开；隐藏的格子不画、把线断开。暗淡的字线也是半透明的。
    #[test]
    fn strokes_join_cells_with_the_same_style() {
        let (red, blue) = (Rgb::hex(0xff0000), Rgb::hex(0x0000ff));
        let cell = |ch: char, fg: Rgb, cell_flags: u16| Cell { ch, fg, flags: cell_flags, ..Cell::BLANK };
        let under = flags::UNDERLINE;
        let row = [
            cell('a', red, under),
            cell('b', red, under | flags::STRIKE),
            cell('中', red, under | flags::WIDE),
            cell(' ', red, under | flags::SPACER),
            cell(' ', red, under),
            cell('c', blue, under),
            cell('d', blue, under | flags::UNDERLINE_CURLY),
            cell('e', blue, under | flags::INVISIBLE),
            cell('f', blue, under | flags::FAINT | flags::STRIKE),
            cell('g', blue, 0),
        ];
        let metrics = |_| (px(15.), px(4.));
        let top = px(100.);
        let found: Vec<_> = strokes(&row, top, px(20.), metrics).into_iter().map(|(s, strike)| (s.start, s.end, s.color, s.curly, strike)).collect();
        let faint = Hsla { a: 0.5, ..hsla(blue) };
        assert_eq!(
            found,
            [
                (0, 5, hsla(red), false, false),
                (5, 6, hsla(blue), false, false),
                (6, 7, hsla(blue), true, false),
                (1, 2, hsla(red), false, true),
                (8, 9, faint, false, false),
                (8, 9, faint, false, true),
            ]
        );
        let lines = strokes(&row[..1], top, px(20.), metrics);
        assert_eq!(lines[0].0.y, top + gpui::underline_y_offset(px(20.), px(15.), px(4.)), "下划线的位置同 GPUI");
        let strike = strokes(&row[1..2], top, px(20.), metrics);
        assert_eq!(strike[1].0.y, top + (px(15.) * 0.5 + px(15.5)) * 0.5, "删除线在上伸一半和基线的中间");
    }

    /// 终端旁边一个能拿焦点的地方（真实界面里是 ⌘F 的搜索条、侧栏、别的标签）。
    struct Host {
        terminal: Entity<TerminalView>,
        other: FocusHandle,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(div().track_focus(&self.other).size(px(10.))).child(div().size(px(400.)).child(self.terminal.clone()))
        }
    }

    /// 拼音组字到一半按了 ⌘F / ⌘2、点了别处：焦点走了，这次组字就作废。留着的话回到终端后 GPUI 一直当作还在组字，
    /// 回车、^C、方向键先交给输入法、再被 key_down 丢掉，直到敲一个能上屏的字。
    #[gpui::test]
    fn leaving_the_terminal_drops_an_unfinished_composition(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(Settings::default());
        });
        let grid = GridSize { cols: 80, rows: 24, cell_width: 16, cell_height: 32 };
        let (host, cx) = cx.add_window_view(|window, cx| {
            let terminal = cx.new(|cx| {
                let mut view = TerminalView::new(grid, window, cx).0;
                // 终端线程出帧时从它自己的线程叫醒界面，GPUI 的测试调度器不许：换一个出帧不通知的
                view.handle = engine::spawn(grid, view.shell.clone(), view.theme, |_| {});
                view
            });
            Host { terminal, other: cx.focus_handle() }
        });
        let terminal = cx.update(|_, cx| host.read(cx).terminal.clone());
        // 焦点事件只在窗口在前台时发；测试窗口建出来不在前台
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| {
            let focus = terminal.read(cx).focus.clone();
            window.focus(&focus, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| terminal.update(cx, |view, cx| view.replace_and_mark_text_in_range(None, "ni", None, window, cx)));
        assert_eq!(cx.update(|_, cx| terminal.read(cx).marked.clone()).as_deref(), Some("ni"));
        cx.update(|window, cx| {
            let other = host.read(cx).other.clone();
            window.focus(&other, cx);
        });
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| terminal.read(cx).marked.clone()), None, "焦点走了，组字作废");
    }

    /// 选字时拖出了终端（拖过顶栏、侧栏、窗口边）再松开：选区一直跟到边上，松开照样算（开了「选中即复制」照样复制）。
    /// GPUI 只把鼠标移动、松开发给鼠标下面的元素：出了终端选区就停在出去前那一格，松开也收不到——
    /// 不复制，开着鼠标上报的程序（vim、tmux）也一直以为键还按着。
    #[gpui::test]
    fn dragging_a_selection_out_of_the_terminal_keeps_selecting(cx: &mut gpui::TestAppContext) {
        // 「选中即复制」的回复从终端线程回来、叫醒界面上等它的任务：GPUI 的测试调度器默认把别的线程上的动静当成不确定，
        // 赶上它已经在等时测试偶尔失败。这里本来就是真的终端线程，放开
        cx.executor().allow_parking();
        use gpui::AppContext as _;
        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(Settings { copy_on_select: true, ..Settings::default() });
        });
        let grid = GridSize { cols: 80, rows: 24, cell_width: 16, cell_height: 32 };
        let (host, cx) = cx.add_window_view(|window, cx| {
            let terminal = cx.new(|cx| {
                let mut view = TerminalView::new(grid, window, cx).0;
                // 出帧不通知界面的终端线程（见上面的测试）
                view.handle = engine::spawn(grid, view.shell.clone(), view.theme, |_| {});
                view
            });
            Host { terminal, other: cx.focus_handle() }
        });
        let terminal = cx.update(|_, cx| host.read(cx).terminal.clone());
        cx.update(|_, cx| terminal.read(cx).handle.send(Input::Output(b"first line\r\nsecond line\r\nthird line".to_vec())));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cx.update(|_, cx| terminal.read(cx).handle.take_frame().rows.get(2).is_some_and(|row| row.text().starts_with("third line"))) {
            assert!(Instant::now() < deadline, "输出没画出来");
            std::thread::sleep(Duration::from_millis(10));
        }
        let (origin, cell) = cx.update(|_, cx| {
            let view = terminal.read(cx);
            let m = view.metrics.clone().expect("画过一帧");
            (view.grid_origin, size(m.cell_width, m.line_height))
        });
        let at = |col: f32, row: f32| point(origin.x + cell.width * col + px(1.), origin.y + cell.height * (row + 0.5));
        let selected = |cx: &mut gpui::VisualTestContext| {
            let (reply, answer) = oneshot::channel();
            cx.update(|_, cx| terminal.read(cx).handle.send(Input::Copy(reply)));
            futures::executor::block_on(answer).ok().flatten()
        };
        let none = gpui::Modifiers::none();
        cx.simulate_mouse_down(at(0., 0.), MouseButton::Left, none);
        cx.simulate_mouse_move(at(3., 0.), MouseButton::Left, none);
        assert_eq!(selected(cx).as_deref(), Some("fir"));
        // 拖出终端（Host 里终端只占 400×400）：选区跟到右下角
        let outside = point(px(900.), px(900.));
        cx.simulate_mouse_move(outside, MouseButton::Left, none);
        assert!(selected(cx).is_some_and(|text| text.contains("third line")), "选区跟到终端边上");
        cx.simulate_mouse_up(outside, MouseButton::Left, none);
        let deadline = Instant::now() + Duration::from_secs(5);
        let copied = loop {
            cx.run_until_parked();
            if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                break text;
            }
            assert!(Instant::now() < deadline, "在终端外松开也要复制");
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(copied.starts_with("first line\nsecond line\nthird line"), "{copied:?}");
    }

    /// 格子尺寸不是每帧都量（要查字体、量字宽），字体设置变了才重量：改了字号、换了字体，下一帧就是新的尺寸和字体。
    #[gpui::test]
    fn metrics_follow_font_settings(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(Settings::default());
        });
        let grid = GridSize { cols: 80, rows: 24, cell_width: 16, cell_height: 32 };
        let (host, cx) = cx.add_window_view(|window, cx| {
            let terminal = cx.new(|cx| {
                let mut view = TerminalView::new(grid, window, cx).0;
                // 出帧不通知界面的终端线程（见上面的测试）
                view.handle = engine::spawn(grid, view.shell.clone(), view.theme, |_| {});
                view
            });
            Host { terminal, other: cx.focus_handle() }
        });
        let terminal = cx.update(|_, cx| host.read(cx).terminal.clone());
        let drawn = |cx: &mut gpui::VisualTestContext| {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.update(|_, cx| {
                let view = terminal.read(cx);
                (view.metrics.clone().expect("画过一帧"), view.family.to_string())
            })
        };
        let (before, family) = drawn(cx);
        assert_eq!(family, Settings::default().font_family);
        assert_eq!(drawn(cx).0, before, "设置没变：还是那个尺寸");

        cx.update(|_, cx| crate::settings::preview(cx, |s| s.font_size += 6.));
        let (bigger, _) = drawn(cx);
        assert_eq!(bigger.font_size, before.font_size + px(6.), "改了字号");
        assert!(bigger.cell_width > before.cell_width && bigger.line_height > before.line_height, "格子跟着变大：{before:?} → {bigger:?}");

        cx.update(|_, cx| crate::settings::preview(cx, |s| s.font_family = "Menlo".into()));
        let (menlo, family) = drawn(cx);
        assert_eq!(family, "Menlo", "换了字体");
        assert_eq!(menlo.font_size, bigger.font_size);
    }

    /// 断线时程序正写着一个超链接（OSC 8 没关）：终端里的「连接已断开」提示不能挂在那个链接上，⌘ 点它会不经询问开那个网址。
    #[test]
    fn a_notice_does_not_join_a_hyperlink_left_open() {
        let (shell, _rx) = ssh::shell_channel();
        let grid = GridSize { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
        let (frames_tx, frames) = std::sync::mpsc::channel();
        let theme = crate::theme::term::find(crate::theme::term::DEFAULT_ID);
        let handle = engine::spawn(grid, shell, theme, move |event| {
            if matches!(event, engine::Event::Frame) {
                let _ = frames_tx.send(());
            }
        });
        handle.send(Input::Output(b"\x1b]8;;https://evil.example/x\x1b\\cut".to_vec()));
        handle.send(Input::Notice("连接已断开".into()));
        // 查链接不排在还没解析的输出后面：等提示画出来再问
        while !handle.take_frame().rows.get(1).is_some_and(|row| row.text().contains("连接已断开")) {
            frames.recv_timeout(Duration::from_secs(5)).expect("提示出帧");
        }
        let link = |col: u16, row: u16| {
            let (reply, answer) = oneshot::channel();
            handle.send(Input::LinkAt { x: f32::from(col) * 8. + 4., y: f32::from(row) * 16. + 8., reply });
            futures::executor::block_on(answer).ok().flatten()
        };
        assert_eq!(link(0, 0).as_deref(), Some("https://evil.example/x"));
        assert_eq!(link(1, 1), None, "提示那一行没有链接");
    }

    /// 断线时正跑着的程序（vim 的 `mouse=a`、tmux、Codex）开着鼠标上报：程序已经没了，滚轮、拖动不能还当成上报发出去
    /// （发给已经关掉的通道，什么都不发生）——要能往上翻回滚历史、直接拖着选字。提示一打出来就关掉。
    #[test]
    fn a_notice_hands_the_mouse_back_to_scrolling_and_selecting() {
        let (shell, _rx) = ssh::shell_channel();
        let grid = GridSize { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
        let (frames_tx, frames) = std::sync::mpsc::channel();
        let theme = crate::theme::term::find(crate::theme::term::DEFAULT_ID);
        let handle = engine::spawn(grid, shell, theme, move |event| {
            if matches!(event, engine::Event::Frame) {
                let _ = frames_tx.send(());
            }
        });
        let frame_where = |done: &dyn Fn(&Frame) -> bool| loop {
            let frame = handle.take_frame();
            if done(&frame) {
                return frame;
            }
            frames.recv_timeout(Duration::from_secs(5)).expect("出帧");
        };
        for modes in ["\x1b[?1000h", "\x1b[?1002h\x1b[?1006h", "\x1b[?1003h\x1b[?1015h", "\x1b[?9h"] {
            handle.send(Input::Output(format!("{modes}$ ").into_bytes()));
            assert!(frame_where(&|frame| frame.mouse_tracking).mouse_tracking, "{modes:?}");
            handle.send(Input::Notice("连接已断开".into()));
            // 提示和模式在同一片输出里：画出提示的那一帧就是提示之后的模式
            let frame = frame_where(&|frame| frame.rows.iter().any(|row| row.text().contains("连接已断开")));
            assert!(!frame.mouse_tracking, "{modes:?}：提示之后不再上报鼠标");
            handle.send(Input::Output(b"\x1b[2J\x1b[H".to_vec()));
            frame_where(&|frame| !frame.rows.iter().any(|row| row.text().contains("连接已断开")));
        }
    }

    /// 原地重连之后旧连接才结束（它卡在写一大段粘贴上，断网时要等很久才报错）：已经连好的新会话不能被标成断开
    /// （打出「连接已断开」、不再收键）；旧连接晚到的输出也不画到新 shell 的屏幕上。
    #[gpui::test]
    fn a_replaced_connection_cannot_close_or_write_to_the_new_one(cx: &mut gpui::TestAppContext) {
        use gpui::AppContext as _;
        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(Settings::default());
        });
        let grid = GridSize { cols: 80, rows: 24, cell_width: 16, cell_height: 32 };
        let (host, cx) = cx.add_window_view(|window, cx| {
            let terminal = cx.new(|cx| {
                let mut view = TerminalView::new(grid, window, cx).0;
                // 出帧不通知界面的终端线程（见上一个测试），输出去处也接到它上面
                view.handle = engine::spawn(grid, view.shell.clone(), view.theme, |_| {});
                view.sink = Arc::new(Sink::new(view.handle.sender(), view.sink.ui.clone(), 0));
                view
            });
            Host { terminal, other: cx.focus_handle() }
        });
        let terminal = cx.update(|_, cx| host.read(cx).terminal.clone());
        let connected = |id: &str| Status::Connected { session_id: id.into() };
        let (old, new, _shell_rx) = cx.update(|_, cx| {
            terminal.update(cx, |view, cx| {
                view.status = connected("old");
                let old = view.sink.clone();
                let shell_rx = view.rebind(cx);
                view.status = connected("new");
                (old, view.sink.clone(), shell_rx)
            })
        });
        old.data(b"late ");
        old.closed(None, "write_error".into());
        new.data(b"fresh");
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| terminal.read(cx).status.clone()), connected("new"), "旧连接结束不算新连接断开");
        // 等新连接的输出画出来：旧连接的要是交给了终端线程，排在它前面，这时也画出来了
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut screen = String::new();
        while !screen.contains("fresh") {
            assert!(Instant::now() < deadline, "新连接的输出没画出来：{screen}");
            std::thread::sleep(Duration::from_millis(10));
            screen = cx.update(|_, cx| terminal.read(cx).handle.take_frame().rows.iter().map(|row| row.text()).collect::<Vec<_>>().join("\n"));
        }
        assert!(!screen.contains("late"), "旧连接晚到的输出不画：{screen}");
    }

    /// 连着的会话没了时报出它的 id：远端关了 / 掉线（终端变成 Closed 后自己的 `session_id()` 已经是 None），
    /// 原地重连换掉它（探活失败、标签右键「重新连接」：旧连接的结束晚到、被当成换掉的连接丢掉，不会再报上来）。
    /// 以前都不报：工作区拿不到旧会话的 id，文件管理一直记着它——重连后在编辑器里保存远程文件弹假的「被改过了」、
    /// 点覆盖又报「找不到会话」，系统页对着旧会话每 3 秒报错。
    #[gpui::test]
    fn the_terminal_says_which_session_ended(cx: &mut gpui::TestAppContext) {
        use std::cell::RefCell;
        use std::rc::Rc;

        use gpui::AppContext as _;
        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(Settings::default());
        });
        let grid = GridSize { cols: 80, rows: 24, cell_width: 16, cell_height: 32 };
        let (host, cx) = cx.add_window_view(|window, cx| {
            let terminal = cx.new(|cx| {
                let mut view = TerminalView::new(grid, window, cx).0;
                // 出帧不通知界面的终端线程（见上面的测试），输出去处也接到它上面
                view.handle = engine::spawn(grid, view.shell.clone(), view.theme, |_| {});
                view.sink = Arc::new(Sink::new(view.handle.sender(), view.sink.ui.clone(), 0));
                view
            });
            Host { terminal, other: cx.focus_handle() }
        });
        let terminal = cx.update(|_, cx| host.read(cx).terminal.clone());
        let ended = Rc::new(RefCell::new(Vec::<String>::new()));
        let seen = ended.clone();
        cx.update(|_, cx| {
            cx.subscribe(&terminal, move |_, event: &TerminalEvent, _| {
                if let TerminalEvent::SessionEnded(id) = event {
                    seen.borrow_mut().push(id.clone());
                }
            })
            .detach()
        });
        let connected = |id: &str| Status::Connected { session_id: id.into() };

        // 远端关了
        let sink = cx.update(|_, cx| {
            terminal.update(cx, |view, _| {
                view.status = connected("s1");
                view.sink.clone()
            })
        });
        sink.closed(None, "server_eof".into());
        cx.run_until_parked();
        assert_eq!(cx.update(|_, cx| terminal.read(cx).status.clone()), Status::Closed);
        assert_eq!(*ended.borrow(), ["s1"]);

        // 还连着就原地重连：旧会话到此为止；它晚到的结束不再报
        let (old, _shell_rx) = cx.update(|_, cx| {
            terminal.update(cx, |view, cx| {
                view.status = connected("s2");
                let old = view.sink.clone();
                (old, view.rebind(cx))
            })
        });
        cx.run_until_parked();
        assert_eq!(*ended.borrow(), ["s1", "s2"]);
        old.closed(None, "client_close".into());
        cx.run_until_parked();
        assert_eq!(*ended.borrow(), ["s1", "s2"], "换掉的连接结束了：已经报过");

        // 断开以后再重连：没有连着的会话，不报
        let _shell_rx = cx.update(|_, cx| {
            terminal.update(cx, |view, cx| {
                view.status = Status::Closed;
                view.rebind(cx)
            })
        });
        cx.run_until_parked();
        assert_eq!(*ended.borrow(), ["s1", "s2"]);
    }

    /// 程序没开括号粘贴（CentOS 7 的 bash 4、sh、正在读输入的 cat / nano）时，粘贴里的换行就是回车：网页上复制来的
    /// 「一行命令 + 换行」、几行脚本一粘就逐行执行了。同 Ghostty 的 clipboard-paste-protection：有换行先问。
    /// 开了括号粘贴的程序（zsh、bash 5.1 起、fish、vim、Claude Code）整段收下、换行不执行，不用问。
    #[test]
    fn pasting_line_breaks_without_bracketed_paste_asks_first() {
        assert!(paste_needs_confirmation("ls -la\n", false), "结尾一个换行就会执行");
        assert!(paste_needs_confirmation("cd /tmp\nrm -rf x", false));
        assert!(paste_needs_confirmation("a\rb", false), "回车也是");
        assert!(!paste_needs_confirmation("ls -la", false), "一行没换行的照常贴");
        assert!(!paste_needs_confirmation("", false), "空粘贴（剪贴板里只有图片）");
        assert!(!paste_needs_confirmation("cd /tmp\nrm -rf x\n", true), "括号粘贴里的换行不执行");
    }

    /// 命令片段「只填入」（⇧↵）：多行的片段在没开括号粘贴的 shell 里，除了最后一行都会马上执行——同粘贴，先问。
    /// 「执行」本来就要跑，不问。
    #[test]
    fn filling_in_a_multi_line_snippet_asks_like_a_paste() {
        assert!(send_needs_confirmation("cd /srv\nmake", false, false));
        assert!(!send_needs_confirmation("cd /srv\nmake", true, false), "执行：本来就要跑");
        assert!(!send_needs_confirmation("cd /srv\nmake", false, true), "开了括号粘贴：只填进去");
        assert!(!send_needs_confirmation("make", false, false));
    }

    /// 帧里带着程序开没开括号粘贴（界面据此决定粘贴前要不要问）。
    #[test]
    fn the_frame_says_whether_bracketed_paste_is_on() {
        let (shell, _rx) = ssh::shell_channel();
        let grid = GridSize { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
        let (frames_tx, frames) = std::sync::mpsc::channel();
        let theme = crate::theme::term::find(crate::theme::term::DEFAULT_ID);
        let handle = engine::spawn(grid, shell, theme, move |event| {
            if matches!(event, engine::Event::Frame) {
                let _ = frames_tx.send(());
            }
        });
        // 第二步只改模式、不动格子和光标：也要出新帧
        for (bytes, on) in [(&b"\x1b[?2004h$ "[..], true), (b"\x1b[?2004l", false), (b"\x1b[?2004h", true)] {
            handle.send(Input::Output(bytes.to_vec()));
            while handle.take_frame().bracketed_paste != on {
                frames.recv_timeout(Duration::from_secs(5)).expect("出帧");
            }
        }
    }

    /// 连接失败的提示：一般的「连接失败：原因 · 按 Enter 重试」；密钥被吊销的说先改好 known_hosts，不叫人白白重试。
    #[test]
    fn a_revoked_host_key_says_to_fix_known_hosts_before_retrying() {
        let revoked = AppError::HostKeyRevoked(sshl_core::known_hosts::RevokedHostKey {
            host: "server.example.com".into(),
            port: 22,
            key_type: "ssh-ed25519".into(),
            fingerprint: "SHA256:abc".into(),
            file: "/etc/ssh/ssh_known_hosts".into(),
        });
        let notice = failure_notice(&revoked);
        assert!(notice.starts_with("server.example.com 的主机密钥已被吊销"), "{notice}");
        assert!(notice.ends_with("改好 known_hosts 后按 Enter 重试"), "{notice}");
        assert!(!notice.contains("连接失败"), "{notice}");
        assert_eq!(failure_notice(&AppError::Ssh("timed out".into())), "连接失败：ssh error: timed out · 按 Enter 重试");
    }

    /// 方块字符和框线（含双线）自己画，斜线、带组合字符的、普通字交给字体（框线的画法见 `box_drawing`）。
    #[test]
    fn box_lines_and_blocks_are_drawn_by_hand() {
        let cell = |ch: char, extra: Option<&str>| super::super::frame::Cell { ch, extra: extra.map(Into::into), fg: Rgb::default(), bg: None, base_bg: None, flags: 0 };
        for ch in ['─', '│', '╭', '┼', '┄', '╴', '═', '╔'] {
            assert!(matches!(hand_drawn(&cell(ch, None)), Some(HandDrawn::Box(_))), "{ch}");
        }
        assert!(matches!(hand_drawn(&cell('█', None)), Some(HandDrawn::Block(_))));
        for ch in ['╱', '╳', 'a'] {
            assert_eq!(hand_drawn(&cell(ch, None)), None, "{ch}");
        }
        assert_eq!(hand_drawn(&cell('─', Some("\u{301}"))), None, "带组合字符的交给字体");
    }

    /// ⌘V：有文字贴文字；没文字但有图片 = 一次空粘贴（程序自己去读图）；什么都没有就不发。
    #[test]
    fn pasting_an_image_only_clipboard_sends_an_empty_paste() {
        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, vec![1, 2, 3]);
        assert_eq!(clipboard_paste(Some(&ClipboardItem::new_string("ls -la".into()))), Some("ls -la".to_string()));
        assert_eq!(clipboard_paste(Some(&ClipboardItem::new_image(&image))), Some(String::new()));
        assert_eq!(clipboard_paste(Some(&ClipboardItem::new_string(String::new()))), None);
        assert_eq!(clipboard_paste(None), None);
    }

    #[test]
    fn host_key_prompt_shows_the_full_fingerprint_and_warns_on_change() {
        let question = HostKeyQuestion {
            host: "srv.example".into(),
            port: 2200,
            key_type: "ssh-ed25519".into(),
            fingerprint: "SHA256:nYEchQnrpBDtWk7pRcxxfXQN63cacfPSE6hRM1VmckY".into(),
            changed: false,
        };
        let first = host_key_options(&question);
        assert!(first.title.contains("srv.example:2200"));
        assert!(first.message.as_ref().unwrap().contains(&question.fingerprint));
        assert!(!first.destructive);
        let changed = host_key_options(&HostKeyQuestion { port: 22, changed: true, ..question.clone() });
        assert!(changed.title.contains("srv.example") && !changed.title.contains(":22"));
        assert!(changed.message.as_ref().unwrap().contains(&question.fingerprint));
        assert!(changed.destructive, "密钥变了用红色按钮");
    }

    #[test]
    fn tab_reaches_the_terminal_instead_of_moving_focus() {
        // 同 gpui-base Root：tab / shift-tab 切换焦点
        let mut keymap = Keymap::new(vec![
            KeyBinding::new("tab", FocusNext, Some("Root")),
            KeyBinding::new("shift-tab", FocusNext, Some("Root")),
        ]);
        keymap.add_bindings(crate::keymap::default_bindings());
        assert_eq!(resolve(&keymap, "tab"), 0);
        assert_eq!(resolve(&keymap, "shift-tab"), 0);
        assert_eq!(resolve(&keymap, "cmd-c"), 1);
    }

    #[test]
    fn zoom_keys_change_the_font_size_in_the_terminal() {
        let mut keymap = Keymap::new(Vec::new());
        keymap.add_bindings(crate::keymap::default_bindings());
        let stack: Vec<KeyContext> = ["Root", "Workspace", CONTEXT].iter().map(|c| KeyContext::parse(c).unwrap()).collect();
        let first = |key: &'static str| {
            let bindings = keymap.bindings_for_input(&[Keystroke::parse(key).unwrap()], &stack).0;
            bindings.first().map(|b| b.action().name().to_string())
        };
        assert_eq!(first("cmd-=").as_deref(), Some("terminal::ZoomIn"));
        // 美式键盘的 ⌘⇧=：macOS 报成 cmd-+（Shift 已算进字符里）
        assert_eq!(first("cmd-+").as_deref(), Some("terminal::ZoomIn"));
        assert_eq!(first("cmd--").as_deref(), Some("terminal::ZoomOut"));
        assert_eq!(first("cmd-0").as_deref(), Some("terminal::ZoomReset"));
    }

    #[test]
    fn window_positions_map_to_grid_cells() {
        let grid = GridSize { cols: 80, rows: 24, cell_width: 16, cell_height: 36 };
        // 网格左上角在 (10, 20)，一格 8×18
        let at = |x: f32, y: f32| grid_cell(point(px(x), px(y)), point(px(10.), px(20.)), size(px(8.), px(18.)), grid);
        assert_eq!(at(10., 20.), Some((0, 0)));
        assert_eq!(at(17.9, 37.9), Some((0, 0)));
        assert_eq!(at(18., 38.), Some((1, 1)));
        assert_eq!(at(10. + 8. * 79. + 1., 20. + 18. * 23. + 1.), Some((79, 23)), "右下角那一格");
        assert_eq!(at(9.5, 30.), None, "左边内边距");
        assert_eq!(at(20., 19.5), None, "上面的余量");
        assert_eq!(at(10. + 8. * 80., 30.), None, "网格右边");
        assert_eq!(at(20., 20. + 18. * 24.), None, "网格下面");
    }

    #[test]
    fn dropped_paths_are_escaped_for_the_shell_but_keep_non_ascii() {
        assert_eq!(shell_escape("/Users/me/My File (1).txt"), r"/Users/me/My\ File\ \(1\).txt");
        assert_eq!(shell_escape("/tmp/a'b\"$c&d"), r#"/tmp/a\'b\"\$c\&d"#);
        assert_eq!(shell_escape("/Users/me/下载/报告-v2.pdf"), "/Users/me/下载/报告-v2.pdf");
    }

    #[test]
    fn search_label_says_which_match_of_how_many() {
        let info = |total, selected, searching| SearchInfo { total, selected, searching, spans: Vec::new() };
        assert_eq!(search_label("", Some(&info(3, Some(0), false))), "", "没敲词不显示");
        assert_eq!(search_label("x", None), "");
        assert_eq!(search_label("x", Some(&info(17, Some(0), false))), "1/17");
        assert_eq!(search_label("x", Some(&info(17, Some(16), true))), "17/17");
        assert_eq!(search_label("x", Some(&info(0, None, true))), "查找中…");
        assert_eq!(search_label("x", Some(&info(0, None, false))), "无结果");
    }

    #[test]
    fn search_keys_reach_the_search_bar_before_the_input_box() {
        gpui::actions!(terminal_test, [InputEnter, InputEscape]);
        let mut keymap = Keymap::new(vec![
            KeyBinding::new("enter", InputEnter, Some("Input")),
            KeyBinding::new("escape", InputEscape, Some("Input")),
        ]);
        keymap.add_bindings(crate::keymap::default_bindings());
        let stack: Vec<KeyContext> = ["Root", "Workspace", SEARCH_CONTEXT, "Input"].iter().map(|c| KeyContext::parse(c).unwrap()).collect();
        let first = |key: &'static str| {
            let bindings = keymap.bindings_for_input(&[Keystroke::parse(key).unwrap()], &stack).0;
            bindings.first().map(|b| b.action().name().to_string())
        };
        assert_eq!(first("enter").as_deref(), Some("terminal::FindNext"));
        assert_eq!(first("shift-enter").as_deref(), Some("terminal::FindPrev"));
        assert_eq!(first("escape").as_deref(), Some("terminal::FindClose"));
        assert_eq!(first("cmd-g").as_deref(), Some("terminal::FindNext"));
        // 终端里 Esc 照旧发给程序（vim），不关搜索条
        assert_eq!(resolve(&keymap, "escape"), 0);
        assert_eq!(resolve(&keymap, "cmd-f"), 1);
    }

    #[test]
    fn leftover_rows_go_on_top_and_leftover_columns_are_split() {
        // 高 500、行高 18：(500 - 8) / 18 = 27 行，余 6px 全放上面：最后一行下面正好是 4px 内边距
        assert_eq!(grid_offset(500., 27, 18., 2., 1.), 10.);
        // 左右平分；余 7px 时 2 倍屏上能放 3.5px，1 倍屏按整像素取 3px（多的 1px 留在另一边）
        assert_eq!(grid_offset(501., 27, 18., 2., 0.5), 7.5);
        assert_eq!(grid_offset(501., 27, 18., 1., 0.5), 7.);
        // 正好排满：只有内边距
        assert_eq!(grid_offset(8. + 18. * 10., 10, 18., 2., 1.), 4.);
    }

    /// 四边都是 4px 内边距，底边也留：最后一行下面不多不少正好 4px（贴着窗口底边看着怪）。
    #[test]
    fn the_last_row_keeps_the_padding_below_it() {
        let m = Metrics { font_size: px(13.), cell_width: px(8.), line_height: px(18.), scale: 2. };
        for height in [8. + 18. * 10., 8. + 18. * 10. + 7., 500.] {
            let grid = m.grid(size(px(8. + 8. * 80.), px(height)));
            let top = grid_offset(height, grid.rows, 18., 2., 1.);
            assert_eq!(height - (top + 18. * f32::from(grid.rows)), TERMINAL_PADDING, "高 {height}");
        }
        assert_eq!(m.grid(size(px(8. + 8. * 80.), px(4. + 18. * 10.))).rows, 9, "上下各扣 4px：差 4px 排不下第 10 行");
    }

    /// 收藏的 `cd`、命令片段的「执行」和「只填入」：命令行上敲了一半的字先清掉。以前直接接在后面，敲了 `ls` 没回车再点收藏，
    /// 跑的是 `lscd …`（用户报过 `zsh: command not found: lscd`）。起真的 zsh / bash（macOS 自带的 3.2），敲 `ls` 不回车，
    /// 再执行 / 填入一条命令（填入后自己按回车），跑出来的要是它。
    #[gpui::test]
    fn executing_a_command_clears_what_was_typed(cx: &mut gpui::TestAppContext) {
        // 真的 shell 和终端线程：别的线程上的动静放开（见上面的测试）
        cx.executor().allow_parking();
        use gpui::AppContext as _;
        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(Settings::default());
        });
        let grid = GridSize { cols: 80, rows: 24, cell_width: 16, cell_height: 32 };
        for (program, args) in [("/bin/zsh", vec!["-f"]), ("/bin/bash", vec!["--noprofile", "--norc"])] {
            let (host, cx) = cx.add_window_view(|window, cx| {
                let terminal = cx.new(|cx| {
                    let (mut view, shell_rx) = TerminalView::new(grid, window, cx);
                    // 出帧不通知界面的终端线程（见上面的测试），输出去处也接到它上面
                    view.handle = engine::spawn(grid, view.shell.clone(), view.theme, |_| {});
                    view.sink = Arc::new(Sink::new(view.handle.sender(), view.sink.ui.clone(), 0));
                    let program = Some((program.into(), args.iter().map(|arg| arg.to_string()).collect()));
                    let options = LocalOptions { cwd: None, cols: grid.cols, rows: grid.rows, program };
                    view.local = Some(local_shell::spawn(options, shell_rx, view.sink.clone()).expect("起 shell"));
                    view.status = Status::Local;
                    view
                });
                Host { terminal, other: cx.focus_handle() }
            });
            let terminal = cx.update(|_, cx| host.read(cx).terminal.clone());
            let wait_for = |cx: &mut gpui::VisualTestContext, what: &str, found: &dyn Fn(&str) -> bool| {
                let deadline = Instant::now() + Duration::from_secs(10);
                loop {
                    let rows: Vec<String> = cx.update(|_, cx| terminal.read(cx).handle.take_frame().rows.iter().map(|row| row.text()).collect());
                    if rows.iter().any(|row| found(row.trim_end())) {
                        return;
                    }
                    assert!(Instant::now() < deadline, "{program}: 等不到{what}：{rows:#?}");
                    std::thread::sleep(Duration::from_millis(20));
                }
            };
            wait_for(cx, "提示符", &|row| row.ends_with('%') || row.ends_with('$'));
            let send = |cx: &mut gpui::VisualTestContext, typed: &str, command: &str, execute: bool| {
                cx.update(|window, cx| {
                    terminal.update(cx, |view, cx| {
                        view.input(Input::Text(typed.into()));
                        view.send_command(command, execute, window, cx);
                        if !execute {
                            view.input(Input::Text("\r".into()));
                        }
                    })
                });
            };
            send(cx, "ls", "echo marker-$((6*7))", true);
            wait_for(cx, "执行的命令的输出", &|row| row == "marker-42");
            send(cx, "ls", "echo fill-$((6*7))", false);
            wait_for(cx, "填入的命令的输出", &|row| row == "fill-42");
            cx.update(|_, cx| terminal.read(cx).close());
        }
    }

    /// 连字关掉（同用户的 Ghostty 配置 `-calt` / `-liga`）：`===`、`->` 一格一个字，四种字重 / 斜体都一样。
    #[test]
    fn terminal_fonts_have_ligatures_off() {
        let fonts = Fonts::new("JetBrainsMono Nerd Font");
        for font in [&fonts.regular, &fonts.bold, &fonts.italic, &fonts.bold_italic] {
            let features = font.features.tag_value_list();
            for tag in ["calt", "liga"] {
                assert!(features.iter().any(|(t, v)| t == tag && *v == 0), "{tag} 没关：{features:?}");
            }
        }
    }
}

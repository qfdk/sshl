//! 终端线程：每个会话一个，独占 libghostty-vt 的终端（它的类型都是 !Send）。
//! SSH 输出、键鼠、改尺寸都以消息进来；解析完一批就把屏幕整理成 [`Frame`] 交给界面，并确认流控字节数。
//! 界面线程从不碰终端本身，刷屏时解析和整理帧都不占界面。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use libghostty_vt::fmt::{Extras, Format, Formatter};
use libghostty_vt::key;
use libghostty_vt::mouse;
use libghostty_vt::selection::gesture::{DragEvent, Gesture, Geometry, PressEvent, ReleaseEvent};
use libghostty_vt::search::{MatchBuffer, Search, Status as SearchStatus};
use libghostty_vt::terminal::{Point, PointCoordinate, PointSpace};
use libghostty_vt::render::{CellIterator, Colors, CursorVisualStyle, Dirty, RowIteration, RowIterator};
use libghostty_vt::screen::{CellWide, GridRef, Screen, TrackedGridRef};
use libghostty_vt::selection::Selection;
use libghostty_vt::style::{PaletteIndex, RgbColor, Style, StyleColor, Underline};
use libghostty_vt::terminal::{
    ClipboardLocation, ClipboardWriteError, CompressionActivity, CompressionMode, CompressionResult, CursorStyle, Mode, ScrollViewport,
};
use libghostty_vt::{RenderState, Terminal};
use sshl_core::ssh::ShellHandle;

use super::frame::{self, flags, Cell, Cursor, CursorShape, Frame, Rgb, Row};
use super::gnu_screen::GnuScreen;
use crate::theme::term::Theme;

/// 给远端 PTY 的 window_change 最多约 30 次/秒：拖动窗口时本地每帧都重排，远端只跟最后的尺寸。
const PTY_RESIZE_INTERVAL: Duration = Duration::from_millis(33);
/// 每轮最多解析这么多输出就回头处理按键、确认流控。
const OUTPUT_SLICE: usize = 64 * 1024;
/// 解析完的字节攒到这么多才确认给流控，闲下来（没有要等的事）时剩下的一起确认。每确认一次都要唤醒 SSH / 本机 shell
/// 那边的线程，本机 PTY 一次只读得出 1KB，原来刷屏时每 1KB 确认一次。远小于流控窗口（2MB），积压上限不变。
const ACK_BATCH: u32 = 64 * 1024;
/// 刷屏时出帧的最短间隔（约一个显示刷新周期）。
const FRAME_INTERVAL: Duration = Duration::from_millis(16);
/// 同步输出（DEC 2026）最多压住画面这么久：程序崩了 / 忘了结束时不至于一直卡在旧画面（同 Ghostty）。
const HOLD_TIMEOUT: Duration = Duration::from_secs(1);
/// 搜索回滚历史每轮最多占这么久，然后回头处理按键和输出。
const SEARCH_SLICE: Duration = Duration::from_millis(4);
/// 匹配不超过这么多时，每次刷新都重新核对选中项和「第几个」（要取整张匹配列表）；再多就只在选中、跳转时算。
const NEWEST_EXACT_MAX: usize = 20_000;
/// 断线重连时写给终端的复位序列（见 `Engine::reset_modes`），只动模式、不动屏幕内容：
/// Kitty 键盘标志清空；鼠标上报（X10 / 普通 / 按钮 / 任意移动，UTF-8 / SGR / urxvt / SGR 像素编码）、焦点事件、括号粘贴、
/// 同步输出、配色变化报告、窗口内改尺寸报告关掉；光标键、小键盘、modifyOtherKeys 回普通；左右边距、滚动区回整屏
/// （DECSTBM 会把光标移到左上角，所以用 DECSC / DECRC 包着；原点模式同理，而且 DECRC 会把它恢复回去，
/// 所以不在这里、由 `reset_modes` 直接改模式位）；插入模式关，自动换行开；字符集回 ASCII；
/// 字的样式清掉，没写完的超链接（OSC 8，SGR 0 不管它）关掉，光标显示出来、回默认样子；程序用 OSC 4 / 10 / 11 / 12 改过的颜色回到配色。
const MODE_RESET: &[u8] = b"\x1b[<255u\
\x1b[?9l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1005l\x1b[?1006l\x1b[?1015l\x1b[?1016l\
\x1b[?1004l\x1b[?2004l\x1b[?2026l\x1b[?2031l\x1b[?2048l\
\x1b[?1l\x1b>\x1b[>4;0m\
\x1b7\x1b[?69l\x1b[r\x1b8\x1b[4l\x1b[?7h\
\x1b(B\x0f\x1b[0m\x1b]8;;\x1b\\\x1b[?25h\x1b[0 q\
\x1b]104\x1b\\\x1b]110\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\";
/// 回滚历史上限，按没压缩的大小算：210 列宽的窗口约 11.6 万行。原来是 20 MB、只有 1 万行出头，脚本输出一多就翻不回第一行。
/// 用到多少才占多少；翻过去的历史闲下来就压缩（[`Compressor`]），日志这类文字压完只剩二十分之一左右。
/// 再往上加之前先跑 `bench_search_in_a_long_history`：历史越大 ⌘F 搜单个字母越慢（200 MB 刷新一次 9ms），这期间终端线程是停着的。
const SCROLLBACK_BYTES: usize = 200 * 1024 * 1024;
/// 历史变了之后隔这么久开始压缩：刷屏途中不跟着反复压。
const COMPRESS_DELAY: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GridSize {
    pub cols: u16,
    pub rows: u16,
    /// 一格的像素尺寸（设备像素），用于图片协议、尺寸报告和鼠标坐标换算。
    pub cell_width: u32,
    pub cell_height: u32,
}

pub struct KeyInput {
    pub key: key::Key,
    pub mods: key::Mods,
    pub consumed_mods: key::Mods,
    pub text: Option<String>,
    pub unshifted: char,
    pub repeat: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum MouseAction {
    Press(mouse::Button),
    Release(mouse::Button),
    Motion { pressed: Option<mouse::Button> },
}

#[derive(Clone, Copy, Debug)]
pub struct MouseInput {
    pub action: MouseAction,
    /// 相对网格左上角的设备像素坐标。
    pub x: f32,
    pub y: f32,
    pub mods: key::Mods,
}

pub enum Input {
    Output(Vec<u8>),
    Key(KeyInput),
    /// 已定稿的文字（普通键入、输入法上屏）。
    Text(String),
    Paste(String),
    Resize(GridSize),
    /// 滚动回滚历史若干行（负数向上）。
    Scroll(isize),
    Mouse(MouseInput),
    Focus(bool),
    /// 复制选区（纯文本）；没有选区时回 None。
    Copy(futures::channel::oneshot::Sender<Option<String>>),
    SelectAll,
    /// 搜索（⌘F）：在回滚历史和屏幕里找这个词（ASCII 字母不分大小写）；空串 = 关掉搜索、去掉高亮。
    Search(String),
    /// 选中下一个匹配并滚到它：`older` 往更早的（上面），否则往更新的；到头绕回。
    SearchStep { older: bool },
    /// ⌘ 点击：查那一格的 OSC 8 超链接（x、y 同 [`MouseInput`]，相对网格左上角的设备像素）；没有回 None。
    LinkAt { x: f32, y: f32, reply: futures::channel::oneshot::Sender<Option<String>> },
    /// 断线重连：之后的输入、终端应答、改尺寸、流控确认都写到新的 shell 通道。屏幕和回滚历史不动。
    Rebind(ShellHandle),
    /// 在终端里另起一行写一句灰色的提示（不经过远端）：连接断开、连接失败、正在重连——这时没有程序在收键鼠。
    /// 排在之前交来的输出后面（先把它们解析完）。
    Notice(String),
    /// 换配色（设置里选了别的、包括预览）：屏幕上和回滚历史里用默认色、色号的字一起换，真彩色的不变。
    Theme(&'static Theme),
    Shutdown,
}

/// 终端线程通知界面的事。
pub enum Event {
    /// 有新帧了（合并：界面取走之前不重复通知）。
    Frame,
    /// 程序响铃（BEL）。
    Bell,
    /// 程序要往剪贴板里写这段文字（OSC 52，见 [`clipboard_text`]）。
    Clipboard(String),
}

struct Shared {
    frame: Mutex<Arc<Frame>>,
    /// 已通知、界面还没取走帧。
    notified: AtomicBool,
}

/// 界面持有的一端。drop 时让终端线程退出。
pub struct TerminalHandle {
    tx: Sender<Input>,
    shared: Arc<Shared>,
}

impl TerminalHandle {
    pub fn send(&self, input: Input) {
        let _ = self.tx.send(input);
    }

    /// 给 SSH 输出用的发送端（在 tokio 线程上调用）。
    pub fn sender(&self) -> Sender<Input> {
        self.tx.clone()
    }

    /// 取最新帧；之后有新帧会再通知。
    pub fn take_frame(&self) -> Arc<Frame> {
        self.shared.notified.store(false, Ordering::Release);
        self.shared.frame.lock().unwrap().clone()
    }
}

impl Drop for TerminalHandle {
    fn drop(&mut self) {
        let _ = self.tx.send(Input::Shutdown);
    }
}

/// 起一个终端线程。`notify` 在终端线程上调用，负责把事件转回界面线程。
pub fn spawn(
    size: GridSize,
    shell: ShellHandle,
    theme: &'static Theme,
    notify: impl Fn(Event) + Send + 'static,
) -> TerminalHandle {
    let (tx, rx) = mpsc::channel();
    let shared = Arc::new(Shared { frame: Mutex::new(Arc::new(Frame::default())), notified: AtomicBool::new(false) });
    let thread_shared = shared.clone();
    std::thread::Builder::new()
        .name("terminal".into())
        .spawn(move || {
            let notify: Box<dyn Fn(Event) + Send> = Box::new(notify);
            match Engine::new(size, shell, theme, thread_shared, notify) {
                Ok(mut engine) => engine.run(rx),
                Err(error) => tracing::error!("terminal engine failed to start: {error}"),
            }
        })
        .expect("spawn terminal thread");
    TerminalHandle { tx, shared }
}

fn rgb(c: RgbColor) -> Rgb {
    Rgb { r: c.r, g: c.g, b: c.b }
}

fn ghostty(c: Rgb) -> RgbColor {
    RgbColor { r: c.r, g: c.g, b: c.b }
}

/// 配色交给 libghostty：改的是默认前景 / 背景 / 光标色和调色板前 16 色，程序用 OSC 10 / 11 / 12 / 4 改过的照样留着。
/// 格子里记的是「默认色 / 第几号色」，画的时候才查颜色；libghostty 改完把整屏标脏，下一帧所有行按新颜色重建，
/// 回滚历史滚出来时也是新颜色。真彩色记的是颜色本身，不受影响。
fn apply_theme(term: &mut Terminal<'static, 'static>, theme: &Theme) -> libghostty_vt::error::Result<()> {
    term.set_default_fg_color(Some(ghostty(theme.foreground)))?;
    term.set_default_bg_color(Some(ghostty(theme.background)))?;
    term.set_default_cursor_color(Some(ghostty(theme.cursor)))?;
    let mut palette = term.default_color_palette()?;
    for (i, color) in theme.ansi.iter().enumerate() {
        palette.set(PaletteIndex(i as _), ghostty(*color));
    }
    term.set_default_color_palette(Some(palette))?;
    Ok(())
}

/// 进行中的搜索。libghostty 自己跟着屏幕变化、换屏、改尺寸更新结果，这里只负责分片推进和取结果。
struct SearchDriver {
    search: Search<'static, 'static>,
    storage: MatchBuffer,
    /// 换了搜索词、还没选中任何一个：一有结果就选中最新的那个（同浏览器的查找）。
    autoselect: bool,
    /// 当前选中的匹配：它第一格的位置（整个屏幕含回滚历史里的行、列）。选中由我们自己记，不用 libghostty 的
    /// select_next / select_prev——它的列表顺序在屏幕跨内部页时是乱的（见 `frame::newest_first_segments`），而且只能一步步走。
    selected: Option<(u32, u16)>,
    /// 钉在 `selected` 那一格上、跟着它走的锚（libghostty 的 tracked grid ref）。回滚历史到了上限时最早的一页整页丢掉，
    /// 整个屏幕的行号都往前挪几百行，`selected` 每次用之前按它对回去（`follow_anchor`）；不然选中项会跳到更新的匹配上。
    anchor: Option<TrackedGridRef>,
    /// 它是从新到旧第几个。
    rank: Option<usize>,
    /// 上次刷新时在哪块屏上搜（主屏 / 备用屏）。
    screen: Screen,
}

/// 选中项怎么动。
#[derive(Clone, Copy, PartialEq)]
enum Select {
    /// 不动，只核对位置和编号（内容变了、改了尺寸之后）。
    Keep,
    /// 最新的那个。
    Newest,
    /// 往更早 / 更新的走一个，到头绕回。
    Step { older: bool },
}

struct Engine {
    /// 写在 term 前面：先于终端释放。
    search: Option<SearchDriver>,
    term: Terminal<'static, 'static>,
    /// 整理帧的那部分。同步输出开始时 libghostty 的回调要在 vt_write 中途拼帧，所以单独拿出来共用。
    painter: Rc<RefCell<Painter>>,
    key_encoder: key::Encoder<'static>,
    key_event: key::Event<'static>,
    mouse_encoder: mouse::Encoder<'static>,
    mouse_event: mouse::Event<'static>,
    selection: SelectionGesture,
    shell: Arc<Mutex<ShellHandle>>,
    notify: Rc<dyn Fn(Event) + Send>,
    size: GridSize,
    /// 解析完、还没确认给 SSH 流控的字节数。
    unacked: u32,
    pty_size: (u16, u16),
    pty_sent_at: Option<Instant>,
    pty_pending: bool,
    buf: Vec<u8>,
    focused: bool,
    cursor_style: CursorPolicy,
    gnu_screen: GnuScreen,
}

/// 什么时候压缩回滚历史。libghostty 只管压，时机由我们定：历史变了就约在 [`COMPRESS_DELAY`] 之后，到点时没有积压的输出就一小步一小步地压
/// （每步不到 1ms，步与步之间照常处理按键）。约好的时刻不随新输出往后推，不然 `tail -f` 这种一直有输出的永远轮不到。
/// 压过的内容再翻到、搜到时 libghostty 自己解开。
#[derive(Default)]
struct Compressor {
    /// 约这一轮时的活动标记：压完后标记还是它，就没有新东西要压。
    seen: Option<CompressionActivity>,
    due: Option<Instant>,
}

impl Compressor {
    fn schedule(&mut self, term: &Terminal<'static, 'static>, now: Instant) {
        if self.due.is_some() {
            return;
        }
        let Ok(activity) = term.compression_activity() else { return };
        if self.seen != Some(activity) {
            self.seen = Some(activity);
            self.due = Some(now + COMPRESS_DELAY);
        }
    }

    /// 到点了就压一小步；还有没压完的，下一步马上接着来。
    fn step(&mut self, term: &mut Terminal<'static, 'static>, now: Instant) {
        if self.due.is_none_or(|due| now < due) {
            return;
        }
        self.due = match term.compress(CompressionMode::Incremental) {
            Ok(CompressionResult::Pending) => Some(now),
            Ok(_) => None,
            Err(error) => {
                tracing::warn!("terminal scrollback compression: {error}");
                None
            }
        };
    }
}

/// 把终端整理成 [`Frame`] 交给界面。
///
/// 同步输出（DEC 2026，Claude Code / Ink、neovim 等重画前后各发一次）：程序开始一段「hold」时，
/// 终端里正好是它想留在屏幕上的那一帧——就在 libghostty 的回调里（vt_write 中途，hold 之后的字节还没解析）
/// 把它拼好；hold 期间界面一直显示这一帧，hold 结束再按最新的出帧。不这样做的话清屏、逐行重写的中间状态
/// 会被画出来，整块界面闪。结束一段马上开始下一段时，中间那个完整的帧也是在回调里留下的，不会丢。
struct Painter {
    render: RenderState<'static>,
    row_it: RowIterator<'static>,
    cell_it: CellIterator<'static>,
    rows: Vec<Arc<Row>>,
    text: String,
    /// 拼一行时解析过的样式（`build_row`）。
    styles: StyleCache,
    /// 最近拼好的帧；`unsent` = 界面还没拿到。
    built: Arc<Frame>,
    unsent: bool,
    /// 当前 hold 开始的时刻；None = 没有 hold。
    held_since: Option<Instant>,
    /// 搜索状态（终端线程每轮算好放这儿），拼帧时带上。
    search: Option<Arc<frame::SearchInfo>>,
    /// 当前配色：选区的颜色从这里取（默认色和调色板在 libghostty 那边）。
    theme: &'static Theme,
    shared: Arc<Shared>,
    notify: Rc<dyn Fn(Event) + Send>,
}

/// 光标样式（DECSCUSR，`CSI Ps SP q`）的两条规矩，libghostty 自己不管：
///
/// 1. 闪不闪只听 DECSCUSR：0 回到默认（闪），1 / 3 / 5 闪，2 / 4 / 6 不闪。DEC 12 不认：vim / htop / less 退出时发的 cnorm
///    （xterm terminfo 是 `\e[?12l\e[?25h`）会用它关掉闪烁，之后光标就一直不闪了。libghostty 里两者是同一个模式位，
///    所以自己记下 DECSCUSR，每片输出之后把模式位设回去。
/// 2. 在备用屏里设的样式只在备用屏里算，离开备用屏时恢复成主屏上的（[`CursorPolicy::feed`] 报出位置，`write_output` 在那里补一句）：
///    nvim 退出前按 xterm-256color 的 terminfo（Se=`\e[2 q`）发「不闪的方块」，然后才离开备用屏，不恢复的话之后 shell 里光标一直不闪
///    （用户 2026-11-23 报过；Ghostty 的 terminfo 里 Se 是 `\e[0 q`，它那里没这个问题。服务器上的 terminfo 我们改不了，所以在这边处理）。
///
/// 软复位（DECSTR，`CSI ! p`）在 libghostty 里也把光标样式回到默认，这里当作 DECSCUSR 0 记下（GNU screen 的 is2 就以它打头）。
/// 状态跨输出切片保留，序列被切成两片也认得出。
#[derive(Default)]
struct CursorPolicy {
    scan: Scan,
    /// 正在收的那个 CSI 参数。
    param: u16,
    /// DEC 私有模式（`CSI ? Pm h/l`）里已经收完的参数中有备用屏（47 / 1047 / 1049）。
    alt_param: bool,
    /// 当前的 DECSCUSR 要的闪不闪；None = 没设过或 Ps 0，用默认（闪）。
    requested: Option<bool>,
    /// 主屏上最后一次 DECSCUSR 的 Ps（0 = 默认）：离开备用屏时恢复成它。
    main: u16,
    alternate: bool,
    /// 这次在备用屏里设过光标样式。
    changed_on_alternate: bool,
}

#[derive(Default, Clone, Copy)]
enum Scan {
    #[default]
    Ground,
    Esc,
    Csi,
    CsiSpace,
    /// `CSI !` 之后（DECSTR）。
    CsiBang,
    /// `CSI ?` 之后（DEC 私有模式）。
    CsiPrivate,
}

impl CursorPolicy {
    /// 看一片输出。返回要补的恢复：（在这片里的位置，主屏上的 Ps）——离开备用屏、而备用屏里改过光标样式时，
    /// 在离开的那个序列后面补一句 `CSI Ps SP q`，形状和闪不闪都回到主屏上的。
    fn feed(&mut self, bytes: &[u8]) -> Vec<(usize, u16)> {
        let mut restores = Vec::new();
        let mut at = 0;
        while at < bytes.len() {
            // 序列外面的字只有 ESC 有用：直接跳到下一个 ESC（刷屏时大部分是字）
            if matches!(self.scan, Scan::Ground) {
                match memchr::memchr(0x1b, &bytes[at..]) {
                    Some(skip) => at += skip,
                    None => break,
                }
            }
            let byte = bytes[at];
            self.scan = match (self.scan, byte) {
                (_, 0x1b) => Scan::Esc,
                (Scan::Esc, b'[') => {
                    self.param = 0;
                    Scan::Csi
                }
                // RIS（`reset`）：回到默认的光标、回到主屏
                (Scan::Esc, b'c') => {
                    *self = Self::default();
                    Scan::Ground
                }
                (Scan::Csi, b'?') => {
                    self.alt_param = false;
                    Scan::CsiPrivate
                }
                (Scan::Csi | Scan::CsiPrivate, b'0'..=b'9') => {
                    self.param = self.param.saturating_mul(10).saturating_add(u16::from(byte - b'0'));
                    self.scan
                }
                (Scan::CsiPrivate, b';') => {
                    self.alt_param |= is_alternate_screen(self.param);
                    self.param = 0;
                    Scan::CsiPrivate
                }
                (Scan::CsiPrivate, b'h' | b'l') => {
                    if self.alt_param || is_alternate_screen(self.param) {
                        if byte == b'h' {
                            self.enter_alternate();
                        } else if let Some(main) = self.leave_alternate() {
                            restores.push((at + 1, main));
                        }
                    }
                    Scan::Ground
                }
                (Scan::Csi, b' ') => Scan::CsiSpace,
                (Scan::CsiSpace, b'q') => {
                    self.set_style(self.param);
                    Scan::Ground
                }
                (Scan::Csi, b'!') => Scan::CsiBang,
                (Scan::CsiBang, b'p') => {
                    self.set_style(0);
                    Scan::Ground
                }
                _ => Scan::Ground,
            };
            at += 1;
        }
        restores
    }

    fn set_style(&mut self, ps: u16) {
        let requested = match ps {
            0 => None,
            1 | 3 | 5 => Some(true),
            2 | 4 | 6 => Some(false),
            _ => return,
        };
        self.requested = requested;
        if self.alternate {
            self.changed_on_alternate = true;
        } else {
            self.main = ps;
        }
    }

    fn enter_alternate(&mut self) {
        if !self.alternate {
            self.alternate = true;
            self.changed_on_alternate = false;
        }
    }

    /// 离开备用屏；备用屏里改过光标样式的话返回主屏上的 Ps（要补发它）。
    fn leave_alternate(&mut self) -> Option<u16> {
        if !std::mem::take(&mut self.alternate) || !std::mem::take(&mut self.changed_on_alternate) {
            return None;
        }
        self.set_style(self.main);
        Some(self.main)
    }

    fn blinking(&self) -> bool {
        self.requested.unwrap_or(true)
    }
}

fn is_alternate_screen(mode: u16) -> bool {
    matches!(mode, 47 | 1047 | 1049)
}

/// 程序要写进剪贴板的文字：系统剪贴板（OSC 52 的 `c`）或选区（`s`，macOS 没有单独的选区剪贴板，同样写系统剪贴板），
/// 取第一份纯文字（`text/plain`，UTF-8）。primary、图片这类、清空剪贴板的请求不理。
fn clipboard_text<'a>(location: ClipboardLocation, contents: impl Iterator<Item = (&'a [u8], &'a [u8])>) -> Option<String> {
    if location == ClipboardLocation::Primary {
        return None;
    }
    contents
        .filter(|(mime, _)| mime.len() >= 10 && mime[..10].eq_ignore_ascii_case(b"text/plain"))
        .find_map(|(_, data)| std::str::from_utf8(data).ok().map(str::to_string))
}

impl Engine {
    fn new(
        size: GridSize,
        shell: ShellHandle,
        theme: &'static Theme,
        shared: Arc<Shared>,
        notify: Box<dyn Fn(Event) + Send>,
    ) -> libghostty_vt::error::Result<Self> {
        let mut term = Terminal::new(size.cols.max(1), size.rows.max(1))?;
        term.resize(size.cols.max(1), size.rows.max(1), size.cell_width, size.cell_height)?;
        term.set_scrollback_max_bytes(Some(SCROLLBACK_BYTES))?;
        apply_theme(&mut term, theme)?;
        // 默认光标：闪烁竖线。程序发 DECSCUSR 0（nvim 退出时）就回到这里。
        term.set_default_cursor_style(Some(CursorStyle::Bar))?;
        term.set_default_cursor_blink(Some(true))?;
        // 终端应答（光标位置报告等）也走可替换的那条通道：断线重连后写到新连接
        let shell = Arc::new(Mutex::new(shell));
        let reply = shell.clone();
        term.on_pty_write(move |_, data| reply.lock().unwrap().write(data.to_vec()))?;

        let notify: Rc<dyn Fn(Event) + Send> = Rc::from(notify);
        // 程序往剪贴板写（OSC 52：远程的 vim / tmux / Mistral Vibe 复制时都这么做）：同 Ghostty 默认的 clipboard-write = allow，
        // 写进系统剪贴板。不接的话 libghostty 直接丢掉，在这些程序里复制什么都进不了剪贴板。
        // 读剪贴板（OSC 52 `?`）不接：远程的程序读不到这台机器的剪贴板（Ghostty 默认也要先问）。
        let clipboard = notify.clone();
        term.on_clipboard_write(move |_, write| {
            let text = clipboard_text(write.location(), write.contents().map(|content| (content.mime, content.data)));
            match text {
                Some(text) => {
                    clipboard(Event::Clipboard(text));
                    write.reply(Ok(()), false);
                }
                None => write.reply(Err(ClipboardWriteError::Unsupported), false),
            }
        })?;
        let painter = Rc::new(RefCell::new(Painter {
            render: RenderState::new()?,
            row_it: RowIterator::new()?,
            cell_it: CellIterator::new()?,
            rows: Vec::new(),
            text: String::with_capacity(8),
            styles: StyleCache::default(),
            built: Arc::new(Frame::default()),
            unsent: false,
            held_since: None,
            search: None,
            theme,
            shared,
            notify: notify.clone(),
        }));
        let hold = painter.clone();
        term.on_render_hold(move |term, held| {
            // 回调在 vt_write / resize / reset 里面跑：那时不会有别处借着 painter，借不到就当没 hold（照常出帧）
            let Ok(mut painter) = hold.try_borrow_mut() else { return };
            if held {
                if let Err(error) = painter.build(term) {
                    tracing::warn!("terminal frame failed: {error}");
                }
                painter.held_since = Some(Instant::now());
            } else {
                painter.held_since = None;
            }
        })?;

        Ok(Self {
            search: None,
            term,
            painter,
            key_encoder: key::Encoder::new()?,
            key_event: key::Event::new()?,
            mouse_encoder: mouse::Encoder::new()?,
            mouse_event: mouse::Event::new()?,
            selection: SelectionGesture::new()?,
            shell,
            notify,
            size,
            unacked: 0,
            pty_size: (size.cols, size.rows),
            pty_sent_at: None,
            pty_pending: false,
            buf: Vec::with_capacity(64),
            focused: true,
            cursor_style: CursorPolicy::default(),
            gnu_screen: GnuScreen::default(),
        })
    }

    /// 远端输出交给 libghostty 解析：GNU screen 的进出备用屏先去掉（[`GnuScreen`]）；光标样式按 [`CursorPolicy`] 改回来
    /// （不认 DEC 12；离开备用屏时恢复成主屏上的）。
    fn write_output(&mut self, bytes: &[u8]) {
        let bytes = self.gnu_screen.filter(bytes);
        let mut start = 0;
        for (end, main) in self.cursor_style.feed(&bytes[..]) {
            self.term.vt_write(&bytes[start..end]);
            self.term.vt_write(format!("\x1b[{main} q").as_bytes());
            start = end;
        }
        self.term.vt_write(&bytes[start..]);
        let _ = self.term.set_mode(Mode::CURSOR_BLINKING, self.cursor_style.blinking());
    }

    fn run(&mut self, rx: Receiver<Input>) {
        // 还没解析的 SSH 输出（最多一个流控窗口，2MB）
        let mut backlog: VecDeque<Vec<u8>> = VecDeque::new();
        let mut offset = 0usize;
        let mut dirty = false;
        // 回滚历史还没搜完：不阻塞等消息，每轮接着搜一片
        let mut searching = false;
        // 画面变了、搜索结果还没跟上；下次最早什么时候再刷新搜索（按上次的耗时节流）
        let mut search_stale = false;
        let mut search_next = Instant::now();
        let mut compressor = Compressor::default();
        let mut bell = false;
        let mut last_frame = Instant::now() - FRAME_INTERVAL;
        loop {
            // 有积压就不阻塞；否则等消息。有待发的 PTY 尺寸、或画面改了但还没到出帧时刻时，最多等到那一刻
            let search_due = (self.search.is_some() && (searching || search_stale)).then_some(search_next);
            let wait = if backlog.is_empty() {
                // hold 期间画面改了也不出帧（只等 hold 结束或超时）；hold 开始时留下的那一帧照常按时交出去
                let (unsent, held_since) = {
                    let painter = self.painter.borrow();
                    (painter.unsent, painter.held_since)
                };
                let frame_due = (unsent || (dirty && held_since.is_none())).then(|| last_frame + FRAME_INTERVAL);
                let hold_due = held_since.map(|since| since + HOLD_TIMEOUT);
                let due = earliest(earliest(earliest(self.pty_deadline(), frame_due), hold_due), search_due);
                if due.is_none() {
                    // 除了压缩历史没有别的事要等了：攒着的确认先发掉
                    self.flush_ack();
                }
                earliest(due, compressor.due)
                    .map(|deadline| deadline.saturating_duration_since(Instant::now()))
            } else {
                Some(Duration::ZERO)
            };
            let first = match wait {
                Some(timeout) => match rx.recv_timeout(timeout) {
                    Ok(input) => Some(input),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                },
                None => match rx.recv() {
                    Ok(input) => Some(input),
                    Err(_) => return,
                },
            };
            // 按键、改尺寸等控制消息立刻处理（刷屏时 ^C 不排在积压的输出后面），输出进积压
            // 这一轮终端有没有变（按键、改尺寸、新输出）：搜索结果要跟着刷新
            let mut touched = false;
            for input in first.into_iter().chain(std::iter::from_fn(|| rx.try_recv().ok())) {
                match input {
                    Input::Shutdown => return,
                    Input::Output(bytes) => backlog.push_back(bytes),
                    // 旧连接剩下还没解析的输出先解析完（里面可能还在开模式），再换通道、复位模式 / 写提示
                    ordered @ (Input::Rebind(_) | Input::Notice(_)) => {
                        for (i, bytes) in backlog.drain(..).enumerate() {
                            self.write_output(&bytes[if i == 0 { offset } else { 0 }..]);
                        }
                        offset = 0;
                        self.handle(ordered);
                        dirty = true;
                        touched = true;
                    }
                    // 只读查询不改画面，不为它出帧
                    query @ (Input::Copy(_) | Input::LinkAt { .. }) => self.handle(query),
                    other => {
                        self.handle(other);
                        dirty = true;
                        touched = true;
                    }
                }
            }
            // 解析一片输出，攒够了就确认给流控
            let mut budget = OUTPUT_SLICE;
            while budget > 0 {
                let Some(front) = backlog.front() else { break };
                let take = (front.len() - offset).min(budget);
                let piece = &front[offset..offset + take];
                if piece.contains(&0x07) {
                    bell = true;
                }
                self.write_output(piece);
                self.unacked = self.unacked.saturating_add(take as u32);
                budget -= take;
                offset += take;
                if offset == front.len() {
                    backlog.pop_front();
                    offset = 0;
                }
                dirty = true;
                touched = true;
            }
            if self.unacked >= ACK_BATCH {
                self.flush_ack();
            }
            self.flush_pty_size();
            if self.search.is_none() {
                searching = false;
                search_stale = false;
            } else {
                search_stale |= touched;
                if (searching || search_stale) && Instant::now() >= search_next {
                    let started = Instant::now();
                    let (changed, pending) = self.refresh_search();
                    dirty |= changed;
                    searching = pending;
                    search_stale = false;
                    // 节流：搜索最多占这个线程约两成时间。平时一次几十微秒，等于不限；匹配几十万个时一次要几毫秒，
                    // 刷屏中每帧都刷新会拖慢解析和按键，高亮晚一点跟上没关系
                    search_next = Instant::now() + started.elapsed() * 4;
                }
            }
            // 出帧：两帧至少隔 FRAME_INTERVAL（屏幕刷新一次）。原来积压一清空就立刻出帧，刷屏时数据一小块一小块地到、
            // 每块都清空积压，一秒出上千帧（屏幕只显示 60 帧），多出来的都白算。打字时两次按键间隔远大于它，回显照样立刻出帧
            self.expire_hold(Instant::now());
            let (unsent, held) = {
                let painter = self.painter.borrow();
                (painter.unsent, painter.held_since.is_some())
            };
            if ((dirty && !held) || unsent) && last_frame.elapsed() >= FRAME_INTERVAL {
                if let Err(error) = self.paint() {
                    tracing::warn!("terminal frame failed: {error}");
                }
                last_frame = Instant::now();
                // hold 里的改动留到 hold 结束 / 超时再画
                if !held {
                    dirty = false;
                }
            }
            // 开着搜索时不压：搜索要读整个历史，刚压好又得解开
            if self.search.is_none() {
                compressor.schedule(&self.term, Instant::now());
                if backlog.is_empty() {
                    compressor.step(&mut self.term, Instant::now());
                }
            } else {
                compressor.due = None;
                compressor.seen = None;
            }
            if bell {
                bell = false;
                (self.notify)(Event::Bell);
            }
        }
    }

    fn flush_ack(&mut self) {
        if self.unacked > 0 {
            self.shell.lock().unwrap().ack(std::mem::take(&mut self.unacked));
        }
    }

    fn handle(&mut self, input: Input) {
        match input {
            Input::Output(_) | Input::Shutdown => unreachable!("handled in run"),
            Input::Key(key) => {
                self.clear_selection();
                self.key(key)
            }
            Input::Text(text) => {
                self.clear_selection();
                self.scroll_to_bottom();
                self.shell.lock().unwrap().write(text.into_bytes());
            }
            Input::Paste(text) => self.paste(text),
            Input::Resize(size) => self.resize(size),
            Input::Scroll(lines) => self.term.scroll_viewport(ScrollViewport::Delta(lines)),
            Input::Mouse(input) => self.mouse(input),
            Input::Focus(focused) => self.focus(focused),
            Input::Copy(reply) => {
                let _ = reply.send(self.selection_text());
            }
            Input::Search(needle) => self.set_search(&needle),
            Input::SearchStep { older } => self.search_step(older),
            Input::LinkAt { x, y, reply } => {
                let _ = reply.send(self.hyperlink_at(x, y));
            }
            Input::Rebind(shell) => {
                *self.shell.lock().unwrap() = shell;
                // 旧通道没确认完的字节不能记到新通道头上
                self.unacked = 0;
                self.gnu_screen.reset();
                self.reset_modes();
                // 新 shell 接手：断开后可能正翻在回滚历史里（按 Enter 重连不往通道里发字，视口不会自己回来），回到底部看新的提示符
                self.scroll_to_bottom();
            }
            Input::Notice(text) => {
                // 程序已经没了：旧连接留下的半截序列不算数，它没结束的同步输出、停着的备用屏收掉，提示才看得见、滚轮才翻得动
                self.gnu_screen.reset();
                self.end_hold();
                self.leave_alternate_screen();
                self.write_output(&notice_line(&text));
            }
            Input::Theme(theme) => {
                if let Err(error) = apply_theme(&mut self.term, theme) {
                    tracing::warn!("terminal theme failed: {error}");
                }
                self.painter.borrow_mut().theme = theme;
            }
            Input::SelectAll => {
                if let Ok(Some(all)) = self.term.select_all() {
                    let _ = self.term.set_selection(Some(&all));
                    self.selection.ends = track_ends(&self.term, &all);
                }
            }
        }
    }

    /// 断线重连后接手的是一个新 shell：把断线时正跑着的程序（Codex、vim、htop）开着没关的模式都复位，
    /// 屏幕上的字和回滚历史不动。不复位的话鼠标一动、方向键一按，新 shell 收到的是鼠标上报、Kitty 键盘协议的序列，
    /// 原样显示成 `35;97;12M`、`1:1A` 这样的乱码；光标也可能还藏着，新 shell 的输出还可能画在备用屏上。
    fn reset_modes(&mut self) {
        self.leave_alternate_screen();
        self.write_output(MODE_RESET);
        // 用序列关原点模式会把光标移到左上角（新连接的输出就从屏幕顶上盖过去了），直接改模式位
        let _ = self.term.set_mode(Mode::ORIGIN, false);
        self.end_hold();
    }

    /// 程序没了（断开、原地重连）还停在备用屏上（vim、less、htop、tmux）：把备用屏上最后的画面原样（字、颜色样式、超链接）
    /// 搬到主屏上，再离开备用屏。画面成了主屏上的普通内容，留在原处，往上滚就进回滚历史；滚轮、⌘F 翻得到之前的输出，
    /// 提示和重连后的提示符接在它下面。光离开备用屏的话画面一下子回到进 vim 之前；停在备用屏上又不行：
    /// 备用屏没有回滚历史，滚轮在那儿换成方向键、发给已经关掉的通道。
    /// 写断开的提示前（`Input::Notice`）和重连复位模式时（`reset_modes`）都走这里；先断开再重连的，第二次已经在主屏上，什么都不做。
    fn leave_alternate_screen(&mut self) {
        if !self.term.active_screen().is_ok_and(|screen| screen == Screen::Alternate) {
            return;
        }
        let picture = self.alternate_picture();
        // Kitty 键盘标志主屏、备用屏各一份：先清掉备用屏的（主屏的由 MODE_RESET 清）。经 write_output 离开：
        // 程序在备用屏里改过的光标样式由 CursorPolicy 换回主屏上的
        self.write_output(b"\x1b[<255u\x1b[?1049l");
        if picture.is_empty() {
            return;
        }
        let rows = self.term.rows().unwrap_or(1);
        // 光标回到了进备用屏时的地方，程序的输出本来就接在那儿（光标前面已经有字就从下一行起）；
        // 也不盖住主屏上的字（程序没存光标、离开时回到了左上角也一样）
        let cursor_row = self.term.cursor_y().unwrap_or(0);
        let mid_row = self.term.cursor_x().unwrap_or(0) > 0 || self.term.is_cursor_pending_wrap().unwrap_or(false);
        let after_text = self.last_text_row().map_or(0, |row| row + 1);
        let start = (cursor_row + u16::from(mid_row)).max(after_text).min(rows);
        // 写字的方式回到默认：程序留下的滚动区、左右边距、原点模式会让换行不往回滚历史里滚，画线字符集会把字母换成框线
        let mut out = b"\x1b[0m\x1b(B\x0f\x1b[4l\x1b[?6l\x1b[?69l\x1b[r".to_vec();
        // 主屏往上滚 start 行（这些行进回滚历史），画面的第一行就落在屏幕顶上，同它在备用屏上的位置；下面原来空着的擦干净
        out.extend_from_slice(format!("\x1b[{rows};1H").as_bytes());
        out.resize(out.len() + usize::from(start), b'\n');
        out.extend_from_slice(b"\x1b[H\x1b[J");
        out.extend_from_slice(&picture);
        self.term.vt_write(&out);
    }

    /// 备用屏上的画面（VT：每一行的字、颜色样式、超链接；色号照旧写色号，之后换配色还跟着变）。末尾的空行不要，
    /// 什么都没有时是空的。
    fn alternate_picture(&self) -> Vec<u8> {
        let format = || -> libghostty_vt::error::Result<Vec<u8>> {
            let mut formatter = Formatter::new(&self.term)?;
            formatter.set_format(Format::Vt)?.set_extras(Extras::NONE)?;
            Ok(formatter.format_alloc(None)?.to_vec())
        };
        format().unwrap_or_else(|error| {
            tracing::warn!("alternate screen picture failed: {error}");
            Vec::new()
        })
    }

    /// 屏幕上（不含回滚历史）最后一行有字的是第几行。
    fn last_text_row(&self) -> Option<u16> {
        let cols = self.term.cols().ok()?;
        let rows = self.term.rows().ok()?;
        (0..rows).rev().find(|&y| {
            (0..cols).any(|x| {
                let cell = self.term.grid_ref(Point::Active(PointCoordinate { x, y: u32::from(y) })).and_then(|at| at.cell());
                cell.and_then(|cell| cell.has_text()).unwrap_or(false)
            })
        })
    }

    /// 结束同步输出的 hold，回到正常出帧。
    fn end_hold(&mut self) {
        if self.painter.borrow().held_since.is_some() {
            let _ = self.term.set_mode(Mode::SYNC_OUTPUT, false);
            self.painter.borrow_mut().held_since = None;
        }
    }

    fn scroll_to_bottom(&mut self) {
        if !self.term.viewport_active().unwrap_or(true) {
            self.term.scroll_viewport(ScrollViewport::Bottom);
        }
    }

    fn key(&mut self, input: KeyInput) {
        self.key_event
            .set_action(if input.repeat { key::Action::Repeat } else { key::Action::Press })
            .set_key(input.key)
            .set_mods(input.mods)
            .set_consumed_mods(input.consumed_mods)
            .set_unshifted_codepoint(input.unshifted)
            .set_utf8(input.text);
        self.buf.clear();
        let encoded = self
            .key_encoder
            .set_options_from_terminal(&self.term)
            .encode_to_vec(&self.key_event, &mut self.buf);
        if let Err(error) = encoded {
            tracing::warn!("key encode failed: {error}");
            return;
        }
        if !self.buf.is_empty() {
            self.scroll_to_bottom();
            self.shell.lock().unwrap().write(std::mem::take(&mut self.buf));
        }
    }

    fn paste(&mut self, text: String) {
        let bracketed = self.term.mode(Mode::BRACKETED_PASTE).unwrap_or(false);
        if let Some(out) = encode_paste(text, bracketed) {
            self.scroll_to_bottom();
            self.shell.lock().unwrap().write(out);
        }
    }

    fn resize(&mut self, size: GridSize) {
        if size == self.size || size.cols == 0 || size.rows == 0 {
            return;
        }
        self.size = size;
        if let Err(error) = self.term.resize(size.cols, size.rows, size.cell_width, size.cell_height) {
            tracing::warn!("terminal resize failed: {error}");
        }
        if (size.cols, size.rows) != self.pty_size {
            self.pty_size = (size.cols, size.rows);
            self.pty_pending = true;
        }
    }

    fn pty_deadline(&self) -> Option<Instant> {
        if !self.pty_pending {
            return None;
        }
        Some(self.pty_sent_at.map_or_else(Instant::now, |at| at + PTY_RESIZE_INTERVAL))
    }

    fn flush_pty_size(&mut self) {
        let Some(deadline) = self.pty_deadline() else { return };
        if Instant::now() < deadline {
            return;
        }
        self.pty_pending = false;
        self.pty_sent_at = Some(Instant::now());
        self.shell.lock().unwrap().resize(u32::from(self.pty_size.0), u32::from(self.pty_size.1));
    }

    fn mouse(&mut self, input: MouseInput) {
        // 程序开了鼠标上报且没按 Shift：交给程序；否则左键做本地选区
        let reporting = self.term.is_mouse_tracking().unwrap_or(false) && !input.mods.contains(key::Mods::SHIFT);
        if !reporting {
            if let Err(error) = self.select(input) {
                tracing::debug!("selection: {error}");
            }
            return;
        }
        let pressed = match input.action {
            MouseAction::Press(_) => true,
            MouseAction::Motion { pressed } => pressed.is_some(),
            MouseAction::Release(_) => false,
        };
        let size = mouse::EncoderSize {
            screen_width: u32::from(self.size.cols) * self.size.cell_width,
            screen_height: u32::from(self.size.rows) * self.size.cell_height,
            cell_width: self.size.cell_width.max(1),
            cell_height: self.size.cell_height.max(1),
            padding_top: 0,
            padding_bottom: 0,
            padding_left: 0,
            padding_right: 0,
        };
        let (action, button) = match input.action {
            MouseAction::Press(button) => (mouse::Action::Press, Some(button)),
            MouseAction::Release(button) => (mouse::Action::Release, Some(button)),
            MouseAction::Motion { pressed } => (mouse::Action::Motion, pressed),
        };
        self.mouse_event
            .set_action(action)
            .set_button(button)
            .set_mods(input.mods)
            .set_position(mouse::Position { x: input.x, y: input.y });
        self.buf.clear();
        let encoder = self.mouse_encoder.set_options_from_terminal(&self.term);
        let encoded = encoder
            .set_size(size)
            .map(|encoder| encoder.set_any_button_pressed(pressed).set_track_last_cell(true))
            .and_then(|encoder| encoder.encode_to_vec(&self.mouse_event, &mut self.buf));
        if let Err(error) = encoded {
            tracing::warn!("mouse encode failed: {error}");
            return;
        }
        if !self.buf.is_empty() {
            self.shell.lock().unwrap().write(std::mem::take(&mut self.buf));
        }
    }

    fn viewport_point(&self, x: f32, y: f32) -> Point {
        let cols = u32::from(self.size.cols.max(1));
        let rows = u32::from(self.size.rows.max(1));
        let col = (x.max(0.0) / self.size.cell_width.max(1) as f32) as u32;
        let row = (y.max(0.0) / self.size.cell_height.max(1) as f32) as u32;
        Point::Viewport(PointCoordinate { x: col.min(cols - 1) as u16, y: row.min(rows - 1) })
    }

    fn select(&mut self, input: MouseInput) -> libghostty_vt::error::Result<()> {
        let point = self.viewport_point(input.x, input.y);
        let g = &mut self.selection;
        match input.action {
            MouseAction::Press(mouse::Button::Left) => {
                let grid_ref = self.term.grid_ref(point)?;
                let selection = g
                    .press
                    .set_repeat_distance(f64::from(self.size.cell_width))?
                    .set_time(g.start.elapsed())?
                    .set_position(f64::from(input.x), f64::from(input.y))?
                    .apply(&mut g.gesture, &self.term, grid_ref)?;
                g.pressed = true;
                self.term.set_selection(selection.as_ref())?;
                g.ends = selection.as_ref().and_then(|selection| track_ends(&self.term, selection));
            }
            MouseAction::Motion { pressed: Some(mouse::Button::Left) } if g.pressed => {
                let grid_ref = self.term.grid_ref(point)?;
                let geometry = Geometry {
                    columns: u32::from(self.size.cols.max(1)),
                    cell_width: self.size.cell_width.max(1),
                    padding_left: 0,
                    screen_height: (u32::from(self.size.rows) * self.size.cell_height).max(1),
                };
                // ⌥ 拖动是矩形选择（同 Ghostty / iTerm2）
                let rectangle = input.mods.contains(key::Mods::ALT);
                let selection = g
                    .drag
                    .set_rectangle(rectangle)?
                    .set_position(f64::from(input.x), f64::from(input.y))?
                    .apply(&mut g.gesture, &self.term, grid_ref, geometry)?;
                self.term.set_selection(selection.as_ref())?;
                g.ends = selection.as_ref().and_then(|selection| track_ends(&self.term, selection));
            }
            MouseAction::Release(mouse::Button::Left) if g.pressed => {
                g.pressed = false;
                let grid_ref = self.term.grid_ref(point).ok();
                g.release.apply(&mut g.gesture, &self.term, grid_ref)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// 那一格的 OSC 8 超链接（程序用 `ESC ] 8 ;; 网址 ST 文字 ESC ] 8 ;; ST` 写的，文字不一定是网址本身）。
    fn hyperlink_at(&self, x: f32, y: f32) -> Option<String> {
        let grid_ref = self.term.grid_ref(self.viewport_point(x, y)).ok()?;
        let mut buf = vec![0u8; 256];
        let len = match grid_ref.hyperlink_uri(&mut buf) {
            Ok(len) => len,
            // 网址比缓冲区长：按它要的大小再取一次
            Err(libghostty_vt::error::Error::OutOfSpace { required }) => {
                buf.resize(required, 0);
                grid_ref.hyperlink_uri(&mut buf).ok()?
            }
            Err(_) => return None,
        };
        (len > 0).then(|| String::from_utf8_lossy(&buf[..len]).into_owned())
    }

    fn clear_selection(&mut self) {
        self.selection.ends = None;
        if self.term.selection().is_ok_and(|s| s.is_some()) {
            let _ = self.term.set_selection(None);
        }
    }

    /// 回滚历史到了上限、整页丢掉最早的行时，选区整个落在丢掉的行里（两头的锚都没了）：选的字已经没了，清掉选区。
    /// libghostty 自己不清，只把两头挪到剩下的第一格，复制出来是那一格的一个字，那一格还高亮着。
    /// 只丢了一头的（选区前面一截被丢掉）留着：丢掉的那头被挪到剩下的第一格，选的正好是还在的那一段。
    fn forget_dropped_selection(&mut self) {
        if self.selection.ends.as_ref().is_some_and(|ends| ends.iter().all(|end| !end.has_value())) {
            self.clear_selection();
        }
    }

    fn selection_text(&mut self) -> Option<String> {
        self.forget_dropped_selection();
        let mut formatter = Formatter::new_selection(&self.term).ok()??;
        formatter.set_format(Format::Plain).ok()?;
        formatter.set_unwrap(true).ok()?;
        formatter.set_trim(true).ok()?;
        let bytes = formatter.format_alloc(None).ok()?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        (!text.is_empty()).then_some(text)
    }

    fn focus(&mut self, focused: bool) {
        if focused == self.focused {
            return;
        }
        self.focused = focused;
        if !self.term.mode(Mode::FOCUS_EVENT).unwrap_or(false) {
            return;
        }
        let event = if focused { libghostty_vt::focus::Event::Gained } else { libghostty_vt::focus::Event::Lost };
        let mut out = [0u8; 8];
        if let Ok(len) = event.encode(&mut out) {
            self.shell.lock().unwrap().write(out[..len].to_vec());
        }
    }

    fn set_search(&mut self, needle: &str) {
        if needle.is_empty() {
            self.search = None;
            self.painter.borrow_mut().search = None;
            return;
        }
        if self.search.is_none() {
            match Search::new(&mut self.term) {
                Ok(search) => {
                    let screen = self.term.active_screen().unwrap_or_default();
                    self.search = Some(SearchDriver { search, storage: MatchBuffer::new(), autoselect: false, selected: None, anchor: None, rank: None, screen })
                }
                Err(error) => {
                    tracing::warn!("terminal search failed to start: {error}");
                    return;
                }
            }
        }
        let Some(driver) = self.search.as_mut() else { return };
        // 和原来等价的词（只差大小写）结果和选中都留着，不用重选
        let same = driver.search.needle().ok().flatten().is_some_and(|old| old.eq_ignore_ascii_case(needle.as_bytes()));
        if let Err(error) = driver.search.set_needle(&mut self.term, needle.as_bytes()) {
            tracing::warn!("terminal search: {error}");
        }
        if !same {
            driver.selected = None;
            driver.rank = None;
        }
        driver.autoselect = driver.selected.is_none();
    }

    fn search_step(&mut self, older: bool) {
        let Some(driver) = self.search.as_mut() else { return };
        driver.follow_screen(&self.term);
        // 词刚敲完、还没来得及选中就按了 ↵：先落在最新的那个上，不从它再走一步
        let select = if std::mem::take(&mut driver.autoselect) && driver.selected.is_none() { Select::Newest } else { Select::Step { older } };
        if let Err(error) = driver.select(&mut self.term, self.size, select) {
            tracing::warn!("terminal search: {error}");
        }
    }

    /// 推进搜索一片（最多 [`SEARCH_SLICE`]）并把结果放进 painter。返回（结果变了，还没搜完）。
    fn refresh_search(&mut self) -> (bool, bool) {
        let Some(driver) = self.search.as_mut() else { return (false, false) };
        match driver.refresh(&mut self.term, self.size) {
            Ok(info) => {
                let searching = info.searching;
                let mut painter = self.painter.borrow_mut();
                let changed = painter.search.as_deref() != Some(&info);
                if changed {
                    painter.search = Some(Arc::new(info));
                }
                (changed, searching)
            }
            Err(error) => {
                tracing::warn!("terminal search: {error}");
                (false, false)
            }
        }
    }

    /// 把屏幕整理成帧交给界面：只重建脏行，没变的行沿用上一帧的 Arc。
    /// 出帧：没有 hold 时按终端此刻的样子拼；hold 里只交 hold 开始时留下的那一帧（还没交的话）。
    fn paint(&mut self) -> libghostty_vt::error::Result<()> {
        self.forget_dropped_selection();
        let mut painter = self.painter.borrow_mut();
        if painter.held_since.is_none() {
            painter.build(&self.term)?;
        }
        painter.send();
        Ok(())
    }

    /// hold 超过 [`HOLD_TIMEOUT`]：自己把模式关掉，回到正常出帧（libghostty 没有时钟，不会自己结束）。
    fn expire_hold(&mut self, now: Instant) {
        let expired = self.painter.borrow().held_since.is_some_and(|since| now.saturating_duration_since(since) >= HOLD_TIMEOUT);
        if expired {
            self.end_hold();
        }
    }
}

impl SearchDriver {
    /// 推进一片并取结果。libghostty 的 feed 在匹配很多时不便宜（200 MB 历史里搜一个字母实测 9ms 一次），所以每次只 feed 一回：
    /// 先在已经取到的数据里 tick，再用一份快照（它会 feed）同时算编号、取屏幕上的匹配。
    fn refresh(&mut self, term: &mut Terminal<'static, 'static>, size: GridSize) -> libghostty_vt::error::Result<frame::SearchInfo> {
        let started = Instant::now();
        self.follow_screen(term);
        self.follow_anchor();
        let mut status = self.search.status()?;
        while status == SearchStatus::Running && started.elapsed() < SEARCH_SLICE {
            status = self.search.tick()?;
        }
        let found = self.search.total_matches()?;
        if self.autoselect && found > 0 {
            self.autoselect = false;
            self.select(term, size, Select::Newest)?;
        } else if self.selected.is_some() && found > 0 && found <= NEWEST_EXACT_MAX {
            // 内容变了（新输出里又有匹配、改了尺寸）：选中项和它的编号跟上。匹配太多时不值得每次都取整张列表，等下次跳转再算
            self.select(term, size, Select::Keep)?;
        }
        let mut spans = Vec::new();
        {
            let snapshot = self.search.snapshot(term)?;
            let term = snapshot.terminal();
            let at = |grid_ref| term.point_from_grid_ref(&grid_ref, PointSpace::Viewport).ok().flatten().map(|p| (p.x, p.y));
            for found in snapshot.viewport_matches(&mut self.storage)? {
                let start = term.point_from_grid_ref(&found.start(), PointSpace::Screen).ok().flatten().map(|p| (p.y, p.x));
                let is_current = self.selected.is_some() && start == self.selected;
                // 结尾是宽字符的话 libghostty 给的是它的第一格：把右半边那格也算上
                let wide_end = found.end().cell().and_then(|cell| cell.wide()).is_ok_and(|wide| wide == CellWide::Wide);
                let end = at(found.end()).map(|(x, y)| (if wide_end { x.saturating_add(1) } else { x }, y));
                frame::match_spans(at(found.start()), end, size.cols, size.rows, is_current, &mut spans);
            }
        }
        spans.sort_by_key(|span| (span.y, span.start));
        // 快照 feed 过了：状态和总数以它之后的为准
        let searching = self.search.status()? != SearchStatus::Complete;
        let total = self.search.total_matches()?;
        if total == 0 && !searching {
            // 确实一个都没有了。还在搜（改尺寸后 libghostty 从头重搜）时选中项先留着，结果回来再对上
            self.autoselect = false;
            self.selected = None;
            self.rank = None;
        }
        let selected = self.rank.filter(|rank| *rank < total);
        // 有结果了但还没选中（刚 feed 出来的）：下一轮接着做
        Ok(frame::SearchInfo { total, selected, searching: searching || (self.autoselect && total > 0), spans })
    }
}

impl SearchDriver {
    /// 换了屏（进出备用屏、断线时把备用屏的画面搬到主屏上）：libghostty 改在新的那块屏上搜，选中项和锚还是另一块屏上的，
    /// 按它对回去会选中一个不相干的匹配。重新选最新的那个。
    fn follow_screen(&mut self, term: &Terminal<'static, 'static>) {
        let Ok(screen) = term.active_screen() else { return };
        if screen == self.screen {
            return;
        }
        self.screen = screen;
        if self.selected.take().is_some() {
            self.rank = None;
            self.anchor = None;
            self.autoselect = true;
        }
    }

    /// 回滚历史丢了最早的几页、行号都变了：按锚把 `selected` 对回原来那个匹配。它本身也被丢掉了就落在最早的位置上，
    /// `select` 再把它对到剩下的最早那个匹配。
    fn follow_anchor(&mut self) {
        if let (Some(anchor), Some(_)) = (&self.anchor, self.selected) {
            self.selected = Some(anchor.point(PointSpace::Screen).ok().flatten().map_or((0, 0), |p| (p.y, p.x)));
        }
    }

    /// 把锚钉到 `selected` 那一格上。钉不上就不要锚（照旧只按行号记），免得之后被对回到上一个选中的匹配。
    fn anchor_selected(&mut self, term: &mut Terminal<'static, 'static>) {
        let Some((row, col)) = self.selected else { return };
        let point = Point::Screen(PointCoordinate { x: col, y: row });
        let anchored = match self.anchor.as_mut() {
            Some(anchor) => anchor.set(term, point).is_ok(),
            None => term.track_grid_ref(point).map(|anchor| self.anchor = Some(anchor)).is_ok(),
        };
        if !anchored {
            self.anchor = None;
        }
    }

    /// 定出选中项（位置和「第几个」）；选了新的就把视口滚到看得见它的地方。
    fn select(&mut self, term: &mut Terminal<'static, 'static>, size: GridSize, select: Select) -> libghostty_vt::error::Result<()> {
        self.follow_anchor();
        let before = self.selected;
        let rows = usize::from(size.rows.max(1));
        let active_top = term.total_rows()?.saturating_sub(rows) as u32;
        // 一页大约能放 46000 / 列数 行（80 列约 570 行、180 列约 256 行）；比活动区顶上再早这么多行的肯定是回滚历史
        let page_rows = 60_000 / u32::from(size.cols.max(1)) + 64;
        {
            let snapshot = self.search.snapshot(term)?;
            let term = snapshot.terminal();
            let all: Vec<_> = snapshot.matches(&mut self.storage)?.collect();
            if all.is_empty() {
                return Ok(());
            }
            let position = |i: usize| term.point_from_grid_ref(&all[i].start(), PointSpace::Screen).ok().flatten().map(|p| (p.y, p.x));
            let segments = frame::newest_first_segments(all.len(), position, |(y, _)| y + page_rows < active_top);
            let at = |rank: usize| frame::segment_index(&segments, rank).and_then(position);
            // 选中项现在排第几：第一个不比它新的（它那里已经不是匹配了——被刷掉、改尺寸重排——就落在挨着的更早那个上）
            let current = self.selected.map(|target| {
                let (mut low, mut high) = (0, all.len());
                while low < high {
                    let middle = (low + high) / 2;
                    if at(middle) > Some(target) {
                        low = middle + 1;
                    } else {
                        high = middle;
                    }
                }
                low.min(all.len() - 1)
            });
            let rank = match (select, current) {
                (Select::Keep, None) => return Ok(()),
                (Select::Keep, Some(rank)) => rank,
                (Select::Newest, _) | (Select::Step { older: true }, None) => 0,
                (Select::Step { older: false }, None) => all.len() - 1,
                // 原来的位置上还是匹配才从它走一步；不是的话 current 已经是挨着的更早那个
                (Select::Step { older: true }, Some(rank)) if at(rank) == self.selected => (rank + 1) % all.len(),
                (Select::Step { older: true }, Some(rank)) => rank,
                (Select::Step { older: false }, Some(rank)) => (rank + all.len() - 1) % all.len(),
            };
            self.selected = at(rank);
            self.rank = Some(rank);
        }
        if self.selected != before {
            self.anchor_selected(term);
        }
        if select != Select::Keep
            && let Some((row, _)) = self.selected
        {
            scroll_into_view(term, row as usize, rows)?;
        }
        Ok(())
    }
}

/// 把回滚历史里的第 `row` 行滚到看得见的地方。已经看得见就不动；头两行算看不见——搜索条盖在右上角。
/// 要滚的时候把它放在离顶三分之一处，上下都留点上下文。
fn scroll_into_view(term: &mut Terminal<'static, 'static>, row: usize, rows: usize) -> libghostty_vt::error::Result<()> {
    let corner = term.grid_ref(Point::Viewport(PointCoordinate { x: 0, y: 0 }))?;
    let Some(top) = term.point_from_grid_ref(&corner, PointSpace::Screen)?.map(|p| p.y as usize) else { return Ok(()) };
    let covered = 2.min(rows.saturating_sub(1));
    if (top + covered..top + rows).contains(&row) {
        return Ok(());
    }
    let bottom = term.total_rows()?.saturating_sub(rows);
    let target = row.saturating_sub(rows / 3);
    // 到底了用 Bottom：视口继续跟着新输出走
    term.scroll_viewport(if target >= bottom { ScrollViewport::Bottom } else { ScrollViewport::Row(target) });
    Ok(())
}

impl Painter {
    /// 交给界面（拼好了还没交才交）。
    fn send(&mut self) {
        if !self.unsent {
            return;
        }
        self.unsent = false;
        *self.shared.frame.lock().unwrap() = self.built.clone();
        if !self.shared.notified.swap(true, Ordering::AcqRel) {
            (self.notify)(Event::Frame);
        }
    }

    /// 按终端此刻的样子拼一帧，和上一帧一样就不动。
    fn build(&mut self, term: &Terminal<'static, 'static>) -> libghostty_vt::error::Result<()> {
        let snapshot = self.render.update(term)?;
        let dirty = snapshot.dirty()?;
        let cols = snapshot.cols()?;
        let rows = snapshot.rows()?;
        let resized = self.rows.len() != usize::from(rows) || self.rows.first().is_some_and(|row| row.cells.len() != usize::from(cols));
        let full = dirty == Dirty::Full || resized;
        // 格子没变也不能直接返回：只移动光标（← →、Home / End）不会把行标脏
        let clean = dirty == Dirty::Clean && !full;
        let palette = snapshot.colors()?;
        let background = rgb(palette.background);
        let foreground = rgb(palette.foreground);
        if resized {
            // 空行之间共用一个 Arc（行不可变，重建时整行替换）
            let empty = Arc::new(Row::default());
            self.rows = vec![empty; usize::from(rows)];
        }

        let mut row_it = self.row_it.update(&snapshot)?;
        let mut y = 0usize;
        while let Some(row) = row_it.next() {
            if y >= self.rows.len() {
                break;
            }
            if full || row.dirty()? {
                let built = build_row(row, &mut self.cell_it, &mut self.styles, &mut self.text, &palette, self.theme)?;
                // 程序常把没变的行原样再写一遍（Ink 每次重画整块，vim、htop 刷新整屏），libghostty 照样标脏：
                // 内容一样就沿用原来那个 Arc，界面按它认出这一行没变、不重画（`TextBand`）
                if *self.rows[y] != built {
                    self.rows[y] = Arc::new(built);
                }
            }
            y += 1;
        }

        // 藏起来的光标也带上位置（输入法用），不在视口里（滚到回滚历史里了）才没有
        let cursor = snapshot.cursor()?;
        let cursor = cursor.viewport.map(|at| Cursor {
            x: at.x,
            y: at.y,
            visible: cursor.visible,
            shape: match cursor.visual_style {
                CursorVisualStyle::Block => CursorShape::Block,
                CursorVisualStyle::Underline => CursorShape::Underline,
                CursorVisualStyle::BlockHollow => CursorShape::BlockHollow,
                _ => CursorShape::Bar,
            },
            blinking: cursor.blinking,
            color: palette.cursor.map_or(foreground, rgb),
            text_color: background,
        });
        snapshot.clean()?;
        let mouse_tracking = term.is_mouse_tracking().unwrap_or(false);
        let alternate_screen = term.active_screen().is_ok_and(|s| s == Screen::Alternate);
        let bracketed_paste = term.mode(Mode::BRACKETED_PASTE).unwrap_or(false);
        if clean {
            let last = &self.built;
            if last.cursor == cursor
                && last.mouse_tracking == mouse_tracking
                && last.alternate_screen == alternate_screen
                && last.bracketed_paste == bracketed_paste
                && last.search == self.search
            {
                return Ok(());
            }
        }

        let grid = &self.rows;
        let width = usize::from(cols);
        let at = |x: usize, y: usize| grid.get(y).and_then(|row| row.cells.get(x));
        let padding = frame::pick_edge_bg(width, grid.len(), |x, y| {
            at(x, y).map(|cell| cell.base_bg.unwrap_or(background))
        })
        .unwrap_or(background);
        let extension = frame::edge_extension(width, grid.len(), |x, y| at(x, y).and_then(|cell| cell.base_bg));
        let password_prompt = cursor
            .filter(|c| c.visible)
            .and_then(|c| grid.get(usize::from(c.y)))
            .is_some_and(|row| frame::is_password_prompt(&row.text()));

        let frame = Frame {
            cols,
            rows: self.rows.clone(),
            cursor,
            background,
            foreground,
            padding,
            extension,
            password_prompt,
            mouse_tracking,
            alternate_screen,
            bracketed_paste,
            search: self.search.clone(),
        };
        // 和上一帧一模一样（程序原样重画了一遍）：不出新帧，界面什么都不用做。行多半是同一个 Arc，比的时候先比指针
        if *self.built == frame {
            return Ok(());
        }
        self.built = Arc::new(frame);
        self.unsent = true;
        Ok(())
    }
}

struct SelectionGesture {
    gesture: Gesture<'static>,
    press: PressEvent<'static>,
    drag: DragEvent<'static>,
    release: ReleaseEvent<'static>,
    start: Instant,
    pressed: bool,
    /// 钉在当前选区两头的锚（libghostty 的 tracked grid ref）：回滚历史丢掉最早的一页时，锚在丢掉的行里就没了值，
    /// 由此知道选的字还在不在（`Engine::forget_dropped_selection`）。
    ends: Option<[TrackedGridRef; 2]>,
}

impl SelectionGesture {
    fn new() -> libghostty_vt::error::Result<Self> {
        let mut press = PressEvent::new()?;
        // 双击 / 三击的间隔（同 macOS 默认）
        press.set_repeat_interval(Duration::from_millis(500))?;
        Ok(Self {
            gesture: Gesture::new()?,
            press,
            drag: DragEvent::new()?,
            release: ReleaseEvent::new()?,
            start: Instant::now(),
            pressed: false,
            ends: None,
        })
    }
}

/// 在选区两头各钉一个锚；钉不上就不要（照旧不清）。
fn track_ends(term: &Terminal<'static, 'static>, selection: &Selection<'_>) -> Option<[TrackedGridRef; 2]> {
    let track = |end: GridRef<'_>| {
        let at = term.point_from_grid_ref(&end, PointSpace::Screen).ok().flatten()?;
        term.track_grid_ref(Point::Screen(at)).ok()
    };
    Some([track(selection.start())?, track(selection.end())?])
}

/// 终端里的提示（[`Input::Notice`]）。断线时程序可能正写到一半：用到一半的样式清掉，提示不跟着变色；
/// 没关的超链接（OSC 8）也关掉（SGR 0 不管它），提示不挂在那个链接上。
/// 提示都是在没有程序收键鼠的时候打的（断开了、连接失败、正在重连）：程序开着的鼠标上报关掉，
/// 滚轮回去翻回滚历史、拖动回去选字，不再发给已经关掉的通道。重连时 `Engine::reset_modes` 再整个复位。
fn notice_line(text: &str) -> Vec<u8> {
    format!("\x1b]8;;\x1b\\\x1b[?9l\x1b[?1000l\x1b[?1002l\x1b[?1003l\r\n\x1b[0m\x1b[2m[{text}]\x1b[0m\r\n").into_bytes()
}

/// 两个截止时刻里早的那个（都没有就 None：一直等消息）。
fn earliest(a: Option<Instant>, b: Option<Instant>) -> Option<Instant> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

/// 一个样式解析好的样子：字色、样式里的底色（None = 没有）、标记（粗体、斜体…）、要不要反显。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Styled {
    fg: Rgb,
    bg: Option<Rgb>,
    flags: u16,
    inverse: bool,
}

impl Styled {
    /// 颜色按这一帧的调色板解析，同 libghostty 渲染状态的 `fg_color` / `bg_color`（调色板也是同一份）。
    fn new(style: &Style, colors: &Colors) -> Self {
        let color = |color: StyleColor| match color {
            StyleColor::None => None,
            StyleColor::Palette(PaletteIndex(i)) => Some(rgb(colors.palette[usize::from(i)])),
            StyleColor::Rgb(c) => Some(rgb(c)),
        };
        let mut fg = color(style.fg_color).unwrap_or(rgb(colors.foreground));
        // 粗体 + 基本 8 色画成亮色（xterm 的 drawBoldTextInBrightColors，旧版 SSHL 的观感）
        if style.bold
            && let StyleColor::Palette(PaletteIndex(i)) = style.fg_color
            && i < 8
        {
            fg = rgb(colors.palette[usize::from(i) + 8]);
        }
        let flags = flag(style.bold, flags::BOLD)
            | flag(style.italic, flags::ITALIC)
            | flag(style.faint, flags::FAINT)
            | flag(style.invisible, flags::INVISIBLE)
            | flag(style.strikethrough, flags::STRIKE)
            | flag(style.overline, flags::OVERLINE)
            | match style.underline {
                Underline::None => 0,
                Underline::Double => flags::UNDERLINE | flags::UNDERLINE_DOUBLE,
                Underline::Curly => flags::UNDERLINE | flags::UNDERLINE_CURLY,
                _ => flags::UNDERLINE,
            };
        Self { fg, bg: color(style.bg_color), flags, inverse: style.inverse }
    }
}

/// 拼一行时解析过的样式，按样式号直接放进一个格子（两个样式号撞在同一格时，后来的挤掉先来的，再遇到前一个就重新问）。
/// 样式号是页内的编号，只在一行里算数（一行的格子都在同一页里）：每行换一个戳，旧戳的都不算。
struct StyleCache {
    slots: Box<[(u32, u16, Styled)]>,
    stamp: u32,
}

impl Default for StyleCache {
    fn default() -> Self {
        Self { slots: vec![(0, 0, Styled::default()); Self::SLOTS].into_boxed_slice(), stamp: 0 }
    }
}

impl StyleCache {
    const SLOTS: usize = 256;

    fn next_row(&mut self) {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.slots.fill((0, 0, Styled::default()));
            self.stamp = 1;
        }
    }

    fn get(&self, id: u16) -> Option<Styled> {
        let (stamp, slot_id, styled) = self.slots[usize::from(id) % Self::SLOTS];
        (stamp == self.stamp && slot_id == id).then_some(styled)
    }

    fn put(&mut self, id: u16, styled: Styled) {
        self.slots[usize::from(id) % Self::SLOTS] = (self.stamp, id, styled);
    }
}

/// libghostty 的格子（`GhosttyCell`）是一个 packed u64，各段的（最低位, 位数）。
/// libghostty 自己带一份类型清单（`ghostty_type_json`），`raw_cell_layout_matches_libghostty` 拿它逐段核对：升级后布局变了测试就失败。
mod raw_cell {
    pub const CONTENT_TAG: (u32, u32) = (0, 2);
    pub const CODEPOINT: (u32, u32) = (2, 21);
    pub const PALETTE_INDEX: (u32, u32) = (2, 8);
    pub const RED: (u32, u32) = (2, 8);
    pub const GREEN: (u32, u32) = (10, 8);
    pub const BLUE: (u32, u32) = (18, 8);
    pub const STYLE_ID: (u32, u32) = (26, 16);
    pub const WIDE: (u32, u32) = (42, 2);

    /// `GhosttyCellContentTag`
    pub const TAG_CODEPOINT: u64 = 0;
    pub const TAG_GRAPHEME: u64 = 1;
    pub const TAG_BG_PALETTE: u64 = 2;
    pub const TAG_BG_RGB: u64 = 3;
    /// `GhosttyCellWide`
    pub const WIDE_WIDE: u64 = 1;
    pub const WIDE_SPACER_TAIL: u64 = 2;
    pub const WIDE_SPACER_HEAD: u64 = 3;

    pub fn bits(cell: u64, (lsb, width): (u32, u32)) -> u64 {
        (cell >> lsb) & ((1 << width) - 1)
    }

    pub fn value(cell: libghostty_vt::screen::Cell) -> u64 {
        // SAFETY: `screen::Cell` 只有一个字段：libghostty 的格子值 `ffi::Cell`（u64）。transmute 在编译时核对两边一样大，
        // 所以这个字段占满整个结构、在偏移 0 上，取出来的就是那个 u64。
        unsafe { std::mem::transmute::<libghostty_vt::screen::Cell, u64>(cell) }
    }
}

/// 一行的格子。原来逐格问 libghostty（每格九次左右的 C 调用：原始格子、宽度、字、字色、底色、有没有样式、样式、选中…），
/// 整屏重画时这占了终端线程一半。现在整行的原始格子一次拿到（`cells_raw`），字、宽度、样式号、底色直接从格子的位上读
/// （`raw_cell`），选区一次拿整行（`selection`）；样式在这一行里第一次见到那个样式号时才去问（`StyleCache`），
/// 颜色自己按调色板解析（`Styled::new`）。组合字符（一格好几个码点）才单独去取。
fn build_row(
    row: &RowIteration<'static, '_>,
    cell_it: &mut CellIterator<'static>,
    styles: &mut StyleCache,
    text: &mut String,
    colors: &Colors,
    theme: &Theme,
) -> libghostty_vt::error::Result<Row> {
    use raw_cell::*;
    let (foreground, background) = (rgb(colors.foreground), rgb(colors.background));
    let wrapped = row.raw_row()?.is_wrapped()?;
    let raw = row.cells_raw()?;
    let mut cells = Vec::with_capacity(raw.len());
    // 要逐格去问时用（样式、组合字符）
    let mut lookup = cell_it.update(row)?;
    styles.next_row();
    for (x, raw) in raw.enumerate() {
        let raw = value(raw);
        let mut out = Cell { fg: foreground, ..Cell::BLANK };
        match bits(raw, WIDE) {
            WIDE_WIDE => out.flags |= flags::WIDE,
            WIDE_SPACER_TAIL | WIDE_SPACER_HEAD => out.flags |= flags::SPACER,
            _ => {}
        }
        // 只有底色、没有字的格子（带底色擦除）：底色是格子自己的，不看样式
        let mut bg = None;
        match bits(raw, CONTENT_TAG) {
            TAG_CODEPOINT => {
                let codepoint = bits(raw, CODEPOINT) as u32;
                if codepoint != 0 {
                    out.ch = char::from_u32(codepoint).unwrap_or(char::REPLACEMENT_CHARACTER);
                }
            }
            TAG_GRAPHEME => {
                lookup.select(x as u16)?;
                lookup.graphemes_utf8(text)?;
                let mut chars = text.chars();
                out.ch = chars.next().unwrap_or(' ');
                let rest = chars.as_str();
                if !rest.is_empty() {
                    out.extra = Some(rest.into());
                }
            }
            TAG_BG_PALETTE => bg = Some(rgb(colors.palette[bits(raw, PALETTE_INDEX) as usize])),
            TAG_BG_RGB => {
                let channel = |at| bits(raw, at) as u8;
                bg = Some(Rgb { r: channel(RED), g: channel(GREEN), b: channel(BLUE) });
            }
            _ => unreachable!("内容标记只有两位"),
        }
        let mut fg = foreground;
        // 样式号 0 是默认样式：默认字色、没有底色和标记
        let style_id = bits(raw, STYLE_ID) as u16;
        if style_id != 0 {
            let styled = match styles.get(style_id) {
                Some(styled) => styled,
                None => {
                    lookup.select(x as u16)?;
                    let styled = Styled::new(&lookup.style()?, colors);
                    styles.put(style_id, styled);
                    styled
                }
            };
            fg = styled.fg;
            bg = bg.or(styled.bg);
            out.flags |= styled.flags;
            if styled.inverse {
                let swapped = bg.unwrap_or(background);
                bg = Some(fg);
                fg = swapped;
            }
        }
        out.base_bg = bg;
        out.fg = fg;
        out.bg = bg;
        cells.push(out);
    }
    if let Some(selection) = row.selection()? {
        let selected = usize::from(selection.start_x)..=usize::from(selection.end_x);
        for cell in cells.iter_mut().take(selected.end() + 1).skip(*selected.start()) {
            cell.fg = theme.selection_fg.unwrap_or(cell.fg);
            cell.bg = Some(theme.selection_bg);
            cell.flags |= flags::SELECTED;
        }
    }
    Ok(Row { cells, wrapped })
}

fn flag(on: bool, bit: u16) -> u16 {
    if on { bit } else { 0 }
}

/// 粘贴发给程序的字节；没有要发的是 None。
fn encode_paste(text: String, bracketed: bool) -> Option<Vec<u8>> {
    let mut data = text.into_bytes();
    let mut out = vec![0u8; data.len() + 16];
    match libghostty_vt::paste::encode(&mut data, bracketed, &mut out) {
        Ok(len) => {
            out.truncate(len);
            (!out.is_empty()).then_some(out)
        }
        Err(error) => {
            tracing::warn!("paste encode failed: {error}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::term;

    fn engine() -> (Engine, Arc<Shared>) {
        let (shell, _rx) = sshl_core::ssh::shell_channel();
        let shared = Arc::new(Shared { frame: Mutex::new(Arc::new(Frame::default())), notified: AtomicBool::new(false) });
        let size = GridSize { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
        (Engine::new(size, shell, term::find(term::DEFAULT_ID), shared.clone(), Box::new(|_| {})).unwrap(), shared)
    }

    /// 程序用 OSC 52 往剪贴板写（Mistral Vibe 复制时发 `ESC ] 52 ; c ; base64 BEL`，远程 vim / tmux 也是）：
    /// 文字交给界面写进系统剪贴板；primary、空的（清空请求）、不是文字的不理。
    #[test]
    fn programs_can_write_text_to_the_clipboard() {
        let (shell, _rx) = sshl_core::ssh::shell_channel();
        let shared = Arc::new(Shared { frame: Mutex::new(Arc::new(Frame::default())), notified: AtomicBool::new(false) });
        let size = GridSize { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
        let written = Arc::new(Mutex::new(Vec::new()));
        let sink = written.clone();
        let mut engine = Engine::new(
            size,
            shell,
            term::find(term::DEFAULT_ID),
            shared,
            Box::new(move |event| {
                if let Event::Clipboard(text) = event {
                    sink.lock().unwrap().push(text);
                }
            }),
        )
        .unwrap();
        // "hello 世界" 的 base64；第二条用 ST 结尾；p 是 primary，空的是清空
        engine.term.vt_write(b"\x1b]52;c;aGVsbG8g5LiW55WM\x07");
        engine.term.vt_write(b"\x1b]52;c;c2Vjb25k\x1b\\");
        engine.term.vt_write(b"\x1b]52;p;cHJpbWFyeQ==\x07");
        engine.term.vt_write(b"\x1b]52;c;\x07");
        assert_eq!(*written.lock().unwrap(), ["hello 世界", "second"]);

        let text = |location, mime: &'static [u8], data: &'static [u8]| clipboard_text(location, [(mime, data)].into_iter());
        assert_eq!(text(ClipboardLocation::Selection, b"text/plain;charset=utf-8", b"s").as_deref(), Some("s"), "选区同样写系统剪贴板");
        assert_eq!(text(ClipboardLocation::Standard, b"image/png", b"\x89PNG"), None);
        assert_eq!(text(ClipboardLocation::Standard, b"text/plain", b"\xff\xfe"), None, "不是 UTF-8 的不要");
    }

    fn cursor_x(engine: &mut Engine, shared: &Shared, bytes: &[u8]) -> u16 {
        engine.term.vt_write(bytes);
        engine.paint().unwrap();
        shared.frame.lock().unwrap().cursor.unwrap().x
    }

    /// 空粘贴（剪贴板里只有图片时的 ⌘V）：开了括号粘贴的程序收到一对空括号，没开的什么都收不到。
    #[test]
    fn an_empty_paste_is_a_bare_bracket_pair_only_in_bracketed_mode() {
        assert_eq!(encode_paste(String::new(), true).as_deref(), Some(&b"\x1b[200~\x1b[201~"[..]));
        assert_eq!(encode_paste(String::new(), false), None);
        assert_eq!(encode_paste("ls".into(), true).as_deref(), Some(&b"\x1b[200~ls\x1b[201~"[..]));
        assert_eq!(encode_paste("ls".into(), false).as_deref(), Some(&b"ls"[..]));
    }

    /// 只移动光标（← →、Home / End）不改任何格子，帧里的光标位置也要跟上。
    #[test]
    fn moving_the_cursor_without_changing_cells_updates_the_frame() {
        let (mut engine, shared) = engine();
        assert_eq!(cursor_x(&mut engine, &shared, b"ls -la"), 6);
        assert_eq!(cursor_x(&mut engine, &shared, b"\x08"), 5);
        assert_eq!(cursor_x(&mut engine, &shared, b"\x08\x08"), 3);
        assert_eq!(cursor_x(&mut engine, &shared, b"\x1b[C"), 4);
        assert_eq!(cursor_x(&mut engine, &shared, b"\r"), 0);
    }

    /// Claude Code（Ink）藏起光标、自己画一个：帧里照样带光标的位置（不画），输入法组字画在那儿，候选框也跟着它（同 Ghostty）。
    /// 没有位置的话组字不画、候选框不知道放哪儿。
    #[test]
    fn a_hidden_cursor_keeps_its_position_for_the_input_method() {
        let (mut engine, shared) = engine();
        engine.write_output(b"\x1b[?25l> ni");
        engine.paint().unwrap();
        let cursor = shared.frame.lock().unwrap().cursor.expect("藏起来的光标也有位置");
        assert_eq!((cursor.x, cursor.y, cursor.visible), (4, 0, false));
        // 只是重新显示出来（格子没变）也要出新帧
        engine.write_output(b"\x1b[?25h");
        engine.paint().unwrap();
        assert!(shared.frame.lock().unwrap().cursor.unwrap().visible);
    }

    fn blinking(engine: &mut Engine, shared: &Shared, bytes: &[u8]) -> bool {
        engine.write_output(bytes);
        engine.paint().unwrap();
        shared.frame.lock().unwrap().cursor.unwrap().blinking
    }

    /// 光标默认闪。vim / htop / less 退出时发的 cnorm（xterm 的 terminfo 里是 `\e[?12l\e[?25h`）
    /// 会用 DEC 12 关掉闪烁，之后光标就一直不闪了——这条不认；程序用 DECSCUSR 明说要什么样的光标才照办。
    #[test]
    fn the_cursor_keeps_blinking_after_cnorm_but_follows_decscusr() {
        let (mut engine, shared) = engine();
        assert!(blinking(&mut engine, &shared, b"$ "), "刚连上默认闪");
        assert!(blinking(&mut engine, &shared, b"\x1b[?12l\x1b[?25h"), "cnorm 之后照样闪");
        assert!(!blinking(&mut engine, &shared, b"\x1b[2 q"), "DECSCUSR 2：不闪的方块");
        assert!(blinking(&mut engine, &shared, b"\x1b[0 q"), "DECSCUSR 0：回到默认（闪）");
        assert!(blinking(&mut engine, &shared, b"\x1b[5 q"), "DECSCUSR 5：闪的竖线");
        // 序列被切在两片输出之间
        assert!(blinking(&mut engine, &shared, b"\x1b[4"), "还没收完，不变");
        assert!(!blinking(&mut engine, &shared, b" q"), "DECSCUSR 4（分两片到）：不闪的下划线");
        assert!(!blinking(&mut engine, &shared, b"\x1b[?12h\x1b[?12l"), "DEC 12 不认，仍按 DECSCUSR 不闪");
    }

    fn cursor(engine: &mut Engine, shared: &Shared, bytes: &[u8]) -> (CursorShape, bool) {
        engine.write_output(bytes);
        engine.paint().unwrap();
        let cursor = shared.frame.lock().unwrap().cursor.unwrap();
        (cursor.shape, cursor.blinking)
    }

    /// nvim 退出前按 xterm-256color 的 terminfo（Se=`\e[2 q`）发「不闪的方块」，然后才离开备用屏：之后 zsh 下光标一直不闪
    /// （用户 2026-11-23：「光标还是要闪烁的」；Ghostty 的 terminfo 里 Se 是 `\e[0 q`，所以它那里退出 nvim 照样闪）。
    /// 在备用屏里设的光标样式只在备用屏里算，回到主屏恢复进去之前的；主屏上自己设的（zsh 的 vi 模式）照旧。
    #[test]
    fn a_cursor_style_set_on_the_alternate_screen_does_not_outlive_it() {
        let (mut engine, shared) = engine();
        assert_eq!(cursor(&mut engine, &shared, b"$ "), (CursorShape::Bar, true), "默认：闪烁竖线");
        // nvim：进备用屏、普通模式是方块，退出时先发 Se 再离开备用屏（录下来的真实顺序）
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[?1049h\x1b[1 q\x1b[2 q"), (CursorShape::Block, false), "nvim 里：不闪的方块");
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[2 q\x1b[?1002l\x1b[?1049l\x1b[23;0;0t"), (CursorShape::Bar, true), "退出 nvim：回到闪烁竖线");
        // 主屏上程序自己设的照办，进出一次备用屏之后还是它
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[2 q"), (CursorShape::Block, false), "主屏上设的不闪方块");
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[?1049h\x1b[5 q"), (CursorShape::Bar, true), "less 之类在备用屏里设闪烁竖线");
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[?1049l"), (CursorShape::Block, false), "回到主屏上设的不闪方块");
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[0 q"), (CursorShape::Bar, true));
        // 序列被切在两片输出之间；1047 也是备用屏
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[?1047h\x1b[4 q\x1b[?10"), (CursorShape::Underline, false), "还在备用屏里");
        assert_eq!(cursor(&mut engine, &shared, b"47l$ "), (CursorShape::Bar, true), "离开备用屏（分两片到）");
        // 备用屏里没改过光标的，离开时不动主屏上的
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[6 q\x1b[?1049h\x1b[?1049l"), (CursorShape::Bar, false), "主屏上设的不闪竖线留着");
        // reset（RIS）回到默认、回到主屏：之后在主屏上设的不当成备用屏里的
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[?1049h\x1bc"), (CursorShape::Bar, true), "RIS 回到默认");
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[2 q\x1b[?1049h\x1b[5 q\x1b[?1049l"), (CursorShape::Block, false), "RIS 之后主屏上设的照旧算主屏");
    }

    /// 软复位（DECSTR，`CSI ! p`）在 libghostty 里也把光标样式回到默认（同 xterm）：之后不能再按软复位前的 DECSCUSR
    /// 把闪烁关掉，那样成了不闪的竖线。在备用屏里软复位只算备用屏的，离开时照旧回到主屏上设的。
    /// （一片输出以 DECSTR 结尾时 `GnuScreen` 先留着它，看后面是不是 screen 的 smcup，所以后面都带点字。）
    #[test]
    fn a_soft_reset_brings_back_the_default_cursor() {
        let (mut engine, shared) = engine();
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[2 q"), (CursorShape::Block, false));
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[!p$ "), (CursorShape::Bar, true), "软复位：回到闪烁竖线");
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[2 q\x1b[!"), (CursorShape::Block, false), "还没收完");
        assert_eq!(cursor(&mut engine, &shared, b"p$ "), (CursorShape::Bar, true), "软复位分两片到");
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[2 q\x1b[?1049h\x1b[!p~"), (CursorShape::Bar, true), "备用屏里软复位");
        assert_eq!(cursor(&mut engine, &shared, b"\x1b[?1049l"), (CursorShape::Block, false), "回到主屏上设的不闪方块");
    }

    /// GNU screen 连上时先发 is2（DECSTR 打头）再发 smcup：不进备用屏，它滚出去的行进回滚历史（滚轮、⌘F 都能用），
    /// 退出时的 rmcup 也不认。vim 这类直接发 smcup 的照常进备用屏。
    #[test]
    fn gnu_screen_stays_on_the_primary_screen_so_its_output_reaches_the_scrollback() {
        let (mut engine, shared) = engine();
        let alternate = |engine: &Engine| engine.term.active_screen().unwrap() == Screen::Alternate;
        engine.write_output(b"$ screen\r\n\x1b[!p\x1b[?3;4l\x1b[4l\x1b>\x1b[?1049h\x1b[22;0;0t\x1b[?1h\x1b=\x1b[H\x1b[2J");
        assert!(!alternate(&engine), "screen 留在主屏");
        // screen 往上滚：滚动区从第一行到倒数第二行（最后一行是 hardstatus），光标到滚动区底边再换行
        engine.write_output(b"\x1b[1;23r");
        for i in 0..40 {
            engine.write_output(format!("\x1b[23;1H\nline {i}").as_bytes());
        }
        engine.write_output(b"\x1b[24;1Hhardstatus");
        // 屏幕上是 line 17…39，滚出去的 line 0…16 在回滚历史最后 17 行
        engine.handle(Input::Scroll(-17));
        engine.paint().unwrap();
        assert_eq!(first_row(&shared), "line 0", "滚出去的行在回滚历史里");
        // screen 退出：rmcup 不认，画面留着，提示符接在下面
        engine.write_output(b"\x1b[r\x1b[24;1H\x1b[?1049l\x1b[23;0;0t\r\n[screen is terminating]\r\n$ ");
        assert!(!alternate(&engine));
        engine.write_output(b"vim\r\n\x1b[?1049h\x1b[22;0;0t");
        assert!(alternate(&engine), "vim 照常进备用屏");
    }

    fn first_row(shared: &Shared) -> String {
        shared.frame.lock().unwrap().rows[0].text().trim_end().to_string()
    }

    fn painted(engine: &mut Engine, shared: &Shared, bytes: &[u8]) -> String {
        engine.write_output(bytes);
        engine.paint().unwrap();
        first_row(shared)
    }

    /// 同步输出（DEC 2026）：程序在 hold 里擦掉重写，hold 结束前界面只看到上一个完整的帧，不出半截的。
    #[test]
    fn a_render_hold_shows_the_last_finished_frame_until_it_ends() {
        let (mut engine, shared) = engine();
        assert_eq!(painted(&mut engine, &shared, b"old frame"), "old frame");
        assert_eq!(painted(&mut engine, &shared, b"\x1b[?2026h\r\x1b[2Knew fr"), "old frame", "hold 里擦了一半不画");
        assert_eq!(painted(&mut engine, &shared, b"ame"), "old frame");
        assert_eq!(painted(&mut engine, &shared, b"\x1b[?2026l"), "new frame", "hold 结束一次换上");
    }

    /// 一段 hold 结束、下一段马上开始（同一片输出里）：中间那个完整的帧要画出来，不能一直停在更早的帧上。
    #[test]
    fn back_to_back_holds_still_show_each_finished_frame() {
        let (mut engine, shared) = engine();
        assert_eq!(painted(&mut engine, &shared, b"frame 0"), "frame 0");
        let both = b"\x1b[?2026h\r\x1b[2Kframe 1\x1b[?2026l\x1b[?2026h\r\x1b[2Kfra";
        assert_eq!(painted(&mut engine, &shared, both), "frame 1");
        assert_eq!(painted(&mut engine, &shared, b"me 2\x1b[?2026l"), "frame 2");
    }

    /// 程序开了 hold 再也不结束（崩了）：超时后照常出帧。
    #[test]
    fn a_hold_that_never_ends_times_out() {
        let (mut engine, shared) = engine();
        assert_eq!(painted(&mut engine, &shared, b"\x1b[?2026hstuck"), "");
        engine.expire_hold(Instant::now() + HOLD_TIMEOUT);
        engine.paint().unwrap();
        assert_eq!(first_row(&shared), "stuck");
        assert!(!engine.term.mode(Mode::SYNC_OUTPUT).unwrap());
    }

    fn search(shared: &Shared) -> Arc<frame::SearchInfo> {
        shared.frame.lock().unwrap().search.clone().expect("帧里有搜索状态")
    }

    /// 搜到底（测试里不分片）并出帧。
    fn searched(engine: &mut Engine, shared: &Shared, input: Input) -> Option<Arc<frame::SearchInfo>> {
        engine.handle(input);
        while engine.refresh_search().1 {}
        engine.paint().unwrap();
        shared.frame.lock().unwrap().search.clone()
    }

    /// ⌘F：回滚历史里的也找得到，不分大小写；一搜就选中最新的那个，屏幕上看得见的匹配带高亮。
    #[test]
    fn search_finds_matches_in_scrollback_and_highlights_the_visible_ones() {
        let (mut engine, shared) = engine();
        engine.write_output(b"Needle one\r\n");
        for i in 0..100 {
            engine.write_output(format!("filler {i}\r\n").as_bytes());
        }
        engine.write_output(b"second NEEDLE here");
        let info = searched(&mut engine, &shared, Input::Search("needle".into())).unwrap();
        assert_eq!((info.total, info.selected, info.searching), (2, Some(0), false));
        // 最新的那个在最后一行（第 23 行）第 7–12 列，是选中的
        assert_eq!(info.spans, [frame::MatchSpan { y: 23, start: 7, end: 13, selected: true }]);
    }

    /// ↵ 往更早的走（滚到回滚历史里那一个），⇧↵ 往回；到头绕回。
    #[test]
    fn search_steps_through_matches_and_scrolls_to_them() {
        let (mut engine, shared) = engine();
        engine.write_output(b"needle one\r\n");
        for i in 0..100 {
            engine.write_output(format!("filler {i}\r\n").as_bytes());
        }
        engine.write_output(b"second needle here");
        searched(&mut engine, &shared, Input::Search("needle".into()));
        let info = searched(&mut engine, &shared, Input::SearchStep { older: true }).unwrap();
        assert_eq!(info.selected, Some(1));
        assert!(!engine.term.viewport_active().unwrap(), "滚到回滚历史里去了");
        assert_eq!(info.spans.len(), 1);
        assert!(info.spans[0].selected && (info.spans[0].start, info.spans[0].end) == (0, 6));
        let info = searched(&mut engine, &shared, Input::SearchStep { older: true }).unwrap();
        assert_eq!(info.selected, Some(0), "过了最早的绕回最新的");
        let info = searched(&mut engine, &shared, Input::SearchStep { older: false }).unwrap();
        assert_eq!(info.selected, Some(1));
    }

    /// 逐字敲搜索词（先「1」再「12」）：每次都选中最新的那个，它本来就在屏幕上，视口不该动。
    #[test]
    fn typing_the_needle_letter_by_letter_keeps_the_viewport_at_the_bottom() {
        let (mut engine, shared) = engine();
        for i in 1..=300 {
            engine.write_output(format!("{i}\r\n").as_bytes());
        }
        engine.write_output(b"needle 12 NEEDLE\r\n$ ");
        let info = searched(&mut engine, &shared, Input::Search("1".into())).unwrap();
        assert_eq!(info.selected, Some(0));
        assert!(engine.term.viewport_active().unwrap(), "搜「1」之后还在底部");
        let info = searched(&mut engine, &shared, Input::Search("12".into())).unwrap();
        assert_eq!((info.total, info.selected), (14, Some(0)));
        assert!(engine.term.viewport_active().unwrap(), "搜「12」之后还在底部");
        assert!(info.spans.iter().any(|span| span.selected && span.y == 22), "选中的是倒数第二行那个：{:?}", info.spans);
    }

    /// 宽终端（回滚历史和屏幕落在同一页）上，libghostty 把屏幕上的匹配排在回滚历史的后面。
    /// 不管它怎么排：一搜选中的是最新（最靠下）的那个、视口不动、编号从它算起，↵ 再一个个往上走。
    #[test]
    fn the_newest_match_is_selected_first_on_a_wide_terminal() {
        let (mut engine, shared) = engine();
        engine.handle(Input::Resize(GridSize { cols: 180, rows: 47, cell_width: 8, cell_height: 16 }));
        for i in 1..=300 {
            engine.write_output(format!("{i}\r\n").as_bytes());
        }
        engine.write_output(b"% echo needle 12 NEEDLE\r\nneedle 12 NEEDLE\r\n% ");
        let selected_row = |info: &frame::SearchInfo| info.spans.iter().find(|span| span.selected).map(|span| span.y);
        let info = searched(&mut engine, &shared, Input::Search("12".into())).unwrap();
        assert_eq!((info.total, info.selected), (15, Some(0)));
        assert!(engine.term.viewport_active().unwrap(), "最新的匹配就在屏幕上，视口不动");
        assert_eq!(selected_row(&info), Some(45), "选中的是输出那一行（倒数第二行）");
        let info = searched(&mut engine, &shared, Input::SearchStep { older: true }).unwrap();
        assert_eq!((info.selected, selected_row(&info)), (Some(1), Some(44)), "再往上是命令那一行");
        let info = searched(&mut engine, &shared, Input::SearchStep { older: true }).unwrap();
        assert_eq!(info.selected, Some(2));
        assert!(!engine.term.viewport_active().unwrap(), "第三个（212）在回滚历史里，滚过去");
        let info = searched(&mut engine, &shared, Input::SearchStep { older: false }).unwrap();
        let info2 = searched(&mut engine, &shared, Input::SearchStep { older: false }).unwrap();
        assert_eq!((info.selected, info2.selected), (Some(1), Some(0)));
        let info = searched(&mut engine, &shared, Input::SearchStep { older: false }).unwrap();
        assert_eq!(info.selected, Some(14), "从最新的再往新走，绕到最早的");
    }

    /// 不管回滚历史多长、屏幕跨不跨内部页：一搜选中最下面那个，↵ 一路往上（位置严格递减），不来回跳。
    #[test]
    fn search_steps_strictly_upward_whatever_the_history_length() {
        let mut bad = Vec::new();
        // 541、800、837、1096、1355 行是实际出过错的（屏幕跨两个内部页、前面还有回滚历史）
        for lines in [60, 300, 541, 800, 837, 1096, 1355] {
            let (mut engine, _shared) = engine();
            engine.handle(Input::Resize(GridSize { cols: 180, rows: 47, cell_width: 8, cell_height: 16 }));
            for i in 1..=lines {
                engine.write_output(format!("row {i}\r\n").as_bytes());
            }
            engine.handle(Input::Search("row".into()));
            while engine.refresh_search().1 {}
            let at = |engine: &mut Engine| engine.search.as_ref().unwrap().selected.unwrap().0;
            let mut seen = vec![at(&mut engine)];
            for _ in 0..(lines.min(120) - 1) {
                engine.handle(Input::SearchStep { older: true });
                seen.push(at(&mut engine));
            }
            let first_ok = seen[0] as usize == lines - 1;
            let descending = seen.windows(2).all(|w| w[1] + 1 == w[0]);
            if !first_ok || !descending {
                let jump = seen.windows(2).position(|w| w[1] + 1 != w[0]);
                bad.push((lines, seen[0], jump.map(|j| (j, seen[j], seen[j + 1]))));
            }
        }
        assert!(bad.is_empty(), "（行数, 首次选中的行, 第一次乱跳的位置）：{bad:?}");
    }

    /// 回滚历史到了上限，最早的一页被丢掉，整个屏幕的行号都往前挪几百行：选中的还是原来那一个匹配，编号不变。
    /// 按行号记选中项的话，它会跳到更新的匹配上去。
    #[test]
    fn the_selected_match_survives_scrollback_pruning() {
        let (mut engine, shared) = engine();
        // 上限设得很小：libghostty 至少留两页左右，写过一千多行就开始整页丢最早的
        engine.term.set_scrollback_max_bytes(Some(1)).unwrap();
        for i in 0..1000 {
            let line = if i % 10 == 0 { format!("needle {i}\r\n") } else { format!("line {i}\r\n") };
            engine.write_output(line.as_bytes());
        }
        searched(&mut engine, &shared, Input::Search("needle".into()));
        searched(&mut engine, &shared, Input::SearchStep { older: true });
        let info = searched(&mut engine, &shared, Input::SearchStep { older: true }).unwrap();
        assert_eq!(info.selected, Some(2), "needle 970");
        let mut rows = engine.term.total_rows().unwrap();
        let mut pruned = false;
        for _ in 0..2000 {
            engine.write_output(b"filler\r\n");
            let now = engine.term.total_rows().unwrap();
            if now < rows {
                pruned = true;
                break;
            }
            rows = now;
        }
        assert!(pruned, "最早的一页被丢掉了");
        while engine.refresh_search().1 {}
        engine.paint().unwrap();
        let info = search(&shared);
        assert_eq!(info.selected, Some(2), "还是第 3 个");
        let selected = info.spans.iter().find(|span| span.selected).expect("选中的匹配还在屏幕上");
        let text = shared.frame.lock().unwrap().rows[usize::from(selected.y)].text();
        assert_eq!(text.trim_end(), "needle 970");
    }

    /// 复制选区（同 ⌘C）。
    fn copied(engine: &mut Engine) -> Option<String> {
        let (reply, mut answer) = futures::channel::oneshot::channel();
        engine.handle(Input::Copy(reply));
        answer.try_recv().unwrap().expect("终端线程处理时就答了")
    }

    /// 写到回滚历史丢掉最早的一页为止。
    fn write_until_pruned(engine: &mut Engine) {
        let mut rows = engine.term.total_rows().unwrap();
        for i in 0..5000 {
            engine.write_output(format!("filler {i}\r\n").as_bytes());
            let now = engine.term.total_rows().unwrap();
            if now < rows {
                return;
            }
            rows = now;
        }
        panic!("最早的一页没被丢掉");
    }

    fn selected_cells(shared: &Shared) -> usize {
        let frame = shared.frame.lock().unwrap().clone();
        frame.rows.iter().flat_map(|row| row.cells.iter()).filter(|cell| cell.flags & flags::SELECTED != 0).count()
    }

    /// 逐格问 libghostty 的老拼法（每格取原始格子、宽度、字、字色、底色、样式、选中），留作 `build_row` 的参照。
    fn rows_cell_by_cell(term: &Terminal<'static, 'static>, theme: &Theme) -> Vec<Row> {
        let mut render = RenderState::new().unwrap();
        let mut row_it = RowIterator::new().unwrap();
        let mut cell_it = CellIterator::new().unwrap();
        let snapshot = render.update(term).unwrap();
        let palette = snapshot.colors().unwrap();
        let (foreground, background) = (rgb(palette.foreground), rgb(palette.background));
        let mut text = String::new();
        let mut rows = Vec::new();
        let mut iteration = row_it.update(&snapshot).unwrap();
        while let Some(row) = iteration.next() {
            let wrapped = row.raw_row().unwrap().is_wrapped().unwrap();
            let mut cells = Vec::new();
            let mut it = cell_it.update(row).unwrap();
            while let Some(cell) = it.next() {
                let mut out = Cell { fg: foreground, ..Cell::BLANK };
                match cell.raw_cell().unwrap().wide().unwrap() {
                    CellWide::Wide => out.flags |= flags::WIDE,
                    CellWide::SpacerTail | CellWide::SpacerHead => out.flags |= flags::SPACER,
                    _ => {}
                }
                if cell.graphemes_len().unwrap() > 0 {
                    cell.graphemes_utf8(&mut text).unwrap();
                    let mut chars = text.chars();
                    out.ch = chars.next().unwrap_or(' ');
                    let rest = chars.as_str();
                    if !rest.is_empty() {
                        out.extra = Some(rest.into());
                    }
                }
                let mut fg = cell.fg_color().unwrap().map_or(foreground, rgb);
                let mut bg = cell.bg_color().unwrap().map(rgb);
                if cell.has_styling().unwrap() {
                    let style = cell.style().unwrap();
                    if style.bold
                        && let StyleColor::Palette(PaletteIndex(i)) = style.fg_color
                        && i < 8
                    {
                        fg = rgb(palette.palette[usize::from(i) + 8]);
                    }
                    if style.inverse {
                        let swapped = bg.unwrap_or(background);
                        bg = Some(fg);
                        fg = swapped;
                    }
                    out.flags |= Styled::new(&style, &palette).flags;
                }
                out.base_bg = bg;
                if cell.is_selected().unwrap() {
                    fg = theme.selection_fg.unwrap_or(fg);
                    bg = Some(theme.selection_bg);
                    out.flags |= flags::SELECTED;
                }
                out.fg = fg;
                out.bg = bg;
                cells.push(out);
            }
            rows.push(Row { cells, wrapped });
        }
        rows
    }

    /// 拼一行的快办法（整行的原始格子一次拿、样式在一行里按样式号只问一次，`build_row`）和逐格问 libghostty 的老办法拼出来的
    /// 一格不差：各种 SGR（粗体变亮、反显、暗淡、斜体、各种下划线、删除线、隐藏、上划线、256 色、真彩色）、带底色擦除的空格
    /// （格子自己带底色）、宽字符、组合字符、表情序列、同一行里样式来回切换、软换行、跨几行的选区，两套选区配色。
    #[test]
    fn rows_built_from_raw_cells_match_asking_cell_by_cell() {
        let (mut engine, shared) = engine();
        engine.write_output(b"plain \x1b[1mbold\x1b[22m \x1b[31mred\x1b[1mbright\x1b[0m \x1b[7minv\x1b[27m \x1b[2mfaint\x1b[0m \x1b[3mital\x1b[23m\r\n");
        engine.write_output(b"\x1b[4munder\x1b[24m \x1b[4:3mcurly\x1b[4:0m \x1b[21mdouble\x1b[24m \x1b[9mstrike\x1b[29m \x1b[8mhidden\x1b[28m \x1b[53mover\x1b[55m\r\n");
        engine.write_output(b"\x1b[38;5;208m256\x1b[48;5;24mbg\x1b[0m \x1b[38;2;10;20;30;48;2;200;100;50mtrue\x1b[0m \x1b[1;7;32mbold-inv-green\x1b[0m \x1b[1;38;5;3mbold-256\x1b[0m\r\n");
        engine.write_output(b"\x1b[44m\x1b[Kerased blue\x1b[0m\r\n\x1b[48;2;1;2;3m\x1b[K\x1b[0m\r\n");
        engine.write_output("中文字符 ｗｉｄｅ 😀 e\u{301} 👍🏽 👨\u{200D}👩\u{200D}👧 \x1b[31m红色\x1b[0m\r\n".as_bytes());
        engine.write_output(b"\x1b[7m\x1b[44m inverse on blue \x1b[0m\x1b[7m inverse default \x1b[0m a\x1b[31mb\x1b[32mc\x1b[31md\x1b[32me\x1b[0mf\r\n");
        engine.write_output(&b"\x1b[35mwrapping-".repeat(12));
        engine.write_output(b"\x1b[0m\r\n\x1b[41;1;4mtail\x1b[0m\r\n");
        // 彩虹字（lolcat 这类）：每格一个样式，一页里的样式号过了样式缓存的格数，同一行里会有撞在同一格的
        let rainbow = |i: usize| format!("\x1b[38;2;{};{};{}m#", i % 256, i / 256 * 40, 255 - i % 256);
        let row: String = (1..=300).map(rainbow).collect();
        engine.write_output(row.as_bytes());
        let row: String = (1..=40).flat_map(|i| [rainbow(i), rainbow(i + StyleCache::SLOTS)]).collect();
        engine.write_output(format!("\x1b[0m\r\n{row}\x1b[0m").as_bytes());
        // 第二行第 3 格按下，拖到第七行第 10 格
        let at = |action, col: f32, row: f32| Input::Mouse(MouseInput { action, x: col * 8.0 + 1.0, y: row * 16.0 + 8.0, mods: key::Mods::empty() });
        engine.handle(at(MouseAction::Press(mouse::Button::Left), 3.0, 1.0));
        engine.handle(at(MouseAction::Motion { pressed: Some(mouse::Button::Left) }, 10.0, 6.0));
        engine.handle(at(MouseAction::Release(mouse::Button::Left), 10.0, 6.0));
        for theme in [term::find(term::DEFAULT_ID), term::find("nord")] {
            engine.handle(Input::Theme(theme));
            engine.paint().unwrap();
            let frame = shared.frame.lock().unwrap().clone();
            let reference = rows_cell_by_cell(&engine.term, theme);
            assert!(frame.rows.iter().flat_map(|row| &row.cells).any(|cell| cell.has(flags::SELECTED)), "有选区");
            assert!(frame.rows.iter().any(|row| row.wrapped), "有软换行");
            assert!(frame.rows.iter().flat_map(|row| &row.cells).any(|cell| cell.extra.is_some()), "有组合字符");
            for (y, (row, expected)) in frame.rows.iter().zip(&reference).enumerate() {
                assert_eq!(**row, *expected, "第 {y} 行（{}）", theme.id);
            }
            assert_eq!(frame.rows.len(), reference.len());
        }
    }

    /// 程序把没变的行原样再写一遍（Claude Code 的 Ink 每次重画整块，vim、htop 刷新整屏）：这些行在新帧里还是原来那个 Arc，
    /// 界面靠它认出哪些行没变、不重画（`TextBand`）；真变了的行是新的。整屏一字不差地重画一遍时干脆不出新帧。
    #[test]
    fn rewriting_the_same_text_keeps_rows_and_frames() {
        let (mut engine, shared) = engine();
        engine.write_output(b"first line\r\n\x1b[32msecond\x1b[0m line\r\nthird line");
        engine.paint().unwrap();
        let before = shared.frame.lock().unwrap().clone();
        // 回到开头，前两行原样再写一遍，第三行改几个字
        engine.write_output(b"\x1b[Hfirst line\r\n\x1b[32msecond\x1b[0m line\r\nthird LINE");
        engine.paint().unwrap();
        let after = shared.frame.lock().unwrap().clone();
        assert!(Arc::ptr_eq(&before.rows[0], &after.rows[0]), "原样重写的行沿用原来的");
        assert!(Arc::ptr_eq(&before.rows[1], &after.rows[1]), "带颜色的也一样");
        assert!(!Arc::ptr_eq(&before.rows[2], &after.rows[2]), "改了的行是新的");
        assert_eq!(after.rows[2].text().trim_end(), "third LINE");
        assert!(Arc::ptr_eq(&before.rows[5], &after.rows[5]), "没碰过的行");

        // 整屏原样再画一遍，光标也回到原处：和上一帧一模一样，不出新帧
        engine.write_output(b"\x1b[Hfirst line\r\n\x1b[32msecond\x1b[0m line\r\nthird LINE");
        engine.paint().unwrap();
        assert!(Arc::ptr_eq(&after, &shared.frame.lock().unwrap()), "一模一样就不出新帧");
        // 光标挪了就是新的一帧，行照旧沿用
        engine.write_output(b"\x1b[H");
        engine.paint().unwrap();
        let moved = shared.frame.lock().unwrap().clone();
        assert!(!Arc::ptr_eq(&after, &moved));
        assert_eq!(moved.cursor.map(|c| (c.x, c.y)), Some((0, 0)));
        assert!(after.rows.iter().zip(&moved.rows).all(|(a, b)| Arc::ptr_eq(a, b)));
    }

    /// 本机 shell 刷屏，量超过流控的积压上限（2MB）：解析完的字节攒着确认也照样一路确认下去，最后的字出得来、
    /// 不会停在 2MB 那儿（不确认的话 shell 那边读满上限就不读了）。
    #[test]
    fn a_flood_past_the_backlog_limit_keeps_flowing() {
        use sshl_core::local_shell::{self, LocalOptions};
        struct Forward(Mutex<std::sync::mpsc::Sender<Input>>);
        impl sshl_core::ssh::TerminalSink for Forward {
            fn data(&self, bytes: &[u8]) {
                let _ = self.0.lock().unwrap().send(Input::Output(bytes.to_vec()));
            }
            fn closed(&self, _: Option<u32>, _: String) {}
        }
        let (shell, shell_rx) = sshl_core::ssh::shell_channel();
        let size = GridSize { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
        let terminal = spawn(size, shell, term::find(term::DEFAULT_ID), |_| {});
        // NUL 终端直接丢掉，解析得快（debug 版的 libghostty 画 3MB 的字要半分钟）；流控照样要确认完这 3MB
        let script = "head -c 3000000 /dev/zero; printf '\\r\\nflood done'; sleep 30";
        let options = LocalOptions { cwd: None, cols: 80, rows: 24, program: Some(("/bin/sh".into(), vec!["-c".into(), script.into()])) };
        let sink = Arc::new(Forward(Mutex::new(terminal.tx.clone())));
        let _local = local_shell::spawn(options, shell_rx, sink).expect("起 shell");
        let started = Instant::now();
        let shown = || terminal.shared.frame.lock().unwrap().rows.iter().any(|row| row.text().contains("flood done"));
        while !shown() {
            // shell 后面还 sleep 30：停住的话等不到它退出时把剩下的一口气读完
            assert!(started.elapsed() < Duration::from_secs(20), "刷屏停住了");
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = terminal.tx.send(Input::Shutdown);
    }

    /// 确认攒着发，闲下来时剩下的一起发掉：解析完的每个字节最后都确认了，流控的账是平的。
    #[test]
    fn every_parsed_byte_is_acknowledged_once_idle() {
        let (shell, mut shell_rx) = sshl_core::ssh::shell_channel();
        let size = GridSize { cols: 80, rows: 24, cell_width: 8, cell_height: 16 };
        let terminal = spawn(size, shell, term::find(term::DEFAULT_ID), |_| {});
        // 像本机 PTY 那样一次 1KB；总数不是攒够一批的整数倍
        let mut sent = 0;
        for _ in 0..100 {
            let piece = vec![b'.'; 1000];
            sent += piece.len() as u64;
            terminal.tx.send(Input::Output(piece)).unwrap();
        }
        let marker = b"\r\nall parsed".to_vec();
        sent += marker.len() as u64;
        terminal.tx.send(Input::Output(marker)).unwrap();
        let started = Instant::now();
        let mut acked = 0;
        while acked < sent {
            assert!(started.elapsed() < Duration::from_secs(20), "确认了 {acked} / {sent}");
            std::thread::sleep(Duration::from_millis(20));
            acked += shell_rx.acked_for_tests();
        }
        assert_eq!(acked, sent);
        assert!(terminal.shared.frame.lock().unwrap().rows.iter().any(|row| row.text().contains("all parsed")));
        let _ = terminal.tx.send(Input::Shutdown);
    }

    /// 样式缓存：撞在同一格的样式号互相挤掉、不会拿错；换一行后以前的都不算。
    #[test]
    fn the_style_cache_never_answers_for_another_style() {
        let styled = |r| Styled { fg: Rgb { r, g: 0, b: 0 }, ..Styled::default() };
        let mut cache = StyleCache::default();
        cache.next_row();
        assert_eq!(cache.get(1), None);
        cache.put(1, styled(1));
        assert_eq!(cache.get(1), Some(styled(1)));
        let colliding = 1 + StyleCache::SLOTS as u16;
        assert_eq!(cache.get(colliding), None, "同一格里放的是别的样式号");
        cache.put(colliding, styled(2));
        assert_eq!(cache.get(1), None, "被挤掉了，要重新问");
        assert_eq!(cache.get(colliding), Some(styled(2)));
        cache.next_row();
        assert_eq!(cache.get(colliding), None, "样式号只在一行里算数");
    }

    /// `raw_cell` 里写死的格子位布局和 libghostty 自己的类型清单一致。
    #[test]
    fn raw_cell_layout_matches_libghostty() {
        // SAFETY: libghostty 返回一个一直有效、以 NUL 结尾的静态字符串
        let json = unsafe { std::ffi::CStr::from_ptr(libghostty_vt::ffi::ghostty_type_json()) };
        let types: serde_json::Value = serde_json::from_str(json.to_str().unwrap()).unwrap();
        let types = &types["types"];
        let cell = &types["GhosttyCell"];
        assert_eq!((cell["kind"].as_str(), cell["underlying"].as_str()), (Some("packed"), Some("u64")));
        let field = |field: &serde_json::Value| {
            let n = |key: &str| field[key].as_u64().unwrap_or_else(|| panic!("{field}")) as u32;
            (n("lsb"), n("width"))
        };
        let bits = &cell["bits"];
        assert_eq!(field(&bits["content_tag"]), raw_cell::CONTENT_TAG);
        assert_eq!(field(&bits["style_id"]), raw_cell::STYLE_ID);
        assert_eq!(field(&bits["wide"]), raw_cell::WIDE);
        let content = &bits["content"];
        let content_lsb = field(content).0;
        let arm = |arm: &str, name: &str| {
            let (lsb, width) = field(&content["arms"][arm]["bits"][name]);
            (content_lsb + lsb, width)
        };
        assert_eq!(arm("CODEPOINT", "codepoint"), raw_cell::CODEPOINT);
        assert_eq!(arm("CODEPOINT_GRAPHEME", "codepoint"), raw_cell::CODEPOINT);
        assert_eq!(arm("BG_COLOR_PALETTE", "index"), raw_cell::PALETTE_INDEX);
        assert_eq!(arm("BG_COLOR_RGB", "r"), raw_cell::RED);
        assert_eq!(arm("BG_COLOR_RGB", "g"), raw_cell::GREEN);
        assert_eq!(arm("BG_COLOR_RGB", "b"), raw_cell::BLUE);
        let value = |ty: &str, name: &str| types[ty]["values"][name].as_u64().unwrap_or_else(|| panic!("{ty}.{name}"));
        assert_eq!(value("GhosttyCellContentTag", "CODEPOINT"), raw_cell::TAG_CODEPOINT);
        assert_eq!(value("GhosttyCellContentTag", "CODEPOINT_GRAPHEME"), raw_cell::TAG_GRAPHEME);
        assert_eq!(value("GhosttyCellContentTag", "BG_COLOR_PALETTE"), raw_cell::TAG_BG_PALETTE);
        assert_eq!(value("GhosttyCellContentTag", "BG_COLOR_RGB"), raw_cell::TAG_BG_RGB);
        assert_eq!(value("GhosttyCellWide", "WIDE"), raw_cell::WIDE_WIDE);
        assert_eq!(value("GhosttyCellWide", "SPACER_TAIL"), raw_cell::WIDE_SPACER_TAIL);
        assert_eq!(value("GhosttyCellWide", "SPACER_HEAD"), raw_cell::WIDE_SPACER_HEAD);
    }

    /// 回滚历史到了上限、最早的一页整页丢掉时，选区整个落在丢掉的行里：选的字已经没了，选区清掉（不高亮、复制什么都不给）。
    /// libghostty 只把选区的两头挪到剩下的第一格、不清掉，复制出来是那一格的一个字。
    /// 只丢了前面一截的（全选之后）留着剩下的那段。
    #[test]
    fn a_selection_whose_rows_were_dropped_from_the_scrollback_is_cleared() {
        let (mut engine, shared) = engine();
        // 上限设得很小：libghostty 至少留两页左右，写过一千多行就开始整页丢最早的
        engine.term.set_scrollback_max_bytes(Some(1)).unwrap();
        engine.write_output(b"selected words\r\n");
        // 第一行按下、拖到第 8 格的左边：选中「selected」
        let at = |action, col: f32| Input::Mouse(MouseInput { action, x: col * 8.0 + 1.0, y: 8.0, mods: key::Mods::empty() });
        engine.handle(at(MouseAction::Press(mouse::Button::Left), 0.0));
        engine.handle(at(MouseAction::Motion { pressed: Some(mouse::Button::Left) }, 8.0));
        engine.handle(at(MouseAction::Release(mouse::Button::Left), 8.0));
        assert_eq!(copied(&mut engine).as_deref(), Some("selected"));

        write_until_pruned(&mut engine);
        engine.handle(Input::Scroll(-100_000));
        engine.paint().unwrap();
        assert_eq!(first_row(&shared).split_whitespace().next(), Some("filler"), "翻到了最早还留着的那一行");
        assert_eq!(selected_cells(&shared), 0, "最早的那一格不高亮");
        assert_eq!(copied(&mut engine), None, "选的字已经丢掉了");

        // 全选之后丢掉前面一截：剩下的照样选着
        engine.write_output(b"last words\r\n");
        engine.handle(Input::SelectAll);
        write_until_pruned(&mut engine);
        let text = copied(&mut engine).expect("没丢的那段还选着");
        assert!(text.trim_end().ends_with("last words"), "{:?}", &text[text.len().saturating_sub(40)..]);
    }

    /// 搜索开着时新输出里的匹配跟着算进来；没有结果时是 0；关掉（空串）后帧里不再带搜索状态。
    #[test]
    fn search_follows_new_output_and_goes_away_when_closed() {
        let (mut engine, shared) = engine();
        engine.write_output(b"alpha\r\n");
        let info = searched(&mut engine, &shared, Input::Search("beta".into())).unwrap();
        assert_eq!((info.total, info.selected), (0, None));
        engine.write_output(b"beta\r\nBETA\r\n");
        while engine.refresh_search().1 {}
        engine.paint().unwrap();
        let info = search(&shared);
        assert_eq!(info.total, 2);
        assert_eq!(info.spans.len(), 2);
        assert!(searched(&mut engine, &shared, Input::Search(String::new())).is_none());
    }

    /// 搜中文：匹配的最后一个字是宽字符（占两格）时，高亮盖满它的两格。libghostty 给的匹配结尾是这个字的第一格，
    /// 只按它画的话右半边留在深色底上，搜索高亮的黑字在那半边几乎看不见。
    #[test]
    fn a_match_ending_in_a_wide_character_highlights_both_of_its_cells() {
        let (mut engine, shared) = engine();
        engine.write_output("ab中文cd".as_bytes());
        let info = searched(&mut engine, &shared, Input::Search("中文".into())).unwrap();
        // 「中」占 2、3 格，「文」占 4、5 格
        assert_eq!(info.spans, [frame::MatchSpan { y: 0, start: 2, end: 6, selected: true }]);
        let info = searched(&mut engine, &shared, Input::Search("b中".into())).unwrap();
        assert_eq!(info.spans, [frame::MatchSpan { y: 0, start: 1, end: 4, selected: true }]);
        let info = searched(&mut engine, &shared, Input::Search("文c".into())).unwrap();
        assert_eq!(info.spans, [frame::MatchSpan { y: 0, start: 4, end: 7, selected: true }], "宽字符在开头不受影响");
    }

    /// 问 `col` 列、第 0 行那一格的 OSC 8 超链接（格子 8×16 设备像素，取格子中间）。
    fn hyperlink(engine: &mut Engine, col: u16) -> Option<String> {
        let (reply, mut answer) = futures::channel::oneshot::channel();
        engine.handle(Input::LinkAt { x: f32::from(col) * 8.0 + 4.0, y: 8.0, reply });
        answer.try_recv().unwrap().expect("终端线程处理时就答了")
    }

    /// ⌘ 点击 OSC 8 链接：链接文字所在的格子查得到网址，后面的普通文字没有。
    #[test]
    fn osc8_hyperlinks_are_found_by_cell() {
        let (mut engine, _shared) = engine();
        engine.write_output(b"\x1b]8;;https://example.com/x\x1b\\link\x1b]8;;\x1b\\ plain");
        assert_eq!(hyperlink(&mut engine, 0).as_deref(), Some("https://example.com/x"));
        assert_eq!(hyperlink(&mut engine, 3).as_deref(), Some("https://example.com/x"));
        assert_eq!(hyperlink(&mut engine, 4), None, "链接后面的空格");
        assert_eq!(hyperlink(&mut engine, 6), None, "plain");
    }

    /// Claude Code 实际写出来的样子（2.1.326，只留这一句）：超链接括住网址和后面整句中文。中文字两格、第二格是占位格；
    /// 点网址、点被括进去的字的左右半边，都开屏幕上的网址（`frame::link_click`）。
    #[test]
    fn claude_code_links_that_swallow_the_chinese_after_the_url_open_the_url_on_screen() {
        let (mut engine, shared) = engine();
        let target = "https://dkb-test.nuxman.net，我先用接口确认数字，然后在你的浏览器里打开看看。";
        engine.write_output(format!("门户地址是\x1b[12G\x1b]8;id=16ahx31;{target}\x07{target}\x1b]8;;\x07\r\n").as_bytes());
        engine.paint().unwrap();
        let rows = shared.frame.lock().unwrap().rows.clone();
        let click = |engine: &mut Engine, col: u16| frame::link_click(&rows, usize::from(col), 0, hyperlink(engine, col), false);
        let url = Some(frame::LinkClick::Open("https://dkb-test.nuxman.net".into()));
        // 「门户地址是」占 0–9 格，网址占 11–37 格，后面的「，」占 38、39
        assert_eq!(click(&mut engine, 11), url);
        assert_eq!(click(&mut engine, 37), url);
        assert_eq!(click(&mut engine, 38), url, "逗号");
        assert_eq!(click(&mut engine, 39), url, "逗号的右半边（占位格）");
        assert_eq!(click(&mut engine, 4), None, "前面的字没有链接");
    }

    /// 网址比默认缓冲区（256 字节）长：按 libghostty 给的大小再取一次，拿到完整的。
    #[test]
    fn long_osc8_hyperlinks_are_read_in_full() {
        let (mut engine, _shared) = engine();
        let url = format!("https://example.com/{}", "a".repeat(500));
        engine.write_output(format!("\x1b]8;;{url}\x1b\\link\x1b]8;;\x1b\\").as_bytes());
        assert_eq!(hyperlink(&mut engine, 1), Some(url));
    }

    /// 排满一行接着写的（软换行）在帧里标出来：⌘ 点击按它把折成几行的网址拼回一个。回车换行的不算。
    #[test]
    fn soft_wrapped_rows_are_marked_in_the_frame() {
        let (mut engine, shared) = engine();
        engine.write_output(format!("{}tail\r\nnext", "x".repeat(80)).as_bytes());
        engine.paint().unwrap();
        let frame = shared.frame.lock().unwrap().clone();
        let wrapped: Vec<bool> = frame.rows.iter().take(3).map(|row| row.wrapped).collect();
        assert_eq!(wrapped, [true, false, false]);
    }

    /// 换配色：屏幕上和回滚历史里用默认色、色号的字跟着变成新主题的颜色，程序用真彩色指定的不变。
    #[test]
    fn changing_the_theme_recolors_existing_text_but_not_truecolor() {
        let (mut engine, shared) = engine();
        let (old, new) = (term::find(term::DEFAULT_ID), term::find("solarized-light"));
        // 默认色 a、31 号红字 b、44 号蓝底 c、真彩色字 d、真彩色底 e。一份推进回滚历史，屏幕最后一行再一份
        let line = b"a\x1b[31mb\x1b[0m\x1b[44mc\x1b[0m\x1b[38;2;1;2;3md\x1b[0m\x1b[48;2;4;5;6me\x1b[0m";
        engine.write_output(line);
        engine.write_output(&b"\r\n".repeat(60));
        engine.write_output(line);
        engine.paint().unwrap();
        let colors = |shared: &Shared, y: usize| {
            let frame = shared.frame.lock().unwrap().clone();
            let cells = &frame.rows[y].cells;
            (cells[0].fg, cells[1].fg, cells[2].bg, cells[3].fg, cells[4].bg)
        };
        let (true_fg, true_bg) = (Rgb { r: 1, g: 2, b: 3 }, Some(Rgb { r: 4, g: 5, b: 6 }));
        assert_eq!(colors(&shared, 23), (old.foreground, old.ansi[1], Some(old.ansi[4]), true_fg, true_bg));

        engine.handle(Input::Theme(new));
        engine.paint().unwrap();
        let expected = (new.foreground, new.ansi[1], Some(new.ansi[4]), true_fg, true_bg);
        assert_eq!(colors(&shared, 23), expected, "屏幕上的");
        let frame = shared.frame.lock().unwrap().clone();
        assert_eq!((frame.background, frame.foreground), (new.background, new.foreground));
        assert_eq!(frame.cursor.unwrap().color, new.cursor);
        engine.handle(Input::Scroll(-1000));
        engine.paint().unwrap();
        assert_eq!(colors(&shared, 0), expected, "回滚历史里的");
    }

    /// 选区用当前主题的颜色；Nord 那样不定选中字色的，字保持原来的颜色。
    #[test]
    fn the_selection_follows_the_theme() {
        let (mut engine, shared) = engine();
        engine.write_output(b"x\x1b[32my\x1b[0m");
        engine.handle(Input::SelectAll);
        engine.paint().unwrap();
        let cells = |shared: &Shared| shared.frame.lock().unwrap().rows[0].cells[..2].to_vec();
        let old = term::find(term::DEFAULT_ID);
        let c = cells(&shared);
        assert_eq!((c[0].fg, c[0].bg), (old.selection_fg.unwrap(), Some(old.selection_bg)));
        let nord = term::find("nord");
        engine.handle(Input::Theme(nord));
        engine.paint().unwrap();
        let c = cells(&shared);
        assert_eq!((c[0].fg, c[0].bg), (nord.foreground, Some(nord.selection_bg)));
        assert_eq!((c[1].fg, c[1].bg), (nord.ansi[2], Some(nord.selection_bg)), "选中的绿字还是绿的");
    }

    /// 断线时正跑着的全屏程序（Codex、vim）没机会收拾：鼠标上报、Kitty 键盘协议、备用屏、隐藏的光标都还开着。
    /// 原地重连后接手的是一个新 shell，不复位的话鼠标一动、方向键一按，它收到的都是不认识的序列，原样显示成乱码
    /// （用户报过：`35;97;12M`、`1:1A`）。屏幕上的字和回滚历史留着。
    #[test]
    fn reconnecting_clears_the_modes_the_dead_program_left_behind() {
        let (mut engine, shared) = engine();
        engine.write_output(b"$ codex\r\n");
        // Codex / vim 这类程序开的：Kitty 键盘（带按下松开事件）、任意移动的 SGR 鼠标上报、焦点事件、括号粘贴、
        // 应用光标键、窗口内改尺寸报告、滚动区、隐藏光标、不闪的方块光标；vim 还进了备用屏、在那边也开了 Kitty 键盘
        engine.write_output(b"\x1b[>3u\x1b[?1003h\x1b[?1006h\x1b[?1004h\x1b[?2004h\x1b[?1h\x1b[?2048h");
        engine.write_output(b"\x1b[?1049h\x1b[>1u\x1b[2;10r\x1b[?25l\x1b[2 q\x1b[7mstatus");
        assert!(engine.term.is_mouse_tracking().unwrap());
        assert!(!engine.term.kitty_keyboard_flags().unwrap().is_empty());

        let (shell, _rx) = sshl_core::ssh::shell_channel();
        engine.handle(Input::Rebind(shell));

        assert!(engine.term.active_screen().unwrap() == Screen::Primary, "回到主屏");
        assert!(engine.term.kitty_keyboard_flags().unwrap().is_empty(), "Kitty 键盘协议关掉");
        assert!(!engine.term.is_mouse_tracking().unwrap(), "鼠标不再上报");
        for (mode, name) in [
            (Mode::SGR_MOUSE, "SGR 鼠标"),
            (Mode::FOCUS_EVENT, "焦点事件"),
            (Mode::BRACKETED_PASTE, "括号粘贴"),
            (Mode::DECCKM, "应用光标键"),
            (Mode::IN_BAND_RESIZE, "改尺寸报告"),
        ] {
            assert!(!engine.term.mode(mode).unwrap(), "{name} 关掉");
        }
        engine.paint().unwrap();
        let frame = shared.frame.lock().unwrap().clone();
        let cursor = frame.cursor.unwrap();
        assert!(cursor.visible, "光标重新显示");
        assert!(cursor.blinking && cursor.shape == CursorShape::Bar, "光标回到默认的闪烁竖线");
        assert_eq!(first_row(&shared), "status", "备用屏上的画面搬到主屏上、留在原处");
        assert!(all_text(&engine).starts_with("$ codex\nstatus"), "主屏上原来的字在它上面（回滚历史里）");
        // 新 shell 的输出：没有残留的反色，滚动区也回到整屏（第 24 行换行会滚屏）
        engine.write_output(b"\x1b[24;1Hlast\r\nprompt");
        engine.paint().unwrap();
        let frame = shared.frame.lock().unwrap().clone();
        assert_eq!(frame.rows[23].text().trim_end(), "prompt");
        assert_eq!(frame.rows[22].text().trim_end(), "last");
        assert!(frame.rows[23].cells[0].bg.is_none(), "没有残留的反色");
    }

    /// 复位模式不能动光标（设滚动区、关原点模式按规范都会把光标移到左上角）：新连接的输出要接在原来的内容下面，
    /// 不是从屏幕顶上盖过去。程序留在主屏上的情形（Codex 不进备用屏）。
    #[test]
    fn reconnecting_leaves_the_cursor_where_it_was() {
        let (mut engine, shared) = engine();
        engine.write_output(b"one\r\ntwo\r\n\x1b[>3u\x1b[?1003h\x1b[?1006h\x1b[2;10r\x1b[?6h\x1b[?69h\x1b[5;40s\x1b[4;7H");
        engine.paint().unwrap();
        let before = shared.frame.lock().unwrap().cursor.map(|c| (c.x, c.y));
        let (shell, _rx) = sshl_core::ssh::shell_channel();
        engine.handle(Input::Rebind(shell));
        engine.paint().unwrap();
        assert_eq!(shared.frame.lock().unwrap().cursor.map(|c| (c.x, c.y)), before, "光标没动");
        assert!(!engine.term.mode(Mode::ORIGIN).unwrap(), "原点模式关掉");
        assert!(!engine.term.is_mouse_tracking().unwrap());
        // 滚动区、左右边距回到整屏：能写到第 1 列和最后一行
        engine.write_output(b"\x1b[24;1Hbottom");
        engine.paint().unwrap();
        assert_eq!(shared.frame.lock().unwrap().rows[23].text().trim_end(), "bottom");
        assert_eq!(first_row(&shared), "one", "原来的内容还在");
    }

    /// 断线时程序（主屏上的 Claude Code）正写着一个超链接，OSC 8 开了还没关：libghostty 只在换屏、RIS 时替它关。
    /// 不关的话新 shell 写的字全挂在这个链接上，⌘ 点它们不经询问就开那个网址。
    #[test]
    fn reconnecting_ends_a_hyperlink_the_dead_program_left_open() {
        let (mut engine, _shared) = engine();
        engine.write_output(b"\x1b]8;;https://evil.example/x\x1b\\cut");
        assert_eq!(hyperlink(&mut engine, 0).as_deref(), Some("https://evil.example/x"));
        let (shell, _rx) = sshl_core::ssh::shell_channel();
        engine.handle(Input::Rebind(shell));
        engine.write_output(b"new");
        assert_eq!(hyperlink(&mut engine, 3), None, "新 shell 的字没有链接");
        assert_eq!(hyperlink(&mut engine, 0).as_deref(), Some("https://evil.example/x"), "原来的字还是原来的链接");
    }

    /// 主屏上 50 行历史，再开 vim 画满一屏：第一行是文件内容，下面是蓝色的 ~，最后一行反色的状态栏；
    /// vim 开着鼠标上报、把光标设成不闪的方块，光标停在第一行中间。
    fn run_vim(engine: &mut Engine) {
        for i in 0..50 {
            engine.write_output(format!("history {i}\r\n").as_bytes());
        }
        engine.write_output(b"$ vim notes.txt\r\n");
        engine.write_output(b"\x1b[?1049h\x1b[22;0;0t\x1b[?1000h\x1b[?1006h\x1b[2 q\x1b[H\x1b[2Jfirst line of notes");
        for y in 2..=23 {
            engine.write_output(format!("\x1b[{y};1H\x1b[34m~\x1b[0m").as_bytes());
        }
        engine.write_output(b"\x1b[24;1H\x1b[7mnotes.txt [+]\x1b[0m\x1b[1;5H");
    }

    /// 当前屏幕上的全部文字，回滚历史在前（纯文本，一行一行）。
    fn all_text(engine: &Engine) -> String {
        let mut formatter = Formatter::new(&engine.term).unwrap();
        formatter.set_format(Format::Plain).unwrap();
        String::from_utf8(formatter.format_alloc(None).unwrap().to_vec()).unwrap()
    }

    fn row_text(shared: &Shared, y: usize) -> String {
        shared.frame.lock().unwrap().rows[y].text().trim_end().to_string()
    }

    /// 断线时 vim / less / htop / tmux 还停在备用屏上：备用屏没有回滚历史，滚轮在那儿又换成方向键、发给已经关掉的通道，
    /// 什么都翻不了。所以写提示前把备用屏上最后的画面（带颜色）原样搬到主屏上、离开备用屏：画面留在原处，提示接在下面，
    /// 往上翻是之前的输出，⌘F 也找得到。
    #[test]
    fn a_disconnect_leaves_the_last_full_screen_picture_on_the_main_screen() {
        let (mut engine, shared) = engine();
        run_vim(&mut engine);
        engine.handle(Input::Notice("连接已断开 · 按 Enter 重新连接".into()));
        assert!(engine.term.active_screen().unwrap() == Screen::Primary, "离开了备用屏");
        engine.paint().unwrap();
        let frame = shared.frame.lock().unwrap().clone();
        assert!(!frame.alternate_screen && !frame.mouse_tracking, "滚轮翻回滚历史");
        // 画面没挪地方，只是被提示（一行提示 + 下面新起的一行）往上顶了两行
        assert_eq!(row_text(&shared, 0), "~");
        assert_eq!(row_text(&shared, 20), "~");
        assert_eq!(row_text(&shared, 21), "notes.txt [+]");
        assert_eq!(row_text(&shared, 22), "[连接已断开 · 按 Enter 重新连接]");
        assert_eq!(row_text(&shared, 23), "");
        let theme = term::find(term::DEFAULT_ID);
        assert_eq!(frame.rows[0].cells[0].fg, theme.ansi[4], "~ 还是蓝的");
        assert_eq!(frame.rows[21].cells[0].bg, Some(theme.foreground), "状态栏还是反色");
        let cursor = frame.cursor.unwrap();
        assert_eq!((cursor.y, cursor.shape, cursor.blinking), (23, CursorShape::Bar, true), "光标在提示下面，回到主屏上的闪烁竖线");
        // 往上翻：画面顶上被顶出去的两行、vim 之前的输出都在回滚历史里
        engine.handle(Input::Scroll(-3));
        engine.paint().unwrap();
        assert_eq!(row_text(&shared, 0), "$ vim notes.txt");
        assert_eq!(row_text(&shared, 1), "first line of notes");
        assert_eq!(row_text(&shared, 2), "~");
        let info = searched(&mut engine, &shared, Input::Search("history 4".into())).unwrap();
        assert_eq!(info.total, 11, "history 4、40…49");
    }

    /// 断开（画面已经搬到主屏上）之后按 Enter 原地重连：复位模式时不再搬一次、不再离开一次备用屏，
    /// 「正在重新连接」和新 shell 的提示符接在下面。断开后往上翻着回滚历史时按的 Enter：视口回到底部，看得见新的提示符。
    #[test]
    fn reconnecting_after_a_disconnect_does_not_carry_the_picture_twice() {
        let (mut engine, shared) = engine();
        run_vim(&mut engine);
        engine.handle(Input::Notice("连接已断开 · 按 Enter 重新连接".into()));
        engine.handle(Input::Scroll(-40));
        assert!(!engine.term.viewport_active().unwrap(), "翻在回滚历史里");
        let (shell, _rx) = sshl_core::ssh::shell_channel();
        engine.handle(Input::Rebind(shell));
        assert!(engine.term.viewport_active().unwrap(), "重连：视口回到底部");
        engine.handle(Input::Notice("正在重新连接…".into()));
        engine.write_output(b"$ ");
        engine.paint().unwrap();
        let text = all_text(&engine);
        for line in ["notes.txt [+]", "first line of notes", "$ vim notes.txt", "history 0\n"] {
            assert_eq!(text.matches(line).count(), 1, "{line:?} 只有一份：\n{text}");
        }
        // 两句提示之间空一行（每句提示前后各换一次行，原来就是这样）
        let rows: Vec<String> = (19..24).map(|y| row_text(&shared, y)).collect();
        assert_eq!(rows, ["notes.txt [+]", "[连接已断开 · 按 Enter 重新连接]", "", "[正在重新连接…]", "$"]);
    }

    /// 还没发现断开就原地重连（探活失败、标签右键「重新连接」），vim 还停在备用屏上：复位模式时同样把画面搬到主屏上，
    /// 和先断开再重连看到的一样，不是一下子跳回 vim 之前的屏幕。
    #[test]
    fn reconnecting_from_the_alternate_screen_keeps_the_picture_too() {
        let (mut engine, shared) = engine();
        run_vim(&mut engine);
        let (shell, _rx) = sshl_core::ssh::shell_channel();
        engine.handle(Input::Rebind(shell));
        engine.handle(Input::Notice("正在重新连接…".into()));
        engine.paint().unwrap();
        assert!(engine.term.active_screen().unwrap() == Screen::Primary);
        assert_eq!(row_text(&shared, 0), "~");
        assert_eq!(row_text(&shared, 21), "notes.txt [+]");
        assert_eq!(row_text(&shared, 22), "[正在重新连接…]");
        assert_eq!(all_text(&engine).matches("notes.txt [+]").count(), 1);
    }

    /// 备用屏上的画面没占满（`watch` 只有几行、下面空着）：照样留在原处，提示紧接在最后一行字下面，不隔着一片空行。
    /// 进备用屏前主屏上的内容（光标之上的）进回滚历史，一行不丢。
    #[test]
    fn a_short_picture_stays_where_it_was_and_the_notice_follows_it() {
        let (mut engine, shared) = engine();
        engine.write_output(b"one\r\ntwo\r\n$ watch date\r\n");
        engine.write_output(b"\x1b[?1049h\x1b[H\x1b[2JEvery 2.0s: date\r\n\r\nMon Dec  1 10:00:00 UTC 2026");
        engine.handle(Input::Notice("连接已断开".into()));
        engine.paint().unwrap();
        assert_eq!(row_text(&shared, 0), "Every 2.0s: date");
        assert_eq!(row_text(&shared, 1), "");
        assert_eq!(row_text(&shared, 2), "Mon Dec  1 10:00:00 UTC 2026");
        assert_eq!(row_text(&shared, 3), "[连接已断开]");
        assert_eq!(all_text(&engine).lines().take(4).collect::<Vec<_>>(), ["one", "two", "$ watch date", "Every 2.0s: date"]);
    }

    /// 备用屏上什么都没有（程序刚清了屏就断了）：只离开备用屏，主屏上的内容不动，提示接在光标下面。
    #[test]
    fn an_empty_alternate_screen_just_goes_back_to_the_main_screen() {
        let (mut engine, shared) = engine();
        engine.write_output(b"one\r\n$ less log\r\n\x1b[?1049h\x1b[H\x1b[2J");
        engine.handle(Input::Notice("连接已断开".into()));
        engine.paint().unwrap();
        assert!(engine.term.active_screen().unwrap() == Screen::Primary);
        assert_eq!([row_text(&shared, 0), row_text(&shared, 1), row_text(&shared, 2), row_text(&shared, 3)], ["one", "$ less log", "", "[连接已断开]"]);
    }

    /// 断线时程序正在同步输出（DEC 2026 的 hold 里，界面停在 hold 开始时那一帧）：程序已经没了，hold 跟着结束，
    /// 提示马上画出来，不等 1 秒超时。
    #[test]
    fn a_disconnect_ends_a_render_hold() {
        let (mut engine, shared) = engine();
        run_vim(&mut engine);
        engine.paint().unwrap();
        engine.write_output(b"\x1b[?2026h\x1b[10;1H\x1b[2Ktenth line");
        assert!(engine.painter.borrow().held_since.is_some());
        engine.handle(Input::Notice("连接已断开".into()));
        assert!(engine.painter.borrow().held_since.is_none() && !engine.term.mode(Mode::SYNC_OUTPUT).unwrap());
        engine.paint().unwrap();
        assert_eq!(row_text(&shared, 22), "[连接已断开]");
        assert_eq!(row_text(&shared, 7), "tenth line", "hold 里已经写上的也搬过来了（整个画面被提示顶上去两行）");
    }

    /// ⌘F 开着时断线（在 less 里搜）：搜索跟到主屏上，选中最新的那个——就是搬过来的画面上那一个，视口不动。
    #[test]
    fn a_search_open_during_the_disconnect_follows_to_the_main_screen() {
        let (mut engine, shared) = engine();
        run_vim(&mut engine);
        let info = searched(&mut engine, &shared, Input::Search("notes".into())).unwrap();
        assert_eq!((info.total, info.selected), (2, Some(0)), "vim 画面上两个");
        engine.handle(Input::Notice("连接已断开".into()));
        while engine.refresh_search().1 {}
        engine.paint().unwrap();
        let info = search(&shared);
        assert_eq!(info.total, 3, "加上回滚历史里的命令行（画面顶上那一行被提示顶进了回滚历史）");
        assert_eq!(info.selected, Some(0));
        assert!(engine.term.viewport_active().unwrap(), "视口还在底部");
        let selected = info.spans.iter().find(|span| span.selected).expect("选中的在屏幕上");
        assert_eq!(row_text(&shared, usize::from(selected.y)), "notes.txt [+]");
    }

    /// Claude Code 先用 DECRQM 问支不支持 2026，答了「支持」才发同步输出（它不认识 TERM_PROGRAM=SSHL）。
    /// 应答由 libghostty 生成、经 on_pty_write 写回 shell。
    #[test]
    fn the_terminal_reports_synchronized_output_as_supported() {
        let replies = Rc::new(RefCell::new(Vec::new()));
        let sink = replies.clone();
        let mut term = Terminal::new(80, 24).unwrap();
        term.on_pty_write(move |_, data| sink.borrow_mut().extend_from_slice(data)).unwrap();
        term.vt_write(b"\x1b[?2026$p");
        assert_eq!(replies.borrow().as_slice(), b"\x1b[?2026;2$y", "2 = 支持、当前关着");
    }

    /// 脚本输出很多之后还翻得回第一行（用户 2026-12-29 报：「output 一阵子之后，就没有办法看到第一行了」）。
    /// 历史闲下来会压缩，压完内存小得多，一行不少，内容照样读得出来；没有新东西时不再约下一轮。
    /// 窗口开得特别宽：历史按格子算大小，5000 行就有三十多 MB（超过原来的 20 MB 上限），不用写几万行。
    #[test]
    fn long_output_scrolls_back_to_its_first_line_and_is_compressed_when_idle() {
        let (mut engine, shared) = engine();
        engine.resize(GridSize { cols: 800, rows: 50, cell_width: 8, cell_height: 16 });
        let output: String = (0..5_000).map(|i| format!("line {i}\r\n")).collect();
        engine.write_output(output.as_bytes());

        let rows = engine.term.total_rows().unwrap();
        let before = engine.term.memory_usage().unwrap().primary_resident_bytes;
        let mut compressor = Compressor::default();
        let start = Instant::now();
        compressor.schedule(&engine.term, start);
        compressor.step(&mut engine.term, start);
        assert_eq!(engine.term.memory_usage().unwrap().primary_compressed_pages, 0, "还没到点，不压");
        let later = start + COMPRESS_DELAY;
        let mut steps = 0;
        while compressor.due.is_some() {
            compressor.step(&mut engine.term, later);
            steps += 1;
            assert!(steps < 10_000, "一直压不完");
        }
        let after = engine.term.memory_usage().unwrap().primary_resident_bytes;
        assert!(after * 5 < before, "{before} → {after}");
        assert_eq!(engine.term.total_rows().unwrap(), rows);
        engine.paint().unwrap();
        compressor.schedule(&engine.term, later);
        assert!(compressor.due.is_none(), "没有新东西，不再约");

        engine.handle(Input::Scroll(-1_000_000));
        engine.paint().unwrap();
        assert_eq!(first_row(&shared), "line 0");
        engine.write_output(b"more\r\n");
        compressor.schedule(&engine.term, later);
        assert!(compressor.due.is_some(), "有新输出，再约一轮");
    }

    /// 历史满了、整页丢掉最早的行时，落在那些页上的匹配跟着去掉，剩下的一个不多一个不少
    /// （vendor/libghostty-vt-sys 的补丁改写了 libghostty 清理匹配的那一段）。
    #[test]
    fn matches_on_dropped_history_go_away_and_the_rest_stay() {
        let (mut engine, _shared) = engine();
        engine.term.set_scrollback_max_bytes(Some(1)).unwrap();
        engine.write_output("needle needle\r\nother\r\n".repeat(400).as_bytes());
        engine.handle(Input::Search("needle".into()));
        while engine.refresh_search().1 {}
        let total = |engine: &Engine| engine.search.as_ref().unwrap().search.total_matches().unwrap();
        assert_eq!(total(&engine), 800);
        for _ in 0..3 {
            write_until_pruned(&mut engine);
            engine.write_output(b"needle\r\n");
            while engine.refresh_search().1 {}
            engine.handle(Input::SelectAll);
            let left = copied(&mut engine).unwrap().matches("needle").count();
            assert!(left < 800, "丢掉的那几页上有匹配：{left}");
            assert_eq!(total(&engine), left);
        }
    }

    /// 历史多大时 ⌘F 会卡：各种上限下，搜一个词、搜一个字母，搜完整个历史和之后每次刷新、跳一次要多久。
    /// `cargo test --release -p sshl --bin sshl bench_search -- --ignored --nocapture`
    #[test]
    #[ignore = "基准，用 release 手动跑"]
    fn bench_search_in_a_long_history() {
        for mb in [20usize, 100, 200, 400] {
            let (mut engine, _shared) = engine();
            engine.resize(GridSize { cols: 210, rows: 55, cell_width: 19, cell_height: 40 });
            engine.term.set_scrollback_max_bytes(Some(mb * 1024 * 1024)).unwrap();
            let line = |i: usize| format!("{i:>8} 2026-12-29 INFO worker[{}] processed item id={} state=ok path=/var/log/app/{}.log\r\n", i % 17, i * 7919, i % 1000);
            let output: String = (0..mb * 600).map(line).collect();
            engine.write_output(output.as_bytes());
            for word in ["worker[3]", "e"] {
                engine.handle(Input::Search(word.into()));
                let (started, mut longest) = (Instant::now(), Duration::ZERO);
                loop {
                    let step = Instant::now();
                    let more = engine.refresh_search().1;
                    longest = longest.max(step.elapsed());
                    if !more {
                        break;
                    }
                }
                let whole = started.elapsed();
                engine.write_output(line(1).as_bytes());
                let started = Instant::now();
                engine.refresh_search();
                let refresh = started.elapsed();
                let started = Instant::now();
                engine.handle(Input::SearchStep { older: true });
                let jump = started.elapsed();
                // 再写几页、丢掉最早的几页之后的那一次刷新
                engine.write_output((0..1500).map(line).collect::<String>().as_bytes());
                let started = Instant::now();
                engine.refresh_search();
                let pruned = started.elapsed();
                println!("{mb} MB「{word}」：搜完 {whole:?}（一步最长 {longest:?}），刷新 {refresh:?}，跳一次 {jump:?}，丢掉几页后刷新 {pruned:?}");
                engine.handle(Input::Search(String::new()));
            }
        }
    }
}

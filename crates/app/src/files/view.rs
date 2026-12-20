//! 文件管理视图：这里是状态（两栏、会话、队列、弹出的东西）和整体布局；各部分的做法在 `view/` 下面：
//! 列目录（load）、地址栏和收藏（path_bar）、一栏的画法（pane）、右键菜单（menu）、删除（ops）、
//! 新建文件夹 / 改权限（dialogs）、传输（transfer）、拖放（dragging）、跟随终端用户（follow）。

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, AppContext, AsyncWindowContext, BoxShadow, Bounds, ClickEvent, Context,
    DragMoveEvent, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable, FontWeight, InteractiveElement,
    IntoElement, KeyBinding, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement,
    PathPromptOptions, Pixels, Point, Render, Role, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Task, Transformation, WeakEntity, Window, actions, anchored, canvas,
    deferred, div, list, percentage, point, prelude::FluentBuilder, px, svg,
};
use gpui_base::input::{Input, InputEvent, InputState};
use sshl_core::config_store;
use sshl_core::events::CoreEvent;
use sshl_core::{local_fs, sftp};

use super::completion::{CompletionQuery, match_directories, split_completion_path, tab_completion};
use super::delete::{delete_prompt, remote_delete_commands};
use super::drag::{DragSource, DropKind, DropTarget, drag_items, drag_label, plan_drop};
use super::identity::{
    FileIdentity, SessionRecord, SyncStatus, TerminalIdentity, Via, record_sync_result, sync_file_user,
};
use super::model::{
    FileColumn, FileEntry, FileSort, ListCache, PaneKind, basename, bookmark_lines, checks_to_permissions, format_date,
    format_file_size, format_permissions, is_root_path, join_path, normalize_remote_path, parent_path,
    permissions_to_checks, readable_permissions, remote_home_from, sort_files, valid_octal, visible_files,
};
use super::progress::{SpeedMeter, TransferProgress, TransferStatus, describe_progress};
use super::sudo::{Outcome, Secret, saved_password_choices, sudo_error_message, upload_with_sudo_fallback};
use crate::assets::Icon;
use crate::backend;
use crate::prompts::{self, Choice, Options, PasswordAnswer};
use crate::theme::{self, ui};
use crate::ui::{self as kit, MenuEntry, MenuItem, Variant};

actions!(files, [SelectAllFiles, ClearFileSelection, PathNext, PathPrev, PathComplete, PathDismiss, ToggleHiddenFiles, ToggleBookmark, RenameFile, ConfirmRename, CancelRename]);

mod dialogs;
mod dragging;
mod edit;
mod follow;
mod load;
mod menu;
mod open;
mod ops;
mod pane;
mod path_bar;
mod rename;
mod transfer;

use dialogs::{NewFolderDialog, PermissionDialog};
use dragging::DragState;
pub use edit::{EditRequest, LoadedFile};
pub use open::remote_stamp;
use open::OpenedFile;
use rename::RenameState;
use transfer::{Finished, Job, WaitingUpload};

/// 文件管理用的会话：切会话 / 断开时由工作区设置。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSession {
    pub session_id: String,
    pub connection_id: String,
    pub name: SharedString,
}

pub enum FileManagerEvent {
    /// 断开后的空状态里点了「重新连接」（标签 id：同一台服务器可以开几个标签，重连的是正在看的这一个）。
    Reconnect(String),
    /// 双击了服务器上的文本文件：在编辑器里打开（`edit.rs`）。
    Edit(EditRequest),
}

const PANE_MIN_WIDTH: f32 = 220.;
const DIVIDER_WIDTH: f32 = 10.;

pub(crate) const MONO_FONT: &str = "Menlo";

/// 文件列表（不含地址栏、对话框）：↵ 改名只在这里管用。
pub const FILE_LIST_CONTEXT: &str = "FileList";

/// 写死的按键（⌘A / ⌘⇧. / ⌘D / ↵ 能在设置里改，在 `keymap.rs`）。要晚于 gpui-base 绑：同一节点上后绑的优先，
/// 地址栏里的方向键 / Tab / Esc 先给补全。改名框里的 ↵ / Esc 也要自己绑：gpui-base 的单行输入框处理完回车还让它
/// 往外传，传到列表上就成了「再改一次名」。
pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("escape", ClearFileSelection, Some("FileManager")),
        KeyBinding::new("enter", ConfirmRename, Some("FileRename > Input")),
        KeyBinding::new("escape", CancelRename, Some("FileRename > Input")),
        KeyBinding::new("down", PathNext, Some("FilePathBar > Input")),
        KeyBinding::new("up", PathPrev, Some("FilePathBar > Input")),
        KeyBinding::new("tab", PathComplete, Some("FilePathBar > Input")),
        KeyBinding::new("escape", PathDismiss, Some("FilePathBar > Input")),
    ]
}

/// 远程栏没东西可列时的原因。存原因不存文字：换语言后提示跟着换。
#[derive(Clone, Copy, PartialEq)]
enum RemoteEmpty {
    NotConnected,
    Disconnected,
}

impl RemoteEmpty {
    fn text(self) -> &'static str {
        match self {
            RemoteEmpty::NotConnected => tr!("请先连接到服务器"),
            RemoteEmpty::Disconnected => tr!("连接已断开，请重新连接到服务器"),
        }
    }
}

struct Pane {
    kind: PaneKind,
    /// 当前目录：列表、上传下载、新建文件夹、收藏、「..」都对着它。
    path: String,
    /// 地址栏里的字：敲字时跟着变，回车（或点 →）才去那里；没回车就离开地址栏时换回 `path`。
    /// 和 `path` 分开放：以前敲字直接改 `path`，敲了一半点到别处再拖文件进来，就传到了敲的那个目录。
    typed: String,
    files: Vec<FileEntry>,
    loading: bool,
    error: Option<String>,
    request: u64,
    input: Entity<InputState>,
    input_focused: bool,
    /// 补全只在用户在地址栏里敲字后出现；双击进目录这类从外部改路径不弹。
    suggesting: bool,
    highlight: Option<usize>,
    listing: Option<(String, Vec<FileEntry>)>,
    listing_requested: Option<String>,
    list_focus: FocusHandle,
    /// 文件列表（行高跟着内容：名字长了折行）。
    rows: kit::Rows,
    /// 上次进入的目录：进入新目录时回到顶部，同目录刷新保留滚动位置。
    listed_path: String,
    selected: HashSet<String>,
    /// 这个目录里没显示的隐藏文件（点开头）个数。
    hidden: usize,
}

impl Pane {
    fn new(kind: PaneKind, window: &mut Window, cx: &mut Context<FileManager>) -> Self {
        Self {
            kind,
            path: String::new(),
            typed: String::new(),
            files: Vec::new(),
            loading: false,
            error: None,
            request: 0,
            input: cx.new(|cx| InputState::new(window, cx)),
            input_focused: false,
            suggesting: false,
            highlight: None,
            listing: None,
            listing_requested: None,
            list_focus: cx.focus_handle(),
            rows: kit::Rows::default(),
            listed_path: String::new(),
            selected: HashSet::new(),
            hidden: 0,
        }
    }

    /// 非根目录时最前面有一行「..」。
    fn parent_offset(&self) -> usize {
        usize::from(!is_root_path(&self.path, self.kind))
    }

    fn row_count(&self) -> usize {
        self.files.len() + self.parent_offset()
    }

    /// 第 ix 行（含「..」）。
    fn row(&self, ix: usize) -> Option<FileEntry> {
        let offset = self.parent_offset();
        if ix < offset {
            return Some(FileEntry { name: "..".into(), path: String::new(), is_directory: true, size: 0, modified: None, permissions: None, owner: None });
        }
        self.files.get(ix - offset).cloned()
    }

    fn query(&self) -> Option<CompletionQuery> {
        if !self.suggesting {
            return None;
        }
        split_completion_path(&self.typed, self.kind)
    }

    fn suggestions(&self) -> Vec<FileEntry> {
        let Some(query) = self.query() else { return Vec::new() };
        match &self.listing {
            Some((directory, entries)) if *directory == query.directory => match_directories(entries, &query.prefix),
            _ => Vec::new(),
        }
    }
}

struct MenuState {
    pane: PaneKind,
    position: Point<Pixels>,
    target: Option<FileEntry>,
}

struct Resize {
    start_x: Pixels,
    local_width: f32,
    remote_width: f32,
    total_flex: f32,
}

pub struct FileManager {
    local: Pane,
    remote: Pane,
    session: Option<FileSession>,
    records: HashMap<String, SessionRecord>,
    local_cache: ListCache,
    remote_cache: ListCache,
    /// 上一次点选的那一项（哪一栏, 路径）：⇧ 点选从它开始。按路径记，列表换了排序、刷新时插进新文件也还是它。
    last_selected: Option<(PaneKind, String)>,
    /// 最近按过的一侧：焦点不在列表上时 ⌘A 全选这一侧；都没碰过时已连接选远程，否则选本地。
    active_pane: Option<PaneKind>,
    remote_empty: Option<RemoteEmpty>,
    /// 断开的远程栏属于哪个标签（标签 id）：空状态里的「重新连接」重连它。
    remote_empty_tab: Option<String>,
    active: bool,
    syncing: bool,
    /// 同步途中又要同步（切到了别的会话的文件管理、点了徽标、刷新）：(会话, 是不是点徽标)，这一次完了接着同步。只留最新的一个。
    sync_again: Option<(FileSession, bool)>,
    /// 拖到终端、等着身份同步的上传：各自等拖进去的那个会话同步完，文件身份和终端一致了才传，取消 / 失败就丢掉。
    after_sync: Vec<WaitingUpload>,
    /// 排队等着传的：一次只传一个，后加的接在后面（多批同时传会抢带宽、进度条来回跳）。
    queue: VecDeque<Job>,
    /// 队列在跑。
    worker: bool,
    /// 这一轮（队列从空到空）连着传完的同一批有几个：传完的提示说「3 个已上传到 …」。
    finished: Finished,
    /// 同名冲突勾了「后面也这样」：(true 都覆盖 / false 都跳过, 管到编号几的任务为止)。见 `remember_conflict`。
    on_conflict: Option<(bool, u64)>,
    /// 上一个加进队列的任务的编号。
    next_job: u64,
    /// 正在传的那一个：(它的会话, 停止开关)；None = 没在传。
    current: Option<(String, Arc<AtomicBool>)>,
    speed: SpeedMeter,
    status: TransferStatus,
    hide_status: Option<Task<()>>,
    menu: Option<MenuState>,
    /// 当前连接收藏的远程目录（按收藏先后）。
    bookmarks: Vec<config_store::Bookmark>,
    /// 远程地址栏下拉列着收藏（点进地址栏时出现，一敲字换成子目录补全）。
    bookmark_list: bool,
    permission: Option<PermissionDialog>,
    new_folder: Option<NewFolderDialog>,
    rename: Option<RenameState>,
    /// 从服务器打开、保存后要传回去的文件。
    opened: Vec<OpenedFile>,
    /// 在每秒看一眼 `opened`。
    watching: bool,
    /// 编辑器正在存回去的文件（会话 id, 远程路径）：它们的上传进度不进状态栏（编辑器自己显示在保存）。
    quiet: HashSet<(String, String)>,
    dragging: Option<DragState>,
    hover_pane: Option<PaneKind>,
    hover_row: Option<(PaneKind, String)>,
    split_bounds: Option<Bounds<Pixels>>,
    local_flex: f32,
    remote_flex: f32,
    resize: Option<Resize>,
    focus: FocusHandle,
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<FileManagerEvent> for FileManager {}

impl Focusable for FileManager {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn spinner(size: f32) -> impl IntoElement {
    svg()
        .path(Icon::LoaderCircle.path())
        .size(px(size))
        .text_color(theme::color(ui::MUTED_FOREGROUND))
        .with_animation("spin", Animation::new(Duration::from_secs(1)).repeat(), |svg, delta| {
            svg.with_transformation(Transformation::rotate(percentage(delta)))
        })
}

fn alert(cx: &mut AsyncWindowContext, title: impl Into<SharedString>, message: impl Into<SharedString>) {
    let options = Options::new(title).message(message);
    let _ = cx.update(|window, cx| prompts::alert_later(window, cx, options));
}

impl FileManager {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let local = Pane::new(PaneKind::Local, window, cx);
        let remote = Pane::new(PaneKind::Remote, window, cx);
        remote.input.update(cx, |input, cx| input.set_disabled(true, cx));
        let subscriptions = [
            cx.subscribe_in(&local.input, window, |this, _, event: &InputEvent, window, cx| this.path_event(PaneKind::Local, event, window, cx)),
            cx.subscribe_in(&remote.input, window, |this, _, event: &InputEvent, window, cx| this.path_event(PaneKind::Remote, event, window, cx)),
        ];
        let local_flex = crate::settings::get(cx).local_pane_flex.filter(|f| *f > 0.0).unwrap_or(1.0);
        Self {
            local,
            remote,
            session: None,
            records: HashMap::new(),
            local_cache: ListCache::new(50),
            remote_cache: ListCache::new(50),
            last_selected: None,
            active_pane: None,
            remote_empty: Some(RemoteEmpty::NotConnected),
            remote_empty_tab: None,
            active: false,
            syncing: false,
            sync_again: None,
            after_sync: Vec::new(),
            queue: VecDeque::new(),
            worker: false,
            finished: Finished::default(),
            on_conflict: None,
            next_job: 0,
            current: None,
            speed: SpeedMeter::default(),
            status: TransferStatus::default(),
            hide_status: None,
            menu: None,
            bookmarks: Vec::new(),
            bookmark_list: false,
            permission: None,
            new_folder: None,
            rename: None,
            opened: Vec::new(),
            watching: false,
            quiet: HashSet::new(),
            dragging: None,
            hover_pane: None,
            hover_row: None,
            split_bounds: None,
            local_flex,
            remote_flex: 1.0,
            resize: None,
            focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    // ---------------------------------------------------------------- 对外接口

    /// 新建文件夹 / 修改权限的对话框开着（焦点在框里，工作区别挪走）。
    pub fn dialog_open(&self) -> bool {
        self.new_folder.is_some() || self.permission.is_some()
    }

    /// 文件管理标签显示 / 隐藏。显示时加载两侧并同步终端用户。
    pub fn set_active(&mut self, active: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.active == active {
            return;
        }
        self.active = active;
        if !active {
            self.close_popups();
            cx.notify();
            return;
        }
        self.load_local_initial(window, cx);
        self.load_remote_initial(window, cx);
        if self.session.is_some() {
            self.sync_identity(false, window, cx);
        }
        cx.notify();
    }

    /// 切会话 / 断开（None）。
    pub fn set_session(&mut self, session: Option<FileSession>, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.as_ref().map(|s| &s.session_id) == session.as_ref().map(|s| &s.session_id) {
            self.session = session;
            return;
        }
        self.session = session.clone();
        self.close_popups();
        self.bookmark_list = false;
        self.reload_bookmarks();
        self.remote.request += 1;
        self.remote.files.clear();
        self.remote.hidden = 0;
        self.remote.error = None;
        self.remote.loading = false;
        self.remote.suggesting = false;
        self.remote.listing = None;
        self.remote.listing_requested = None;
        self.remote.selected.clear();
        self.remote_cache.clear();
        self.remote_empty_tab = None;
        self.remote.input.update(cx, |input, cx| input.set_disabled(session.is_none(), cx));
        match session {
            Some(session) => {
                let record = self.records.entry(session.session_id.clone()).or_default();
                let path = record.remote_path.clone();
                self.remote_empty = None;
                self.set_path(PaneKind::Remote, path, window, cx);
                if self.active {
                    self.load_remote_initial(window, cx);
                    self.sync_identity(false, window, cx);
                }
            }
            None => {
                self.remote_empty = Some(RemoteEmpty::NotConnected);
                self.set_path(PaneKind::Remote, String::new(), window, cx);
            }
        }
        cx.notify();
    }

    /// 右键菜单、改权限 / 新建文件夹的框只属于打开它们的会话，也只在文件管理页上画：换会话、离开这一页就收掉。
    /// 以前留着：切到终端页后框看不见却还算开着（快捷键都不动，焦点停在看不见的输入框里），
    /// 切到另一台服务器的文件管理时它又冒出来，点确定改的是那台上的同名文件。
    /// 焦点不在这里挪：工作区随后走 `refocus`（别的提示框开着时焦点留在那儿）。
    fn close_popups(&mut self) {
        self.menu = None;
        self.permission = None;
        self.new_folder = None;
    }

    /// 断开 / 失效后的远程空状态；带标签 id 时显示「重新连接」。
    pub fn show_disconnected(&mut self, tab: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        self.remote_empty_tab = tab;
        self.remote_empty = Some(RemoteEmpty::Disconnected);
        self.remote.request += 1;
        self.remote.files.clear();
        self.remote.hidden = 0;
        self.remote.loading = false;
        self.remote.listing = None;
        self.remote.listing_requested = None;
        self.remote.selected.clear();
        self.remote_cache.clear();
        self.set_path(PaneKind::Remote, String::new(), window, cx);
        cx.notify();
    }

    /// 会话被移除（断开 / 远端关闭 / 失效丢弃 / 原地重连换掉）：丢掉它的文件管理身份、拒绝记录和远程目录，
    /// 还在等它身份同步的上传也不传了（身份对不上了）。它排着的传输不传了，正在传的停下（不弹「传输失败」）。
    /// 从它打开的远程文件留着、先不传回：标签还在的话重连上了接着传（`session_connected`），标签关了才丢（`forget_connection`）。
    pub fn forget_session(&mut self, session_id: &str) {
        self.records.remove(session_id);
        self.after_sync.retain(|upload| upload.session.session_id != session_id);
        self.detach_opened(session_id);
        self.forget_transfers(session_id);
    }

    /// 标签关了：从这个连接打开的远程文件不再传回。
    pub fn forget_connection(&mut self, connection_id: &str) {
        self.forget_opened(connection_id);
    }

    /// 这个连接有会话连上了（原地重连上了、同一台服务器的另一个标签还连着）：从这个连接打开、会话没了的远程文件接到它上面
    /// （断开期间保存的改动接着传回，再双击打开的还是手上那份副本）。
    pub fn session_connected(&mut self, session: &FileSession) {
        self.reattach_opened(session);
    }

    // ---------------------------------------------------------------- 状态工具

    fn pane(&self, kind: PaneKind) -> &Pane {
        match kind {
            PaneKind::Local => &self.local,
            PaneKind::Remote => &self.remote,
        }
    }

    fn pane_mut(&mut self, kind: PaneKind) -> &mut Pane {
        match kind {
            PaneKind::Local => &mut self.local,
            PaneKind::Remote => &mut self.remote,
        }
    }

    fn session_id(&self) -> Option<String> {
        self.session.as_ref().map(|s| s.session_id.clone())
    }

    fn identity(&self) -> Option<&FileIdentity> {
        let id = self.session.as_ref()?.session_id.as_str();
        self.records.get(id)?.identity.as_ref()
    }

    fn set_path(&mut self, kind: PaneKind, path: String, window: &mut Window, cx: &mut Context<Self>) {
        self.pane_mut(kind).path = path.clone();
        self.set_typed(kind, path, window, cx);
    }

    /// 只换地址栏里的字（Tab 补全、离开地址栏时换回当前目录），当前目录不动。
    fn set_typed(&mut self, kind: PaneKind, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let pane = self.pane_mut(kind);
        pane.typed = text.clone();
        pane.input.update(cx, |input, cx| input.set_value(text, window, cx));
    }

    fn cache_key(&self, kind: PaneKind, path: &str) -> String {
        match (kind, &self.session) {
            (PaneKind::Remote, Some(session)) => format!("{}:{}", session.session_id, normalize_remote_path(path)),
            _ => path.to_string(),
        }
    }

    fn invalidate(&mut self, kind: PaneKind) {
        let key = self.cache_key(kind, &self.pane(kind).path.clone());
        match kind {
            PaneKind::Local => self.local_cache.delete(&key),
            PaneKind::Remote => self.remote_cache.delete(&key),
        }
    }

    // ---------------------------------------------------------------- 选择

    fn select_row(&mut self, kind: PaneKind, entry: &FileEntry, index: usize, modifiers: Modifiers) {
        let mut next = HashSet::new();
        if modifiers.platform || modifiers.control {
            next = self.pane(kind).selected.clone();
            if !next.remove(&entry.path) {
                next.insert(entry.path.clone());
            }
        } else if let (true, Some((pane, anchor))) = (modifiers.shift, &self.last_selected) {
            if *pane == kind {
                next = shift_range(&self.pane(kind).files, anchor, index);
            } else {
                next.insert(entry.path.clone());
            }
        } else {
            next.insert(entry.path.clone());
        }
        self.pane_mut(kind).selected = next;
        self.pane_mut(kind.other()).selected.clear();
        self.last_selected = Some((kind, entry.path.clone()));
    }

    /// 按键（⌘A、↵）管哪一栏：焦点在哪个列表上就是哪个；都不在时是最近按过的一侧，都没碰过时已连接选远程，否则选本地。
    fn focused_pane(&self, window: &Window) -> PaneKind {
        if self.local.list_focus.is_focused(window) {
            PaneKind::Local
        } else if self.remote.list_focus.is_focused(window) {
            PaneKind::Remote
        } else {
            self.active_pane.unwrap_or(if self.session.is_some() { PaneKind::Remote } else { PaneKind::Local })
        }
    }

    /// 全选当前目录的全部条目（含没画出来的行），并清空另一侧，与点选规则一致。
    fn select_all(&mut self, _: &SelectAllFiles, window: &mut Window, cx: &mut Context<Self>) {
        let kind = self.focused_pane(window);
        let all = self.pane(kind).files.iter().map(|f| f.path.clone()).collect();
        self.pane_mut(kind).selected = all;
        self.pane_mut(kind.other()).selected.clear();
        cx.notify();
    }

    fn clear_selection(&mut self, _: &ClearFileSelection, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu.take().is_some()
            || std::mem::take(&mut self.bookmark_list)
            || self.new_folder.take().is_some()
            || self.permission.take().is_some()
        {
            window.focus(&self.focus, cx);
            cx.notify();
            return;
        }
        if self.local.input_focused || self.remote.input_focused {
            cx.propagate();
            return;
        }
        self.local.selected.clear();
        self.remote.selected.clear();
        cx.notify();
    }

    fn selected_items(&self, kind: PaneKind) -> Vec<FileEntry> {
        let pane = self.pane(kind);
        pane.files.iter().filter(|f| pane.selected.contains(&f.path)).cloned().collect()
    }

    fn ensure_context_selection(&mut self, kind: PaneKind, entry: &FileEntry) {
        if !self.pane(kind).selected.contains(&entry.path) {
            self.pane_mut(kind).selected = HashSet::from([entry.path.clone()]);
            self.pane_mut(kind.other()).selected.clear();
        }
    }

    /// 点了列名：按这一列排，再点同一列反过来（`FileSort::clicked`）。写进设置（这一栏换目录、换服务器、重开 SSHL 都照这样排）；
    /// 列着的就地重排、回到顶部，不重新列目录，选中的照旧（按路径记的）。
    fn sort_by_column(&mut self, kind: PaneKind, column: FileColumn, cx: &mut Context<Self>) {
        let sort = file_sort(kind, cx).clicked(column);
        crate::settings::update(cx, |s| match kind {
            PaneKind::Local => s.local_file_sort = sort,
            PaneKind::Remote => s.remote_file_sort = sort,
        });
        let pane = self.pane_mut(kind);
        sort_files(&mut pane.files, sort);
        pane.rows.reset();
        cx.notify();
    }

    /// 显示 / 隐藏点开头的文件（⌘⇧.）。两侧都从缓存重新套用，不重新列目录。
    fn toggle_hidden_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::settings::update(cx, |s| s.show_hidden_files = !s.show_hidden_files);
        self.load(PaneKind::Local, None, false, window, cx);
        if self.session.is_some() && !self.remote.path.is_empty() {
            self.load(PaneKind::Remote, None, false, window, cx);
        }
    }

    // ---------------------------------------------------------------- 面板宽度

    fn start_resize(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let Some(bounds) = self.split_bounds else { return };
        let available = f32::from(bounds.size.width) - DIVIDER_WIDTH;
        let total_flex = self.local_flex + self.remote_flex;
        let local_width = available * self.local_flex / total_flex;
        self.resize = Some(Resize { start_x: position.x, local_width, remote_width: available - local_width, total_flex });
        cx.notify();
    }

    fn resize_to(&mut self, x: Pixels, cx: &mut Context<Self>) {
        let Some(resize) = &self.resize else { return };
        let total = resize.local_width + resize.remote_width;
        let width = (resize.local_width + f32::from(x - resize.start_x)).max(PANE_MIN_WIDTH).min(total - PANE_MIN_WIDTH);
        let ratio = width / total;
        self.local_flex = ratio * resize.total_flex;
        self.remote_flex = resize.total_flex - self.local_flex;
        cx.notify();
    }

    /// 一栏里列表的宽度（两栏按 flex 分，减去 1px 边框 ×2）；还没量到时 None。
    fn pane_width(&self, kind: PaneKind) -> Option<f32> {
        let bounds = self.split_bounds?;
        let available = f32::from(bounds.size.width) - DIVIDER_WIDTH;
        let flex = if kind == PaneKind::Local { self.local_flex } else { self.remote_flex };
        Some(available * flex / (self.local_flex + self.remote_flex) - 2.)
    }

    fn end_resize(&mut self, cx: &mut Context<Self>) {
        if self.resize.take().is_some() {
            let flex = self.local_flex;
            crate::settings::update(cx, |settings| settings.local_pane_flex = Some(flex));
            cx.notify();
        }
    }

}

impl Render for FileManager {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.settle_rename(window, cx);
        let weak = cx.entity().downgrade();
        let resizing = self.resize.is_some();
        let local = self.render_pane(PaneKind::Local, window, cx);
        let remote = self.render_pane(PaneKind::Remote, window, cx);
        let menu = self.menu.as_ref().map(|menu| {
            let entries = self.menu_entries(menu, cx);
            let dismiss_weak = cx.entity().downgrade();
            let dismiss = move |_: &mut Window, cx: &mut App| {
                let _ = dismiss_weak.update(cx, |this, cx| {
                    this.menu = None;
                    cx.notify();
                });
            };
            let outside = dismiss.clone();
            deferred(
                anchored().position(menu.position).snap_to_window().child(
                    div()
                        .occlude()
                        .on_mouse_down_out(move |_, window, cx| outside(window, cx))
                        .child(kit::menu_panel(entries, dismiss)),
                ),
            )
            .with_priority(2)
        });
        let permission = self.permission.as_ref().map(|d| Self::overlay(self.render_permission_dialog(d, cx), window));
        let new_folder = self.new_folder.as_ref().map(|d| Self::overlay(self.render_new_folder_dialog(d, cx), window));

        div()
            .id("file-manager")
            .key_context("FileManager")
            .track_focus(&self.focus)
            .size_full()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(10.))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::clear_selection))
            .on_action(cx.listener(|this, _: &RenameFile, window, cx| this.rename_selected(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleHiddenFiles, window, cx| this.toggle_hidden_files(window, cx)))
            .on_action(cx.listener(|this, _: &ToggleBookmark, window, cx| {
                if this.session.is_some() {
                    this.toggle_bookmark(window, cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    if !this.focus.contains_focused(window, cx) {
                        window.focus(&this.focus, cx);
                    }
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .relative()
                    .child(
                        canvas(
                            {
                                let weak = weak.clone();
                                move |bounds, _, cx| {
                                    let _ = weak.update(cx, |this, cx| {
                                        // 宽度变了要重绘：栏窄时藏哪些列按这个宽度算（columns_for）
                                        let resized = this.split_bounds.is_none_or(|old| old.size.width != bounds.size.width);
                                        this.split_bounds = Some(bounds);
                                        if resized {
                                            cx.notify();
                                        }
                                    });
                                }
                            },
                            move |_, _, window, _| {
                                if !resizing {
                                    return;
                                }
                                let moved = weak.clone();
                                window.on_mouse_event(move |event: &MouseMoveEvent, _, _, cx| {
                                    let _ = moved.update(cx, |this, cx| {
                                        if event.pressed_button == Some(MouseButton::Left) {
                                            this.resize_to(event.position.x, cx);
                                        } else {
                                            this.end_resize(cx);
                                        }
                                    });
                                });
                                let released = weak.clone();
                                window.on_mouse_event(move |_: &MouseUpEvent, _, _, cx| {
                                    let _ = released.update(cx, |this, cx| this.end_resize(cx));
                                });
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .min_h_0()
                            .flex_basis(px(0.))
                            .map(|d| {
                                let mut d = d;
                                d.style().flex_grow = Some(self.local_flex);
                                d
                            })
                            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.active_pane = Some(PaneKind::Local)))
                            .child(local),
                    )
                    .child(
                        div()
                            .id("pane-divider")
                            .w(px(DIVIDER_WIDTH))
                            .flex_shrink_0()
                            .rounded_full()
                            .cursor_col_resize()
                            .hover(|s| s.bg(theme::alpha(ui::PRIMARY, 0.15)))
                            .when(resizing, |d| d.bg(theme::alpha(ui::PRIMARY, 0.15)))
                            .tooltip(|window, cx| kit::tooltip(tr!("拖动调整面板宽度").into(), window, cx))
                            .on_mouse_down(MouseButton::Left, cx.listener(|this, event: &MouseDownEvent, _, cx| this.start_resize(event.position, cx))),
                    )
                    .child(
                        div()
                            .flex()
                            .min_w_0()
                            .min_h_0()
                            .flex_basis(px(0.))
                            .map(|d| {
                                let mut d = d;
                                d.style().flex_grow = Some(self.remote_flex);
                                d
                            })
                            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.active_pane = Some(PaneKind::Remote)))
                            .child(remote),
                    ),
            )
            .when(self.status.active, |root| root.child(self.render_status(cx)))
            .children(menu)
            .children(permission)
            .children(new_folder)
    }
}

/// 这一栏按什么排（点列名换，记在设置里）。
fn file_sort(kind: PaneKind, cx: &App) -> FileSort {
    let settings = crate::settings::get(cx);
    match kind {
        PaneKind::Local => settings.local_file_sort,
        PaneKind::Remote => settings.remote_file_sort,
    }
}

/// ⇧ 点选：从起点（上一次点选的那一项，按路径在当前列表里找）到点的第 `index` 行。起点不在列表里了（删了、换了目录）就只选点的这一项。
fn shift_range(files: &[FileEntry], anchor: &str, index: usize) -> HashSet<String> {
    let Some(start) = files.iter().position(|file| file.path == anchor) else {
        return files.get(index).map(|file| file.path.clone()).into_iter().collect();
    };
    let (first, last) = (start.min(index), start.max(index));
    files.iter().skip(first).take(last + 1 - first).map(|file| file.path.clone()).collect()
}

#[cfg(test)]
mod tests {
    use gpui::{
        AppContext, Context, Entity, IntoElement, KeyBinding, KeyContext, Keymap, Keystroke, Modifiers, ParentElement, Render, Styled,
        TestAppContext, VisualTestContext, Window, div, point, px,
    };
    use gpui_base::input::InputEvent;

    use super::transfer::{Job, Op};
    use super::{
        DragSource, DropTarget, FILE_LIST_CONTEXT, FileManager, FileSession, PaneKind, SyncStatus, ToggleHiddenFiles, WaitingUpload,
        key_bindings, plan_drop,
    };

    /// 测试窗口里的文件管理（不画出来：画要用到后端）。
    struct Holder(Entity<FileManager>);

    impl Render for Holder {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    pub(super) fn file_manager(cx: &mut TestAppContext) -> (Entity<FileManager>, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(crate::settings::Settings::default());
        });
        let (holder, cx) = cx.add_window_view(|window, cx| Holder(cx.new(|cx| FileManager::new(window, cx))));
        let files = cx.update(|_, cx| holder.read(cx).0.clone());
        (files, cx)
    }

    /// 只画提示框的窗口（确认框要画出来才收得到按键）。
    struct Prompts(Entity<crate::prompts::PromptHost>);

    impl Render for Prompts {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    /// 同 `file_manager`，窗口里画着提示框：同名时问的、传输失败的框可以用按键回答。
    pub(super) fn file_manager_with_prompts(cx: &mut TestAppContext) -> (Entity<FileManager>, &mut VisualTestContext) {
        let host = cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(crate::settings::Settings::default());
            crate::prompts::init(cx)
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let page = cx.new(|_| Prompts(host));
            gpui_base::Root::new(page, window, cx)
        });
        let files = cx.update(|window, cx| cx.new(|cx| FileManager::new(window, cx)));
        (files, cx)
    }

    /// 地址栏里敲了路径没回车：当前目录不变（拖下来的文件、上传下载、新建文件夹、收藏都还对着列出来的那个），
    /// 补全照样按敲的字列；离开地址栏时字换回当前目录。以前敲的字直接当了当前目录：
    /// 敲了 /etc/nginx/ 点到别处，列表还是原来的目录，拖个文件进来却传进了 /etc/nginx/。
    #[gpui::test]
    fn typing_a_path_without_enter_keeps_the_listed_directory(cx: &mut TestAppContext) {
        let (files, cx) = file_manager(cx);
        let input = cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                files.set_path(PaneKind::Local, "/Users/me".into(), window, cx);
                // 补全要列的那一层已经有了：不去后端列目录
                files.local.listing = Some(("/etc".into(), Vec::new()));
                files.local.input.clone()
            })
        });
        // 同用户敲字：发 Change
        cx.update(|window, cx| input.update(cx, |input, cx| input.replace_all("/etc/ngi", window, cx)));
        cx.run_until_parked();
        cx.update(|_, cx| {
            let files = files.read(cx);
            assert_eq!(files.local.path, "/Users/me", "敲字不换当前目录");
            assert_eq!(files.local.parent_offset(), 1, "「..」还是当前目录的上一级");
            assert_eq!(files.local.query().map(|query| query.directory).as_deref(), Some("/etc"), "补全按敲的字列");
            let target = DropTarget { pane: PaneKind::Local, directory: None };
            let drop = plan_drop(DragSource::Pane(PaneKind::Remote), Some(&target), &files.local.path, &files.remote.path);
            assert_eq!(drop.map(|action| action.directory).as_deref(), Some("/Users/me"), "拖下来的落在列出来的目录");
        });
        // 没回车就离开地址栏
        cx.update(|window, cx| files.update(cx, |files, cx| files.path_event(PaneKind::Local, &InputEvent::Blur, window, cx)));
        cx.run_until_parked();
        cx.update(|_, cx| {
            assert_eq!(input.read(cx).value(), "/Users/me", "地址栏换回当前目录");
            assert_eq!(files.read(cx).local.typed, "/Users/me");
        });
    }

    fn session(id: &str) -> FileSession {
        FileSession { session_id: id.into(), connection_id: id.into(), name: id.to_string().into() }
    }

    fn uploads(ready: &[WaitingUpload]) -> Vec<(&str, Vec<String>)> {
        ready.iter().map(|upload| (upload.session.session_id.as_str(), upload.paths.clone())).collect()
    }

    /// 拖到终端的上传要等身份同步：记着拖在哪个会话上，只等那个会话同步完、只传到那个会话。
    /// 以前排着的是「到时候传到当前会话」：在 A 的终端上拖了 x，切到 B 又拖了 y（A 还在同步，y 只是排着），
    /// A 同步完之前切回 A，两个都传到了 A；停在 B 上的话两个都悄悄丢了。
    #[gpui::test]
    fn uploads_dropped_on_a_terminal_go_to_that_session(cx: &mut TestAppContext) {
        let (files, cx) = file_manager(cx);
        cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                // A 的身份同步正在跑：拖进来的都只是排着（不碰后端）
                files.syncing = true;
                files.session = Some(session("a"));
                files.upload_to_terminal_cwd(vec!["/tmp/x".into()], window, cx);
                files.session = Some(session("b"));
                files.upload_to_terminal_cwd(vec!["/tmp/y".into()], window, cx);
                files.session = Some(session("a"));

                // A 同步完（此刻在看 A）：只传 x，y 接着等 B
                let (ready, next) = files.settle_waiting("a", Some(SyncStatus::Same), true);
                assert_eq!(uploads(&ready), [("a", vec!["/tmp/x".to_string()])]);
                assert_eq!(next, Some(session("b")), "接着同步 B");
                // B 同步完（此刻还在看 A）：y 传到 B
                let (ready, next) = files.settle_waiting("b", Some(SyncStatus::Switched), true);
                assert_eq!(uploads(&ready), [("b", vec!["/tmp/y".to_string()])]);
                assert_eq!(next, None);

                // 停在 B 上：A 同步完照样传 x，不丢
                files.session = Some(session("a"));
                files.upload_to_terminal_cwd(vec!["/tmp/x".into()], window, cx);
                files.session = Some(session("b"));
                let (ready, _) = files.settle_waiting("a", Some(SyncStatus::Same), true);
                assert_eq!(uploads(&ready), [("a", vec!["/tmp/x".to_string()])]);
            })
        });
    }

    /// 同步没对上身份时：问过被取消、切换失败、会话没了就不传；不弹框的同步被取消（之前拒绝过这个用户）时接着等，
    /// 为这次上传正式问一次。
    #[gpui::test]
    fn uploads_wait_for_an_asked_sync(cx: &mut TestAppContext) {
        let (files, cx) = file_manager(cx);
        cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                files.syncing = true;
                files.session = Some(session("a"));
                files.upload_to_terminal_cwd(vec!["/tmp/x".into()], window, cx);
                let (ready, next) = files.settle_waiting("a", Some(SyncStatus::Cancelled), false);
                assert!(ready.is_empty());
                assert_eq!(next, Some(session("a")), "安静同步被取消：再正式问一次");
                let (ready, next) = files.settle_waiting("a", Some(SyncStatus::Cancelled), true);
                assert!(ready.is_empty() && next.is_none(), "问过、用户取消了：不传");
                for status in [Some(SyncStatus::Failed), None] {
                    files.upload_to_terminal_cwd(vec!["/tmp/x".into()], window, cx);
                    let (ready, next) = files.settle_waiting("a", status, true);
                    assert!(ready.is_empty() && next.is_none(), "{status:?}");
                }
                // 关掉的会话：等着的上传一起丢掉，不去同步它
                files.upload_to_terminal_cwd(vec!["/tmp/x".into()], window, cx);
                files.forget_session("a");
                assert!(files.after_sync.is_empty());
            })
        });
    }

    fn upload(session_id: &str, name: &str) -> Job {
        Job::new(session(session_id), Op::UploadFile, format!("/tmp/{name}"), format!("/srv/{name}"))
    }

    /// 同名时勾「后面再遇到同名的也这样处理」：只管回答时已经排着的。之后才加进来的（另一台服务器、一次下载）照样问。
    /// 以前管到队列传空为止：给 A 上传一批时勾了「都覆盖」，传着的工夫从 B 拖下来的同名文件也悄悄覆盖了本地的。
    #[gpui::test]
    fn the_same_name_answer_covers_only_what_was_queued(cx: &mut TestAppContext) {
        let (files, cx) = file_manager(cx);
        cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                // 队列在跑（不真的去传）
                files.worker = true;
                files.enqueue(vec![upload("a", "1"), upload("a", "2"), upload("a", "3")], window, cx);
                let first = files.queue.pop_front().unwrap();
                assert_eq!(files.remembered_conflict(first.seq), None, "还没问过");
                // 同名框弹出来：框里「还有 2 个」
                let queued: Vec<u64> = files.queue.iter().map(|job| job.seq).collect();
                let last = files.queue_tail(first.seq);
                // 框开着的时候又加进来一个
                files.enqueue(vec![upload("b", "0")], window, cx);
                let during = files.queue.back().unwrap().seq;
                files.remember_conflict(true, last);
                assert!(queued.iter().all(|&seq| files.remembered_conflict(seq) == Some(true)), "问的时候排着的：照办");
                assert_eq!(files.remembered_conflict(during), None, "框开着时加进来的：照样问");

                files.enqueue(vec![upload("b", "1")], window, cx);
                let later = files.queue.back().unwrap().seq;
                assert_eq!(files.remembered_conflict(later), None, "回答以后才加进来的：照样问");
            })
        });
    }

    /// 会话没了（关标签、断开、标签右键「重新连接」）：它排着的传输不再传，正在传的停下，别的会话的照常。
    /// 以前照样一个个去传：用户确认过「正在进行的文件传输会中断」，还弹「上传失败：session not found」。
    #[gpui::test]
    fn closing_a_session_drops_its_transfers(cx: &mut TestAppContext) {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (files, cx) = file_manager(cx);
        cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                files.worker = true;
                files.enqueue(vec![upload("a", "1"), upload("b", "1"), upload("a", "2")], window, cx);
                let stop = Arc::new(AtomicBool::new(false));
                files.current = Some(("a".into(), stop.clone()));
                let sessions = |files: &FileManager| files.queue.iter().map(|job| job.session.session_id.clone()).collect::<Vec<_>>();

                files.forget_session("b");
                assert_eq!(sessions(files), ["a", "a"]);
                assert!(!stop.load(Ordering::Relaxed), "别的会话的不停");

                files.forget_session("a");
                assert!(files.queue.is_empty());
                assert!(stop.load(Ordering::Relaxed), "正在传的停下");
            })
        });
    }

    /// 远程栏还没有目录（刚换了身份、正在重新找终端目录）时，右键「上传文件」「新建文件夹」不动手。
    /// 以前空目录拼出来是 `/名字`：sudo -i 之后切到文件管理、列表还没出来就上传，文件以 root 落在服务器的根目录里。
    #[gpui::test]
    fn nothing_lands_in_the_server_root_before_the_remote_folder_is_known(cx: &mut TestAppContext) {
        let (files, cx) = file_manager(cx);
        cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                files.worker = true;
                files.session = Some(session("a"));
                assert!(files.remote.path.is_empty());
                let entry = super::FileEntry { name: "a.txt".into(), path: "/tmp/a.txt".into(), is_directory: false, size: 1, modified: None, permissions: None, owner: None };
                files.upload_items(vec![entry.clone()], None, window, cx);
                assert!(files.queue.is_empty(), "不传到 /a.txt");
                files.upload_items(vec![entry], Some("/srv".into()), window, cx);
                assert_eq!(files.queue.len(), 1, "拖到某个目录行上的照传");
            })
        });
        assert_eq!(super::dialogs::new_folder_path("", "logs"), None);
        assert_eq!(super::dialogs::new_folder_path("/", "logs").as_deref(), Some("/logs"));
        assert_eq!(super::dialogs::new_folder_path("/srv", "logs").as_deref(), Some("/srv/logs"));
    }

    /// 改权限 / 新建文件夹的框和右键菜单只属于打开它们的会话和文件管理页：离开这一页（从访达开了本机终端）、换了会话就收掉，
    /// 确定时用打开时记下的会话和目录。以前框只在文件管理页画，切走后看不见却还算开着（快捷键全不动、焦点停在看不见的
    /// 输入框里）；切到服务器 B 的文件管理时它又冒出来，点确定改的是 B 上的 /var/www/html，新建文件夹建在 B 的当前目录里。
    #[gpui::test]
    fn dialogs_and_the_menu_belong_to_the_session_they_were_opened_on(cx: &mut TestAppContext) {
        let (files, cx) = file_manager(cx);
        let html = super::FileEntry {
            name: "html".into(),
            path: "/var/www/html".into(),
            is_directory: true,
            size: 0,
            modified: None,
            permissions: Some(0o755),
            owner: None,
        };
        cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                files.active = true;
                files.session = Some(session("a"));
                files.set_path(PaneKind::Remote, "/var/www".into(), window, cx);

                // 访达的按钮：切到终端页
                files.open_permissions(&html, window, cx);
                files.open_menu(PaneKind::Remote, Some(html.clone()), point(px(10.), px(10.)), window, cx);
                files.set_active(false, window, cx);
                assert!(!files.dialog_open(), "离开文件管理页：框收掉");
                assert!(files.menu.is_none());

                // 换会话（换成没有会话：换到别的服务器要读那台的收藏，测试里不碰数据库）
                files.active = true;
                files.open_permissions(&html, window, cx);
                files.open_new_folder(window, cx);
                files.open_menu(PaneKind::Remote, None, point(px(10.), px(10.)), window, cx);
                files.set_session(None, window, cx);
                assert!(!files.dialog_open(), "换了会话：框收掉");
                assert!(files.menu.is_none(), "换了会话：右键菜单收掉");

                // 新建文件夹建在打开框时的会话和目录里：框开着时文件管理跟着终端去了别处、换了会话也一样
                files.session = Some(session("a"));
                files.set_path(PaneKind::Remote, "/var/www".into(), window, cx);
                files.open_new_folder(window, cx);
                files.session = Some(session("b"));
                files.set_path(PaneKind::Remote, "/var/log".into(), window, cx);
                let input = files.new_folder.as_ref().map(|dialog| dialog.input.clone()).unwrap();
                input.update(cx, |input, cx| input.set_value("backup", window, cx));
                assert_eq!(files.take_new_folder(window, cx), Some(("a".to_string(), "/var/www/backup".to_string())));
                assert!(!files.dialog_open());
            })
        });
    }

    /// 右键服务器上的文件：能进 SSHL 编辑器的第一项是「编辑」（同双击），后面是「用默认程序打开」；
    /// 图片、压缩包和本机的文件是「打开」（用户 2026-12-12：右键要能用自带的编辑器，原来都叫「打开」，看不出是哪个）。
    #[gpui::test]
    fn remote_text_files_are_edited_from_the_menu(cx: &mut TestAppContext) {
        fn first_two(files: &mut FileManager, kind: PaneKind, name: &str, window: &mut Window, cx: &mut Context<FileManager>) -> Vec<String> {
            let entry = super::FileEntry { name: name.into(), path: format!("/srv/{name}"), is_directory: false, size: 10, modified: None, permissions: None, owner: None };
            files.open_menu(kind, Some(entry), point(px(10.), px(10.)), window, cx);
            let menu = files.menu.take().unwrap();
            let labels = files.menu_entries(&menu, cx).into_iter().filter_map(|entry| match entry {
                crate::ui::MenuEntry::Item(item) => Some(item.label.to_string()),
                crate::ui::MenuEntry::Separator => None,
            });
            labels.take(2).collect()
        }
        let (files, cx) = file_manager(cx);
        cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                files.session = Some(session("a"));
                assert_eq!(first_two(files, PaneKind::Remote, "app.js", window, cx), ["编辑", "用默认程序打开"]);
                assert_eq!(first_two(files, PaneKind::Remote, "nginx.conf", window, cx)[0], "编辑");
                assert_eq!(first_two(files, PaneKind::Remote, "shot.png", window, cx)[0], "打开");
                assert_ne!(first_two(files, PaneKind::Remote, "shot.png", window, cx)[1], "用默认程序打开", "「打开」就是用默认程序，不重复");
                assert_eq!(first_two(files, PaneKind::Remote, "backup.tar.gz", window, cx)[0], "打开");
                assert_eq!(first_two(files, PaneKind::Local, "app.js", window, cx)[0], "打开");
            })
        });
    }

    /// 身份同步途中又要同步：记着，这一次完了接着同步正在看的那个会话。以前直接丢掉：在 A 同步的工夫切到 B 的文件管理，
    /// B 的终端是 root、文件管理一直以登录用户跑；点「切到 root」赶上后台同步也没反应。
    #[gpui::test]
    fn a_sync_asked_for_during_another_runs_afterwards(cx: &mut TestAppContext) {
        let (files, cx) = file_manager(cx);
        cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                // A 正在同步
                files.syncing = true;
                files.session = Some(session("b"));
                files.sync_identity(false, window, cx);
                files.sync_identity(true, window, cx);
                files.sync_identity(false, window, cx);
                assert_eq!(files.sync_again, Some((session("b"), true)), "点过徽标：接着同步时也要问");
                assert_eq!(files.take_sync_again(), Some((session("b"), true)));
                assert_eq!(files.take_sync_again(), None);

                // 又切到了 C：只同步 C；切走了的 B 不在背后同步（不弹 B 的密码框）
                files.sync_identity(false, window, cx);
                files.session = Some(session("c"));
                files.sync_identity(false, window, cx);
                assert_eq!(files.take_sync_again(), Some((session("c"), false)));
                files.sync_identity(false, window, cx);
                files.session = Some(session("a"));
                assert_eq!(files.take_sync_again(), None, "已经不在看 C 了");
            })
        });
    }

    /// 后台同步正跑着时往终端上拖了文件：为上传的那次同步排在 `sync_again` 里。后台同步完了（之前拒绝过这个用户，
    /// 不弹框的同步被取消）为上传正式同步同一个会话时，排着的那次一并算进来。以前没清：用户在密码框里取消，
    /// 完了排着的那次又对同一个会话来一遍，密码框又弹一次。
    #[gpui::test]
    fn a_queued_sync_of_the_same_session_is_folded_into_the_next_one(cx: &mut TestAppContext) {
        let (files, cx) = file_manager(cx);
        cx.update(|window, cx| {
            files.update(cx, |files, cx| {
                files.syncing = true;
                files.session = Some(session("a"));
                files.upload_to_terminal_cwd(vec!["/tmp/x".into()], window, cx);
                assert_eq!(files.sync_again, Some((session("a"), true)));

                // 后台同步完了：上传还等着，接着为它正式同步 a
                files.syncing = false;
                let (ready, next) = files.settle_waiting("a", Some(SyncStatus::Cancelled), false);
                assert!(ready.is_empty());
                assert_eq!(next, Some(session("a")));
                assert_eq!(files.begin_sync(&session("a"), true), Some(true));
                assert_eq!(files.take_sync_again(), None, "排着的那次已经算进来了：用户取消以后不再问一遍");

                // 排着的是别的会话：留着，这次完了照样同步它
                files.session = Some(session("b"));
                files.sync_identity(true, window, cx);
                files.syncing = false;
                assert_eq!(files.begin_sync(&session("a"), false), Some(false));
                assert_eq!(files.sync_again, Some((session("b"), true)));

                // 排着的是点过徽标的同一个会话、这次是不弹框的：并进来以后这次就要问
                files.session = Some(session("a"));
                files.sync_identity(true, window, cx);
                files.syncing = false;
                assert_eq!(files.begin_sync(&session("a"), false), Some(true));
                assert_eq!(files.sync_again, None);
            })
        });
    }

    /// macOS 上按 ⌘⇧. 送来的按键：Shift 并进字符，key 是「>」、只剩 ⌘（gpui-pre-macos 的 parse_keystroke）。
    /// 绑定写成 cmd-shift-. 永远对不上。
    /// ⇧ 点选的起点按路径找：点了 b 之后列表变了（换了排序、刷新时插进了刚传完的文件），起点还是 b，
    /// 不是原来的第几行。以前记的是行号：插进一个 a0 之后 ⇧ 点 d，选中的是 a0…d，b 前面多出一个。
    #[test]
    fn a_shift_click_range_starts_at_the_same_file_after_the_list_changes() {
        let entry = |name: &str| super::FileEntry {
            name: name.into(),
            path: format!("/srv/{name}"),
            is_directory: false,
            size: 1,
            modified: None,
            permissions: None,
            owner: None,
        };
        let files: Vec<_> = ["a", "a0", "b", "c", "d"].into_iter().map(entry).collect();
        let mut picked: Vec<String> = super::shift_range(&files, "/srv/b", 4).into_iter().collect();
        picked.sort();
        assert_eq!(picked, ["/srv/b", "/srv/c", "/srv/d"]);
        let mut picked: Vec<String> = super::shift_range(&files, "/srv/d", 1).into_iter().collect();
        picked.sort();
        assert_eq!(picked, ["/srv/a0", "/srv/b", "/srv/c", "/srv/d"], "往上选");
        let picked: Vec<String> = super::shift_range(&files, "/srv/gone", 3).into_iter().collect();
        assert_eq!(picked, ["/srv/c"], "起点那一项没了：只选点的这一项");
    }

    #[test]
    fn cmd_shift_period_toggles_hidden_files() {
        let keymap = Keymap::new(crate::keymap::default_bindings());
        let stack: Vec<KeyContext> = ["Root", "Workspace", "FileManager"].iter().map(|c| KeyContext::parse(c).unwrap()).collect();
        let typed = Keystroke { modifiers: Modifiers::command(), key: ">".into(), key_char: None };
        let (bindings, _) = keymap.bindings_for_input(&[typed], &stack);
        assert_eq!(bindings.len(), 1);
        assert!(bindings[0].action().partial_eq(&ToggleHiddenFiles));
    }

    /// ↵：文件列表上是改名（同 Finder）；改名框里是确认改名，排在最前、不往外传；地址栏和对话框里的输入框
    /// 还是它自己的回车，不能顺带把选中的文件改名（gpui-base 的单行输入框处理完回车会让它接着往外传）。
    #[test]
    fn enter_renames_only_in_the_file_list() {
        gpui::actions!(files_test, [InputEnter]);
        let mut keymap = Keymap::new(vec![KeyBinding::new("enter", InputEnter, Some("Input"))]);
        keymap.add_bindings(crate::keymap::default_bindings());
        keymap.add_bindings(key_bindings());
        let enter = |path: &[&str]| -> Vec<String> {
            let stack: Vec<KeyContext> = path.iter().map(|c| KeyContext::parse(c).unwrap()).collect();
            let (bindings, _) = keymap.bindings_for_input(&[Keystroke::parse("enter").unwrap()], &stack);
            bindings.iter().map(|b| b.action().name().to_string()).collect()
        };
        let list = ["Root", "Workspace", "FileManager", FILE_LIST_CONTEXT];
        assert_eq!(enter(&list), ["files::RenameFile"]);
        let renaming = enter(&[&list[..], &["FileRename", "Input"]].concat());
        assert_eq!(renaming.first().map(String::as_str), Some("files::ConfirmRename"), "{renaming:?}");
        for path in [&["Root", "Workspace", "FileManager", "FilePathBar", "Input"][..], &["Root", "Workspace", "FileManager", "Input"]] {
            assert!(!enter(path).iter().any(|a| a == "files::RenameFile"), "{path:?}");
        }
    }
}

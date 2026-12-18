//! 编辑器页（顶栏的「编辑器」，⌘E）：文件管理里双击服务器上的文本文件，在 SSHL 里改，⌘S 存回服务器
//! （用户 2026-12-11 在设计画布上选的方案 A：单独一页，编辑区跟终端配色）。
//!
//! 打开的文件按连接记：这一页只显示当前标签那个连接打开的。会话没了（掉线、正在重连）时文件留着，这时按的保存等重连上了
//! 接着存（`session_connected`），关标签才丢（`forget_connection`）。存回去经文件管理（`FileManager::save_text`：文件管理当前身份，
//! 没权限时问 sudo）；存之前比一比服务器上的大小和修改时间，打开之后被别人改过就先问。
//! 查找替换用 gpui-base 编辑器自带的匹配（不开它自己的查找面板：`searchable(false)`，⌘F 交给这一页），
//! 高亮自己画成终端里查找的样子（黄底黑字、当前那个橙底），不用它拿选区色画的那一套。
//! 右键菜单（格式化文档、剪切、拷贝、粘贴、全选）是这一页自己画的：gpui-base 只在右键时叫一下，不带菜单。

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Action, App, AppContext as _, AsyncWindowContext, ClickEvent, Context, Div, Edges, Entity, EventEmitter, FocusHandle, Focusable, FontWeight, HighlightStyle,
    InteractiveElement, IntoElement, KeyBinding, MouseButton, MouseDownEvent, ParentElement, Pixels, Point, Render, Role, SharedString, Stateful, StatefulInteractiveElement, Styled,
    Subscription, Task, WeakEntity, Window, actions, anchored, deferred, div, point, prelude::FluentBuilder, px,
};
use gpui_base::input::{
    self as base, Editor, EditorState, Input as TextInput, InputEvent, InputState, Rope, RopeExt as _, TabSize, TextDecoration, TextDecorationCollection,
};
use sshl_core::sftp::RemoteStamp;

use super::format;
use super::palette::Palette;
use super::syntax::Lang;
use super::text::{self, Indent, LineEnding};
use super::highlight;
use crate::assets::Icon;
use crate::files::{EditRequest, FileManager, FileSession, LoadedFile, MONO_FONT, Outcome, remote_stamp};
use crate::keymap;
use crate::prompts::{self, Answer, Options};
use crate::settings;
use crate::theme::{self, term, ui};
use crate::ui as kit;

actions!(editor, [Save, Find, FindReplace, FindNext, FindPrev, FindClose, FindSwitchField, ReplaceOne, ReplaceAll, Format, CloseMenu]);

/// 编辑器页的按键上下文：⌘S、⌘F 这些（能在设置里改，在 `keymap.rs`）绑在它上面。
pub const CONTEXT: &str = "EditorPage";
/// 右键菜单开着时焦点在它上面（同系统的右键菜单：敲的字不落进文件），Esc 关掉。
const MENU_CONTEXT: &str = "EditorMenu";

/// 查找条里写死的按键：回车 / ⇧回车 上下找，替换框里回车替换当前这个、⌘回车全部替换，Esc 关查找条。
/// Tab 在查找、替换两个框之间切（不让 Root 把焦点切到别处去，也不能当成字敲进框里）。
/// 绑在比 gpui-base 输入框更深的上下文里，压过它自己的回车 / Esc。
pub fn key_bindings() -> Vec<KeyBinding> {
    vec![
        KeyBinding::new("enter", FindNext, Some("EditorFind > Input")),
        KeyBinding::new("shift-enter", FindPrev, Some("EditorFind > Input")),
        KeyBinding::new("escape", FindClose, Some("EditorFind > Input")),
        KeyBinding::new("tab", FindSwitchField, Some("EditorFind > Input")),
        KeyBinding::new("shift-tab", FindSwitchField, Some("EditorFind > Input")),
        KeyBinding::new("enter", ReplaceOne, Some("EditorReplace > Input")),
        KeyBinding::new("cmd-enter", ReplaceAll, Some("EditorReplace > Input")),
        KeyBinding::new("escape", FindClose, Some("EditorReplace > Input")),
        KeyBinding::new("tab", FindSwitchField, Some("EditorReplace > Input")),
        KeyBinding::new("shift-tab", FindSwitchField, Some("EditorReplace > Input")),
        KeyBinding::new("escape", CloseMenu, Some(MENU_CONTEXT)),
    ]
}

/// 高亮最多画这么多个匹配（当前那个前后各一半）：在大文件里搜一个常见的字母会有几十万个，全画每帧都要过一遍。
const MAX_HIGHLIGHTS: usize = 4000;
/// 查找条开着时改了字，隔这么久再重新找（连着敲字不每个键都把整篇搜一遍）。
const RESEARCH_DELAY: Duration = Duration::from_millis(150);
/// 没认出缩进的文件按几格缩进。
const DEFAULT_INDENT: usize = 4;

pub enum EditorEvent {
    /// 打开的文件多了、少了：顶栏的「编辑器」跟着出现 / 消失，这个连接的最后一个关了回文件管理。
    Changed,
    /// 切到编辑器页看这个连接的文件（双击打开了，或者它已经开着）。
    Show(String),
}

/// 一个打开的文件。
struct Doc {
    id: u64,
    connection_id: String,
    /// 存回去用的会话；None = 会话没了（掉线、正在重连）：按的保存等重连上了再存。
    session: Option<FileSession>,
    path: String,
    name: String,
    state: Entity<EditorState>,
    /// 上次读下来 / 存回去时的字：编辑器里的和它不一样 = 改过、还没保存。
    saved: Rope,
    dirty: bool,
    line_ending: LineEnding,
    bom: bool,
    /// 读下来 / 上次存回去后服务器上的样子：存之前比一比，不一样就是这期间被别人改过。
    stamp: Option<RemoteStamp>,
    saving: bool,
    /// 断开时按了保存：重连上了接着存。
    save_on_reconnect: bool,
    /// 查找的高亮。
    highlights: TextDecorationCollection,
    /// 按 Tab 插的缩进，格式化也按它。
    indent: Indent,
    /// 能不能格式化、按哪种。
    format: Option<sshl_format::Kind>,
    /// 正在后台格式化。
    formatting: bool,
    _subscription: Subscription,
}

/// 开着的右键菜单：在哪个文件上、窗口里哪个位置。
struct ContextMenu {
    doc: u64,
    position: Point<Pixels>,
}

struct FindBar {
    open: bool,
    /// 替换那一行展开着。
    replace: bool,
    query: Entity<InputState>,
    replacement: Entity<InputState>,
    /// 当前文件里有几个匹配、现在是第几个（从 0 数）。
    count: (usize, Option<usize>),
    /// 改了字之后排着的重新查找。
    research: Option<Task<()>>,
    /// 上一次找的时候文件里的字：替换完马上重新找过了，替换引起的那次「字变了」不用再找一遍
    /// （再找会从屏幕上第一个算起，当前那个就不是替换后该轮到的下一个了）。
    searched: Option<Rope>,
}

pub struct EditorPage {
    files: WeakEntity<FileManager>,
    docs: Vec<Doc>,
    /// 每个连接正在看哪个文件（文件的 id）。
    current: HashMap<String, u64>,
    /// 这一页显示哪个连接的文件（当前标签）。
    connection: Option<String>,
    /// 正在读下来的（连接 id, 路径）：读的途中再双击不读第二遍。
    loading: HashSet<(String, String)>,
    find: FindBar,
    palette: Palette,
    /// 编辑区的颜色按哪套终端配色算的：换了配色重算。
    theme_id: &'static str,
    next_id: u64,
    focus: FocusHandle,
    menu: Option<ContextMenu>,
    menu_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<EditorEvent> for EditorPage {}

impl Focusable for EditorPage {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.shown() {
            Some(doc) => doc.state.read(cx).focus_handle(cx),
            None => self.focus.clone(),
        }
    }
}

impl EditorPage {
    pub fn new(files: &Entity<FileManager>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = kit::input(|| tr!("查找"), window, cx);
        let replacement = kit::input(|| tr!("替换为"), window, cx);
        let theme = settings::get(cx).terminal_theme();
        let subscriptions = vec![
            cx.subscribe_in(&query, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.query_changed(window, cx);
                }
            }),
            // 终端配色、字体换了：编辑区跟着变（设置里预览时也跟着）
            cx.observe_global_in::<settings::Settings>(window, |this, _, cx| this.settings_changed(cx)),
            // 徽标上的身份（文件管理跟随终端 su / sudo -i）
            cx.observe(files, |_, _, cx| cx.notify()),
        ];
        Self {
            files: files.downgrade(),
            docs: Vec::new(),
            current: HashMap::new(),
            connection: None,
            loading: HashSet::new(),
            find: FindBar { open: false, replace: false, query, replacement, count: (0, None), research: None, searched: None },
            palette: Palette::new(theme),
            theme_id: theme.id,
            next_id: 0,
            focus: cx.focus_handle(),
            menu: None,
            menu_focus: cx.focus_handle(),
            _subscriptions: subscriptions,
        }
    }

    // ---------------------------------------------------------------- 对外接口

    /// 这个连接开着文件吗（顶栏有没有「编辑器」）。
    pub fn has_docs(&self, connection_id: &str) -> bool {
        self.docs.iter().any(|doc| doc.connection_id == connection_id)
    }

    /// 改过还没保存的文件：`connection_id` 给了就只看这个连接的。
    pub fn unsaved(&self, connection_id: Option<&str>) -> Vec<u64> {
        self.docs.iter().filter(|doc| doc.dirty && connection_id.is_none_or(|id| doc.connection_id == id)).map(|doc| doc.id).collect()
    }

    /// 这些文件的连接都还在（存得了）。
    pub fn connected(&self, ids: &[u64]) -> bool {
        ids.iter().all(|id| self.doc(*id).is_some_and(|doc| doc.session.is_some()))
    }

    /// 这一页显示哪个连接的文件（工作区切标签时告诉它）。
    pub fn set_connection(&mut self, connection_id: Option<String>, cx: &mut Context<Self>) {
        if self.connection == connection_id {
            return;
        }
        if let Some(doc) = self.shown() {
            doc.highlights.clear(cx);
        }
        self.find.research = None;
        self.connection = connection_id;
        if self.find.open
            && let Some(id) = self.shown().map(|doc| doc.id)
        {
            self.search(id, true, cx);
        }
        cx.notify();
    }

    /// 双击了服务器上的文本文件：开着就切过去，没开的读下来再打开。
    pub fn open(&mut self, request: EditRequest, window: &mut Window, cx: &mut Context<Self>) {
        let connection_id = request.session.connection_id.clone();
        if let Some(id) = self.docs.iter().find(|doc| doc.connection_id == connection_id && doc.path == request.path).map(|doc| doc.id) {
            self.show_doc(id, window, cx);
            cx.emit(EditorEvent::Show(connection_id));
            return;
        }
        let key = (connection_id.clone(), request.path.clone());
        if !self.loading.insert(key.clone()) {
            return;
        }
        let Some(load) = self.files.update(cx, |files, cx| files.load_for_editor(request.clone(), window, cx)).ok() else { return };
        cx.spawn_in(window, async move |this, cx| {
            let loaded = load.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.loading.remove(&key);
                if let Some(file) = loaded {
                    this.add_doc(request, file, window, cx);
                    cx.emit(EditorEvent::Show(connection_id));
                }
            });
        })
        .detach();
    }

    /// 这个连接有会话连上了（原地重连上了、同一台服务器的另一个标签还连着）：会话没了的文件接到它上面，断开时按过保存的这就存。
    /// 还连着的不动：同一台服务器可以开几个标签，各是一条连接、各有各的身份（那边 sudo -i 了是 root），从哪个标签打开的就经哪个存。
    pub fn session_connected(&mut self, session: &FileSession, window: &mut Window, cx: &mut Context<Self>) {
        let mut pending = Vec::new();
        for doc in &mut self.docs {
            if doc.connection_id == session.connection_id && doc.session.is_none() {
                doc.session = Some(session.clone());
                if std::mem::take(&mut doc.save_on_reconnect) {
                    pending.push(doc.id);
                }
            }
        }
        if !pending.is_empty() {
            self.save_docs(pending, window, cx).detach();
        }
        cx.notify();
    }

    /// 会话没了（标签还在）：开着的文件留着，先存不了。
    pub fn forget_session(&mut self, session_id: &str, cx: &mut Context<Self>) {
        for doc in &mut self.docs {
            if doc.session.as_ref().is_some_and(|session| session.session_id == session_id) {
                doc.session = None;
            }
        }
        cx.notify();
    }

    /// 标签关了：这个连接开着的文件都关掉（没保存的已经问过了）。
    pub fn forget_connection(&mut self, connection_id: &str, cx: &mut Context<Self>) {
        let before = self.docs.len();
        self.docs.retain(|doc| doc.connection_id != connection_id);
        self.current.remove(connection_id);
        self.loading.retain(|(connection, _)| connection != connection_id);
        if self.docs.len() != before {
            cx.emit(EditorEvent::Changed);
        }
        cx.notify();
    }

    /// 焦点交给正在看的文件（工作区的 `refocus`）。没有文件时给这一页自己。
    pub fn focus_current(&self, window: &mut Window, cx: &mut App) {
        match self.shown() {
            Some(doc) => doc.state.update(cx, |state, cx| state.focus(window, cx)),
            None => window.focus(&self.focus, cx),
        }
    }

    /// ⌘W 在编辑器页上：关掉正在看的文件（没保存的先问）。
    pub fn close_current(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.shown().map(|doc| doc.id) {
            self.close_doc(id, window, cx);
        }
    }

    /// 依次存这些文件（关标签、退出前「保存」，重连上了补存断开时按的保存）。全存上了才是 true：有一个没存上
    /// （取消、失败、连接断了）就停下。不换正在看的文件、不挪焦点：重连时人可能在终端里敲字，没存上的提示框里写着是哪个文件。
    pub fn save_docs(&mut self, ids: Vec<u64>, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        cx.spawn_in(window, async move |this, cx| {
            for id in ids {
                let Ok(task) = this.update_in(cx, |this, window, cx| this.save(id, window, cx)) else {
                    return false;
                };
                if !task.await {
                    return false;
                }
            }
            true
        })
    }

    /// 这些文件的名字（提示框里列出来）。
    pub fn names(&self, ids: &[u64]) -> Vec<String> {
        ids.iter().filter_map(|id| self.doc(*id)).map(|doc| doc.name.clone()).collect()
    }

    // ---------------------------------------------------------------- 文件

    fn doc(&self, id: u64) -> Option<&Doc> {
        self.docs.iter().find(|doc| doc.id == id)
    }

    fn doc_mut(&mut self, id: u64) -> Option<&mut Doc> {
        self.docs.iter_mut().find(|doc| doc.id == id)
    }

    /// 正在看的文件（当前连接的）。
    fn shown(&self) -> Option<&Doc> {
        let connection = self.connection.as_deref()?;
        let id = *self.current.get(connection)?;
        self.doc(id)
    }

    fn add_doc(&mut self, request: EditRequest, file: LoadedFile, window: &mut Window, cx: &mut Context<Self>) {
        let EditRequest { session, path, name } = request;
        let LoadedFile { loaded, stamp } = file;
        let id = self.next_id;
        self.next_id += 1;
        let lang = Lang::detect(&path, loaded.text.lines().next().unwrap_or(""));
        let indent = text::detect_indent(&loaded.text, DEFAULT_INDENT);
        let format = format::kind(&path, lang);
        let style = self.palette.editor_style();
        let page = cx.weak_entity();
        let state = cx.new(|cx| {
            let mut state = EditorState::new(window, cx)
                .language(lang.name())
                .line_number(true)
                // 折叠那一栏（18px）在行号和正文之间：高亮器不给折叠范围，栏里什么都不画，只是让行号别贴着字（不开只隔 6px）
                .folding(true)
                .auto_close(false)
                .indent_guides(false)
                .tab_size(TabSize { tab_size: indent.width, hard_tabs: indent.tabs })
                .searchable(false);
            state.set_highlighter_factory(Rc::new(highlight::for_language), cx);
            state.set_editor_style(style);
            state.set_editor_paddings(Edges { top: px(8.), right: px(12.), bottom: px(8.), left: px(4.) });
            state.set_value(loaded.text, window, cx);
            state.on_context_menu(Rc::new(move |_, _, position, window, cx| {
                let _ = page.update(cx, |page, cx| page.open_menu(id, position, window, cx));
            }));
            state
        });
        let saved = state.read(cx).text().clone();
        let highlights = state.update(cx, |state, cx| state.create_decorations_collection(Vec::new(), cx));
        let subscription = cx.subscribe_in(&state, window, move |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change) {
                this.edited(id, window, cx);
            }
        });
        let connection_id = session.connection_id.clone();
        self.docs.push(Doc {
            id,
            connection_id: connection_id.clone(),
            session: Some(session),
            path,
            name,
            state,
            saved,
            dirty: false,
            line_ending: loaded.line_ending,
            bom: loaded.bom,
            stamp,
            saving: false,
            save_on_reconnect: false,
            highlights,
            indent,
            format,
            formatting: false,
            _subscription: subscription,
        });
        cx.emit(EditorEvent::Changed);
        self.show_doc(id, window, cx);
    }

    /// 切到这个文件（它那个连接正在看的就是它），焦点给它。
    fn show_doc(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(connection_id) = self.doc(id).map(|doc| doc.connection_id.clone()) else { return };
        if self.connection.as_deref() == Some(connection_id.as_str())
            && let Some(old) = self.shown().filter(|doc| doc.id != id)
        {
            old.highlights.clear(cx);
        }
        self.current.insert(connection_id.clone(), id);
        if self.find.open && self.connection.as_deref() == Some(connection_id.as_str()) {
            self.find.research = None;
            self.search(id, true, cx);
        }
        if let Some(doc) = self.doc(id) {
            doc.state.update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    /// 编辑器里的字变了：和存过的一样就不算改过（撤销回去了）。查找条开着时等一会儿重新找。
    fn edited(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.doc_mut(id) else { return };
        let dirty = doc.state.read(cx).text() != &doc.saved;
        if doc.dirty != dirty {
            doc.dirty = dirty;
            cx.notify();
        }
        let searched = self.find.searched.as_ref().is_some_and(|text| self.doc(id).is_some_and(|doc| doc.state.read(cx).text() == text));
        if self.find.open && !searched && self.shown().is_some_and(|doc| doc.id == id) {
            self.find.research = Some(cx.spawn_in(window, async move |this, cx| {
                cx.background_executor().timer(RESEARCH_DELAY).await;
                let _ = this.update(cx, |this, cx| {
                    this.find.research = None;
                    // 等的工夫换了文件：高亮只画在看着的那个上（关查找条时只清它的）
                    if this.find.open && this.shown().is_some_and(|doc| doc.id == id) {
                        this.search(id, true, cx);
                    }
                });
            }));
        }
    }

    /// 关掉一个文件。改过没保存的先问（同系统的「要存吗」）：连着时可以存了再关，断开了只能丢掉或者不关。
    fn close_doc(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.doc(id) else { return };
        if !doc.dirty {
            return self.remove_doc(id, window, cx);
        }
        let name = doc.name.clone();
        if doc.session.is_none() {
            let mut options = Options::new(tr!("「{}」还没保存", name))
                .message(tr!("连接已断开，现在存不了。关掉会丢掉这些修改。"))
                .confirm(tr!("关闭"));
            options.destructive = true;
            let answer = prompts::confirm(window, cx, options);
            cx.spawn_in(window, async move |this, cx| {
                if answer.await.unwrap_or(false) {
                    let _ = this.update_in(cx, |this, window, cx| this.remove_doc(id, window, cx));
                }
            })
            .detach();
            return;
        }
        let options = Options::new(tr!("要保存对「{}」的修改吗？", name))
            .message(tr!("不保存的话，这些修改会丢掉。"))
            .confirm(tr!("保存"))
            .alternative(tr!("不保存"));
        let answer = prompts::choose(window, cx, options);
        cx.spawn_in(window, async move |this, cx| {
            let close = match answer.await.unwrap_or(Answer::Cancel) {
                Answer::Cancel => false,
                Answer::Alternative => true,
                Answer::Confirm => {
                    let Ok(saved) = this.update_in(cx, |this, window, cx| this.save(id, window, cx)) else { return };
                    saved.await
                }
            };
            if close {
                let _ = this.update_in(cx, |this, window, cx| this.remove_doc(id, window, cx));
            }
        })
        .detach();
    }

    fn remove_doc(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.docs.iter().position(|doc| doc.id == id) else { return };
        let doc = self.docs.remove(index);
        let connection_id = doc.connection_id;
        if self.current.get(&connection_id) == Some(&id) {
            // 换成同一个连接里挨着的那个（后面的，没有就前面的）
            let siblings: Vec<u64> = self.docs.iter().filter(|doc| doc.connection_id == connection_id).map(|doc| doc.id).collect();
            let before = self.docs[..index].iter().filter(|doc| doc.connection_id == connection_id).count();
            match siblings.get(before).or(siblings.last()) {
                Some(&next) => {
                    self.current.insert(connection_id.clone(), next);
                    if self.connection.as_deref() == Some(connection_id.as_str()) {
                        self.show_doc(next, window, cx);
                    }
                }
                None => {
                    self.current.remove(&connection_id);
                }
            }
        }
        cx.emit(EditorEvent::Changed);
        cx.notify();
    }

    // ---------------------------------------------------------------- 格式化

    fn format_action(&mut self, _: &Format, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.shown().map(|doc| doc.id) {
            self.format(id, window, cx);
        }
    }

    /// 格式化这个文件（右键「格式化文档」、⇧⌘F）：在格式化子程序里跑，跑完文件没再改过才换上。换上算一步，⌘Z 撤得回去；
    /// 光标留在原来那个字上，它那一行在屏幕上的位置不变。格式化器报错（文件里有语法错误）就说哪儿错了，一个字不改。
    fn format(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(doc) = self.doc_mut(id) else { return };
        if doc.formatting {
            return;
        }
        let Some(kind) = doc.format else {
            let options = Options::new(tr!("这种文件不能格式化")).message(tr!(
                "能格式化的有 JSON、JavaScript / TypeScript、YAML、TOML、CSS、HTML、XML、Markdown、shell 脚本、Python、Go、PHP、Lua、SQL、Dockerfile、nginx 配置，以及 git、systemd、ssh、php.ini 这类 INI 配置。.env 和 .properties 的值连空格都算数，不格式化。"
            ));
            prompts::alert_later(window, cx, options);
            return;
        };
        doc.formatting = true;
        let before = doc.state.read(cx).text().clone();
        let job = format_in_background(kind, doc.path.clone(), before.to_string(), doc.indent);
        cx.spawn_in(window, async move |this, cx| {
            let result = job.await;
            let _ = this.update_in(cx, |this, window, cx| {
                let Some(doc) = this.doc_mut(id) else { return };
                doc.formatting = false;
                let state = doc.state.clone();
                match result {
                    // 跑的工夫又改了字：这份结果对不上了，不换（再按一次就是）
                    Ok(formatted) => {
                        if state.read(cx).text() == &before {
                            state.update(cx, |state, cx| replace_formatted(state, &formatted, window, cx));
                        }
                    }
                    Err(error) => {
                        prompts::alert_later(window, cx, Options::new(tr!("格式化失败")).message(error));
                    }
                }
            });
        })
        .detach();
    }

    // ---------------------------------------------------------------- 右键菜单

    /// 在编辑区里右键（gpui-base 先按系统的习惯挪好了光标：点在选中的字外面就把光标挪过去）。
    fn open_menu(&mut self, id: u64, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        if self.shown().map(|doc| doc.id) != Some(id) {
            return;
        }
        self.menu = Some(ContextMenu { doc: id, position });
        window.focus(&self.menu_focus, cx);
        cx.notify();
    }

    fn close_menu(&mut self, _: &CloseMenu, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        self.focus_current(window, cx);
        cx.notify();
    }

    fn menu_entries(&self, doc: &Doc, window: &Window, cx: &mut Context<Self>) -> Vec<kit::MenuEntry> {
        let state = doc.state.read(cx);
        let selected = !state.selected_range().is_empty();
        let editor_focus = state.focus_handle(cx);
        let id = doc.id;
        let page = cx.weak_entity();
        let format = kit::MenuItem::new(tr!("格式化文档"), move |window, cx| {
            let _ = page.update(cx, |page, cx| {
                page.focus_current(window, cx);
                page.format(id, window, cx);
            });
        })
        .shortcut(keymap::shortcut(cx, "editor-format"))
        .disabled(doc.format.is_none() || doc.formatting);
        // 剪切、拷贝、粘贴、全选交给编辑区自己（gpui-base 的动作），快捷键也读它实际绑的
        let edit = |label: String, action: Box<dyn Action>, disabled: bool| {
            let shortcut = window
                .highest_precedence_binding_for_action_in(action.as_ref(), &editor_focus)
                .and_then(|binding| binding.keystrokes().first().map(|stroke| keymap::display(&stroke.unparse(gpui::OperatingSystem::Mac))));
            let focus = editor_focus.clone();
            kit::MenuItem::new(label, move |window, cx| {
                window.focus(&focus, cx);
                window.dispatch_action(action.boxed_clone(), cx);
            })
            .shortcut(shortcut)
            .disabled(disabled)
        };
        vec![
            kit::MenuEntry::Item(format),
            kit::MenuEntry::Separator,
            kit::MenuEntry::Item(edit(tr!("剪切").into(), Box::new(base::Cut), !selected)),
            kit::MenuEntry::Item(edit(tr!("拷贝").into(), Box::new(base::Copy), !selected)),
            kit::MenuEntry::Item(edit(tr!("粘贴").into(), Box::new(base::Paste), false)),
            kit::MenuEntry::Separator,
            kit::MenuEntry::Item(edit(tr!("全选").into(), Box::new(base::SelectAll), false)),
        ]
    }

    fn render_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let menu = self.menu.as_ref()?;
        // 菜单开着时换了文件、关了文件：菜单跟着没了
        let Some(doc) = self.shown().filter(|doc| doc.id == menu.doc) else {
            self.menu = None;
            return None;
        };
        let position = menu.position;
        let entries = self.menu_entries(doc, window, cx);
        let page = cx.weak_entity();
        let dismiss = move |_: &mut Window, cx: &mut App| {
            let _ = page.update(cx, |page, cx| {
                page.menu = None;
                cx.notify();
            });
        };
        let outside = dismiss.clone();
        Some(
            deferred(
                anchored().position(position).snap_to_window().child(
                    div()
                        .id("editor-menu")
                        .key_context(MENU_CONTEXT)
                        .track_focus(&self.menu_focus)
                        .on_action(cx.listener(Self::close_menu))
                        .occlude()
                        .on_mouse_down_out(move |_, window, cx| outside(window, cx))
                        .child(kit::menu_panel(entries, dismiss)),
                ),
            )
            .with_priority(2),
        )
    }

    // ---------------------------------------------------------------- 保存

    fn save_action(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.shown().map(|doc| doc.id) {
            self.save(id, window, cx).detach();
        }
    }

    /// 存一个文件，存上了是 true。断开了的记下来，重连上了接着存（`session_connected`）。
    fn save(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) -> Task<bool> {
        let Some(doc) = self.doc_mut(id) else { return Task::ready(false) };
        if doc.saving {
            return Task::ready(false);
        }
        let Some(session) = doc.session.clone() else {
            doc.save_on_reconnect = true;
            cx.notify();
            return Task::ready(false);
        };
        doc.saving = true;
        let job = SaveJob {
            id,
            session,
            path: doc.path.clone(),
            name: doc.name.clone(),
            text: doc.state.read(cx).text().clone(),
            stamp: doc.stamp,
            line_ending: doc.line_ending,
            bom: doc.bom,
        };
        let files = self.files.clone();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let saved = save_doc(&this, &files, cx, job).await;
            let _ = this.update(cx, |this, cx| {
                if let Some(doc) = this.doc_mut(id) {
                    doc.saving = false;
                }
                cx.notify();
            });
            saved
        })
    }

    /// 存完了：存的那一版成了「存过的」（存的途中又敲了字的，照旧算改过），记下服务器上现在的样子。
    fn saved(&mut self, id: u64, text: Rope, stamp: Option<RemoteStamp>, cx: &mut Context<Self>) {
        let Some(doc) = self.doc_mut(id) else { return };
        doc.dirty = doc.state.read(cx).text() != &text;
        doc.saved = text;
        doc.stamp = stamp;
        doc.save_on_reconnect = false;
        cx.notify();
    }

    /// 存的途中会话没了：这次不算，重连上了再存。
    fn interrupted(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(doc) = self.doc_mut(id) {
            doc.save_on_reconnect = true;
        }
        cx.notify();
    }

    fn still_on(&self, id: u64, session_id: &str) -> bool {
        self.doc(id).and_then(|doc| doc.session.as_ref()).is_some_and(|session| session.session_id == session_id)
    }

    // ---------------------------------------------------------------- 外观

    /// 字体、字号画的时候现取；终端配色换了重算编辑区的颜色。
    fn settings_changed(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        let theme = settings::get(cx).terminal_theme();
        if theme.id == self.theme_id {
            return;
        }
        self.theme_id = theme.id;
        self.palette = Palette::new(theme);
        let style = self.palette.editor_style();
        for doc in &self.docs {
            doc.state.update(cx, |state, cx| {
                state.set_editor_style(style.clone());
                state.refresh(cx);
            });
        }
    }

    // ---------------------------------------------------------------- 查找、替换

    fn find_action(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(false, window, cx);
    }

    fn find_replace(&mut self, _: &FindReplace, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find(true, window, cx);
    }

    /// ⌘F / ⌥⌘F：打开查找条，焦点进查找框、全选里面的字。编辑区里选着一段（一行以内）就拿它来找。
    /// ⌥⌘F 同 VS Code：选着的字拿来当了查找词、或者焦点本来就在查找框里，才进「替换为」；不然先敲要找的。
    fn open_find(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((id, selected)) = self.shown().map(|doc| (doc.id, doc.state.read(cx).selected_value())) else { return };
        let in_query = self.find.open && self.find.query.read(cx).focus_handle(cx).is_focused(window);
        let seeded = !selected.is_empty() && !selected.contains('\n');
        self.find.open = true;
        self.find.replace |= replace;
        if seeded {
            self.find.query.update(cx, |input, cx| input.set_value(selected, window, cx));
        }
        self.search(id, true, cx);
        let focus = if replace && (seeded || in_query) { self.find.replacement.clone() } else { self.find.query.clone() };
        focus.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        cx.notify();
    }

    fn query_changed(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.shown().map(|doc| doc.id) {
            self.search(id, true, cx);
        }
    }

    fn find_next(&mut self, _: &FindNext, window: &mut Window, cx: &mut Context<Self>) {
        self.step(true, window, cx);
    }

    fn find_prev(&mut self, _: &FindPrev, window: &mut Window, cx: &mut Context<Self>) {
        self.step(false, window, cx);
    }

    /// 下一个 / 上一个（两头绕回），滚过去。查找条没开时先打开（⌘G 接着找上次的词）。
    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find.open {
            return self.open_find(false, window, cx);
        }
        self.settle(cx);
        let Some(doc) = self.shown() else { return };
        let id = doc.id;
        doc.state.update(cx, |state, cx| {
            if forward {
                state.next_search_match(cx);
            } else {
                state.previous_search_match(cx);
            }
        });
        self.search(id, false, cx);
    }

    /// 关查找条：高亮去掉，选中找到的那个，焦点回编辑区（同 VS Code）。
    fn find_close(&mut self, _: &FindClose, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find.open {
            return;
        }
        self.settle(cx);
        self.find.open = false;
        self.find.searched = None;
        if let Some(doc) = self.shown() {
            doc.highlights.clear(cx);
            let current = doc.state.read(cx).search_session().matcher.current().and_then(|index| {
                let ranges = doc.state.read(cx).search_session().matcher.matched_ranges();
                ranges.get(index).cloned()
            });
            doc.state.update(cx, |state, cx| {
                state.close_search(cx);
                if let Some(range) = current {
                    state.set_selected_range(range, cx);
                }
                state.focus(window, cx);
            });
        }
        cx.notify();
    }

    fn switch_field(&mut self, _: &FindSwitchField, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find.replace {
            return;
        }
        let to_query = self.find.replacement.read(cx).focus_handle(cx).is_focused(window);
        let target = if to_query { self.find.query.clone() } else { self.find.replacement.clone() };
        target.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
    }

    fn replace_one(&mut self, _: &ReplaceOne, window: &mut Window, cx: &mut Context<Self>) {
        self.settle(cx);
        let Some(doc) = self.shown() else { return };
        let id = doc.id;
        let replacement = self.find.replacement.read(cx).value().to_string();
        doc.state.update(cx, |state, cx| state.replace_current_search_match(&replacement, window, cx));
        self.search(id, false, cx);
    }

    fn replace_all(&mut self, _: &ReplaceAll, window: &mut Window, cx: &mut Context<Self>) {
        self.settle(cx);
        let Some(doc) = self.shown() else { return };
        let id = doc.id;
        let replacement = self.find.replacement.read(cx).value().to_string();
        doc.state.update(cx, |state, cx| state.replace_all_search_matches(&replacement, window, cx));
        self.search(id, false, cx);
    }

    /// 改了字还没重新找（等着的那 150ms 里）就上下找、替换、关查找条：先找完。不然 gpui-base 拿新的字重扫、
    /// 当前那个回到第一个，替换掉的不是高亮的那个；关查找条时选中的还是改字之前的位置。
    fn settle(&mut self, cx: &mut Context<Self>) {
        if self.find.research.take().is_some()
            && let Some(id) = self.shown().map(|doc| doc.id)
        {
            self.search(id, true, cx);
        }
    }

    /// 按查找框里的词重新找一遍、重画高亮。`anchor`：当前那个从屏幕上看得见的第一个算起（敲了新词、改了字之后），
    /// 否则留在原来那个（上下找、替换之后）。gpui-base 的查找会话找完就关掉：开着的话它自己拿选区色把匹配再画一遍。
    fn search(&mut self, id: u64, anchor: bool, cx: &mut Context<Self>) {
        let query = if self.find.open { self.find.query.read(cx).value().to_string() } else { String::new() };
        let Some(doc) = self.doc(id) else { return };
        let (ranges, current) = doc.state.update(cx, |state, cx| {
            if anchor {
                // 换个词再换回来：gpui-base 只在词变了的时候从屏幕上算起
                state.set_search_query(String::new(), true, cx);
            }
            state.set_search_query(query.clone(), true, cx);
            // 当前那个不在屏幕上就滚过去（下一个再上一个，停在它那儿）；在屏幕上的不动，敲词时编辑区不跟着跳
            let matcher = &state.search_session().matcher;
            let row = matcher.current().and_then(|index| matcher.matched_ranges().get(index).map(|range| state.text().offset_to_point(range.start).row));
            if anchor && let Some(row) = row && !state.visible_row_range().is_some_and(|rows| rows.contains(&row)) {
                state.next_search_match(cx);
                state.previous_search_match(cx);
            }
            state.close_search(cx);
            let matcher = &state.search_session().matcher;
            (matcher.matched_ranges(), matcher.current())
        });
        doc.highlights.set(match_highlights(&ranges, current), cx);
        self.find.searched = Some(doc.state.read(cx).text().clone());
        self.find.count = (ranges.len(), current);
        cx.notify();
    }

    // ---------------------------------------------------------------- 画

    fn header(&self, doc: &Doc, cx: &mut Context<Self>) -> Div {
        let palette = self.palette;
        let connection = doc.connection_id.clone();
        let tabs: Vec<_> = self.docs.iter().filter(|d| d.connection_id == connection).map(|d| self.file_tab(d, d.id == doc.id, cx)).collect();
        let user = doc.session.as_ref().and_then(|session| self.files.upgrade().and_then(|files| files.read(cx).file_user(&session.session_id)));
        div()
            .debug_selector(|| "editor-header".into())
            .min_h(px(44.))
            .flex_shrink_0()
            .pl(px(8.))
            .pr(px(10.))
            .py(px(8.))
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .border_b_1()
            .border_color(palette.ink(0.08))
            .child(div().flex().flex_wrap().items_center().gap(px(2.)).children(tabs))
            .child(
                div()
                    .ml_auto()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .when_some(user, |row, user| row.child(user_badge(user, &palette)))
                    .child(
                        div()
                            .min_w_0()
                            .font_family(MONO_FONT)
                            .text_size(px(12.))
                            .text_color(term::hsla(palette.muted))
                            .child(doc.path.clone()),
                    )
                    .child(self.save_button(doc, cx)),
            )
    }

    /// 一个文件标签：没保存的带个点（悬停变成 ×），正在看的带 ×。
    fn file_tab(&self, doc: &Doc, active: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let palette = self.palette;
        let id = doc.id;
        let group: SharedString = format!("editor-tab-{id}").into();
        let close_label: SharedString =
            if doc.dirty { tr!("关闭 {}（还没保存）", doc.name).into() } else { tr!("关闭 {}", doc.name).into() };
        let (dot, cross) = match (doc.dirty, active) {
            (true, _) => (true, false),
            (false, true) => (false, true),
            (false, false) => (false, false),
        };
        div()
            .id(("editor-tab", id as usize))
            .group(group.clone())
            .role(Role::Tab)
            .aria_label(SharedString::from(doc.name.clone()))
            .h(px(28.))
            .pl(px(10.))
            .pr(px(4.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(4.))
            .rounded(px(6.))
            .text_size(px(13.))
            .whitespace_nowrap()
            .cursor_pointer()
            .map(|tab| {
                if active {
                    tab.bg(palette.ink(0.10)).text_color(palette.ink(0.9)).font_weight(FontWeight::MEDIUM)
                } else {
                    tab.text_color(term::hsla(palette.muted)).hover(move |s| s.bg(palette.ink(0.05)))
                }
            })
            .tooltip({
                let path: SharedString = doc.path.clone().into();
                move |window, cx| kit::tooltip(path.clone(), window, cx)
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.show_doc(id, window, cx)))
            .child(doc.name.clone())
            .child(
                div()
                    .id(("editor-tab-close", id as usize))
                    .role(Role::Button)
                    .aria_label(close_label)
                    .relative()
                    .size(px(18.))
                    .flex_shrink_0()
                    .rounded(px(4.))
                    .hover(move |s| s.bg(palette.ink(0.10)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.close_doc(id, window, cx);
                    }))
                    // 点和 × 叠在一起：悬停时只显示 ×
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(!dot, |d| d.invisible())
                            .group_hover(group.clone(), |s| s.invisible())
                            .child(div().size(px(8.)).rounded_full().bg(palette.ink(0.9))),
                    )
                    .child(
                        div()
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(!cross, |d| d.invisible())
                            .group_hover(group, |s| s.visible())
                            .child(kit::icon_sized(Icon::X, 12.)),
                    ),
            )
    }

    fn save_button(&self, doc: &Doc, cx: &mut Context<Self>) -> Stateful<Div> {
        let id = doc.id;
        let (label, enabled): (SharedString, bool) = if doc.saving {
            (tr!("保存中…").into(), false)
        } else if doc.save_on_reconnect {
            (tr!("重连后保存").into(), false)
        } else {
            (tr!("保存").into(), doc.dirty)
        };
        let title = keymap::with_shortcut(cx, tr!("保存"), "editor-save");
        div()
            .id("editor-save")
            .role(Role::Button)
            .aria_label(title.clone())
            .h(px(28.))
            .px(px(12.))
            .flex()
            .flex_shrink_0()
            .items_center()
            .rounded(px(8.))
            .bg(theme::color(ui::PRIMARY))
            .text_color(theme::color(ui::PRIMARY_FOREGROUND))
            .text_size(px(13.))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .when(!enabled, |b| b.opacity(0.5))
            .when(enabled, |b| b.cursor_pointer().hover(|s| s.opacity(0.9)))
            .tooltip(move |window, cx| kit::tooltip(title.clone(), window, cx))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if this.doc(id).is_some_and(|doc| doc.dirty && !doc.saving) {
                    this.save(id, window, cx).detach();
                }
            }))
            .child(label)
    }

    fn find_bar(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let (total, current) = self.find.count;
        let query = self.find.query.read(cx).value();
        let count: SharedString = match (query.is_empty(), total, current) {
            (true, ..) => SharedString::default(),
            (false, total, Some(index)) => format!("{}/{total}", index + 1).into(),
            (false, ..) => tr!("无结果").into(),
        };
        let replace = self.find.replace;
        let toggle_label = keymap::with_shortcut(cx, if replace { tr!("收起替换") } else { tr!("替换") }, "editor-replace");
        div()
            .id("editor-find")
            .debug_selector(|| "editor-find-bar".into())
            .role(Role::Search)
            .aria_label(tr!("在文件里查找"))
            .absolute()
            .top(px(8.))
            .right(px(12.))
            .occlude()
            .py(px(4.))
            .pl(px(4.))
            .pr(px(4.))
            .flex()
            .flex_col()
            .gap(px(4.))
            .rounded(px(9.))
            .border_1()
            .border_color(theme::color(ui::BORDER))
            .bg(theme::color(ui::CARD))
            .text_color(theme::color(ui::FOREGROUND))
            .text_size(px(13.))
            .shadow_md()
            .child(
                div()
                    .key_context("EditorFind")
                    .h(px(26.))
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .child(
                        kit::mini_button("editor-find-toggle", if replace { Icon::ChevronDown } else { Icon::ChevronRight }, toggle_label, ui::MUTED_FOREGROUND)
                            .size(px(24.))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.find.replace = !this.find.replace;
                                if this.find.replace {
                                    this.find.replacement.update(cx, |input, cx| input.focus(window, cx));
                                } else {
                                    this.find.query.update(cx, |input, cx| input.focus(window, cx));
                                }
                                cx.notify();
                            })),
                    )
                    .child(div().w(px(170.)).child(TextInput::new(&self.find.query)))
                    .child(div().min_w(px(44.)).px(px(6.)).flex_shrink_0().text_size(px(12.)).text_color(theme::color(ui::MUTED_FOREGROUND)).child(count))
                    .child(
                        kit::mini_button("editor-find-prev", Icon::ChevronUp, tr!("上一个（⇧↵）"), ui::MUTED_FOREGROUND)
                            .size(px(24.))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.step(false, window, cx))),
                    )
                    .child(
                        kit::mini_button("editor-find-next", Icon::ChevronDown, tr!("下一个（↵）"), ui::MUTED_FOREGROUND)
                            .size(px(24.))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.step(true, window, cx))),
                    )
                    .child(
                        kit::mini_button("editor-find-close", Icon::X, tr!("关闭（Esc）"), ui::MUTED_FOREGROUND)
                            .size(px(24.))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.find_close(&FindClose, window, cx))),
                    ),
            )
            .when(replace, |bar| {
                bar.child(
                    div()
                        .key_context("EditorReplace")
                        .h(px(26.))
                        .pl(px(26.))
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(div().w(px(170.)).child(TextInput::new(&self.find.replacement)))
                        .child(
                            text_button("editor-replace-one", tr!("替换"), tr!("替换这一个（↵）"))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.replace_one(&ReplaceOne, window, cx))),
                        )
                        .child(
                            text_button("editor-replace-all", tr!("全部替换"), tr!("全部替换（⌘↵）"))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.replace_all(&ReplaceAll, window, cx))),
                        ),
                )
            })
    }
}

impl Render for EditorPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = self.palette;
        let settings = settings::get(cx);
        let (family, size) = (settings.font_family.clone(), settings.font_size);
        let page = div()
            .id("editor-page")
            .key_context(CONTEXT)
            .size_full()
            .flex()
            .flex_col()
            .bg(term::hsla(palette.background))
            .text_color(term::hsla(palette.text))
            .on_action(cx.listener(Self::save_action))
            .on_action(cx.listener(Self::find_action))
            .on_action(cx.listener(Self::find_replace))
            .on_action(cx.listener(Self::find_next))
            .on_action(cx.listener(Self::find_prev))
            .on_action(cx.listener(Self::find_close))
            .on_action(cx.listener(Self::switch_field))
            .on_action(cx.listener(Self::replace_one))
            .on_action(cx.listener(Self::replace_all))
            .on_action(cx.listener(Self::format_action))
            // 按在拿不了焦点的地方（标签行的空白、路径、按钮）：焦点给正在看的文件，不落到外面（工作区的根）去，
            // 不然之后打字、⌘S、⌘F 都没反应。按在编辑区里的它自己拿了焦点（标记过已处理），不动光标；查找条挡着后面，按不到这儿
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    if !window.default_prevented() && this.shown().is_some() {
                        this.focus_current(window, cx);
                        window.prevent_default();
                    }
                }),
            );
        let menu = self.render_menu(window, cx);
        let Some(doc) = self.shown() else {
            return page.track_focus(&self.focus);
        };
        let header = self.header(doc, cx);
        let state = doc.state.clone();
        let find = self.find.open.then(|| self.find_bar(cx));
        let code = code_area(family.into(), size).debug_selector(|| "editor-code".into()).child(Editor::new(&state)).children(find);
        page.child(header).child(code).children(menu)
    }
}

/// 在后台格式化：格式化子程序（`sshl-format`，Go 和 shell 脚本是 `sshl-format-go`）跑，这边一个线程等它，不占界面线程。`Err` 是给用户看的原因。
fn format_in_background(kind: sshl_format::Kind, path: String, text: String, indent: Indent) -> impl Future<Output = Result<String, String>> {
    let (sender, receiver) = futures::channel::oneshot::channel();
    let builder = std::thread::Builder::new().name("format".into());
    // 测试里在这个线程上直接格式化（debug 构建的栈帧大）
    #[cfg(test)]
    let builder = builder.stack_size(64 << 20);
    let spawned = builder.spawn(move || {
        let _ = sender.send(run_formatter(kind, &path, text, indent));
    });
    async move {
        spawned.map_err(|error| error.to_string())?;
        receiver.await.unwrap_or(Err(sshl_format::Failure::Crashed)).map_err(format::explain)
    }
}

/// 格式化子程序和 SSHL 自己在同一个目录里（SSHL.app/Contents/MacOS/、target/debug/）。
#[cfg(not(test))]
fn run_formatter(kind: sshl_format::Kind, path: &str, text: String, indent: Indent) -> Result<String, sshl_format::Failure> {
    let program = std::env::current_exe().map_err(sshl_format::Failure::Spawn)?.with_file_name(kind.program());
    sshl_format::run(&program, kind, path, text, indent, sshl_format::LIMITS)
}

/// 单元测试的程序旁边没有格式化子程序；起子程序的那一套在 `tests/format_process.rs` 里测（Go、shell 的在 `crates/format-go/tests`）。
#[cfg(test)]
fn run_formatter(kind: sshl_format::Kind, path: &str, text: String, indent: Indent) -> Result<String, sshl_format::Failure> {
    sshl_formatters::format(kind, path, &text, indent).map_err(sshl_format::Failure::Error)
}

/// 换上格式化好的字：只换前后不一样的中间那一段，算一步编辑（⌘Z 一下撤回去）。光标留在原来那个字上，
/// 它那一行在屏幕上的位置不变（整篇往上或往下挪，光标那一行不跳）。
fn replace_formatted(state: &mut EditorState, formatted: &str, window: &mut Window, cx: &mut Context<EditorState>) {
    let old = state.text().to_string();
    if old == formatted {
        return;
    }
    let cursor = state.cursor();
    let line = state.cursor_position().line;
    let scroll = state.scroll_offset();
    let (start, old_end, new_end) = changed_range(&old, formatted);
    state.set_selected_range(start..old_end, cx);
    state.replace(formatted[start..new_end].to_string(), window, cx);
    let cursor = follow_offset(&old, formatted, cursor);
    state.set_selected_range(cursor..cursor, cx);
    if let Some(line_height) = state.line_height() {
        let moved = state.cursor_position().line as f32 - line as f32;
        state.set_scroll_offset(point(scroll.x, scroll.y - line_height * moved), cx);
    }
}

/// 两段字不一样的那一段：（开头，原来的结尾，新的结尾），都在字符边界上。
fn changed_range(old: &str, new: &str) -> (usize, usize, usize) {
    let mut start = old.bytes().zip(new.bytes()).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(start) || !new.is_char_boundary(start) {
        start -= 1;
    }
    let room = (old.len() - start).min(new.len() - start);
    let mut suffix = old.bytes().rev().zip(new.bytes().rev()).take(room).take_while(|(a, b)| a == b).count();
    while !old.is_char_boundary(old.len() - suffix) || !new.is_char_boundary(new.len() - suffix) {
        suffix -= 1;
    }
    (start, old.len() - suffix, new.len() - suffix)
}

/// 格式化后光标该在哪：数它前面有几个不是空白的字，在新的字里数到同样多——格式化多半只改空白，数出来正好是原来那个字。
/// 光标贴在一个字后面（行尾、词尾）就跟着那个字，在空白里就跟着后面那个字。
fn follow_offset(old: &str, new: &str, offset: usize) -> usize {
    let before = &old[..offset];
    let count = before.chars().filter(|c| !c.is_whitespace()).count();
    let after_a_char = before.chars().next_back().is_some_and(|c| !c.is_whitespace());
    let mut seen = 0;
    for (index, c) in new.char_indices() {
        if c.is_whitespace() {
            continue;
        }
        if seen == count && !after_a_char {
            return index;
        }
        seen += 1;
        if seen == count && after_a_char {
            return index + c.len_utf8();
        }
    }
    new.len()
}

/// 编辑区：字体、字号同终端，也同终端不连字（`->`、`==` 不连成箭头、长等号）。
fn code_area(family: SharedString, size: f32) -> Div {
    div()
        .flex_1()
        .min_h_0()
        .relative()
        .font_family(family)
        .font_features(crate::terminal::without_ligatures())
        .text_size(px(size))
        .line_height(px((size * 1.375).round()))
}

/// 存一个文件要的东西（存的那一刻的字）。
struct SaveJob {
    id: u64,
    session: FileSession,
    path: String,
    name: String,
    text: Rope,
    stamp: Option<RemoteStamp>,
    line_ending: LineEnding,
    bom: bool,
}

/// 存一个文件：先比服务器上的样子（打开之后被别人改过就问要不要覆盖），再按读进来时的行尾和 BOM 写回去。
/// 存的途中会话没了：安静地记下来，重连上了再存（不弹假的「被改过了」、「找不到会话」）。
async fn save_doc(this: &WeakEntity<EditorPage>, files: &WeakEntity<FileManager>, cx: &mut AsyncWindowContext, job: SaveJob) -> bool {
    let SaveJob { id, session, path, name, text, stamp, line_ending, bom } = job;
    let alive = |this: &WeakEntity<EditorPage>, cx: &mut AsyncWindowContext| {
        let alive = this.read_with(cx, |this, _| this.still_on(id, &session.session_id)).unwrap_or(false);
        if !alive {
            let _ = this.update(cx, |this, cx| this.interrupted(id, cx));
        }
        alive
    };
    let current = remote_stamp(&session.session_id, &path).await;
    if !alive(this, cx) {
        return false;
    }
    if current != stamp {
        let mut options = match current {
            Some(_) => Options::new(tr!("「{}」在服务器上被改过了", name)).message(tr!("打开之后，服务器上的这个文件又被改过。用你改的版本覆盖它吗？")).confirm(tr!("覆盖")),
            None => Options::new(tr!("「{}」在服务器上不见了", name)).message(tr!("打开之后，服务器上的这个文件被删掉或改了名。要按原来的路径再存一份吗？")).confirm(tr!("保存")),
        }
        .detail(path.clone());
        options.destructive = current.is_some();
        let Ok(answer) = cx.update(|window, cx| prompts::confirm(window, cx, options)) else { return false };
        if !answer.await.unwrap_or(false) || !alive(this, cx) {
            return false;
        }
    }
    let snapshot = text.clone();
    let bytes = cx.background_executor().spawn(async move { text::encode(&snapshot.to_string(), line_ending, bom) }).await;
    let Ok(upload) = files.update_in(cx, |files, window, cx| files.save_text(session.clone(), path.clone(), bytes, window, cx)) else { return false };
    let outcome = upload.await;
    if outcome != Outcome::Ok && !alive(this, cx) {
        return false;
    }
    match outcome {
        Outcome::Ok => {
            let stamp = remote_stamp(&session.session_id, &path).await;
            let _ = this.update(cx, |this, cx| this.saved(id, text, stamp, cx));
            true
        }
        Outcome::Failed(error) => {
            let options = Options::new(tr!("保存失败")).detail(path).message(error);
            let _ = cx.update(|window, cx| prompts::alert_later(window, cx, options));
            false
        }
        Outcome::Cancelled | Outcome::Stopped => false,
    }
}

/// 查找的高亮：同终端里的查找，匹配淡黄底黑字、当前那个橙底。最多画 `MAX_HIGHLIGHTS` 个（当前那个前后各一半）。
fn match_highlights(ranges: &[Range<usize>], current: Option<usize>) -> Vec<TextDecoration> {
    let style = |bg| HighlightStyle { background_color: Some(term::hsla(bg)), color: Some(term::hsla(term::SEARCH_FG)), ..Default::default() };
    let center = current.unwrap_or(0);
    let start = center.saturating_sub(MAX_HIGHLIGHTS / 2);
    let end = (start + MAX_HIGHLIGHTS).min(ranges.len());
    let start = end.saturating_sub(MAX_HIGHLIGHTS);
    (start..end)
        .map(|index| TextDecoration::new(ranges[index].clone(), style(if Some(index) == current { term::SEARCH_SELECTED_BG } else { term::SEARCH_BG })))
        .collect()
}

/// 标签行上的身份徽标：保存时以谁的身份写（文件管理跟随终端 su / sudo -i）。
fn user_badge(user: String, palette: &Palette) -> Stateful<Div> {
    let title: SharedString = tr!("以 {} 身份保存", user).into();
    div()
        .id("editor-user")
        .h(px(24.))
        .px(px(8.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .gap(px(4.))
        .rounded(px(6.))
        .bg(term::hsla(palette.accent_bg))
        .text_color(term::hsla(palette.accent))
        .text_size(px(12.))
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .tooltip(move |window, cx| kit::tooltip(title.clone(), window, cx))
        .child(kit::icon_sized(Icon::UserRound, 14.))
        .child(user)
}

/// 查找条里替换那一行的文字按钮。
fn text_button(id: &'static str, label: &'static str, title: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(title)
        .h(px(24.))
        .px(px(8.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .rounded(px(6.))
        .text_size(px(12.))
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(|s| s.bg(theme::color(ui::MUTED)))
        .tooltip(move |window, cx| kit::tooltip(title.into(), window, cx))
        .child(label)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui::{Modifiers, TestAppContext, VisualTestContext, point};

    use super::*;
    use crate::editor::text::Loaded;
    use crate::prompts::PromptHost;

    struct Harness {
        editor: Entity<EditorPage>,
        _files: Entity<FileManager>,
        host: Entity<PromptHost>,
        /// 外面一层能拿焦点的（同工作区的根）：点到编辑器页上拿不了焦点的地方，GPUI 把焦点给它。
        focus: FocusHandle,
    }

    impl Render for Harness {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().track_focus(&self.focus).child(self.editor.clone()).child(self.host.clone())
        }
    }

    /// 一个编辑器页，开着连接 a 上的 /etc/nginx/nginx.conf（内容 `text`），焦点在编辑区。
    fn editor_with<'a>(cx: &'a mut TestAppContext, text: &str) -> (Entity<EditorPage>, &'a mut VisualTestContext) {
        editor_at(cx, "/etc/nginx/nginx.conf", text)
    }

    /// 同上，开着的是服务器上的 `path`。
    fn editor_at<'a>(cx: &'a mut TestAppContext, path: &str, text: &str) -> (Entity<EditorPage>, &'a mut VisualTestContext) {
        let host = cx.update(|cx| {
            gpui_base::init(cx);
            cx.set_global(settings::Settings::default());
            // 真的键位表（⌘F、⌘S 这些按设置里的默认值，查找条里的回车、Esc）
            keymap::init(cx);
            prompts::init(cx)
        });
        let slot = Rc::new(RefCell::new(None));
        let (_, cx) = cx.add_window_view({
            let slot = slot.clone();
            move |window, cx| {
                let files = cx.new(|cx| FileManager::new(window, cx));
                let editor = cx.new(|cx| EditorPage::new(&files, window, cx));
                *slot.borrow_mut() = Some(editor.clone());
                let harness = cx.new(|cx| Harness { editor, _files: files, host, focus: cx.focus_handle() });
                gpui_base::Root::new(harness, window, cx)
            }
        });
        let editor = slot.borrow_mut().take().unwrap();
        let text = text.to_string();
        let (path, name) = (path.to_string(), path.rsplit('/').next().unwrap_or(path).to_string());
        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.set_connection(Some("a".into()), cx);
                let session = FileSession { session_id: "s1".into(), connection_id: "a".into(), name: "a".into() };
                let request = EditRequest { session, path, name };
                let file = LoadedFile { loaded: Loaded { text, line_ending: LineEnding::Lf, bom: false }, stamp: None };
                editor.add_doc(request, file, window, cx);
            })
        });
        cx.run_until_parked();
        (editor, cx)
    }

    fn unsaved(editor: &Entity<EditorPage>, cx: &mut VisualTestContext) -> usize {
        cx.update(|_, cx| editor.read(cx).unsaved(None).len())
    }

    fn count(editor: &Entity<EditorPage>, cx: &mut VisualTestContext) -> (usize, Option<usize>) {
        cx.update(|_, cx| editor.read(cx).find.count)
    }

    fn text(editor: &Entity<EditorPage>, cx: &mut VisualTestContext) -> String {
        cx.update(|_, cx| editor.read(cx).shown().unwrap().state.read(cx).text().to_string())
    }

    /// 画着的高亮（当前那个是橙底）。
    fn highlighted(editor: &Entity<EditorPage>, cx: &mut VisualTestContext) -> Vec<Range<usize>> {
        cx.update(|_, cx| editor.read(cx).shown().unwrap().highlights.get_ranges(cx))
    }

    /// 同一台服务器开着两个标签（各一条 SSH 连接）：另一个标签连上 / 重连上了，不把从这个标签打开的文件抢过去
    /// （存的时候用打开它的那个标签的身份，那边 sudo -i 了是 root）；这个标签的会话没了，才接到另一个连着的会话上接着能存。
    #[gpui::test]
    fn another_tab_of_the_same_server_takes_only_orphaned_files(cx: &mut TestAppContext) {
        let (editor, cx) = editor_with(cx, "listen 80;\n");
        let bound = |editor: &Entity<EditorPage>, cx: &mut VisualTestContext| {
            cx.update(|_, cx| editor.read(cx).docs[0].session.as_ref().map(|session| session.session_id.clone()))
        };
        let other = FileSession { session_id: "s2".into(), connection_id: "a".into(), name: "a".into() };
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.session_connected(&other, window, cx)));
        assert_eq!(bound(&editor, cx).as_deref(), Some("s1"), "s1 还连着：不抢");
        cx.update(|_, cx| editor.update(cx, |editor, cx| editor.forget_session("s1", cx)));
        assert_eq!(bound(&editor, cx), None);
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.session_connected(&other, window, cx)));
        assert_eq!(bound(&editor, cx).as_deref(), Some("s2"), "s1 没了：接到 s2 上");
    }

    /// 编辑区的字同终端不连字：`->`、`==`、`!=` 一个字一个字（以前 JetBrains Mono 把它们连成箭头、长等号，终端里却是分开的）。
    #[test]
    fn code_is_written_without_ligatures_like_the_terminal() {
        let mut area = code_area("JetBrainsMono Nerd Font".into(), 14.);
        let features = area.text_style().font_features.clone().unwrap_or_default();
        let features = features.tag_value_list();
        for tag in ["calt", "liga"] {
            assert!(features.iter().any(|(t, v)| t == tag && *v == 0), "{tag} 没关：{features:?}");
        }
    }

    /// 点标签行的空白处（文件名、路径之间）：焦点还在编辑区，接着打字、⌘S、⌘F 照常（以前焦点落到外面，按什么都没反应）。
    #[gpui::test]
    fn clicking_the_header_keeps_typing_in_the_file(cx: &mut TestAppContext) {
        let (editor, cx) = editor_with(cx, "listen 80;\n");
        let header = cx.debug_bounds("editor-header").expect("标签行画出来了");
        cx.simulate_click(header.center(), Modifiers::none());
        cx.simulate_input("x");
        assert_eq!(text(&editor, cx), "xlisten 80;\n");
        cx.simulate_keystrokes("cmd-f");
        assert!(cx.update(|_, cx| editor.read(cx).find.open), "⌘F 打开查找条");
    }

    /// 点查找条上的空白处（边上的留白）：焦点还在查找框里，接着敲的是查找词，不是落进文件。
    #[gpui::test]
    fn clicking_the_find_bar_keeps_typing_in_its_field(cx: &mut TestAppContext) {
        let (editor, cx) = editor_with(cx, "listen 80;\n");
        cx.simulate_keystrokes("cmd-f");
        let bar = cx.debug_bounds("editor-find-bar").expect("查找条画出来了");
        cx.simulate_click(bar.origin + point(px(2.), px(2.)), Modifiers::none());
        cx.simulate_input("80");
        assert_eq!(cx.update(|_, cx| editor.read(cx).find.query.read(cx).value()), "80");
        assert_eq!(text(&editor, cx), "listen 80;\n");
    }

    /// ⌥⌘F 同 VS Code：没有要找的词时焦点进查找框（先敲要找的）；选着一段字（拿来当查找词）、或者焦点本来就在查找框里，
    /// 才进「替换为」。
    #[gpui::test]
    fn replace_starts_in_the_search_field_until_there_is_something_to_find(cx: &mut TestAppContext) {
        let (editor, cx) = editor_with(cx, "listen 80;\n");
        let fields = |editor: &Entity<EditorPage>, cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                let find = &editor.read(cx).find;
                (find.query.read(cx).value().to_string(), find.replacement.read(cx).value().to_string())
            })
        };
        cx.simulate_keystrokes("alt-cmd-f");
        cx.simulate_input("80");
        assert_eq!(fields(&editor, cx), ("80".into(), "".into()), "没有词：先敲要找的");
        cx.simulate_keystrokes("alt-cmd-f");
        cx.simulate_input("90");
        assert_eq!(fields(&editor, cx), ("80".into(), "90".into()), "在查找框里再按：进「替换为」");

        cx.simulate_keystrokes("escape");
        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                editor.find.query.update(cx, |input, cx| input.set_value("", window, cx));
                editor.find.replacement.update(cx, |input, cx| input.set_value("", window, cx));
                let state = editor.shown().unwrap().state.clone();
                state.update(cx, |state, cx| state.set_selected_range(0..6, cx));
            })
        });
        cx.simulate_keystrokes("alt-cmd-f");
        cx.simulate_input("port");
        assert_eq!(fields(&editor, cx), ("listen".into(), "port".into()), "选着的字当查找词：直接进「替换为」");
    }

    /// 改了字算没保存，撤销回去和存过的一样就不算（标签上的点跟着没了）。
    #[gpui::test]
    fn typing_marks_a_file_unsaved_until_it_is_undone(cx: &mut TestAppContext) {
        let (editor, cx) = editor_with(cx, "listen 80;\n");
        assert_eq!(unsaved(&editor, cx), 0);
        cx.simulate_input("x");
        assert_eq!(text(&editor, cx), "xlisten 80;\n");
        assert_eq!(unsaved(&editor, cx), 1);
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(text(&editor, cx), "listen 80;\n");
        assert_eq!(unsaved(&editor, cx), 0, "撤销回去了");
    }

    /// ⌘F 找到的都画上高亮；替换掉当前这个之后接着是它后面那个——过一会儿（改了字之后排着的重新查找）也还是它，
    /// 不跳回屏幕上的第一个。
    #[gpui::test]
    fn replacing_moves_on_to_the_next_match_and_stays_there(cx: &mut TestAppContext) {
        let (editor, cx) = editor_with(cx, "foo bar foo baz foo\n");
        cx.simulate_keystrokes("cmd-f");
        cx.simulate_input("foo");
        assert_eq!(count(&editor, cx), (3, Some(0)));
        assert_eq!(highlighted(&editor, cx), [0..3, 8..11, 16..19]);
        cx.simulate_keystrokes("enter");
        assert_eq!(count(&editor, cx), (3, Some(1)), "回车：下一个");
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.find.replacement.update(cx, |input, cx| input.set_value("X", window, cx))));
        cx.dispatch_action(ReplaceOne);
        assert_eq!(text(&editor, cx), "foo bar X baz foo\n", "换掉的是第二个");
        assert_eq!(count(&editor, cx), (2, Some(1)), "当前的是原来的第三个");
        cx.executor().advance_clock(RESEARCH_DELAY * 4);
        cx.run_until_parked();
        assert_eq!(count(&editor, cx), (2, Some(1)), "替换引起的改字不再从头找");
        assert_eq!(highlighted(&editor, cx), [0..3, 14..17]);
    }

    /// 查找条开着时在编辑区里改了字：等一会儿重新找，新敲的也算进去。
    #[gpui::test]
    fn typing_while_finding_updates_the_matches(cx: &mut TestAppContext) {
        let (editor, cx) = editor_with(cx, "foo\nbar\n");
        cx.simulate_keystrokes("cmd-f");
        cx.simulate_input("foo");
        assert_eq!(count(&editor, cx), (1, Some(0)));
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.focus_current(window, cx)));
        cx.simulate_input("foo");
        cx.executor().advance_clock(RESEARCH_DELAY * 2);
        cx.run_until_parked();
        assert_eq!(text(&editor, cx), "foofoo\nbar\n");
        assert_eq!(count(&editor, cx).0, 2);
        assert_eq!(highlighted(&editor, cx), [0..3, 3..6]);
    }

    /// 关查找条：高亮去掉，选中找到的那个。
    #[gpui::test]
    fn closing_the_find_bar_selects_the_match(cx: &mut TestAppContext) {
        let (editor, cx) = editor_with(cx, "foo bar foo\n");
        cx.simulate_keystrokes("cmd-f");
        cx.simulate_input("foo");
        cx.simulate_keystrokes("enter escape");
        assert!(highlighted(&editor, cx).is_empty());
        let selected = cx.update(|_, cx| editor.read(cx).shown().unwrap().state.read(cx).selected_range());
        assert_eq!(selected, 8..11);
    }

    /// 改了字、还没等到重新查找就点了关闭（×）：选中的得是一个真的匹配，不是改字之前的位置。
    #[gpui::test]
    fn closing_right_after_typing_selects_a_real_match(cx: &mut TestAppContext) {
        let (editor, cx) = editor_with(cx, "foo bar foo\n");
        cx.simulate_keystrokes("cmd-f");
        cx.simulate_input("foo");
        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.focus_current(window, cx)));
        cx.simulate_input("x");
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.find_close(&FindClose, window, cx)));
        let selected = cx.update(|_, cx| {
            let state = editor.read(cx).shown().unwrap().state.read(cx);
            state.text().slice(state.selected_range()).to_string()
        });
        assert_eq!(selected, "foo");
    }

    /// 关掉改过没保存的文件先问：取消就不关，「不保存」才关。没改过的直接关。
    #[gpui::test]
    fn closing_an_unsaved_file_asks_first(cx: &mut TestAppContext) {
        let (editor, cx) = editor_with(cx, "a\n");
        cx.simulate_input("b");
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.close_current(window, cx)));
        cx.run_until_parked();
        assert!(cx.update(|_, cx| prompts::is_open(cx)), "问要不要保存");
        cx.simulate_keystrokes("escape");
        assert!(cx.update(|_, cx| editor.read(cx).has_docs("a")), "取消：还开着");
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.close_current(window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-d");
        assert!(!cx.update(|_, cx| editor.read(cx).has_docs("a")), "不保存：关了");
    }

    #[gpui::test]
    fn a_clean_file_closes_without_asking(cx: &mut TestAppContext) {
        let (editor, cx) = editor_with(cx, "a\n");
        cx.update(|window, cx| editor.update(cx, |editor, cx| editor.close_current(window, cx)));
        cx.run_until_parked();
        assert!(!cx.update(|_, cx| prompts::is_open(cx)));
        assert!(!cx.update(|_, cx| editor.read(cx).has_docs("a")));
    }

    /// 等后台的格式化跑完（真的线程：放开调度器的等待，同终端的测试）。
    fn wait_formatted(editor: &Entity<EditorPage>, cx: &mut VisualTestContext) {
        cx.executor().allow_parking();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            cx.run_until_parked();
            if !cx.update(|_, cx| editor.read(cx).shown().unwrap().formatting) {
                return;
            }
            assert!(std::time::Instant::now() < deadline, "格式化没跑完");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn cursor(editor: &Entity<EditorPage>, cx: &mut VisualTestContext) -> Range<usize> {
        cx.update(|_, cx| editor.read(cx).shown().unwrap().state.read(cx).selected_range())
    }

    fn set_cursor(editor: &Entity<EditorPage>, offset: usize, cx: &mut VisualTestContext) {
        cx.update(|_, cx| {
            let state = editor.read(cx).shown().unwrap().state.clone();
            state.update(cx, |state, cx| state.set_selected_range(offset..offset, cx));
        });
    }

    fn menu_open(editor: &Entity<EditorPage>, cx: &mut VisualTestContext) -> bool {
        cx.update(|_, cx| editor.read(cx).menu.is_some())
    }

    /// 在编辑区第一行上右键。
    fn right_click(cx: &mut VisualTestContext) {
        let code = cx.debug_bounds("editor-code").expect("编辑区画出来了");
        let at = code.origin + point(px(120.), px(14.));
        cx.simulate_mouse_down(at, MouseButton::Right, Modifiers::none());
        cx.simulate_mouse_up(at, MouseButton::Right, Modifiers::none());
        cx.run_until_parked();
    }

    /// 右键菜单里的各项：（名字，快捷键，是不是灰的）。
    fn menu_items(editor: &Entity<EditorPage>, cx: &mut VisualTestContext) -> Vec<(String, Option<String>, bool)> {
        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                let entries = editor.menu_entries(editor.shown().unwrap(), window, cx);
                entries
                    .into_iter()
                    .filter_map(|entry| match entry {
                        kit::MenuEntry::Item(item) => Some((item.label.to_string(), item.shortcut.map(|keys| keys.to_string()), item.disabled)),
                        kit::MenuEntry::Separator => None,
                    })
                    .collect()
            })
        })
    }

    /// 点右键菜单里的某一项（同点击：先收菜单再做）。
    fn choose_in_menu(editor: &Entity<EditorPage>, label: &str, cx: &mut VisualTestContext) {
        cx.update(|window, cx| {
            let entries = editor.update(cx, |editor, cx| editor.menu_entries(editor.shown().unwrap(), window, cx));
            let item = entries
                .into_iter()
                .find_map(|entry| match entry {
                    kit::MenuEntry::Item(item) if item.label.as_ref() == label => Some(item),
                    _ => None,
                })
                .expect("菜单里有这一项");
            editor.update(cx, |editor, cx| {
                editor.menu = None;
                cx.notify();
            });
            (item.action)(window, cx);
        });
        cx.run_until_parked();
    }

    /// ⌘⇧F 格式化（用户 2026-12-12：「我一般是用 ⌘⇧F」）：换上格式化好的字，算没保存；⌘Z 一下撤回原样。
    #[gpui::test]
    fn formatting_is_one_step_to_undo(cx: &mut TestAppContext) {
        let (editor, cx) = editor_at(cx, "/srv/app/package.json", "{\"name\":\"app\",\"private\":true}\n");
        cx.simulate_keystrokes("cmd-shift-f");
        wait_formatted(&editor, cx);
        assert_eq!(text(&editor, cx), "{\n    \"name\": \"app\",\n    \"private\": true\n}\n");
        assert_eq!(unsaved(&editor, cx), 1);
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(text(&editor, cx), "{\"name\":\"app\",\"private\":true}\n");
        assert_eq!(unsaved(&editor, cx), 0, "撤回去了");
    }

    /// 格式化后光标还在原来那个字上：贴在字后面的跟着那个字，在空白里的跟着后面那个字。
    #[gpui::test]
    fn the_cursor_stays_on_its_character(cx: &mut TestAppContext) {
        let (editor, cx) = editor_at(cx, "/srv/a.json", "{\"a\":1,\"b\":2}\n");
        set_cursor(&editor, "{\"a\":1,\"".len(), cx);
        cx.simulate_keystrokes("cmd-shift-f");
        wait_formatted(&editor, cx);
        let formatted = text(&editor, cx);
        let at = cursor(&editor, cx);
        assert!(at.is_empty());
        assert_eq!(&formatted[at.start..at.start + 2], "b\"", "光标还在 b 前面：{formatted:?}");
        assert_eq!(follow_offset("a  b", "a b", 1), 1, "贴在 a 后面");
        assert_eq!(follow_offset("a  b", "a\n  b", 2), 4, "在空白里：跟着 b");
        assert_eq!(follow_offset("ab", "a b", 2), 3);
        assert_eq!(follow_offset("中 文", "中文", 4), 3, "按字符数，不按字节");
    }

    /// 只换前后不一样的那一段，落在字符边界上。
    #[test]
    fn only_the_changed_middle_is_replaced() {
        assert_eq!(changed_range("a{b}c", "a{ b }c"), (2, 3, 5));
        assert_eq!(changed_range("same", "same"), (4, 4, 4));
        assert_eq!(changed_range("中文a", "中文b"), (6, 7, 7));
        let (start, old_end, new_end) = changed_range("aé", "aè");
        assert_eq!((start, old_end, new_end), (1, 3, 3), "é、è 头一个字节一样：从字的开头换");
    }

    /// 在编辑区里右键：出菜单，焦点在菜单上（敲的字不落进文件）；Esc 关掉，焦点回编辑区。
    #[gpui::test]
    fn right_click_opens_the_menu(cx: &mut TestAppContext) {
        let (editor, cx) = editor_with(cx, "listen 80;\n");
        right_click(cx);
        assert!(menu_open(&editor, cx), "右键出菜单");
        cx.simulate_input("x");
        assert_eq!(text(&editor, cx), "listen 80;\n", "菜单开着：敲的字不进文件");
        cx.simulate_keystrokes("escape");
        assert!(!menu_open(&editor, cx), "Esc 关掉");
        cx.simulate_input("y");
        assert!(text(&editor, cx).contains('y'), "焦点回到编辑区：{:?}", text(&editor, cx));
    }

    /// 菜单里的「格式化文档」同 ⌘⇧F，写着实际的快捷键；剪切、拷贝没选着字时是灰的。
    #[gpui::test]
    fn formatting_from_the_menu(cx: &mut TestAppContext) {
        let (editor, cx) = editor_at(cx, "/srv/app.js", "let a=1\n");
        right_click(cx);
        let items = menu_items(&editor, cx);
        let labels: Vec<&str> = items.iter().map(|(label, _, _)| label.as_str()).collect();
        assert_eq!(labels, ["格式化文档", "剪切", "拷贝", "粘贴", "全选"]);
        assert_eq!(items[0].1.as_deref(), Some("⇧⌘F"));
        assert!(!items[0].2);
        assert_eq!(items[2].1.as_deref(), Some("⌘C"), "gpui-base 的快捷键也读实际绑定");
        assert!(items[1].2 && items[2].2, "没选着字：剪切、拷贝是灰的");
        choose_in_menu(&editor, "格式化文档", cx);
        wait_formatted(&editor, cx);
        assert_eq!(text(&editor, cx), "let a = 1;\n");
        cx.simulate_input("x");
        assert!(text(&editor, cx).contains('x'), "格式化完焦点在编辑区");
    }

    /// 不能格式化的文件（.env：值里的空白算数）：菜单里那一项是灰的，按快捷键说一声能格式化哪些，字不动。
    #[gpui::test]
    fn files_that_cannot_be_formatted(cx: &mut TestAppContext) {
        let (editor, cx) = editor_at(cx, "/srv/app/.env", "A=1  \n");
        assert!(menu_items(&editor, cx)[0].2, "灰的");
        cx.simulate_keystrokes("cmd-shift-f");
        cx.run_until_parked();
        assert!(cx.update(|_, cx| prompts::is_open(cx)));
        assert_eq!(text(&editor, cx), "A=1  \n");
    }

    /// 配置文件也能格式化（用户拿 .gitconfig 试过「不大行啊」）：git 的配置按 git 写出来的样子排。
    #[gpui::test]
    fn config_files_are_formatted(cx: &mut TestAppContext) {
        let (editor, cx) = editor_at(cx, "/root/.gitconfig", "[user]\nname=qfdk\n\n\n[core]\neditor = vim\n");
        assert!(!menu_items(&editor, cx)[0].2, "能点");
        cx.simulate_keystrokes("cmd-shift-f");
        wait_formatted(&editor, cx);
        assert!(!cx.update(|_, cx| prompts::is_open(cx)));
        assert_eq!(text(&editor, cx), "[user]\n\tname = qfdk\n\n[core]\n\teditor = vim\n");
    }

    /// 文件里有语法错误：说哪儿错了，一个字不改。
    #[gpui::test]
    fn a_syntax_error_changes_nothing(cx: &mut TestAppContext) {
        let (editor, cx) = editor_at(cx, "/srv/a.json", "{\"a\": 1,, }\n");
        cx.simulate_keystrokes("cmd-shift-f");
        wait_formatted(&editor, cx);
        assert!(cx.update(|_, cx| prompts::is_open(cx)), "报错");
        assert_eq!(text(&editor, cx), "{\"a\": 1,, }\n");
        assert_eq!(unsaved(&editor, cx), 0);
    }

    /// 格式化的工夫又改了字：结果对不上了，不换（不然刚敲的字就没了）。
    #[gpui::test]
    fn edits_made_while_formatting_win(cx: &mut TestAppContext) {
        let (editor, cx) = editor_at(cx, "/srv/a.json", "{\"a\":1}\n");
        cx.update(|window, cx| {
            editor.update(cx, |editor, cx| {
                let id = editor.shown().unwrap().id;
                editor.format(id, window, cx);
                let state = editor.shown().unwrap().state.clone();
                state.update(cx, |state, cx| state.insert("x", window, cx));
            })
        });
        wait_formatted(&editor, cx);
        assert_eq!(text(&editor, cx), "x{\"a\":1}\n");
    }

    #[test]
    fn highlights_are_capped_around_the_current_match() {
        let ranges: Vec<Range<usize>> = (0..10_000).map(|i| i * 4..i * 4 + 3).collect();
        let around = |current| match_highlights(&ranges, Some(current));
        assert_eq!(around(0).len(), MAX_HIGHLIGHTS);
        assert_eq!(around(0)[0].range, 0..3, "开头：从第一个画起");
        assert_eq!(around(5000)[0].range, ranges[5000 - MAX_HIGHLIGHTS / 2], "中间：当前那个前后各一半");
        assert_eq!(around(9999).last().unwrap().range, ranges[9999], "末尾：画到最后一个");
        assert_eq!(around(9999).len(), MAX_HIGHLIGHTS);
        assert_eq!(match_highlights(&ranges[..3], Some(1)).len(), 3);
        assert!(match_highlights(&[], None).is_empty());
    }
}

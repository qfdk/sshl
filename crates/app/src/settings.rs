//! 界面设置：~/.sshl/settings.json。首次启动时从旧版（WebView）的 localStorage 迁移字号、字体、收起的分组。

use std::path::PathBuf;

use gpui::{App, Global};
use serde::{Deserialize, Serialize};
use sshl_core::i18n::{self, Lang};

use crate::files::FileSort;
use crate::keymap::Overrides;
use crate::screen::Frame;
use crate::theme::{Appearance, term};

pub const DEFAULT_FONT_FAMILY: &str = "JetBrainsMono Nerd Font";
pub const DEFAULT_FONT_SIZE: f32 = 16.0;

/// 设置里的「语言」。不认识的值（以后加的语言、手改的）按跟随系统。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Zh,
    En,
    /// 跟随系统「语言与地区」里排在前面的那个。
    #[default]
    #[serde(other)]
    System,
}

impl Language {
    pub fn resolve(self) -> Lang {
        match self {
            Language::System => i18n::system(),
            Language::Zh => Lang::Zh,
            Language::En => Lang::En,
        }
    }
}

/// 设置里的「连接图标」（侧栏、⌘K、分组树）。不认识的值按默认。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionIcons {
    /// 一律服务器图标。
    Generic,
    /// 连上时认出的服务器系统的标志（Ubuntu、Debian…）；还没认出的是服务器图标。
    #[default]
    #[serde(other)]
    System,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Settings {
    pub font_size: f32,
    pub font_family: String,
    /// 侧栏里收起的分组（「未分组」也算一个名字）。
    pub collapsed_groups: Vec<String>,
    pub sidebar_collapsed: bool,
    /// 文件管理本地栏占的比例（旧版 sshl.localPaneFlex）。
    pub local_pane_flex: Option<f32>,
    /// 文件管理显示点开头的隐藏文件（⌘⇧.）。
    pub show_hidden_files: bool,
    /// 文件管理两栏各按哪一列排、是不是反过来（点列名换）：换目录、换服务器、重开都照这样排。
    pub local_file_sort: FileSort,
    pub remote_file_sort: FileSort,
    /// 终端里拖选完自动复制。
    pub copy_on_select: bool,
    /// 终端里右键直接粘贴（程序在接收鼠标时除外）。
    pub right_click_paste: bool,
    /// 打开 SSHL 时（启动、关窗口后从程序坞点开）没有标签就先开一个本机终端（`Workspace::open_terminal_on_launch`）。
    pub open_terminal_on_launch: bool,
    /// 终端配色的 id（`theme::term::THEMES`）。不认识的按默认显示，存的值不动。
    pub terminal_theme: String,
    /// 界面外观：跟随系统 / 浅色 / 深色（终端里的颜色归 `terminal_theme` 管）。
    pub appearance: Appearance,
    /// 界面语言：跟随系统 / 简体中文 / English。
    pub language: Language,
    /// 连接图标画服务器的系统还是通用的服务器图标。
    pub connection_icons: ConnectionIcons,
    /// 紧凑标题栏（设置 →「外观」，仿 Ghostty）：侧栏收起时顶栏缩成和红绿灯同一行的细条（`Settings::compact_bar`）。
    pub compact_title_bar: bool,
    /// 打开 SSHL 时检查更新（设置 →「关于」，`update.rs`）；关了手动检查照样能用。
    pub auto_check_updates: bool,
    /// 新版本提示框里点了「以后再说」的版本（tag，`v0.7.6`）：这个版本不再自动提醒（`update.rs`）。
    pub skipped_update: String,
    /// 改过的快捷键（命令 id → 快捷键，空 = 不要快捷键）；没改过的不存，用默认的（`keymap::COMMANDS`）。
    pub key_bindings: Overrides,
    /// 用户摆过的窗口大小和位置（`screen.rs`）：下次打开照这样摆。没摆过（或又拉满了）是空的，打开时铺满屏幕。
    pub window_frame: Option<Frame>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            font_size: DEFAULT_FONT_SIZE,
            font_family: DEFAULT_FONT_FAMILY.into(),
            collapsed_groups: Vec::new(),
            sidebar_collapsed: false,
            local_pane_flex: None,
            show_hidden_files: false,
            local_file_sort: FileSort::default(),
            remote_file_sort: FileSort::default(),
            copy_on_select: false,
            right_click_paste: false,
            open_terminal_on_launch: true,
            terminal_theme: term::DEFAULT_ID.into(),
            appearance: Appearance::System,
            language: Language::System,
            connection_icons: ConnectionIcons::System,
            compact_title_bar: true,
            auto_check_updates: true,
            skipped_update: String::new(),
            key_bindings: Overrides::new(),
            window_frame: None,
        }
    }
}

impl Settings {
    pub fn terminal_theme(&self) -> &'static term::Theme {
        term::find(&self.terminal_theme)
    }

    /// 顶栏现在是不是紧凑标题栏：勾了这一项、而且侧栏收起（展开时红绿灯在侧栏那一行，顶栏照旧）。
    pub fn compact_bar(&self) -> bool {
        self.compact_title_bar && self.sidebar_collapsed
    }
}

impl Global for Settings {}

/// 磁盘上的那份（最后一次写盘的）。设置对话框开着时内存里有预览着、还没保存的（配色、语言、快捷键…），
/// `update` 只把它自己改的那几项写到这份上再写盘，不把预览顺带写进去。
struct Saved(Settings);

impl Global for Saved {}

pub fn clamp_font_size(size: f32) -> f32 {
    if size.is_finite() && size > 0.0 { size.clamp(8.0, 40.0) } else { DEFAULT_FONT_SIZE }
}

/// 数据目录 `~/.sshl`（连接库、主密钥、设置、主机密钥记录；设置 →「关于」里显示、能打开）。
pub fn data_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".sshl"))
}

fn path() -> Option<PathBuf> {
    data_dir().map(|dir| dir.join("settings.json"))
}

pub fn init(cx: &mut App) {
    let settings = load();
    i18n::set(settings.language.resolve());
    cx.set_global(Saved(settings.clone()));
    cx.set_global(settings);
}

pub fn get(cx: &App) -> &Settings {
    cx.global::<Settings>()
}

/// 改设置并立即写盘。写盘的是磁盘上那份加上这次改的几项（[`with_changes`]）：设置对话框里预览着没保存的不跟着写进去。
pub fn update(cx: &mut App, change: impl FnOnce(&mut Settings)) {
    let before = cx.global::<Settings>().clone();
    preview(cx, change);
    let saved = cx.try_global::<Saved>().map_or_else(|| before.clone(), |saved| saved.0.clone());
    let written = with_changes(&saved, &before, cx.global::<Settings>());
    write(cx, written);
}

/// `saved` 上换上 `before` → `after` 之间变了的那几项（按 settings.json 里的字段比）。
fn with_changes(saved: &Settings, before: &Settings, after: &Settings) -> Settings {
    let fields = |settings: &Settings| match serde_json::to_value(settings) {
        Ok(serde_json::Value::Object(fields)) => Some(fields),
        _ => None,
    };
    let (Some(mut out), Some(old), Some(new)) = (fields(saved), fields(before), fields(after)) else { return after.clone() };
    for (key, value) in new {
        if old.get(&key) != Some(&value) {
            out.insert(key, value);
        }
    }
    serde_json::from_value(serde_json::Value::Object(out)).unwrap_or_else(|_| after.clone())
}

/// 只改内存里的设置并重绘（设置对话框的实时预览），不写盘；`replace` 可整份换回。
pub fn preview(cx: &mut App, change: impl FnOnce(&mut Settings)) {
    let mut settings = cx.global::<Settings>().clone();
    change(&mut settings);
    settings.font_size = clamp_font_size(settings.font_size);
    if settings.font_family.trim().is_empty() {
        settings.font_family = DEFAULT_FONT_FAMILY.into();
    }
    replace(cx, settings);
}

/// 先换语言再换设置：盯着设置的地方（输入框的占位字）被叫到时，`tr!` 已经是新语言了。
/// 快捷键改了就重建键位表。菜单栏的文字和快捷键是建的时候定的，语言或快捷键变了都重建菜单。
pub fn replace(cx: &mut App, settings: Settings) {
    let language_changed = i18n::set(settings.language.resolve());
    let keys_changed = cx.global::<Settings>().key_bindings != settings.key_bindings;
    cx.set_global(settings);
    if keys_changed {
        crate::keymap::apply(cx);
    }
    if language_changed || keys_changed {
        crate::set_menus(cx);
    }
    cx.refresh_windows();
}

/// 把内存里的设置整份写盘（设置对话框的「保存」）。
pub fn persist(cx: &mut App) {
    let settings = cx.global::<Settings>().clone();
    write(cx, settings);
}

fn write(cx: &mut App, settings: Settings) {
    save(&settings);
    cx.set_global(Saved(settings));
}

fn load() -> Settings {
    let Some(path) = path() else { return Settings::default() };
    if let Ok(text) = std::fs::read_to_string(&path) {
        return parse(&text);
    }
    let migrated = migrate_from_webview().unwrap_or_default();
    save(&migrated);
    migrated
}

/// 写盘（不动内存里的设置）。外面用 `update` / `persist`，它们同时记下磁盘上是哪一份。
/// 测试里不写：测试进程的主目录就是开发机的，写了会把真的 settings.json 换成测试里的。
fn save(settings: &Settings) {
    if cfg!(test) {
        return;
    }
    let Some(path) = path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    match serde_json::to_string_pretty(settings) {
        Ok(text) => {
            if let Err(error) = write_atomically(&path, &text) {
                tracing::warn!("save settings: {error}");
            }
        }
        Err(error) => tracing::warn!("encode settings: {error}"),
    }
}

/// 读 settings.json。有哪一项读不了（类型不对：手改的、以后的版本换了格式）只把那一项当默认值，别的照读：
/// 不然整份回默认，下次存盘把所有设置冲掉。整个不是 JSON 对象的（写到一半）才整份回默认。
fn parse(text: &str) -> Settings {
    if let Ok(settings) = serde_json::from_str(text) {
        return settings;
    }
    let Ok(serde_json::Value::Object(fields)) = serde_json::from_str::<serde_json::Value>(text) else { return Settings::default() };
    let Ok(serde_json::Value::Object(mut good)) = serde_json::to_value(Settings::default()) else { return Settings::default() };
    for (key, value) in fields {
        let mut candidate = good.clone();
        candidate.insert(key, value);
        if serde_json::from_value::<Settings>(serde_json::Value::Object(candidate.clone())).is_ok() {
            good = candidate;
        }
    }
    serde_json::from_value(serde_json::Value::Object(good)).unwrap_or_default()
}

/// 先写到同一目录的临时文件再改名换上（同一个卷上 rename 是原子的）：写到一半断电、崩溃时原来的文件还在。
fn write_atomically(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    let temp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    std::fs::write(&temp, text).and_then(|()| std::fs::rename(&temp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

/// 旧版把设置存在 WKWebView 的 localStorage（SQLite，值是 UTF-16LE）。
fn migrate_from_webview() -> Option<Settings> {
    let root = dirs::home_dir()?.join("Library/WebKit/me.qfdk.sshl/WebsiteData/Default");
    let db = find_file(&root, "localstorage.sqlite3", 4)?;
    let conn = rusqlite::Connection::open_with_flags(&db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let mut stmt = conn.prepare("SELECT key, value FROM ItemTable").ok()?;
    let rows = stmt
        .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?)))
        .ok()?
        .filter_map(Result::ok)
        .map(|(key, value)| (key, utf16le(&value)));
    let mut settings = Settings::default();
    for (key, value) in rows {
        apply_legacy(&mut settings, &key, &value);
    }
    tracing::info!("migrated settings from the WebView version");
    Some(settings)
}

fn apply_legacy(settings: &mut Settings, key: &str, value: &str) {
    match key {
        "sshl.terminalSettings" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Legacy {
                font_size: Option<f32>,
                font_family: Option<String>,
            }
            if let Ok(legacy) = serde_json::from_str::<Legacy>(value) {
                if let Some(size) = legacy.font_size {
                    settings.font_size = clamp_font_size(size);
                }
                if let Some(family) = legacy.font_family.as_deref().and_then(first_family) {
                    settings.font_family = family;
                }
            }
        }
        "sshl.collapsedConnectionGroups" => {
            if let Ok(groups) = serde_json::from_str::<Vec<String>>(value) {
                settings.collapsed_groups = groups;
            }
        }
        "sshl.localPaneFlex" => settings.local_pane_flex = value.trim().parse().ok(),
        _ => {}
    }
}

/// CSS 字体栈取第一个家族名：`"JetBrainsMono Nerd Font Mono", Menlo, monospace` → `JetBrainsMono Nerd Font Mono`。
fn first_family(stack: &str) -> Option<String> {
    let first = stack.split(',').next()?.trim().trim_matches(|c| c == '"' || c == '\'').trim();
    (!first.is_empty() && first != "monospace").then(|| first.to_string())
}

fn utf16le(bytes: &[u8]) -> String {
    let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|pair| u16::from_le_bytes([pair[0], pair[1]])).collect();
    String::from_utf16_lossy(&units)
}

fn find_file(dir: &std::path::Path, name: &str, depth: usize) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.file_name().is_some_and(|n| n == name) {
            return Some(path);
        }
        if depth > 0 && path.is_dir()
            && let Some(found) = find_file(&path, name, depth - 1) {
                return Some(found);
            }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn language_defaults_to_system_and_survives_unknown_values() {
        let old: Settings = serde_json::from_str(r#"{"fontSize":14}"#).unwrap();
        assert_eq!(old.language, Language::System, "旧设置里没有这一项：跟随系统");
        let english: Settings = serde_json::from_str(r#"{"language":"en"}"#).unwrap();
        assert_eq!((english.language, english.language.resolve()), (Language::En, Lang::En));
        assert!(serde_json::to_string(&english).unwrap().contains(r#""language":"en""#));
        let unknown: Settings = serde_json::from_str(r#"{"language":"fr","fontSize":14}"#).unwrap();
        assert_eq!((unknown.language, unknown.font_size), (Language::System, 14.0), "不认识的语言按跟随系统，别的设置不能跟着丢");
        assert_eq!(Language::Zh.resolve(), Lang::Zh);
    }

    /// 文件管理的排法两栏各记一份；不认识的列按名称，写错了类型的那一项回默认、别的照读。
    #[test]
    fn file_sorts_are_kept_per_pane() {
        let json = |sort: FileSort| serde_json::to_string(&sort).unwrap();
        let s = parse(r#"{"remoteFileSort":{"column":"modified","descending":true},"localFileSort":{"column":"size"}}"#);
        assert_eq!(json(s.remote_file_sort), r#"{"column":"modified","descending":true}"#);
        assert_eq!(json(s.local_file_sort), r#"{"column":"size","descending":false}"#);
        let s = parse(r#"{"remoteFileSort":{"column":"colour","descending":true},"localFileSort":"size","showHiddenFiles":true}"#);
        assert_eq!(json(s.remote_file_sort), r#"{"column":"name","descending":true}"#, "不认识的列按名称");
        assert_eq!(s.local_file_sort, FileSort::default(), "类型不对的那一项回默认");
        assert!(s.show_hidden_files, "别的照读");
        assert_eq!(parse(r#"{"fontSize":14}"#).remote_file_sort, FileSort::default(), "旧设置里没有这一项：按名称");
    }

    #[test]
    fn legacy_values_are_migrated() {
        let mut s = Settings::default();
        apply_legacy(&mut s, "sshl.terminalSettings", r#"{"fontSize":14,"fontFamily":"\"JetBrainsMono Nerd Font Mono\", \"Apple Color Emoji\", Menlo, Monaco, monospace"}"#);
        apply_legacy(&mut s, "sshl.collapsedConnectionGroups", r#"["jimi","seo","未分组","CDG"]"#);
        apply_legacy(&mut s, "sshl.localPaneFlex", "0.969591");
        assert_eq!(s.font_size, 14.0);
        assert_eq!(s.font_family, "JetBrainsMono Nerd Font Mono");
        assert_eq!(s.collapsed_groups, ["jimi", "seo", "未分组", "CDG"]);
        assert_eq!(s.local_pane_flex, Some(0.969591));
    }

    #[test]
    fn plain_monospace_keeps_the_bundled_font() {
        assert_eq!(first_family("monospace"), None);
        assert_eq!(first_family("'Menlo', monospace").as_deref(), Some("Menlo"));
    }

    #[test]
    fn font_size_is_clamped() {
        assert_eq!(clamp_font_size(4.0), 8.0);
        assert_eq!(clamp_font_size(99.0), 40.0);
        assert_eq!(clamp_font_size(f32::NAN), DEFAULT_FONT_SIZE);
    }

    #[test]
    fn old_settings_without_a_terminal_theme_use_the_default() {
        let s: Settings = serde_json::from_str(r#"{"fontSize":14,"fontFamily":"Menlo","copyOnSelect":true}"#).unwrap();
        assert_eq!(s.terminal_theme, "carbonfox");
        assert_eq!(s.terminal_theme().id, "carbonfox");
        assert_eq!((s.font_size, s.copy_on_select), (14.0, true), "其他字段照常读出来");
    }

    #[test]
    fn the_terminal_theme_round_trips() {
        let s = Settings { terminal_theme: "nord".into(), ..Settings::default() };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""terminalTheme":"nord""#), "{json}");
        let back: Settings = serde_json::from_str(&json).unwrap();
        assert_eq!(back, s);
        assert_eq!(back.terminal_theme().name, "Nord");
    }

    /// 不认识的 id（手改的、以后删掉的主题）：照默认的显示，存的值原样留着，不报错、别的设置也不丢。
    #[test]
    fn an_unknown_terminal_theme_shows_the_default_and_is_kept_as_is() {
        let s: Settings = serde_json::from_str(r#"{"fontSize":15,"terminalTheme":"no-such-theme"}"#).unwrap();
        assert_eq!(s.font_size, 15.0);
        assert_eq!(s.terminal_theme, "no-such-theme");
        assert_eq!(s.terminal_theme().id, "carbonfox");
        assert!(serde_json::to_string(&s).unwrap().contains(r#""terminalTheme":"no-such-theme""#), "写盘时不改写");
    }

    /// settings.json 里有一项类型不对（手改成 `"fontSize": "16"`、以后的版本换了格式）：只有这一项回默认，别的照读。
    /// 以前整份读不出来，所有设置回默认，下次存盘把它们全冲掉。读不成 JSON 的（写到一半断电）才整份回默认。
    #[test]
    fn one_bad_field_does_not_reset_the_others() {
        let s = parse(r#"{"fontSize":"16","terminalTheme":"nord","sidebarCollapsed":true,"collapsedGroups":["k3s",3]}"#);
        assert_eq!(s.font_size, Settings::default().font_size);
        assert_eq!(s.terminal_theme, "nord");
        assert!(s.sidebar_collapsed);
        assert_eq!(s.collapsed_groups, Settings::default().collapsed_groups);
        assert_eq!(parse(r#"{"fontSize":16,"#), Settings::default(), "写到一半的文件");
    }

    /// 写盘先写到旁边的临时文件再改名换上：写到一半断电、崩溃，原来的 settings.json 还在，不是半截。
    #[test]
    fn settings_are_written_by_replacing_the_file() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("sshl-settings-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, "old").unwrap();
        write_atomically(&path, "new").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "临时文件不留");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_appearance_defaults_to_the_system_and_round_trips() {
        let old: Settings = serde_json::from_str(r#"{"fontSize":14}"#).unwrap();
        assert_eq!(old.appearance, Appearance::System, "旧设置里没有这一项：跟随系统");
        let s = Settings { appearance: Appearance::Dark, ..Settings::default() };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""appearance":"dark""#), "{json}");
        assert_eq!(serde_json::from_str::<Settings>(&json).unwrap().appearance, Appearance::Dark);
        // 不认识的值（手改成 "Dark"、以后的版本加的选项）：按跟随系统，别的设置不能跟着丢（以前整份设置读不出来，全回默认）
        for odd in [r#""Dark""#, r#""auto""#] {
            let s: Settings = serde_json::from_str(&format!(r#"{{"appearance":{odd},"fontSize":14,"terminalTheme":"nord"}}"#)).unwrap();
            assert_eq!((s.appearance, s.font_size, s.terminal_theme.as_str()), (Appearance::System, 14.0, "nord"), "{odd}");
        }
    }

    #[test]
    fn connection_icons_default_to_the_system_logo_and_round_trip() {
        let old: Settings = serde_json::from_str(r#"{"fontSize":14}"#).unwrap();
        assert_eq!(old.connection_icons, ConnectionIcons::System, "旧设置里没有这一项：画系统标志");
        let s = Settings { connection_icons: ConnectionIcons::Generic, ..Settings::default() };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""connectionIcons":"generic""#), "{json}");
        assert_eq!(serde_json::from_str::<Settings>(&json).unwrap().connection_icons, ConnectionIcons::Generic);
        let unknown: Settings = serde_json::from_str(r#"{"connectionIcons":"rainbow"}"#).unwrap();
        assert_eq!(unknown.connection_icons, ConnectionIcons::System, "不认识的值按默认");
    }

    #[test]
    fn compact_title_bar_is_on_by_default_and_only_applies_with_the_sidebar_hidden() {
        let old: Settings = serde_json::from_str(r#"{"fontSize":14}"#).unwrap();
        assert!(old.compact_title_bar, "旧设置里没有这一项：默认紧凑（用户 2026-11-23）");
        let s = Settings { compact_title_bar: false, ..Settings::default() };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""compactTitleBar":false"#), "{json}");
        assert!(!serde_json::from_str::<Settings>(&json).unwrap().compact_title_bar, "关掉的照旧是关的");
        // 侧栏展开时红绿灯在侧栏那一行，顶栏照旧
        assert!(!Settings::default().compact_bar());
        assert!(Settings { sidebar_collapsed: true, ..Settings::default() }.compact_bar());
        assert!(!Settings { sidebar_collapsed: true, ..s }.compact_bar());
    }

    #[test]
    fn a_local_terminal_opens_on_launch_unless_turned_off() {
        let old: Settings = serde_json::from_str(r#"{"fontSize":14}"#).unwrap();
        assert!(old.open_terminal_on_launch, "旧设置里没有这一项：打开时开本机终端");
        let s = Settings { open_terminal_on_launch: false, ..Settings::default() };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""openTerminalOnLaunch":false"#), "{json}");
        assert!(!serde_json::from_str::<Settings>(&json).unwrap().open_terminal_on_launch);
    }

    #[test]
    fn update_checks_are_on_unless_turned_off() {
        let old: Settings = serde_json::from_str(r#"{"fontSize":14}"#).unwrap();
        assert!(old.auto_check_updates, "旧设置里没有这一项：自动检查");
        let s = Settings { auto_check_updates: false, ..Settings::default() };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""autoCheckUpdates":false"#), "{json}");
        assert!(!serde_json::from_str::<Settings>(&json).unwrap().auto_check_updates);
    }

    #[test]
    fn changed_shortcuts_round_trip_and_old_settings_have_none() {
        let old: Settings = serde_json::from_str(r#"{"fontSize":14}"#).unwrap();
        assert!(old.key_bindings.is_empty(), "旧设置里没有这一项：全用默认");
        let mut s = Settings::default();
        s.key_bindings.insert("quick-connect".into(), vec!["ctrl-alt-k".into()]);
        s.key_bindings.insert("show-system".into(), Vec::new());
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""keyBindings":{"quick-connect":["ctrl-alt-k"],"show-system":[]}"#), "{json}");
        assert_eq!(serde_json::from_str::<Settings>(&json).unwrap(), s);
    }

    /// 窗口摆在哪：旧设置里没有这一项 = 没摆过；记了的读得回来；手改坏了的只有这一项回默认。
    #[test]
    fn the_window_frame_round_trips_and_old_settings_have_none() {
        let old: Settings = serde_json::from_str(r#"{"fontSize":14}"#).unwrap();
        assert_eq!(old.window_frame, None, "旧设置里没有这一项：打开时铺满屏幕");
        let s = Settings { window_frame: Some(Frame { x: 120., y: 80.5, width: 1100., height: 700. }), ..Settings::default() };
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""windowFrame":{"x":120.0,"y":80.5,"width":1100.0,"height":700.0}"#), "{json}");
        assert_eq!(serde_json::from_str::<Settings>(&json).unwrap(), s);
        let broken = parse(r#"{"windowFrame":{"x":"left","width":1100},"terminalTheme":"nord"}"#);
        assert_eq!((broken.window_frame, broken.terminal_theme.as_str()), (None, "nord"), "这一项读不了就当没摆过，别的照读");
        // 窗口挪了、改了大小时只写这一项：设置对话框里预览着没保存的不跟着写进去
        let previewing = Settings { terminal_theme: "nord".into(), ..Settings::default() };
        let after = Settings { window_frame: s.window_frame, ..previewing.clone() };
        assert_eq!(with_changes(&Settings::default(), &previewing, &after), s);
    }

    /// 设置对话框开着、预览着没保存的配色 / 语言 / 紧凑标题栏时按 ⌘B（或在更新提示里点「以后再说」）：
    /// 写盘的只有这次改的那一项，预览的不跟着写进去（以前整份写盘，关掉对话框不保存，下次启动还是预览的）。
    #[test]
    fn an_update_while_settings_are_previewed_writes_only_its_own_change() {
        let saved = Settings::default();
        let previewing = Settings { terminal_theme: "nord".into(), language: Language::En, compact_title_bar: false, ..saved.clone() };
        let after = Settings { sidebar_collapsed: true, ..previewing.clone() };
        assert_eq!(with_changes(&saved, &previewing, &after), Settings { sidebar_collapsed: true, ..Settings::default() });
        // 「关于」页的开关、「以后再说」也是这样：只写这一项
        let after = Settings { auto_check_updates: false, skipped_update: "v0.8.0".into(), ..previewing.clone() };
        assert_eq!(with_changes(&saved, &previewing, &after), Settings { auto_check_updates: false, skipped_update: "v0.8.0".into(), ..Settings::default() });
        // 没有预览时就是改完的整份
        let after = Settings { font_size: 18., ..saved.clone() };
        assert_eq!(with_changes(&saved, &saved, &after), after);
    }

    #[test]
    fn webview_values_are_utf16le() {
        let bytes: Vec<u8> = "[\"中\"]".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert_eq!(utf16le(&bytes), "[\"中\"]");
    }
}

//! 编辑区的颜色：跟着终端配色走（用户 2026-12-11 在设计画布上选的「编辑区跟终端配色」），设置里换配色时一起变。
//! 每种颜色怎么从配色里取，规则在各个函数上；11 套内置配色逐套量过对比度（见测试）。

use std::sync::Arc;

use gpui::{HighlightStyle, Hsla};
use gpui_base::input::{DiagnosticColors, HighlightStyleResolver, InputEditorStyle};

use crate::terminal::frame::Rgb;
use crate::theme::term::{self, Theme};

/// 一套终端配色在编辑区里的颜色。都是不透明色（叠在底色上的半透明先算好），好量对比度。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Palette {
    pub background: Rgb,
    pub text: Rgb,
    pub keyword: Rgb,
    pub name: Rgb,
    pub string: Rgb,
    pub constant: Rgb,
    pub variable: Rgb,
    pub comment: Rgb,
    pub selection: Rgb,
    pub caret: Rgb,
    /// 行号（光标所在行的行号用正文色）。
    pub gutter: Rgb,
    /// 光标所在那一行的底。
    pub active_line: Rgb,
    /// 文件标签行上没选中的标签、路径这类次要的字：对底色 ≥ 4.5:1，同紧凑标题栏。
    pub muted: Rgb,
    /// 深底白、浅底黑：标签行上按不透明度分层次的底和字从它来（同紧凑标题栏）。
    pub ink: Rgb,
    /// 标签行上的身份徽标（以谁的身份保存）：4 号色（蓝）淡淡地叠在底色上，字是 12 号（亮蓝），对徽标底 ≥ 4.5:1。
    pub accent_bg: Rgb,
    pub accent: Rgb,
}

/// 语法色、注释、行号对底色至少这么多（WCAG 对非正文的要求）。
const SYNTAX_MIN: f32 = 3.0;
/// 正文对底色至少这么多。
const TEXT_MIN: f32 = 4.5;

impl Palette {
    pub fn new(theme: &Theme) -> Self {
        let bg = theme.background;
        let ink = theme.ink();
        let text = text_color(theme);
        let syntax = |index: usize| readable(theme.ansi[index], ink, bg);
        Self {
            background: bg,
            text,
            keyword: syntax(1),
            string: syntax(2),
            constant: syntax(3),
            name: syntax(4),
            variable: syntax(5),
            comment: fade(text, bg, 0.56),
            selection: selection(theme, text),
            caret: theme.cursor,
            gutter: fade(ink, bg, 0.38),
            active_line: term::blend(ink, bg, 0.045),
            muted: term::blend(ink, bg, crate::topbar::muted_alpha(theme)),
            ink,
            accent_bg: term::blend(theme.ansi[4], bg, 0.16),
            accent: readable_on(theme.ansi[12], ink, term::blend(theme.ansi[4], bg, 0.16), TEXT_MIN),
        }
    }

    /// `ink` 按 `a` 的不透明度叠在底色上（标签行的底、分隔线）。
    pub fn ink(&self, a: f32) -> Hsla {
        term::hsla(term::blend(self.ink, self.background, a))
    }

    /// 交给 gpui-base 编辑器画的颜色。每一项都给：没给的（透明）它会拿界面的颜色补，深色界面配浅色终端配色时就不对了。
    pub fn editor_style(&self) -> InputEditorStyle {
        let hsla = term::hsla;
        InputEditorStyle {
            foreground: hsla(self.text),
            muted_foreground: hsla(self.gutter),
            background: hsla(self.background),
            border: self.ink(0.08),
            selection: hsla(self.selection),
            caret: hsla(self.caret),
            diagnostics: DiagnosticColors {
                error: hsla(self.keyword),
                warning: hsla(self.constant),
                info: hsla(self.name),
                hint: hsla(self.comment),
            },
            highlight_styles: Arc::new(SyntaxStyles::new(self)),
            editor_invisible: Some(hsla(self.comment)),
            editor_active_line: Some(hsla(self.active_line)),
            editor_gutter_background: Some(hsla(self.background)),
            fold_icon_renderer: None,
        }
    }
}

/// 正文：终端前景色本身是灰的、够清楚才用它。Carbonfox 的前景是亮黄（#f6f825），整篇配置文件写成黄字不好读，
/// 这时退到 16 色里的白（深底，7 / 15 号）或黑（浅底，0 / 8 号），再不行用纯白 / 纯黑。
fn text_color(theme: &Theme) -> Rgb {
    let bg = theme.background;
    let candidates = if theme.is_light() { [theme.foreground, theme.ansi[0], theme.ansi[8]] } else { [theme.foreground, theme.ansi[7], theme.ansi[15]] };
    candidates.into_iter().find(|&c| chroma(c) <= 64 && term::contrast(c, bg) >= TEXT_MIN).unwrap_or_else(|| theme.ink())
}

/// 颜色有多「彩」：最大分量减最小分量（灰是 0）。
fn chroma(c: Rgb) -> u8 {
    c.r.max(c.g).max(c.b) - c.r.min(c.g).min(c.b)
}

/// 语法色取 16 色里的那一个；对底色不到 3:1 时往 `ink` 那边（浅底加深、深底提亮）一点点挪到够为止，色相不变。
/// Solarized Light 的绿、Catppuccin Latte 的黄在浅底上本来不到 3:1，退回正文色的话字符串、常量就没颜色了。
fn readable(color: Rgb, ink: Rgb, bg: Rgb) -> Rgb {
    readable_on(color, ink, bg, SYNTAX_MIN)
}

/// 同 [`readable`]，要的对比度是 `min`。
fn readable_on(color: Rgb, ink: Rgb, bg: Rgb, min: f32) -> Rgb {
    (0..=20).map(|step| term::blend(ink, color, step as f32 * 0.05)).find(|&c| term::contrast(c, bg) >= min).unwrap_or(ink)
}

/// `fg` 叠在底色上，不透明度从 `start` 往上加到对底色够 3:1：注释是淡了的正文，行号是淡了的 ink。
fn fade(fg: Rgb, bg: Rgb, start: f32) -> Rgb {
    (0..=25)
        .map(|step| term::blend(fg, bg, (start + step as f32 * 0.02).min(1.)))
        .find(|&c| term::contrast(c, bg) >= SYNTAX_MIN)
        .unwrap_or(fg)
}

/// 选区：配色自己的选区色看得出来（对底色 ≥ 1.3:1）、上面的正文又读得清（≥ 3:1）才用；
/// 不然用 4 号色（蓝）叠在底色上。Carbonfox 的选区 #2a2a2a 和底色几乎一样，GitHub Light 的是黑底（终端里配白字，编辑区里字不变色）。
fn selection(theme: &Theme, text: Rgb) -> Rgb {
    let bg = theme.background;
    let fits = |s: Rgb| term::contrast(s, bg) >= 1.3 && term::contrast(text, s) >= 3.0;
    if fits(theme.selection_bg) {
        return theme.selection_bg;
    }
    let tinted = |a: f32| term::blend(theme.ansi[4], bg, a);
    [0.35, 0.3, 0.25, 0.2].into_iter().map(tinted).find(|&s| fits(s)).unwrap_or_else(|| tinted(0.2))
}

/// 语法高亮的名字 → 颜色（名字见 `syntax::Token::style_name`）。
pub struct SyntaxStyles {
    keyword: Hsla,
    name: Hsla,
    string: Hsla,
    constant: Hsla,
    variable: Hsla,
    comment: Hsla,
}

impl SyntaxStyles {
    fn new(palette: &Palette) -> Self {
        let hsla = term::hsla;
        Self {
            keyword: hsla(palette.keyword),
            name: hsla(palette.name),
            string: hsla(palette.string),
            constant: hsla(palette.constant),
            variable: hsla(palette.variable),
            comment: hsla(palette.comment),
        }
    }
}

impl HighlightStyleResolver for SyntaxStyles {
    fn style(&self, name: &str) -> Option<HighlightStyle> {
        let color = match name {
            "keyword" => self.keyword,
            "name" => self.name,
            "string" => self.string,
            "constant" => self.constant,
            "variable" => self.variable,
            "comment" => self.comment,
            _ => return None,
        };
        Some(HighlightStyle { color: Some(color), ..Default::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::term::{contrast, THEMES};

    /// 用户看过、选定的就是 Carbonfox 上的这一套（设计画布 TerminalColors 那块）。
    #[test]
    fn carbonfox_matches_the_approved_design() {
        let p = Palette::new(term::find(term::DEFAULT_ID));
        assert_eq!(p.text, Rgb::hex(0xdfdfe0), "不用黄色的前景");
        assert_eq!(p.keyword, Rgb::hex(0xee5396));
        assert_eq!(p.string, Rgb::hex(0x00ff74));
        assert_eq!(p.constant, Rgb::hex(0x08bdba));
        assert_eq!(p.name, Rgb::hex(0x78a9ff));
        assert_eq!(p.variable, Rgb::hex(0xbe95ff));
        assert_eq!(p.comment, Rgb::hex(0x8a8a8a));
        assert_eq!(p.selection, Rgb::hex(0x3d4e6c));
        assert_eq!(p.gutter, Rgb::hex(0x737373));
        assert_eq!(p.accent, Rgb::hex(0x8cb6ff), "徽标的字");
    }

    #[test]
    fn every_theme_stays_readable() {
        for theme in THEMES {
            let p = Palette::new(theme);
            let bg = p.background;
            assert!(contrast(p.text, bg) >= TEXT_MIN, "{}: 正文", theme.name);
            assert!(contrast(p.muted, bg) >= TEXT_MIN, "{}: 次要的字", theme.name);
            for (what, c) in [("关键字", p.keyword), ("名字", p.name), ("字符串", p.string), ("常量", p.constant), ("变量", p.variable), ("注释", p.comment), ("行号", p.gutter)] {
                assert!(contrast(c, bg) >= SYNTAX_MIN, "{}: {what} {:06x} 只有 {:.2}", theme.name, c.to_u32(), contrast(c, bg));
            }
            assert!(contrast(p.selection, bg) >= 1.3, "{}: 选区看不出来", theme.name);
            assert!(contrast(p.text, p.selection) >= 3.0, "{}: 选中的字读不清", theme.name);
            assert!(contrast(p.caret, bg) >= 3.0, "{}: 光标", theme.name);
            assert!(contrast(p.accent, p.accent_bg) >= TEXT_MIN, "{}: 徽标的字", theme.name);
        }
    }

    /// 语法色不够清楚时是挪亮度、不是退回正文色：字符串、常量在浅色配色上也还有颜色。
    #[test]
    fn faint_syntax_colors_keep_their_hue() {
        let latte = term::find("catppuccin-latte");
        let p = Palette::new(latte);
        for c in [p.string, p.constant, p.variable] {
            assert_ne!(c, p.text);
        }
        // 黄 #df8e1d 加深后还是偏黄（红 > 绿 > 蓝）
        assert!(p.constant.r > p.constant.g && p.constant.g > p.constant.b, "{:06x}", p.constant.to_u32());
    }

    #[test]
    fn the_resolver_knows_every_token() {
        let p = Palette::new(term::find(term::DEFAULT_ID));
        let styles = SyntaxStyles::new(&p);
        for name in ["keyword", "name", "string", "constant", "variable", "comment"] {
            assert!(styles.style(name).and_then(|s| s.color).is_some(), "{name}");
        }
        assert!(styles.style("punctuation").is_none());
    }
}

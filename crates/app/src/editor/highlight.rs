//! 语法高亮接到 gpui-base 的编辑器上（`InputHighlighter`）。按行扫（`syntax::lex_line`）：每行开头的状态
//! （是不是在多行注释、多行字符串、heredoc 里）记下来，改了哪一行，它后面各行的状态就作废；画到哪儿才扫到哪儿，
//! 10 MB 的文件打开时不用先把整篇扫一遍，在文件开头打字也只重扫到屏幕底下。

use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::Range;

use gpui::{Context, HighlightStyle, SharedString, Window};
use gpui_base::input::{EditorState, FoldRange, HighlightStyleResolver, InputEdit, InputHighlighter, Rope, RopeExt};

use super::syntax::{lex_line, Lang, LineState, Token};

/// 给编辑器的高亮器：纯文本（认不出是什么文件）不要高亮器，编辑器照正文色画。
pub fn for_language(name: &str) -> Option<Box<dyn InputHighlighter>> {
    let lang = Lang::from_name(name)?;
    (lang != Lang::Plain).then(|| Box::new(Highlighter::new(lang)) as Box<dyn InputHighlighter>)
}

struct Highlighter {
    lang: Lang,
    /// 编辑器现在的文字（`styles` 拿不到文字，`update` 时留一份；Rope 的克隆只是加引用计数）。
    text: Rope,
    /// `styles` 只给 `&self`，扫过的状态要记下来就得放在 RefCell 里。
    lines: RefCell<LineStates>,
}

impl Highlighter {
    fn new(lang: Lang) -> Self {
        Self { lang, text: Rope::new(), lines: RefCell::new(LineStates::new(lang)) }
    }
}

impl InputHighlighter for Highlighter {
    fn language(&self) -> SharedString {
        self.lang.name().into()
    }

    fn update(&mut self, edit: Option<InputEdit>, text: &Rope, _folding: bool, _window: &mut Window, _cx: &mut Context<EditorState>) {
        self.lines.get_mut().invalidate_from(edit.map_or(0, |edit| edit.start_position.row));
        self.text = text.clone();
    }

    /// 一次改了好几处（多光标打字）：从最靠前的那处往后作废。每处只改它开头往后的文字，所以最靠前的那行以前的都没变。
    fn update_batch(&mut self, edits: &[(InputEdit, Rope)], _folding: bool, _window: &mut Window, _cx: &mut Context<EditorState>) {
        let Some((_, text)) = edits.last() else { return };
        let row = edits.iter().map(|(edit, _)| edit.start_position.row).min().unwrap_or(0);
        self.lines.get_mut().invalidate_from(row);
        self.text = text.clone();
    }

    fn styles(&self, range: &Range<usize>, resolver: &dyn HighlightStyleResolver) -> Vec<(Range<usize>, HighlightStyle)> {
        let tokens = self.lines.borrow_mut().tokens(&self.text, range.clone());
        runs(&tokens, range.clone(), resolver)
    }

    fn fold_ranges(&self, _text: &Rope) -> Vec<FoldRange> {
        Vec::new()
    }
}

/// 各行开头的扫描状态，只算到用过的那一行。
struct LineStates {
    lang: Lang,
    /// `starts[i]` 是第 i 行开头的状态；`starts[0]` 是默认状态，一直在。
    starts: Vec<LineState>,
}

impl LineStates {
    fn new(lang: Lang) -> Self {
        Self { lang, starts: vec![LineState::default()] }
    }

    /// 第 `row` 行改了：它开头的状态还对（由前面的行定），后面各行的都不算数了。
    fn invalidate_from(&mut self, row: usize) {
        self.starts.truncate(row + 1);
    }

    /// 扫过的行数（测试看是不是只扫到了要画的地方）。
    #[cfg(test)]
    fn known(&self) -> usize {
        self.starts.len()
    }

    /// `range`（整篇里的字节位置，按整行给，含行尾的换行）里的各段；位置是整篇里的。前面没扫过的行先扫过去。
    fn tokens(&mut self, text: &Rope, range: Range<usize>) -> Vec<(Range<usize>, Token)> {
        let rows = text.lines_len();
        let first = text.offset_to_point(range.start).row;
        let mut scratch = Vec::new();
        while self.starts.len() <= first.min(rows) {
            let row = self.starts.len() - 1;
            scratch.clear();
            let next = lex_line(self.lang, self.starts[row], &line(text, row), &mut scratch);
            self.starts.push(next);
        }
        let mut out = Vec::new();
        let mut row = first;
        while row < rows && text.line_start_offset(row) < range.end {
            let start = text.line_start_offset(row);
            let content = line(text, row);
            scratch.clear();
            let next = lex_line(self.lang, self.starts[row], &content, &mut scratch);
            if self.starts.len() == row + 1 {
                self.starts.push(next);
            }
            // 落在字中间的段不要（扫描写错了也不至于让排版在半个字上切开）
            out.extend(
                scratch
                    .drain(..)
                    .filter(|(r, _)| r.start < r.end && content.is_char_boundary(r.start) && content.is_char_boundary(r.end))
                    .map(|(r, token)| (start + r.start..start + r.end, token)),
            );
            row += 1;
        }
        out
    }
}

/// 第 `row` 行的文字（不带换行）。多半在 Rope 的一块里，直接借；跨块才拼一份。
fn line(text: &Rope, row: usize) -> Cow<'_, str> {
    let slice = text.slice_line(row);
    match slice.as_str() {
        Some(s) => Cow::Borrowed(s),
        None => Cow::Owned(slice.to_string()),
    }
}

/// 编辑器要的样式：按顺序、互不重叠、把 `range` 整个铺满，中间没有颜色的地方用默认样式（正文色）。
fn runs(tokens: &[(Range<usize>, Token)], range: Range<usize>, resolver: &dyn HighlightStyleResolver) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut out = Vec::with_capacity(tokens.len() * 2 + 1);
    let mut at = range.start;
    for (r, token) in tokens {
        let r = r.start.max(at)..r.end.min(range.end);
        if r.start >= r.end {
            continue;
        }
        if r.start > at {
            out.push((at..r.start, HighlightStyle::default()));
        }
        out.push((r.clone(), resolver.style(token.style_name()).unwrap_or_default()));
        at = r.end;
    }
    if at < range.end || out.is_empty() {
        out.push((at..range.end, HighlightStyle::default()));
    }
    out
}

#[cfg(test)]
mod tests {
    use gpui::{hsla, Hsla};

    use super::*;

    /// 每种语法色一个好认的颜色。
    struct Names;

    fn color_of(name: &str) -> Option<Hsla> {
        let hue = ["keyword", "name", "string", "constant", "variable", "comment"].iter().position(|n| *n == name)?;
        Some(hsla(hue as f32 / 6., 1., 0.5, 1.))
    }

    impl HighlightStyleResolver for Names {
        fn style(&self, name: &str) -> Option<HighlightStyle> {
            Some(HighlightStyle { color: Some(color_of(name)?), ..Default::default() })
        }
    }

    fn highlighter(lang: Lang, text: &str) -> Highlighter {
        let mut h = Highlighter::new(lang);
        h.text = Rope::from(text);
        h
    }

    /// 某个字节位置上的颜色（None = 正文色）。
    fn color_at(runs: &[(Range<usize>, HighlightStyle)], offset: usize) -> Option<Hsla> {
        runs.iter().find(|(r, _)| r.contains(&offset)).and_then(|(_, style)| style.color)
    }

    fn assert_covers(runs: &[(Range<usize>, HighlightStyle)], range: Range<usize>) {
        assert_eq!(runs.first().map(|(r, _)| r.start), Some(range.start), "{runs:?}");
        assert_eq!(runs.last().map(|(r, _)| r.end), Some(range.end), "{runs:?}");
        for pair in runs.windows(2) {
            assert_eq!(pair[0].0.end, pair[1].0.start, "按顺序、首尾相接：{runs:?}");
        }
    }

    /// 编辑器按屏幕上看得见的几行来要样式：从中间要也认得出上面开始的多行注释，样式把这几行整个铺满。
    #[test]
    fn a_block_comment_opened_above_the_screen_still_colors_the_lines_below() {
        let text = "let a = 1;\n/* 开头\n中间\n结尾 */ let b = \"x\";\n";
        let h = highlighter(Lang::JavaScript, text);
        let rope = Rope::from(text);
        let range = rope.line_start_offset(2)..rope.line_start_offset(4);
        let runs = h.styles(&range, &Names);
        assert_covers(&runs, range.clone());
        let middle = text.find("中间").unwrap();
        assert_eq!(color_at(&runs, middle), color_of("comment"));
        let after = text.find("let b").unwrap();
        assert_eq!(color_at(&runs, after), color_of("keyword"), "注释结束后照常着色");
        let string = text.find("\"x\"").unwrap();
        assert_eq!(color_at(&runs, string), color_of("string"));
    }

    /// 只扫到要画的地方；改了一行，它后面的状态作废、前面的留着。
    #[test]
    fn lines_are_scanned_lazily_and_edits_forget_only_what_follows() {
        let text = "a\n".repeat(1000);
        let rope = Rope::from(text.as_str());
        let mut lines = LineStates::new(Lang::Python);
        lines.tokens(&rope, rope.line_start_offset(10)..rope.line_start_offset(20));
        assert_eq!(lines.known(), 21, "扫到第 20 行开头");
        lines.invalidate_from(5);
        assert_eq!(lines.known(), 6);
        lines.tokens(&rope, rope.line_start_offset(0)..rope.line_start_offset(3));
        assert_eq!(lines.known(), 6, "前面的不重扫");
    }

    /// 在上面加了开头的引号：下面的行从多行字符串里面开始算，再删掉又恢复。
    #[test]
    fn an_edit_above_changes_how_the_lines_below_are_colored() {
        let before = "x = 1\ny = 2\n";
        let after = "\"\"\"\nx = 1\ny = 2\n";
        let rope = Rope::from(before);
        let mut lines = LineStates::new(Lang::Python);
        let range = rope.line_start_offset(1)..rope.len();
        assert!(!lines.tokens(&rope, range).iter().any(|(_, t)| *t == Token::String));
        let rope = Rope::from(after);
        lines.invalidate_from(0);
        let range = rope.line_start_offset(2)..rope.len();
        let tokens = lines.tokens(&rope, range.clone());
        assert!(tokens.iter().any(|(r, t)| *t == Token::String && r.start == range.start), "{tokens:?}");
    }

    #[test]
    fn runs_fill_the_gaps_and_ignore_overlaps() {
        let tokens = vec![(2..4, Token::Keyword), (3..6, Token::String), (8..9, Token::Comment), (12..20, Token::Name)];
        let runs = runs(&tokens, 0..10, &Names);
        assert_covers(&runs, 0..10);
        assert_eq!(color_at(&runs, 0), None);
        assert_eq!(color_at(&runs, 2), color_of("keyword"));
        assert_eq!(color_at(&runs, 4), color_of("string"), "重叠的部分归前一段，剩下的照画");
        assert_eq!(color_at(&runs, 8), color_of("comment"));
        assert_eq!(color_at(&runs, 9), None);
        // 空的一段（空文件）也要给一个
        assert_eq!(super::runs(&[], 0..0, &Names).len(), 1);
    }

    #[test]
    fn plain_text_needs_no_highlighter() {
        assert!(for_language(Lang::Plain.name()).is_none());
        assert!(for_language(Lang::Nginx.name()).is_some());
        assert!(for_language("no-such-language").is_none());
    }
}

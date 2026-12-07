//! 终端线程交给界面的帧：纯数据（Send），界面线程只读它来画。
//! 行用 Arc 共享：没变的行在帧与帧之间是同一个 Arc，界面据此复用排好的字形。

use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Rgb {
    pub const fn hex(v: u32) -> Self {
        Self { r: (v >> 16) as u8, g: (v >> 8) as u8, b: v as u8 }
    }

    pub const fn to_u32(self) -> u32 {
        (self.r as u32) << 16 | (self.g as u32) << 8 | self.b as u32
    }
}

pub mod flags {
    pub const BOLD: u16 = 1 << 0;
    pub const ITALIC: u16 = 1 << 1;
    pub const FAINT: u16 = 1 << 2;
    pub const UNDERLINE: u16 = 1 << 3;
    pub const UNDERLINE_DOUBLE: u16 = 1 << 4;
    pub const UNDERLINE_CURLY: u16 = 1 << 5;
    pub const STRIKE: u16 = 1 << 6;
    pub const INVISIBLE: u16 = 1 << 7;
    /// 宽字符（占两格）的第一格。
    pub const WIDE: u16 = 1 << 8;
    /// 宽字符的第二格 / 软换行行尾的占位：不画字。
    pub const SPACER: u16 = 1 << 9;
    pub const SELECTED: u16 = 1 << 10;
    pub const OVERLINE: u16 = 1 << 11;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    /// 格子的第一个码点；空格子是 ' '。
    pub ch: char,
    /// 组合字符、emoji 修饰等第一个码点之后的部分（少见）。
    pub extra: Option<Box<str>>,
    /// 已解析好的前景色（反显、选中、粗体变亮都已算进去）。
    pub fg: Rgb,
    /// 画出来的底色；None = 终端默认底色（不单独画）。
    pub bg: Option<Rgb>,
    /// 不算选中时的底色：内边距取色只看程序画的，不跟着鼠标选区变。
    pub base_bg: Option<Rgb>,
    pub flags: u16,
}

impl Cell {
    pub const BLANK: Cell = Cell { ch: ' ', extra: None, fg: Rgb::hex(0), bg: None, base_bg: None, flags: 0 };

    pub fn has(&self, flag: u16) -> bool {
        self.flags & flag != 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Row {
    pub cells: Vec<Cell>,
    /// 软换行：这一行排满了，内容接着下一行（长命令、长网址折成几行）。
    pub wrapped: bool,
}

impl Row {
    /// 这一行的文字（宽字符的占位格跳过），用于密码提示检测和复制。
    pub fn text(&self) -> String {
        let mut out = String::with_capacity(self.cells.len());
        for cell in &self.cells {
            if cell.has(flags::SPACER) {
                continue;
            }
            out.push(cell.ch);
            if let Some(extra) = &cell.extra {
                out.push_str(extra);
            }
        }
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Bar,
    Block,
    Underline,
    BlockHollow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub x: u16,
    pub y: u16,
    /// 程序藏起了光标（`\e[?25l`，Claude Code / Ink 自己画光标）：不画，但输入法组字、候选框照样跟着它的位置（同 Ghostty）。
    pub visible: bool,
    pub shape: CursorShape,
    pub blinking: bool,
    pub color: Rgb,
    /// 光标所在格的字是什么颜色（方块光标里反显用）。
    pub text_color: Rgb,
}

/// 内边距延伸：边缘一整行都有底色时，把它延伸进卡片的内边距（同 Ghostty 的 window-padding-color = extend）。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct EdgeExtension {
    /// 首行每格的底色（整行都有底色时）。
    pub top: Option<Vec<Rgb>>,
    /// 每行最左一格的底色（该行整行都有底色时）。
    pub left: Vec<Option<Rgb>>,
    /// 每行最右一格的底色（该行整行都有底色时）。
    pub right: Vec<Option<Rgb>>,
}

/// 一行里一段搜索匹配（`start..end` 是格子列号，不含 end）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchSpan {
    pub y: u16,
    pub start: u16,
    pub end: u16,
    /// 是不是当前选中的那一个（↵ / ⇧↵ 走到的）。
    pub selected: bool,
}

/// 回滚搜索（⌘F）此刻的状态。
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct SearchInfo {
    /// 找到的总数（还在搜时是目前为止的）。
    pub total: usize,
    /// 当前选中第几个：0 是最新（最靠下）的那个。
    pub selected: Option<usize>,
    /// 回滚历史还没搜完。
    pub searching: bool,
    /// 屏幕上看得见的匹配，按行切好。
    pub spans: Vec<MatchSpan>,
}

/// 把一个匹配（首尾格子都算在内，视口坐标 `(列, 行)`）按行切成高亮段。
/// 端点不在视口里时是 None：只有头在外面 = 从上面延续下来，只有尾在外面 = 一直延续到视口下面，两头都不在就不画。
pub fn match_spans(start: Option<(u16, u32)>, end: Option<(u16, u32)>, cols: u16, rows: u16, selected: bool, out: &mut Vec<MatchSpan>) {
    if cols == 0 || rows == 0 {
        return;
    }
    let last = (cols - 1, u32::from(rows) - 1);
    let (start, end) = match (start, end) {
        (None, None) => return,
        (start, end) => (start.unwrap_or((0, 0)), end.unwrap_or(last)),
    };
    // 端点可能是反着的（选区保留方向）
    let (start, end) = if (start.1, start.0) <= (end.1, end.0) { (start, end) } else { (end, start) };
    if start.1 > last.1 {
        return;
    }
    let end = if end.1 > last.1 { last } else { end };
    for y in start.1..=end.1 {
        let from = if y == start.1 { start.0.min(cols - 1) } else { 0 };
        let to = if y == end.1 { end.0.min(cols - 1) + 1 } else { cols };
        if from < to {
            out.push(MatchSpan { y: y as u16, start: from, end: to, selected });
        }
    }
}

/// libghostty 的匹配列表按文档是从新到旧，实际上屏幕（活动区）跨几个内部页时，这几页的先后是反的：
/// `[最旧那页 新→旧][…][最新那页 新→旧][更早的回滚历史 新→旧]`。这里把它切成几段（列表下标区间），
/// 按真正从新到旧的顺序排好，连起来就是整张列表。
///
/// `position` 给出第 i 项的位置（越大越新）；`in_history` 对「肯定在活动区那几页之前」的位置返回 true——
/// 页的交界只会出现在它之前，扫到这样的一项就不用再往后看（后面一路递减），所以只扫屏幕附近那一小段。
#[allow(clippy::single_range_in_vec_init)] // 就是要「只有一段」的列表
pub fn newest_first_segments<K: Ord + Copy>(
    len: usize,
    position: impl Fn(usize) -> Option<K>,
    in_history: impl Fn(K) -> bool,
) -> Vec<std::ops::Range<usize>> {
    if len == 0 {
        return Vec::new();
    }
    // 每一页那一段的开头：位置比前一项新的地方
    let mut starts = vec![0];
    let mut previous = position(0);
    for i in 1..len {
        let Some(at) = position(i) else { break };
        if previous.is_some_and(|previous| at > previous) {
            starts.push(i);
        } else if in_history(at) {
            break;
        }
        previous = Some(at);
    }
    if starts.len() == 1 {
        return vec![0..len];
    }
    // 最后一段是「最新那页 + 回滚历史」：回滚历史从第一个比最旧那页还旧的地方开始（这一段是递减的，二分）
    let last = starts[starts.len() - 1];
    let floor = position(starts[1] - 1);
    let (mut low, mut high) = (last, len);
    while low < high {
        let middle = (low + high) / 2;
        if position(middle) >= floor {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    let mut segments = vec![last..low];
    segments.extend((0..starts.len() - 1).rev().map(|page| starts[page]..starts[page + 1]));
    if low < len {
        segments.push(low..len);
    }
    segments
}

/// 从新到旧第 `rank` 个在列表里的下标。
pub fn segment_index(segments: &[std::ops::Range<usize>], rank: usize) -> Option<usize> {
    let mut skipped = 0;
    for segment in segments {
        if rank < skipped + segment.len() {
            return Some(segment.start + rank - skipped);
        }
        skipped += segment.len();
    }
    None
}

/// 一行里一段链接的格子（`start..end` 是格子列号，不含 end）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinkSpan {
    pub y: u16,
    pub start: u16,
    pub end: u16,
}

/// 屏幕上认出来的是网址还是路径。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    Url,
    /// 本机的文件 / 文件夹（只在本机终端里认）。
    Path,
}

/// 屏幕上的一个纯文本网址或路径：按住 ⌘ 时画下划线、点击打开。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// 屏幕上的字。
    pub text: String,
    pub kind: LinkKind,
    /// 占的格子，按行切好（折行的有好几段）。
    pub spans: Vec<LinkSpan>,
}

/// 认作网址开头的 scheme（ASCII 字母不分大小写）。
const URL_SCHEMES: &[&str] = &["http://", "https://", "ftp://"];

/// 格子 `(x, y)` 处的纯文本网址，`paths` 时也认路径（本机终端）。整条逻辑行一起看：上一行是软换行就接着往上找开头，
/// 本行是软换行就接着往下，登录类命令打印的长链接折成几行也是同一个。
pub fn link_at(rows: &[Arc<Row>], x: usize, y: usize, paths: bool) -> Option<Link> {
    let line = LogicalLine::at(rows, x, y)?;
    let (range, kind) = line.link_at(paths)?;
    Some(Link { text: line.text(range.clone()), kind, spans: link_spans(&line.cells[range]) })
}

/// `(x, y)` 所在的逻辑行（软换行接起来的几行）；比对超链接时是整屏（`joined`）。
#[derive(Default)]
struct LogicalLine {
    /// 字符（宽字符的占位格跳过）和每个字符所在的格子（行, 列）。
    chars: Vec<char>,
    cells: Vec<(u16, u16)>,
    /// `(x, y)` 那一格是第几个字符。
    at: usize,
    /// 硬换行接上的地方：下一行的第一个字是第几个（只有 `joined` 有）。网址不跨这里认。
    breaks: Vec<usize>,
}

impl LogicalLine {
    fn at(rows: &[Arc<Row>], x: usize, y: usize) -> Option<Self> {
        if x >= rows.get(y)?.cells.len() {
            return None;
        }
        let mut first = y;
        while first > 0 && rows[first - 1].wrapped {
            first -= 1;
        }
        let mut last = y;
        while last + 1 < rows.len() && rows[last].wrapped {
            last += 1;
        }
        let mut line = Self::default();
        let mut at = None;
        for (row_y, row) in rows.iter().enumerate().take(last + 1).skip(first) {
            line.push(row_y, row, 0..row.cells.len(), (x, y), &mut at);
        }
        line.at = at?;
        Some(line)
    }

    /// 整屏的字连成一串，比对超链接用（`swallowed_by`）：软换行同 `at`；程序自己折的行（硬换行）也接上——
    /// Ink 把放不下的长词硬折到下一行，在下一行重新挂上同一个超链接。接口处上一行行尾和下一行行首（缩进）的空白不算。
    fn joined(rows: &[Arc<Row>], x: usize, y: usize) -> Option<Self> {
        if x >= rows.get(y)?.cells.len() {
            return None;
        }
        let blank = |cell: &&Cell| cell.ch == ' ' && cell.extra.is_none() && !cell.has(flags::SPACER);
        let mut line = Self::default();
        let mut at = None;
        for (row_y, row) in rows.iter().enumerate() {
            let mut from = 0;
            if row_y > 0 && !rows[row_y - 1].wrapped {
                line.breaks.push(line.chars.len());
                from = row.cells.iter().take_while(blank).count();
            }
            let to = if row.wrapped { row.cells.len() } else { row.cells.len() - row.cells.iter().rev().take_while(blank).count() };
            line.push(row_y, row, from..to.max(from), (x, y), &mut at);
        }
        line.at = at?;
        Some(line)
    }

    /// 把第 `row_y` 行的 `cols` 这几格接到后面；点的那一格 `(x, y)` 在里面就记下它是第几个字。
    fn push(&mut self, row_y: usize, row: &Row, cols: std::ops::Range<usize>, (x, y): (usize, usize), at: &mut Option<usize>) {
        for col in cols {
            let cell = &row.cells[col];
            let here = (row_y, col) == (y, x);
            if cell.has(flags::SPACER) {
                // 点在宽字符的右半边：算点在这个字上
                if here {
                    *at = self.chars.len().checked_sub(1);
                }
                continue;
            }
            if here {
                *at = Some(self.chars.len());
            }
            self.chars.push(cell.ch);
            self.cells.push((row_y as u16, col as u16));
        }
    }

    /// `start` 处是网址开头的话，网址的结尾（不含）。网址不跨硬换行：只在 `start` 所在的那一段里认。
    fn url_end_at(&self, start: usize) -> Option<usize> {
        let from = self.breaks.iter().rev().find(|&&at| at <= start).copied().unwrap_or(0);
        let to = self.breaks.iter().find(|&&at| at > start).copied().unwrap_or(self.chars.len());
        url_end(&self.chars[from..to], start - from).map(|end| from + end)
    }

    /// 屏幕上从 `start` 起和 `target` 对得上几个字：比到 `target` 完或者屏幕上的字完；在硬换行处下一行接的不是它
    /// 也算完（超链接剩下的没显示出来）。别处对不上是 0。
    fn matching(&self, start: usize, target: &[char]) -> usize {
        for (i, want) in target.iter().enumerate() {
            match self.chars.get(start + i) {
                Some(got) if got == want => {}
                Some(_) if !self.breaks.contains(&(start + i)) => return 0,
                _ => return i,
            }
        }
        target.len()
    }

    /// 从开头起、开头不在 `at` 后面的网址（字符下标区间），从左到右。
    fn urls_from_start(&self) -> impl Iterator<Item = std::ops::Range<usize>> + '_ {
        let mut start = 0;
        std::iter::from_fn(move || {
            while start <= self.at {
                match self.url_end_at(start) {
                    Some(end) => {
                        let range = start..end;
                        start = end;
                        return Some(range);
                    }
                    None => start += 1,
                }
            }
            None
        })
    }

    /// `at` 那个字所在的网址。
    fn url_at(&self) -> Option<std::ops::Range<usize>> {
        self.urls_from_start().find(|range| self.at < range.end)
    }

    /// `at` 那个字所在的网址；不在网址里、`paths` 时再找路径。
    fn link_at(&self, paths: bool) -> Option<(std::ops::Range<usize>, LinkKind)> {
        if let Some(url) = self.url_at() {
            return Some((url, LinkKind::Url));
        }
        paths.then(|| self.path_at()).flatten().map(|range| (range, LinkKind::Path))
    }

    /// `at` 那个字所在的路径。路径里只有 `path_char`，所以只在 `at` 所在的那一串里从左往右找（同网址，找到一个就跳到它后面），
    /// 往前最多看 `PATH_MAX` 个字：一大段没有空格的字（base64）里不会每个字都从头扫一遍。不跨硬换行（只用在 `at` 上）。
    fn path_at(&self) -> Option<std::ops::Range<usize>> {
        if !path_char(*self.chars.get(self.at)?) {
            return None;
        }
        let mut start = self.at;
        while start > 0 && path_char(self.chars[start - 1]) && self.at - start < PATH_MAX {
            start -= 1;
        }
        while start <= self.at {
            match path_end(&self.chars, start) {
                Some(end) if self.at < end => return Some(start..end),
                Some(end) => start = end,
                None => start += 1,
            }
        }
        None
    }

    fn text(&self, range: std::ops::Range<usize>) -> String {
        self.chars[range].iter().collect()
    }

    /// 程序给网址挂的超链接把后面紧跟着的标点和字也括了进去：返回网址。
    /// Claude Code 给回复里的网址自动挂超链接，一直括到下一个空白；中文句子里网址后面直接接「，」「。」、不留空格，
    /// 超链接就成了 `https://a.net，我先用接口确认数字…`，浏览器把整串当成域名，开出来是 `xn--net,,-…` 这样的乱码。
    /// 认法：超链接 = 网址 + 从标点 / 空白开头的一段字，屏幕上从一个网址开始显示的正是它，点的那一格落在里面
    /// （点在网址后面被括进去的字上也开网址）。多出来的从字开头的不算：路径里直接写中文的网址（维基百科），
    /// 屏幕上只认得出中文前面那段，照旧开超链接。在 `joined` 的整屏上比：程序自己折行时超链接接着下一行，
    /// 网址本身也可能被折成两截；超链接剩下的没显示出来就只比显示出来的。网址的主机要整个在它开头那一行上，
    /// 不然那一行上看到的是另一个站（折在主机中间的照旧按超链接、先问）。
    /// 括进去的字里还有别的网址（「官网https://a.net，文档https://docs.a.net。」整句一个超链接），点在它上面开它：
    /// ⌘ 悬停时下划线画的就是它。
    fn swallowed_by(&self, target: &str) -> Option<String> {
        let target: Vec<char> = target.chars().collect();
        let url = url_end(&target, 0)?;
        if !target.get(url).is_some_and(|c| !c.is_alphanumeric()) {
            return None;
        }
        let url_text: String = target[..url].iter().collect();
        let host = link_host(&url_text)?;
        self.urls_from_start().find_map(|range| {
            let matched = self.matching(range.start, &target);
            let swallowed = matched > url && self.at < range.start + matched && link_host(&self.text(range.clone())).as_ref() == Some(&host);
            swallowed.then(|| match self.url_at() {
                Some(clicked) if clicked.start > range.start => self.text(clicked),
                _ => url_text.clone(),
            })
        })
    }
}

/// `start` 处是网址开头的话，返回网址（去掉结尾标点后）的结尾下标（不含）。
fn url_end(chars: &[char], start: usize) -> Option<usize> {
    // 前面紧挨着字母数字（xhttps://、nothttp://）不算开头
    if start > 0 && chars[start - 1].is_ascii_alphanumeric() {
        return None;
    }
    let rest = &chars[start..];
    let scheme = URL_SCHEMES
        .iter()
        .find(|scheme| scheme.len() <= rest.len() && scheme.chars().zip(rest).all(|(want, got)| got.eq_ignore_ascii_case(&want)))?;
    let body = start + scheme.len();
    let mut end = body;
    while end < chars.len() && chars[end].is_ascii_graphic() && !"\"<>\\`{}|^".contains(chars[end]) {
        end += 1;
    }
    // 结尾的标点多半属于句子；没配对的右括号是外面套的括号（网址里有对应的左括号时留着，如维基百科的 Rust_(language)）
    while end > body {
        let unpaired = |open: char, close: char| {
            let count = |c: char| chars[body..end].iter().filter(|&&x| x == c).count();
            count(open) < count(close)
        };
        let trim = match chars[end - 1] {
            '.' | ',' | ';' | ':' | '!' | '?' | '\'' | '"' => true,
            ')' => unpaired('(', ')'),
            ']' => unpaired('[', ']'),
            _ => false,
        };
        if !trim {
            break;
        }
        end -= 1;
    }
    // 只有 scheme（`https://` 单独出现）不算
    (end > body).then_some(end)
}

/// 路径最长多少个字（macOS 的 PATH_MAX）：再长的不当路径，也免得在一大段没有空格的字里来回扫。
const PATH_MAX: usize = 1024;

/// 路径里的字（同 Ghostty 的 path_chars）：字母数字（含中文）和 `_-.~:/?#@!$&*+;=%`。
/// 空白、逗号、括号、引号和全角标点都不算：`截图：/tmp/a.png`、`Read(src/x.rs)` 里认出来的只是路径。
fn path_char(c: char) -> bool {
    c.is_alphanumeric() || "_-.~:/?#@!$&*+;=%".contains(c)
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `start` 处是路径开头的话，路径的结尾（不含）。认法同 Ghostty（`src/config/url.zig`，只是路径里不带空格）：
/// `/…`、`~/…`、`./…`、`../…`、隐藏目录开头的 `.config/…`，和有点的相对路径（`src/main.rs:12`、`2024/report.txt`；
/// 没有点的 `and/or`、`12/05` 不算）。结尾的 `:` `.` `;` `!` `?` 属于句子，`.`、`..` 这一段本身除外（`cd ../..`）。
fn path_end(chars: &[char], start: usize) -> Option<usize> {
    let prev = start.checked_sub(1).map(|i| chars[i]);
    let at = |i: usize| chars.get(start + i).copied();
    // 多看一个字：路径比 PATH_MAX 还长就不算
    let limit = chars.len().min(start + PATH_MAX + 1);
    let body = match (at(0), at(1), at(2)) {
        (Some('.'), Some('.'), Some('/')) => start + 3,
        (Some('.'), Some('/'), _) => start + 2,
        (Some('~'), Some('/'), _) if !prev.is_some_and(word_char) => start + 2,
        // 前面紧挨着字母数字、~、/ 的不是开头；`//` 不是（网址 scheme 后面、注释）
        (Some('/'), next, _) if !prev.is_some_and(|c| word_char(c) || c == '~' || c == '/') && next != Some('/') => start + 1,
        (Some('/' | '~'), ..) => return None,
        (first, ..) => {
            // 相对路径：第一段（字母数字开头；隐藏目录是 `.` + 字母数字开头）后面跟 `/`
            let hidden = first == Some('.');
            let name = if hidden { start + 1 } else { start };
            if !chars.get(name).copied().is_some_and(word_char) || (!hidden && prev.is_some_and(|c| word_char(c) || c == '$')) {
                return None;
            }
            let mut slash = name + 1;
            while slash < limit && (word_char(chars[slash]) || matches!(chars[slash], '-' | '.')) {
                slash += 1;
            }
            if chars.get(slash) != Some(&'/') {
                return None;
            }
            if !hidden {
                let run = start + chars[start..limit].iter().take_while(|&&c| path_char(c)).count();
                if !(start..run).any(|i| chars[i] == '.' && i + 1 < run) {
                    return None;
                }
            }
            slash + 1
        }
    };
    let mut end = body;
    while end < limit && path_char(chars[end]) {
        end += 1;
    }
    if end > start + PATH_MAX {
        return None;
    }
    while end > body && matches!(chars[end - 1], ':' | '.' | ';' | '!' | '?') {
        if chars[end - 1] == '.' && chars.get(end) != Some(&'.') {
            let segment = chars[..end].iter().rposition(|&c| c == '/').map_or(start, |slash| slash + 1);
            if segment > start && matches!(&chars[segment..end], ['.'] | ['.', '.']) {
                break;
            }
        }
        end -= 1;
    }
    (end > body).then_some(end)
}

/// 网址的格子按行切成段。
fn link_spans(cells: &[(u16, u16)]) -> Vec<LinkSpan> {
    let mut spans: Vec<LinkSpan> = Vec::new();
    for &(y, x) in cells {
        match spans.last_mut() {
            Some(span) if span.y == y => span.end = x + 1,
            _ => spans.push(LinkSpan { y, start: x, end: x + 1 }),
        }
    }
    spans
}

/// ⌘ 点击时允许打开的链接：只开网页和邮件（ASCII 不分大小写）；file:、javascript:、
/// 打开系统设置之类的 scheme 一律不开（OSC 8 的链接是远端程序写的，不能由它决定打开什么）。
/// ftp: 也不开：访达会直接去挂载对方的服务器。
pub fn openable(url: &str) -> bool {
    ["http://", "https://", "mailto:"]
        .iter()
        .any(|scheme| url.get(..scheme.len()).is_some_and(|head| head.eq_ignore_ascii_case(scheme)))
}

/// 浏览器按主机找站的网址（http / https / ftp，ASCII 不分大小写）。
fn web_scheme(url: &str) -> bool {
    url.split_once(':').is_some_and(|(scheme, _)| ["http", "https", "ftp"].iter().any(|web| scheme.eq_ignore_ascii_case(web)))
}

/// 网址里的主机（小写，不带用户名和端口），照浏览器（WHATWG URL）的认法：协议后面的 / 和 \ 不管几个都跳过，
/// 主机到下一个 / \ ? # 为止。不是 `web_scheme` 的、主机是空的是 None。
fn link_host(url: &str) -> Option<String> {
    if !web_scheme(url) {
        return None;
    }
    let rest = url.split_once(':')?.1.trim_start_matches(['/', '\\']);
    let authority = rest.split(['/', '\\', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    // IPv6 写在方括号里，里面的冒号不是端口
    let host = match host.strip_prefix('[').and_then(|v6| v6.split_once(']')) {
        Some((v6, _)) => v6,
        None => host.split(':').next()?,
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// 屏幕上显示的是网址 `shown`，程序给它挂的超链接（OSC 8）却指向另一个站 `target`：打开前要让用户看到真正的目标。
/// 悬停时看不到 OSC 8 的目标，服务器的输出可以写着 github.com、点下去开的是别处。同一个站（显示的是截断的网址）不算。
/// 是网页地址却认不出主机的（`https:///`）也算：浏览器会开到哪儿说不准。
pub fn disguised(shown: &str, target: &str) -> bool {
    match (link_host(shown), link_host(target)) {
        (Some(shown), Some(target)) => shown != target,
        (shown_host, target_host) => (shown_host.is_none() && web_scheme(shown)) || (target_host.is_none() && web_scheme(target)),
    }
}

/// ⌘ 点击链接之后做什么。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkClick {
    Open(String),
    /// 屏幕上显示的是 `shown`，超链接却指向另一个站 `target`：先给用户看真正的目标。
    Confirm { shown: String, target: String },
    /// 屏幕上的路径（照写的，相对路径、`~/`、行号由打开的地方处理）。
    Path(String),
}

/// ⌘ 点击格子 `(x, y)`：`hyperlink` 是那一格的 OSC 8 超链接（终端线程查的），纯文本网址按屏幕上的字认，`paths` 时也认路径。
/// 有超链接时以它为准（程序明说的目标，显示的字可能是截断的网址），显示的是一个站、指向另一个站时先问（`disguised`）；
/// 超链接把网址后面的标点和字也括进去了的，打开屏幕上的网址（`LogicalLine::swallowed_by`）。只开 `openable` 的由打开的地方管。
pub fn link_click(rows: &[Arc<Row>], x: usize, y: usize, hyperlink: Option<String>, paths: bool) -> Option<LinkClick> {
    let Some(target) = hyperlink else {
        let line = LogicalLine::at(rows, x, y)?;
        let (range, kind) = line.link_at(paths)?;
        let text = line.text(range);
        return Some(match kind {
            LinkKind::Url => LinkClick::Open(text),
            LinkKind::Path => LinkClick::Path(text),
        });
    };
    let shown = LogicalLine::at(rows, x, y).and_then(|line| Some(line.text(line.url_at()?)));
    if let Some(url) = LogicalLine::joined(rows, x, y).and_then(|line| line.swallowed_by(&target)) {
        return Some(LinkClick::Open(url));
    }
    Some(match shown {
        Some(shown) if openable(&target) && disguised(&shown, &target) => LinkClick::Confirm { shown, target },
        _ => LinkClick::Open(target),
    })
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Frame {
    pub cols: u16,
    pub rows: Vec<Arc<Row>>,
    pub cursor: Option<Cursor>,
    /// 终端默认底色（OSC 11 改过就是改后的）。
    pub background: Rgb,
    /// 终端默认前景色（OSC 10 改过就是改后的）：输入法组字用它。
    pub foreground: Rgb,
    /// 卡片和内边距的底色：边缘格子的主色（全屏 TUI 的根背景），定不下来时是 background。
    pub padding: Rgb,
    pub extension: EdgeExtension,
    /// 光标行像密码提示（sudo / su 等），界面据此显示「填充密码」。
    pub password_prompt: bool,
    /// 程序开了鼠标上报（vim、htop 等）：滚轮、点击交给程序。
    pub mouse_tracking: bool,
    /// 在备用屏（全屏程序）上：没有回滚历史。
    pub alternate_screen: bool,
    /// 程序开了括号粘贴（DEC 2004）：粘贴里的换行不会被当成回车执行。
    pub bracketed_paste: bool,
    /// 正在搜索（⌘F）时的状态和高亮；没在搜是 None。
    pub search: Option<Arc<SearchInfo>>,
}

fn majority(colors: &[Option<Rgb>], strict: bool) -> Option<Rgb> {
    let mut counts: HashMap<Rgb, usize> = HashMap::new();
    for color in colors.iter().flatten() {
        *counts.entry(*color).or_default() += 1;
    }
    let (best, max) = counts.into_iter().max_by_key(|(_, count)| *count)?;
    let enough = if strict { max * 2 > colors.len() } else { max * 2 >= colors.len() };
    enough.then_some(best)
}

/// 终端内边距取什么底色：看贴着内边距的边缘格子。
/// 先看左右两列：光标行、标签栏、状态栏这类横贯整行的条带在两列里各只占一格，两列最能代表 TUI 的根背景。
/// 只看四条边时，宽屏上首末两行（各 cols 格）压过两侧：vim 光标停在首行时首行是 cursorline 色、末行是状态栏，
/// 根背景只剩约 24%，内边距回落默认色，四周露出一圈黑框。
/// 两列凑不出严格过半（左右分属不同面板）再按四条边取众数（≥50%）。
/// 四条边也定不下来（左边文件树、右边编辑区、首行标签栏、末行状态栏各一种色）时，取屏幕中央的主色：
/// 中央是正文区，内边距跟正文同色；回落默认色反而四周一圈黑框。
pub fn pick_edge_bg(cols: usize, rows: usize, color_at: impl Fn(usize, usize) -> Option<Rgb>) -> Option<Rgb> {
    if cols == 0 || rows == 0 {
        return None;
    }
    let mut sides = Vec::with_capacity(rows * 2);
    for y in 0..rows {
        sides.push(color_at(0, y));
        sides.push(color_at(cols - 1, y));
    }
    if let Some(side) = majority(&sides, true) {
        return Some(side);
    }
    let mut edges = sides;
    for x in 0..cols {
        edges.push(color_at(x, 0));
        edges.push(color_at(x, rows - 1));
    }
    if let Some(edge) = majority(&edges, false) {
        return Some(edge);
    }
    // 中央一半区域隔格取样，够定主色，也免得每帧读上千个格子
    let mut center = Vec::new();
    let mut y = rows / 4;
    while y < (rows * 3).div_ceil(4) {
        let mut x = cols / 4;
        while x < (cols * 3).div_ceil(4) {
            center.push(color_at(x, y));
            x += 2;
        }
        y += 2;
    }
    majority(&center, false)
}

/// 只延伸「整行都有底色」的行：shell 提示符、ls 着色只占半行，抹进内边距反而难看。
/// `color_at` 对默认底色返回 None。
pub fn edge_extension(cols: usize, rows: usize, color_at: impl Fn(usize, usize) -> Option<Rgb>) -> EdgeExtension {
    let mut ext = EdgeExtension { left: Vec::with_capacity(rows), right: Vec::with_capacity(rows), ..Default::default() };
    for y in 0..rows {
        let edge_row = y == 0;
        let mut colors: Vec<Rgb> = Vec::new();
        let mut first = None;
        let mut last = None;
        let mut full = cols > 0;
        for x in 0..cols {
            let Some(color) = color_at(x, y) else {
                full = false;
                break;
            };
            if edge_row {
                colors.push(color);
            }
            if x == 0 {
                first = Some(color);
            }
            if x + 1 == cols {
                last = Some(color);
            }
        }
        ext.left.push(if full { first } else { None });
        ext.right.push(if full { last } else { None });
        if full && y == 0 {
            ext.top = Some(colors);
        }
    }
    ext
}

const PASSWORD_WORDS: &[&str] = &["password", "mot de passe", "passwort", "contraseña", "пароль"];

/// 光标所在行像不像密码提示：含「password」等词，并以冒号结尾（sudo、su、ssh 的 keyboard-interactive）。
pub fn is_password_prompt(line: &str) -> bool {
    let trimmed = line.trim_end();
    if !(trimmed.ends_with(':') || trimmed.ends_with('：')) {
        return false;
    }
    let lower = trimmed.to_lowercase();
    PASSWORD_WORDS.iter().any(|word| lower.contains(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(v: u32) -> Option<Rgb> {
        Some(Rgb::hex(v))
    }

    #[test]
    fn nvim_status_bar_and_painted_rows_reach_the_card_edge() {
        // 6×4：首行编辑区，第 2 行 cursorline，末行状态栏（NORMAL 蓝 | 中间深 | 时钟蓝）
        let rows = [
            [c(0x222436); 6],
            [c(0x2f334d); 6],
            [c(0x222436); 6],
            [c(0x82aaff), c(0x82aaff), c(0x1e2030), c(0x1e2030), c(0x82aaff), c(0x82aaff)],
        ];
        let ext = edge_extension(6, 4, |x, y| rows[y][x]);
        assert_eq!(ext.top, Some(rows[0].iter().map(|v| v.unwrap()).collect()));
        assert_eq!(ext.left, vec![c(0x222436), c(0x2f334d), c(0x222436), c(0x82aaff)]);
        assert_eq!(ext.right, vec![c(0x222436), c(0x2f334d), c(0x222436), c(0x82aaff)]);
    }

    #[test]
    fn partly_colored_shell_rows_are_not_extended() {
        // 提示符 / ls 着色只占半行：不往内边距里抹
        let rows = [
            [None, None, None, None],
            [c(0x00ff74), c(0x00ff74), None, None],
            [None, None, c(0xee5396), c(0xee5396)],
            [c(0x78a9ff), c(0x78a9ff), None, None],
        ];
        let ext = edge_extension(4, 4, |x, y| rows[y][x]);
        assert_eq!(ext.top, None);
        assert_eq!(ext.left, vec![None; 4]);
        assert_eq!(ext.right, vec![None; 4]);
    }

    #[test]
    fn vim_with_cursor_on_first_line_keeps_its_own_background() {
        // 150×48：首行是 cursorline，末行是状态栏，其余是 vim 的根背景
        let color = pick_edge_bg(150, 48, |x, y| {
            if y == 0 {
                c(0x2f334d)
            } else if y == 47 {
                if x < 10 { c(0x82aaff) } else { c(0x1e2030) }
            } else {
                c(0x222436)
            }
        });
        assert_eq!(color, c(0x222436));
    }

    #[test]
    fn plain_shell_stays_on_default_background() {
        assert_eq!(pick_edge_bg(120, 40, |_, _| c(0x1d1d1d)), c(0x1d1d1d));
    }

    #[test]
    fn centered_dialog_does_not_move_the_padding() {
        let color = pick_edge_bg(100, 30, |x, y| {
            if x > 20 && x < 80 && y > 8 && y < 22 { c(0xc0c0c0) } else { c(0x5f5fd7) }
        });
        assert_eq!(color, c(0x5f5fd7));
    }

    #[test]
    fn four_edges_decide_when_side_columns_disagree() {
        // 左侧文件树一种底色、右侧编辑区另一种：两侧打平，四边里编辑区占多数
        assert_eq!(pick_edge_bg(100, 30, |x, _| if x < 30 { c(0x111111) } else { c(0x222222) }), c(0x222222));
    }

    #[test]
    fn editor_in_the_middle_decides_when_edges_disagree() {
        // 文件树 + 标签栏 + 状态栏：两列打平，四边谁也不过半，中央的编辑区定
        let color = pick_edge_bg(120, 40, |x, y| {
            if y == 0 {
                c(0x3b4261)
            } else if y == 39 {
                c(0x82aaff)
            } else if x < 30 {
                c(0x1a1b26)
            } else {
                c(0x222436)
            }
        });
        assert_eq!(color, c(0x222436));
    }

    #[test]
    fn no_majority_anywhere_gives_no_opinion() {
        let palette = [c(0x111111), c(0x222222), c(0x333333)];
        assert_eq!(pick_edge_bg(40, 40, |x, y| palette[(x + y) % 3]), None);
        assert_eq!(pick_edge_bg(0, 0, |_, _| c(0)), None);
    }

    #[test]
    fn password_prompts_are_recognized() {
        assert!(is_password_prompt("[sudo] password for alice: "));
        assert!(is_password_prompt("Password:"));
        assert!(is_password_prompt("alice@host's password: "));
        assert!(is_password_prompt("Mot de passe :"));
        assert!(is_password_prompt("密码 Password："));
        assert!(!is_password_prompt("alice@host:~$ "));
        assert!(!is_password_prompt("echo password"));
        assert!(!is_password_prompt("password changed successfully."));
    }

    fn spans(start: Option<(u16, u32)>, end: Option<(u16, u32)>, selected: bool) -> Vec<(u16, u16, u16, bool)> {
        let mut out = Vec::new();
        match_spans(start, end, 10, 4, selected, &mut out);
        out.into_iter().map(|s| (s.y, s.start, s.end, s.selected)).collect()
    }

    #[test]
    fn a_match_becomes_one_highlight_span_per_row() {
        // 一行之内：首尾格子都算
        assert_eq!(spans(Some((2, 1)), Some((4, 1)), false), [(1, 2, 5, false)]);
        // 折行的匹配：第一行到行尾，下一行从行首
        assert_eq!(spans(Some((8, 0)), Some((1, 1)), true), [(0, 8, 10, true), (1, 0, 2, true)]);
        // 端点反着给也一样
        assert_eq!(spans(Some((1, 1)), Some((8, 0)), false), [(0, 8, 10, false), (1, 0, 2, false)]);
    }

    #[test]
    fn matches_partly_outside_the_viewport_are_clipped() {
        // 头在视口上面：从第一行行首画到尾
        assert_eq!(spans(None, Some((2, 0)), false), [(0, 0, 3, false)]);
        // 尾在视口下面：画到最后一行行尾
        assert_eq!(spans(Some((7, 3)), None, false), [(3, 7, 10, false)]);
        // 两头都不在视口里、或整个在视口下面：不画
        assert_eq!(spans(None, None, false), []);
        assert_eq!(spans(Some((0, 9)), Some((3, 9)), false), []);
    }

    /// 把列表按算出的段连起来，应当是严格从新到旧。
    fn reordered(list: &[u32], history_below: u32) -> Vec<u32> {
        let segments = newest_first_segments(list.len(), |i| Some(list[i]), |at| at < history_below);
        let ranks: usize = segments.iter().map(|s| s.len()).sum();
        assert_eq!(ranks, list.len(), "每一项都在且只在一段里：{segments:?}");
        (0..list.len()).map(|rank| list[segment_index(&segments, rank).unwrap()]).collect()
    }

    #[test]
    fn match_lists_are_put_back_in_newest_first_order() {
        let sorted = |list: &[u32]| {
            let mut v = list.to_vec();
            v.sort_unstable_by(|a, b| b.cmp(a));
            v
        };
        // 顺序本来就对（屏幕在一页里）
        let fine = [90, 80, 70, 30, 20, 10];
        assert_eq!(reordered(&fine, 50), fine);
        // 屏幕跨两页、没有更早的历史：libghostty 实际给过 [211 … 11, 301, 300]
        let two_pages = [211, 128, 127, 126, 125, 124, 123, 122, 121, 120, 119, 111, 11, 301, 300];
        assert_eq!(reordered(&two_pages, 0), sorted(&two_pages));
        // 跨两页、前面还有历史：[旧页][新页][历史]
        let with_history = [529, 528, 400, 266, 540, 539, 531, 530, 264, 200, 100, 3];
        assert_eq!(reordered(&with_history, 100), sorted(&with_history));
        // 历史紧挨着活动区的页（还没到「肯定是历史」的线就开始了）也分得对
        assert_eq!(reordered(&with_history, 0), sorted(&with_history));
        // 跨三页（字号很小）
        let three_pages = [30, 29, 21, 60, 55, 41, 90, 88, 61, 20, 10, 1];
        assert_eq!(reordered(&three_pages, 15), sorted(&three_pages));
        // 边界
        assert_eq!(reordered(&[], 0), Vec::<u32>::new());
        assert_eq!(reordered(&[7], 0), [7]);
        assert_eq!(segment_index(&[2..4, 0..2], 4), None);
    }

    fn text_rows(lines: &[(&str, bool)]) -> Vec<Arc<Row>> {
        lines
            .iter()
            .map(|(text, wrapped)| Arc::new(Row { cells: text.chars().map(|ch| Cell { ch, ..Cell::BLANK }).collect(), wrapped: *wrapped }))
            .collect()
    }

    /// 网址和它的格子（行, 起, 止）。
    type Found = (String, Vec<(u16, u16, u16)>);

    fn link(lines: &[(&str, bool)], x: usize, y: usize) -> Option<Found> {
        link_at(&text_rows(lines), x, y, false).map(|link| (link.text, link.spans.iter().map(|s| (s.y, s.start, s.end)).collect()))
    }

    /// 本机终端里 `(x, 0)` 处认出来的（字, 是网址还是路径）。
    fn local_link(line: &str, x: usize) -> Option<(String, LinkKind)> {
        link_at(&text_rows(&[(line, false)]), x, 0, true).map(|link| (link.text, link.kind))
    }

    /// 一行里的 `want` 在头、尾两个字上都认得出来，是路径。
    fn assert_path(line: &str, want: &str) {
        let start = line[..line.find(want).unwrap_or_else(|| panic!("{line:?} 里没有 {want:?}"))].chars().count();
        let last = start + want.chars().count() - 1;
        let found = Some((want.to_string(), LinkKind::Path));
        assert_eq!(local_link(line, start), found, "{line:?} 点第一个字");
        assert_eq!(local_link(line, last), found, "{line:?} 点最后一个字");
    }

    /// 本机终端里认路径，认法同 Ghostty：下面是它 `url.zig` 里的测试用例（带空格的路径不认，去掉了）。
    #[test]
    fn paths_are_found_the_way_ghostty_finds_them() {
        for (line, want) in [
            ("/tmp/test.txt http://www.google.com", "/tmp/test.txt"),
            ("/Users/ghostty.user/code/example.py", "/Users/ghostty.user/code/example.py"),
            ("/Users/ghostty.user/code/../example.py hello world", "/Users/ghostty.user/code/../example.py"),
            ("../example.py ", "../example.py"),
            ("first time ../example.py contributor ", "../example.py"),
            ("[link](/home/user/ghostty.user/example)", "/home/user/ghostty.user/example"),
            ("./spaces-end.   ", "./spaces-end"),
            ("diff --git a/src/font/shaper/harfbuzz.zig b/src/font/shaper/harfbuzz.zig", "a/src/font/shaper/harfbuzz.zig"),
            ("/tmp/foo /tmp/bar", "/tmp/foo"),
            ("/tmp/foo.txt /tmp/bar.txt", "/tmp/foo.txt"),
            ("src/config/url.zig", "src/config/url.zig"),
            ("app/folder/file.rb:1", "app/folder/file.rb:1"),
            ("modified:   src/config/url.zig", "src/config/url.zig"),
            ("lib/ghostty/terminal.zig:42:10", "lib/ghostty/terminal.zig:42:10"),
            ("some-pkg/src/file.txt more text", "some-pkg/src/file.txt"),
            ("src/foo.c,baz.txt", "src/foo.c"),
            ("~/foo/bar.txt", "~/foo/bar.txt"),
            ("open ~/Documents/notes.md please", "~/Documents/notes.md"),
            ("~/.config/ghostty/config", "~/.config/ghostty/config"),
            ("directory: ~/src/ghostty-org/ghostty", "~/src/ghostty-org/ghostty"),
            (".config/ghostty/config", ".config/ghostty/config"),
            ("loaded from .local/share/ghostty/state.db now", ".local/share/ghostty/state.db"),
            ("../some/where", "../some/where"),
            ("  - shared/src/foo/SomeItem.m:12, shared/src/", "shared/src/foo/SomeItem.m:12"),
            ("foo.local/share", "foo.local/share"),
            ("2024/report.txt", "2024/report.txt"),
            ("./.config/ghostty: Needs upstream (main)", "./.config/ghostty"),
            ("./Downloads: Operation not permitted", "./Downloads"),
            ("See /etc/hosts.", "/etc/hosts"),
            ("Wrote ./out/report.pdf.", "./out/report.pdf"),
            ("Edit src/config/url.zig.", "src/config/url.zig"),
            ("Loading /usr/share/foo...", "/usr/share/foo"),
            ("Shift+Cmd+click ~/.config/ghostty/config again.", "~/.config/ghostty/config"),
            ("Is it in /etc/hosts?", "/etc/hosts"),
            ("Did you edit src/main.zig?", "src/main.zig"),
            ("Edit ./config.toml!", "./config.toml"),
            ("see /etc/hosts; then reload", "/etc/hosts"),
            ("cd ../..", "../.."),
            ("cd ../../..", "../../.."),
            ("ls /tmp/..", "/tmp/.."),
        ] {
            assert_path(line, want);
        }
        // 第二个也认得出来，网址照旧是网址
        assert_path("/tmp/foo /tmp/bar", "/tmp/bar");
        assert_eq!(local_link("/tmp/test.txt http://www.google.com", 16), Some(("http://www.google.com".into(), LinkKind::Url)));
    }

    /// Claude Code 回复里的路径（录自 2.1.337：纯文本，没挂超链接）：中文和全角标点紧挨着，括号里的、句末的。
    #[test]
    fn paths_next_to_chinese_and_brackets_are_found() {
        assert_path(
            "  - 载入画面，左浅色、右深色：/private/tmp/claude-501/s/069600852327/scratchpad/shot/brand-1-loading.png",
            "/private/tmp/claude-501/s/069600852327/scratchpad/shot/brand-1-loading.png",
        );
        assert_path("⏺ - 截图：/private/tmp/shot/brand-1-loading.png", "/private/tmp/shot/brand-1-loading.png");
        assert_path("⏺ Read(crates/app/src/main.rs)", "crates/app/src/main.rs");
        assert_path("改在 crates/app/src/terminal/frame.rs:252，然后", "crates/app/src/terminal/frame.rs:252");
        assert_path("保存在 /tmp/a.png。", "/tmp/a.png");
        assert_path("「~/Downloads/报告.pdf」", "~/Downloads/报告.pdf");
        assert_path("`/etc/nginx/nginx.conf`", "/etc/nginx/nginx.conf");
        // 冒号前面的字不算
        assert_eq!(local_link("截图：/tmp/a.png", 2), None);
    }

    #[test]
    fn things_that_only_look_like_paths_are_not_found() {
        for line in ["and/or", "TCP/IP", "12/05", "a / b", "// comment", "~user/x", "foo/bar", "/", "~/", "./", "$1/a.txt", "x/y/z"] {
            for x in 0..line.chars().count() {
                assert_eq!(local_link(line, x), None, "{line:?} 第 {x} 个字");
            }
        }
        // 网址里的斜杠不是路径；不是网址的也不拆出路径来
        for x in 0..22 {
            assert_eq!(local_link("https://example.com/a/b.png", x).map(|(_, kind)| kind), Some(LinkKind::Url), "第 {x} 个字");
        }
        assert_eq!(local_link("xhttps://a.io", 8), None);
        // 太长的不是路径（PATH_MAX），也不会在一大串字里来回扫很久
        assert_eq!(local_link(&format!("/{}.txt", "a".repeat(2000)), 0), None);
        assert_path(&format!("/{}.txt", "a".repeat(1000)), &format!("/{}.txt", "a".repeat(1000)));
        let started = std::time::Instant::now();
        for long in [format!("{}/b.c", "a".repeat(5000)), "-a".repeat(3000)] {
            for x in [0, 2500, 5002] {
                assert_eq!(local_link(&long, x), None);
            }
        }
        assert!(started.elapsed() < std::time::Duration::from_millis(200), "{:?}", started.elapsed());
        // SSH 会话里路径在服务器上，不认
        assert_eq!(link_at(&text_rows(&[("/tmp/a.png", false)]), 1, 0, false), None);
    }

    #[test]
    fn a_soft_wrapped_path_is_one_link_across_rows() {
        let rows = text_rows(&[("ls /Users/me/Downl", true), ("oads/a.png done", false)]);
        let link = link_at(&rows, 2, 1, true).unwrap();
        assert_eq!(link.text, "/Users/me/Downloads/a.png");
        assert_eq!(link.spans.iter().map(|s| (s.y, s.start, s.end)).collect::<Vec<_>>(), [(0, 3, 18), (1, 0, 10)]);
    }

    #[test]
    fn clicking_a_path_in_a_local_terminal() {
        let rows = text_rows(&[("see ./out/report.pdf or https://a.io", false)]);
        assert_eq!(link_click(&rows, 6, 0, None, true), Some(LinkClick::Path("./out/report.pdf".into())));
        assert_eq!(link_click(&rows, 6, 0, None, false), None, "SSH 会话里不认路径");
        assert_eq!(link_click(&rows, 26, 0, None, true), open("https://a.io"));
        // 程序给的超链接照旧优先
        assert_eq!(link_click(&rows, 6, 0, Some("https://b.io".into()), true), open("https://b.io"));
    }

    #[test]
    fn a_url_under_the_pointer_is_found_with_its_cells() {
        let lines = [("see https://example.com/a?b=1 for more", false)];
        let url = Some(("https://example.com/a?b=1".to_string(), vec![(0, 4, 29)]));
        assert_eq!(link(&lines, 4, 0), url, "第一个字符");
        assert_eq!(link(&lines, 28, 0), url, "最后一个字符");
        assert_eq!(link(&lines, 3, 0), None, "前面的空格");
        assert_eq!(link(&lines, 29, 0), None, "后面的空格");
        assert_eq!(link(&lines, 0, 5), None, "行号越界");
    }

    #[test]
    fn trailing_punctuation_and_brackets_are_not_part_of_the_url() {
        assert_eq!(link(&[("(see http://a.io/x).", false)], 6, 0).unwrap().0, "http://a.io/x");
        assert_eq!(link(&[("wiki https://en.wikipedia.org/wiki/Rust_(language), ok", false)], 10, 0).unwrap().0, "https://en.wikipedia.org/wiki/Rust_(language)");
        assert_eq!(link(&[("\"https://a.io/x\"", false)], 3, 0).unwrap().0, "https://a.io/x");
        // 中文紧跟在后面：不算进网址
        assert_eq!(link(&[("打开https://a.io/x。然后", false)], 4, 0).unwrap().0, "https://a.io/x");
        // 不是网址
        assert_eq!(link(&[("xhttps://a.io nothttp:// https://", false)], 3, 0), None);
        assert_eq!(link(&[("xhttps://a.io nothttp:// https://", false)], 27, 0), None);
    }

    #[test]
    fn a_soft_wrapped_url_is_one_link_across_rows() {
        // 登录类命令打印的长链接折成两行（第一行软换行）
        let lines = [("$ login", false), ("open https://a.io/auth?c", true), ("ode=42 now", false), ("https://b.io", false)];
        let url = Some(("https://a.io/auth?code=42".to_string(), vec![(1, 5, 24), (2, 0, 6)]));
        assert_eq!(link(&lines, 10, 1), url);
        assert_eq!(link(&lines, 2, 2), url, "点第二行那一截也是同一个");
        assert_eq!(link(&lines, 8, 2), None);
        // 硬换行的下一行是另一个网址，不拼在一起
        assert_eq!(link(&lines, 3, 3).unwrap().0, "https://b.io");
    }

    #[test]
    fn only_web_and_mail_links_are_opened() {
        assert!(openable("https://example.com"));
        assert!(openable("HTTP://example.com"));
        assert!(openable("mailto:me@example.com"));
        assert!(!openable("ftp://example.com/file"), "访达会去挂载对方的服务器");
        assert!(!openable("file:///etc/passwd"));
        assert!(!openable("javascript:alert(1)"));
        assert!(!openable("x-apple.systempreferences:com.apple.preference"));
        assert!(!openable(""));
    }

    /// 程序给的链接（OSC 8）可以显示成一个网址、实际指向另一个：两边主机不一样要先问。
    #[test]
    fn a_link_shown_as_one_site_but_pointing_to_another_is_disguised() {
        assert!(disguised("https://github.com/qfdk/sshl", "https://evil.example/qfdk/sshl"));
        assert!(disguised("https://github.com/login", "https://github.com@evil.example/login"), "@ 前面的是用户名，不是主机");
        assert!(disguised("http://bank.example", "https://bank.example.evil.example/"));
        // 同一个站：显示的是截断的、大小写 / 端口 / 协议不同，都不算
        assert!(!disguised("https://github.com/qfdk/ss", "https://github.com/qfdk/sshl/releases?x=1#top"));
        assert!(!disguised("https://GitHub.com", "http://github.com:443/a"));
        assert!(!disguised("https://[::1]:8080/a", "https://[::1]/b"));
        // 邮件地址没有主机可比
        assert!(!disguised("mailto:me@example.com", "https://example.com"));
    }

    /// 浏览器（WHATWG）把协议后面的 / 和 \ 不管几个都跳过，\ 也算路径的开头：`https:///evil.example` 开的是 evil.example。
    /// 主机照同样的规矩认，不然显示 github.com、指向 evil.example 的超链接不弹框就开了。
    #[test]
    fn hosts_are_read_the_way_browsers_read_them() {
        assert!(disguised("https://github.com/login", "https:///evil.example/login"));
        assert!(disguised("https://github.com/login", "https://\\evil.example/login"));
        assert!(disguised("https://github.com/", "https://evil.example\\@github.com/"), "\\ 后面是路径，@ 后面的不是主机");
        assert!(disguised("https:///github.com/login", "https://evil.example/login"), "屏幕上的也一样认");
        assert!(!disguised("https:///github.com/a", "https://github.com/b"), "多几个斜杠还是同一个站");
        // 是网页地址却认不出主机：浏览器会开到哪儿说不准，先问
        assert!(disguised("https://github.com", "https:///"));
        assert!(disguised("https://github.com", "https://user@:443/"));
        let lines = [("https://github.com/login", false)];
        let confirm = Some(LinkClick::Confirm { shown: "https://github.com/login".into(), target: "https:///evil.example/login".into() });
        assert_eq!(click(&lines, 3, 0, Some("https:///evil.example/login")), confirm);
    }

    fn click(lines: &[(&str, bool)], x: usize, y: usize, hyperlink: Option<&str>) -> Option<LinkClick> {
        link_click(&text_rows(lines), x, y, hyperlink.map(String::from), false)
    }

    fn open(url: &str) -> Option<LinkClick> {
        Some(LinkClick::Open(url.into()))
    }

    /// Claude Code 给回复里的网址挂超链接，一直括到下一个空白（目标录自 Claude Code 2.1.326）：中文句子里网址后面的
    /// 「，我先…」也在超链接里。点网址、点被括进去的字，都开屏幕上的网址，不弹「指向别处」，也不开乱码域名。
    #[test]
    fn a_hyperlink_that_swallows_the_sentence_after_the_url_opens_the_url() {
        let target = "https://dkb-test.nuxman.net，我先用接口确认数字，然后在你的浏览器里打开看看。";
        let url = open("https://dkb-test.nuxman.net");
        let lines = [("门户地址是 https://dkb-test.nuxman.net，我先用接口确认数字，然后在你的浏览器里打开看看。", false)];
        assert_eq!(click(&lines, 6, 0, Some(target)), url, "网址的第一个字符");
        assert_eq!(click(&lines, 32, 0, Some(target)), url, "网址的最后一个字符");
        assert_eq!(click(&lines, 33, 0, Some(target)), url, "被括进超链接的逗号");
        assert_eq!(click(&lines, 57, 0, Some(target)), url, "被括进超链接的最后一个字");
        // 程序自己折行：这一行只到「我先用接口」，超链接接着下一行
        let lines = [("门户地址是 https://dkb-test.nuxman.net，我先用接口", false), ("确认数字，然后在你的浏览器里打开看看。", false)];
        assert_eq!(click(&lines, 10, 0, Some(target)), url);
        // 英文里网址后面接的是别的标点
        let lines = [("docs: https://a.io/x—see below", false)];
        assert_eq!(click(&lines, 8, 0, Some("https://a.io/x—see")), open("https://a.io/x"));
    }

    /// Ink 把放不下的长词硬折到下一行，在下一行重新挂上超链接（Claude Code 的回复，续行前面缩进两格）：
    /// 点下一行被括进去的字也开屏幕上的网址；网址本身被折成两截时开整个网址，不带后面的字。
    #[test]
    fn a_swallowing_hyperlink_broken_onto_the_next_row_still_opens_the_url() {
        let target = "https://dkb-test.nuxman.net，我先用接口确认数字，然后在你的浏览器里打开看看。";
        let url = open("https://dkb-test.nuxman.net");
        let lines = [("⏺ 门户地址是 https://dkb-test.nuxman.net，我先用接口", false), ("  确认数字，然后在你的浏览器里打开看看。", false)];
        assert_eq!(click(&lines, 5, 1, Some(target)), url, "下一行被括进去的字");
        assert_eq!(click(&lines, 10, 0, Some(target)), url, "网址");
        let target = "https://docs.google.com/document/d/1AbCd/edit，你看一下。";
        let url = open("https://docs.google.com/document/d/1AbCd/edit");
        let lines = [("⏺ 文档在 https://docs.google.com/document/d/1Ab", false), ("  Cd/edit，你看一下。", false)];
        assert_eq!(click(&lines, 10, 0, Some(target)), url, "网址的前一截");
        assert_eq!(click(&lines, 3, 1, Some(target)), url, "网址的后一截");
        assert_eq!(click(&lines, 10, 1, Some(target)), url, "后面被括进去的字");
        // 折在主机中间：开头那一行看到的是另一个站，照旧先问
        let target = "https://github.com.evil.example/x，看";
        let lines = [("⏺ 见 https://github.com", false), ("  .evil.example/x，看", false)];
        let confirm = Some(LinkClick::Confirm { shown: "https://github.com".into(), target: target.into() });
        assert_eq!(click(&lines, 6, 0, Some(target)), confirm);
    }

    /// 一句话里两个网址，超链接从第一个一直括到句尾（Claude Code 括到下一个空白）：⌘ 悬停第二个网址时下划线画在它上面，
    /// 点下去开的也要是它，不是第一个。
    #[test]
    fn a_second_url_inside_a_swallowing_hyperlink_opens_itself() {
        let target = "https://x.com，文档https://docs.x.com。";
        let lines = [("官网https://x.com，文档https://docs.x.com。", false)];
        // 「官网」占 0、1，第一个网址 2–14，「，文档」15–17，第二个网址 18–35，「。」36
        assert_eq!(link(&lines, 20, 0).unwrap().0, "https://docs.x.com", "悬停时下划线在第二个网址上");
        assert_eq!(click(&lines, 20, 0, Some(target)), open("https://docs.x.com"), "点第二个网址");
        assert_eq!(click(&lines, 35, 0, Some(target)), open("https://docs.x.com"));
        assert_eq!(click(&lines, 3, 0, Some(target)), open("https://x.com"), "点第一个网址");
        assert_eq!(click(&lines, 16, 0, Some(target)), open("https://x.com"), "两个网址中间被括进去的字");
    }

    /// 只有超链接多出来的那段正是屏幕上紧跟着的字、而且从标点开头时才算括多了；别的照旧以超链接为准。
    #[test]
    fn other_hyperlinks_still_win_over_the_text_on_screen() {
        // 路径里直接写中文（维基百科）：屏幕上只认得出中文前面那段，多出来的是字
        let target = "https://zh.wikipedia.org/wiki/中文";
        assert_eq!(click(&[("见 https://zh.wikipedia.org/wiki/中文 条目", false)], 5, 0, Some(target)), open(target));
        // 显示截断的网址，同一个站
        let target = "https://github.com/qfdk/sshl";
        assert_eq!(click(&[("https://github.com/…/sshl", false)], 3, 0, Some(target)), open(target));
        // 程序自己折行把长网址切成两截：两截都开整个网址
        let target = "https://example.com/very/long/path";
        let lines = [("see https://example.com/very/lo", false), ("ng/path", false)];
        assert_eq!(click(&lines, 8, 0, Some(target)), open(target), "屏幕上这一行先到头，不算括多了");
        assert_eq!(click(&lines, 2, 1, Some(target)), open(target));
        // 字上挂的链接（Claude Code 状态栏的 /rc）
        let target = "https://claude.ai/code/session_x?from=cli";
        assert_eq!(click(&[("  /rc", false)], 3, 0, Some(target)), open(target));
        // 多出来的那段和屏幕上的字对不上：显示一个站、指向另一个站，照旧先问
        let lines = [("go https://github.com，see", false)];
        let disguised = Some(LinkClick::Confirm { shown: "https://github.com".into(), target: "https://github.com，evil".into() });
        assert_eq!(click(&lines, 5, 0, Some("https://github.com，evil")), disguised);
        let disguised = Some(LinkClick::Confirm { shown: "https://github.com".into(), target: "https://evil.example/x".into() });
        assert_eq!(click(&lines, 5, 0, Some("https://evil.example/x")), disguised);
        // 没有超链接：开屏幕上的网址；都没有：什么都不开
        assert_eq!(click(&lines, 5, 0, None), open("https://github.com"));
        assert_eq!(click(&lines, 0, 0, None), None);
    }

    #[test]
    fn row_text_skips_wide_char_spacers() {
        let mut wide = Cell { ch: '中', ..Cell::BLANK };
        wide.flags = flags::WIDE;
        let spacer = Cell { flags: flags::SPACER, ..Cell::BLANK };
        let row = Row { cells: vec![wide, spacer, Cell { ch: 'a', ..Cell::BLANK }], wrapped: false };
        assert_eq!(row.text(), "中a");
    }
}

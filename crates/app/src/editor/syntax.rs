//! 编辑器的语法高亮：一行一行扫，只交出要着色的片段（关键字、名字、字符串、常量、变量、注释）。
//!
//! 跨行的东西（块注释、多行字符串、YAML 块标量、Markdown 代码块…）记在 `LineState` 里交给下一行。
//! 不用正则，手写按字节扫：每行从头到尾走一遍，10 MB 的文件逐行扫也是线性的。
//! 宁可少着色也别着错色：这是给人在服务器上改配置用的，拿不准的就不着色。

use std::ops::Range;

/// 认得的语言。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    Plain,
    Nginx,
    Shell,
    Yaml,
    Json,
    Ini,
    Toml,
    Dockerfile,
    Python,
    JavaScript,
    Php,
    Sql,
    Xml,
    Markdown,
    Lua,
}

const ALL_LANGS: [Lang; 15] = [
    Lang::Plain,
    Lang::Nginx,
    Lang::Shell,
    Lang::Yaml,
    Lang::Json,
    Lang::Ini,
    Lang::Toml,
    Lang::Dockerfile,
    Lang::Python,
    Lang::JavaScript,
    Lang::Php,
    Lang::Sql,
    Lang::Xml,
    Lang::Markdown,
    Lang::Lua,
];

/// 按目录认的「键 值」配置。
const INI_DIRS: [&str; 4] = ["/etc/systemd/", "/etc/ssh/", "/etc/supervisor/", "/etc/php/"];

impl Lang {
    /// 按远程路径（完整路径）和文件第一行（shebang）认语言；认不出是 Plain。
    pub fn detect(path: &str, first_line: &str) -> Lang {
        let (dir, name) = match path.rfind('/') {
            Some(i) => (&path[..i], &path[i + 1..]),
            None => ("", path),
        };
        if let Some(lang) = by_name(dir, name) {
            return lang;
        }
        let ext = extension(name).map(str::to_ascii_lowercase);
        let ext = ext.as_deref();
        // 别的语言的扩展名在前：/usr/share/nginx/html/index.html 是网页，openresty 下的 .lua 是 Lua
        if let Some(lang) = ext.and_then(by_extension) {
            return lang;
        }
        // nginx 目录里没扩展名的（sites-available/acme）、.conf、拿站点名当文件名的（example.com）都是 nginx 配置；日志不是
        if ext != Some("log") && dir.split('/').any(|c| c == "nginx" || c == "openresty") {
            return Lang::Nginx;
        }
        if ext.is_some_and(is_ini_extension) || INI_DIRS.iter().any(|d| path.starts_with(d)) {
            return Lang::Ini;
        }
        shebang(first_line).unwrap_or(Lang::Plain)
    }

    /// 给 gpui-base 的语言名（小写英文，如 "nginx"、"shell"、"plain"）。
    pub fn name(self) -> &'static str {
        match self {
            Lang::Plain => "plain",
            Lang::Nginx => "nginx",
            Lang::Shell => "shell",
            Lang::Yaml => "yaml",
            Lang::Json => "json",
            Lang::Ini => "ini",
            Lang::Toml => "toml",
            Lang::Dockerfile => "dockerfile",
            Lang::Python => "python",
            Lang::JavaScript => "javascript",
            Lang::Php => "php",
            Lang::Sql => "sql",
            Lang::Xml => "xml",
            Lang::Markdown => "markdown",
            Lang::Lua => "lua",
        }
    }

    /// `name()` 的反查；不是这里的名字（gpui-base 别的语言）→ None。
    pub fn from_name(name: &str) -> Option<Lang> {
        ALL_LANGS.into_iter().find(|lang| lang.name() == name)
    }
}

/// 扩展名（不含点）。点开头、只有这一个点的（.bashrc）没有扩展名。
fn extension(name: &str) -> Option<&str> {
    let dot = name.rfind('.')?;
    (dot > 0 && dot + 1 < name.len()).then(|| &name[dot + 1..])
}

/// 看文件名就能定的。
fn by_name(dir: &str, name: &str) -> Option<Lang> {
    let lang = match name {
        "nginx.conf" => Lang::Nginx,
        "Dockerfile" | "dockerfile" | "Containerfile" | "containerfile" => Lang::Dockerfile,
        ".bashrc" | ".bash_profile" | ".bash_login" | ".bash_logout" | ".bash_aliases" | ".profile"
        | ".zshrc" | ".zprofile" | ".zshenv" | ".zlogin" | ".kshrc" => Lang::Shell,
        "composer.lock" | "package-lock.json" => Lang::Json,
        ".env" | ".gitconfig" | "gitconfig" | ".gitmodules" | ".editorconfig" | ".npmrc" | ".yarnrc" | ".pylintrc"
        | ".flake8" | ".htaccess" | "sshd_config" | "ssh_config" | "crontab" | "my.cnf" => Lang::Ini,
        // ~/.ssh/config、.git/config、~/.config/git/config、裸仓库的 x.git/config
        "config" if matches!(base_name(dir), ".ssh" | ".git" | "git") || base_name(dir).ends_with(".git") => Lang::Ini,
        _ if name.starts_with("Dockerfile.") || name.starts_with("dockerfile.") => Lang::Dockerfile,
        _ if name.starts_with(".env.") => Lang::Ini,
        _ => return None,
    };
    Some(lang)
}

/// 扩展名（已转小写）定的语言；「键 值」配置的扩展名另算（`is_ini_extension`），排在 nginx 目录之后。
fn by_extension(ext: &str) -> Option<Lang> {
    let lang = match ext {
        "sh" | "bash" | "zsh" | "ksh" | "ash" => Lang::Shell,
        "yml" | "yaml" => Lang::Yaml,
        "json" | "jsonc" | "json5" | "webmanifest" => Lang::Json,
        "toml" => Lang::Toml,
        "py" | "pyw" | "pyi" => Lang::Python,
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" => Lang::JavaScript,
        "php" | "phtml" => Lang::Php,
        "sql" => Lang::Sql,
        "xml" | "html" | "htm" | "xhtml" | "svg" | "plist" | "xsd" | "xsl" => Lang::Xml,
        "md" | "markdown" => Lang::Markdown,
        "lua" => Lang::Lua,
        "dockerfile" => Lang::Dockerfile,
        "nginx" => Lang::Nginx,
        _ => return None,
    };
    Some(lang)
}

fn is_ini_extension(ext: &str) -> bool {
    matches!(
        ext,
        "ini" | "cfg" | "cnf" | "conf" | "config" | "properties" | "env" | "desktop" | "service"
            | "socket" | "timer" | "target" | "mount" | "automount" | "path" | "slice" | "scope"
            | "network" | "netdev" | "link" | "container" | "volume"
    )
}

/// 第一行的 `#!`：解释器的名字（`/usr/bin/env bash` 取 env 后面那个），去掉版本号（python3.12、php8.2）再认。
fn shebang(first_line: &str) -> Option<Lang> {
    let mut words = first_line.strip_prefix("#!")?.split_ascii_whitespace();
    let mut program = base_name(words.next()?);
    if program == "env" {
        // env 后面可能先是选项（-S）和变量赋值
        program = base_name(words.find(|w| !w.starts_with('-') && !w.contains('='))?);
    }
    let lang = match program.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.') {
        "sh" | "bash" | "zsh" | "ksh" | "dash" | "ash" => Lang::Shell,
        "python" => Lang::Python,
        "node" | "nodejs" | "deno" | "bun" => Lang::JavaScript,
        "php" => Lang::Php,
        "lua" | "luajit" => Lang::Lua,
        _ => return None,
    };
    Some(lang)
}

fn base_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// 片段的角色，界面按它取颜色。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Token {
    Keyword,
    Name,
    String,
    Constant,
    Variable,
    Comment,
}

impl Token {
    /// 高亮样式名："keyword" "name" "string" "constant" "variable" "comment"。
    pub fn style_name(self) -> &'static str {
        match self {
            Token::Keyword => "keyword",
            Token::Name => "name",
            Token::String => "string",
            Token::Constant => "constant",
            Token::Variable => "variable",
            Token::Comment => "comment",
        }
    }
}

/// 一行开头时词法器的状态（在块注释里、多行字符串里…），Default 是普通状态。
/// 低 8 位是各语言自己的模式，高 24 位是附带的数（YAML 块标量的缩进、Lua 长括号的等号个数、heredoc 结束词的指纹…）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LineState(u32);

impl LineState {
    const NORMAL: LineState = LineState(0);

    fn new(mode: u32, data: u32) -> Self {
        LineState((mode & 0xFF) | (data & 0xFF_FFFF) << 8)
    }

    fn mode(self) -> u32 {
        self.0 & 0xFF
    }

    fn data(self) -> u32 {
        self.0 >> 8
    }
}

/// 扫一行（不含行尾的 \n；可能以 \r 结尾，\r 不着色），把要着色的片段追加到 `out`：行内字节范围，按位置排好、互不重叠、
/// 不空；不着色的字不出现。返回下一行开头的状态。
pub fn lex_line(lang: Lang, state: LineState, line: &str, out: &mut Vec<(Range<usize>, Token)>) -> LineState {
    let line = line.strip_suffix('\r').unwrap_or(line);
    let mut o = Out { line, out, end: 0 };
    match lang {
        Lang::Plain => LineState::NORMAL,
        Lang::Nginx => nginx::lex(state, line, &mut o),
        Lang::Shell => shell::lex(state, line, &mut o),
        Lang::Dockerfile => shell::lex_dockerfile(state, line, &mut o),
        Lang::Yaml => yaml::lex(state, line, &mut o),
        Lang::Json => json::lex(state, line, &mut o),
        Lang::Ini => ini::lex(line, &mut o),
        Lang::Toml => toml::lex(state, line, &mut o),
        Lang::Python => python::lex(state, line, &mut o),
        Lang::JavaScript => js::lex(state, line, &mut o),
        Lang::Php => php::lex(state, line, &mut o),
        Lang::Sql => sql::lex(state, line, &mut o),
        Lang::Xml => xml::lex(state, line, &mut o),
        Lang::Markdown => markdown::lex(state, line, &mut o),
        Lang::Lua => lua::lex(state, line, &mut o),
    }
}

/// 往结果里追加片段，守住约定：按位置排好、不重叠、不空、落在字符边界上。
struct Out<'a> {
    line: &'a str,
    out: &'a mut Vec<(Range<usize>, Token)>,
    /// 已经交出去的片段到哪儿为止。
    end: usize,
}

impl Out<'_> {
    fn push(&mut self, start: usize, end: usize, token: Token) {
        let start = start.max(self.end);
        let end = end.min(self.line.len());
        if start >= end {
            return;
        }
        let on_boundary = self.line.is_char_boundary(start) && self.line.is_char_boundary(end);
        debug_assert!(on_boundary, "片段 {start}..{end} 不在字符边界上：{:?}", self.line);
        if on_boundary {
            self.out.push((start..end, token));
            self.end = end;
        }
    }

    /// 下一个片段会放在哪儿（Python 的软关键字先放上，行尾不像再撤掉）。
    fn mark(&self) -> usize {
        self.out.len()
    }

    fn retract(&mut self, at: usize) {
        if at < self.out.len() {
            self.out.remove(at);
        }
    }
}

// ---- 各语言共用的小工具。位置都按字节算；只在 ASCII 字节处或行尾切片段，所以不会切进多字节字符。

/// 标识符里的字：ASCII 字母数字、下划线，非 ASCII 的字节（中文变量名、乱码）整个算进去，词的边界只会落在 ASCII 上。
fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

fn is_word_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_' || b >= 0x80
}

fn word_end(s: &[u8], mut i: usize) -> usize {
    while i < s.len() && is_word(s[i]) {
        i += 1;
    }
    i
}

fn is_blank(b: u8) -> bool {
    b == b' ' || b == b'\t'
}

fn skip_blank(s: &[u8], mut i: usize) -> usize {
    while i < s.len() && is_blank(s[i]) {
        i += 1;
    }
    i
}

/// 跳过一个完整的字（UTF-8 的一个字符）。
fn next_char(s: &[u8], i: usize) -> usize {
    let len = match s[i] {
        0..0x80 => 1,
        0xF0.. => 4,
        0xE0.. => 3,
        _ => 2,
    };
    (i + len).min(s.len())
}

/// 从 `from` 起找收尾的引号 `q`，`escapes` 时反斜杠吃掉下一个字节；返回收尾引号之后的位置，这行没收尾返回 None。
fn quoted_end(s: &[u8], from: usize, q: u8, escapes: bool) -> Option<usize> {
    let mut i = from;
    while i < s.len() {
        let b = s[i];
        if b == q {
            return Some(i + 1);
        }
        i += if escapes && b == b'\\' { 2 } else { 1 };
    }
    None
}

/// 从 `from` 起找 `pat`（很短：`*/`、`-->`、`"""`…），返回它开头的位置。
fn find(s: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
    if from >= s.len() {
        return None;
    }
    s[from..].windows(pat.len()).position(|w| w == pat).map(|p| p + from)
}

/// 不分大小写比关键字：先转小写放进栈上的小缓冲；太长或不是 ASCII 的词不会是关键字，返回空串。
fn lower<'b>(word: &str, buf: &'b mut [u8; 16]) -> &'b str {
    if word.len() > buf.len() || !word.is_ascii() {
        return "";
    }
    for (d, c) in buf.iter_mut().zip(word.bytes()) {
        *d = c.to_ascii_lowercase();
    }
    std::str::from_utf8(&buf[..word.len()]).unwrap_or("")
}

/// 认一个数（Python / JS / Lua / JSON / PHP / SQL 共用）：0x / 0o / 0b、下划线分隔、小数、指数，
/// 再加调用方给的一个后缀字母（Python 的 j、JS 的 n）。`hex_float` 是 Lua 的 `0x1.8p3`。
/// 返回结束位置；后面紧跟字母数字（`1abc`）的不算数。
fn number_end(s: &[u8], start: usize, suffixes: &[u8], hex_float: bool) -> Option<usize> {
    let n = s.len();
    let digits = |mut j: usize, ok: fn(u8) -> bool| {
        while j < n && (ok(s[j]) || s[j] == b'_') {
            j += 1;
        }
        j
    };
    let dec: fn(u8) -> bool = |b| b.is_ascii_digit();
    let mut j = start;
    let radix = if s[j] == b'0' && j + 1 < n { s[j + 1] | 0x20 } else { 0 };
    if matches!(radix, b'x' | b'o' | b'b') {
        let ok: fn(u8) -> bool = match radix {
            b'x' => |b| b.is_ascii_hexdigit(),
            b'o' => |b| matches!(b, b'0'..=b'7'),
            _ => |b| matches!(b, b'0' | b'1'),
        };
        j = digits(j + 2, ok);
        if j == start + 2 {
            return None;
        }
        if hex_float && radix == b'x' {
            if j < n && s[j] == b'.' && s.get(j + 1) != Some(&b'.') {
                j = digits(j + 1, ok);
            }
            j = exponent(s, j, b'p').unwrap_or(j);
        }
    } else {
        j = digits(j, dec);
        // `1..2`（Lua 的连接）不吃第二个点
        if j < n && s[j] == b'.' && s.get(j + 1) != Some(&b'.') {
            j = digits(j + 1, dec);
        }
        if j == start || (j == start + 1 && s[start] == b'.') {
            return None;
        }
        j = exponent(s, j, b'e').unwrap_or(j);
    }
    if j < n && suffixes.contains(&s[j]) {
        j += 1;
    }
    if j < n && is_word(s[j]) {
        return None;
    }
    Some(j)
}

/// `e+10`、`p-3` 这样的指数，`mark` 是小写的指数字母。
fn exponent(s: &[u8], j: usize, mark: u8) -> Option<usize> {
    if j >= s.len() || s[j] | 0x20 != mark {
        return None;
    }
    let mut k = j + 1;
    if k < s.len() && matches!(s[k], b'+' | b'-') {
        k += 1;
    }
    let digits_start = k;
    while k < s.len() && s[k].is_ascii_digit() {
        k += 1;
    }
    (k > digits_start).then_some(k)
}

/// 「数 + 单位」整个词（nginx 的 `30d`、`20m`、`1h30m`、`1.5`，配置里的 `64M`、`10s`）。
fn is_number_with_unit(w: &[u8]) -> bool {
    let n = w.len();
    let mut i = 0;
    if n == 0 || !w[0].is_ascii_digit() {
        return false;
    }
    loop {
        let start = i;
        while i < n && w[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return false;
        }
        if i < n && w[i] == b'.' {
            i += 1;
            let frac = i;
            while i < n && w[i].is_ascii_digit() {
                i += 1;
            }
            if i == frac {
                return false;
            }
        }
        if i == n {
            return true;
        }
        if w[i..].starts_with(b"ms") {
            i += 2;
        } else if matches!(w[i], b'k' | b'K' | b'm' | b'M' | b'g' | b'G' | b's' | b'h' | b'd' | b'w' | b'y') {
            i += 1;
        } else {
            return false;
        }
        if i == n {
            return true;
        }
    }
}

/// `$name`、`${name}`（nginx、ini 用的简单变量），不超过 `limit`；后面不是变量名就是个普通的 `$`，返回 None。
/// 花括号里只认变量名，所以找 `}` 不会越过一个名字，整行不会被反复扫。
fn simple_var_end(s: &[u8], i: usize, limit: usize) -> Option<usize> {
    let mut j = i + 1;
    let braced = j < limit && s[j] == b'{';
    if braced {
        j += 1;
    }
    let name = j;
    while j < limit && (s[j].is_ascii_alphanumeric() || s[j] == b'_') {
        j += 1;
    }
    if j == name {
        return None;
    }
    if braced {
        return (j < limit && s[j] == b'}').then_some(j + 1);
    }
    Some(j)
}

mod nginx {
    use super::*;

    /// 语句开头（下一个词是指令）是默认状态；这几个是跨行的。
    const ARGS: u32 = 1;
    const DOUBLE: u32 = 2;
    const SINGLE: u32 = 3;

    fn is_block(word: &str) -> bool {
        matches!(
            word,
            "server" | "location" | "upstream" | "http" | "events" | "if" | "map" | "types" | "stream" | "mail"
                | "geo" | "split_clients" | "limit_except" | "match"
        )
    }

    /// 指令名只有字母数字下划线；`text/html`（types 块里的键）这类不当指令。
    fn is_directive(word: &[u8]) -> bool {
        (word[0].is_ascii_alphabetic() || word[0] == b'_')
            && word.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
    }

    pub(super) fn lex(state: LineState, line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let n = s.len();
        let mut i = 0;
        let mut statement_start = state.mode() == 0;
        // location 后面：1 = 下一个词可能是修饰符，2 = 下一个词是正则
        let mut location = 0u8;
        if matches!(state.mode(), DOUBLE | SINGLE) {
            let q = if state.mode() == DOUBLE { b'"' } else { b'\'' };
            match quoted(s, 0, q, 0, o) {
                Some(end) => i = end,
                None => return state,
            }
            statement_start = false;
        }
        while i < n {
            match s[i] {
                b' ' | b'\t' => i += 1,
                b';' | b'{' | b'}' => {
                    statement_start = true;
                    location = 0;
                    i += 1;
                }
                // 只有词首的 # 是注释（`a#b` 是一个词），nginx 自己也这么认
                b'#' => {
                    o.push(i, n, Token::Comment);
                    break;
                }
                q @ (b'"' | b'\'') => {
                    statement_start = false;
                    location = 0;
                    match quoted(s, i + 1, q, i, o) {
                        Some(end) => i = end,
                        None => return LineState::new(if q == b'"' { DOUBLE } else { SINGLE }, 0),
                    }
                }
                _ => {
                    let end = token_end(s, i);
                    let word = &line[i..end];
                    if statement_start && is_directive(word.as_bytes()) {
                        let token = if is_block(word) { Token::Keyword } else { Token::Name };
                        o.push(i, end, token);
                        location = u8::from(word == "location");
                    } else {
                        argument(s, i, end, &mut location, o);
                    }
                    statement_start = false;
                    i = end;
                }
            }
        }
        // 语句没写完（没到 ; 或 {）就换行：下一行接着是参数
        LineState::new(if statement_start { 0 } else { ARGS }, 0)
    }

    /// 一个词到空白或 `; { }` 为止；`${name}` 里的花括号属于变量。
    fn token_end(s: &[u8], mut i: usize) -> usize {
        while i < s.len() {
            match s[i] {
                b' ' | b'\t' | b';' | b'{' | b'}' => break,
                b'$' if s.get(i + 1) == Some(&b'{') => match simple_var_end(s, i, s.len()) {
                    Some(end) => i = end,
                    None => i += 1,
                },
                _ => i += 1,
            }
        }
        i
    }

    /// 指令的一个参数：location 的修饰符和正则、数（可带单位）、on / off，词里的变量。
    fn argument(s: &[u8], start: usize, end: usize, location: &mut u8, o: &mut Out) {
        let word = &s[start..end];
        match std::mem::take(location) {
            1 => {
                // = ~ ~* ^~，也可能直接贴着写（`=/50x.html`、`~\.php$`）
                let modifier = if word.starts_with(b"~*") || word.starts_with(b"^~") {
                    2
                } else if matches!(word[0], b'~' | b'=') {
                    1
                } else {
                    0
                };
                if modifier > 0 {
                    o.push(start, start + modifier, Token::Keyword);
                    if word[0] == b'~' {
                        if start + modifier < end {
                            o.push(start + modifier, end, Token::String);
                        } else {
                            *location = 2;
                        }
                    }
                    return;
                }
            }
            2 => {
                o.push(start, end, Token::String);
                return;
            }
            _ => {}
        }
        if word == b"on" || word == b"off" || is_number_with_unit(word) {
            o.push(start, end, Token::Constant);
            return;
        }
        // 词里的变量：`https://$host$request_uri`、`$uri/`
        let mut i = start;
        while i < end {
            if s[i] == b'$'
                && let Some(var_end) = simple_var_end(s, i, end)
            {
                o.push(i, var_end, Token::Variable);
                i = var_end;
            } else {
                i += 1;
            }
        }
    }

    /// 引号里：从 `from` 扫到收尾的引号，变量单独着色，其余是字符串（这一段从 `seg` 起）。
    /// nginx 单引号里的变量照样展开（log_format 常用单引号），所以两种引号一样处理。
    /// 返回收尾引号之后的位置，这行没收尾返回 None。
    fn quoted(s: &[u8], from: usize, q: u8, mut seg: usize, o: &mut Out) -> Option<usize> {
        let mut i = from;
        while i < s.len() {
            match s[i] {
                b'\\' => i += 2,
                b if b == q => {
                    o.push(seg, i + 1, Token::String);
                    return Some(i + 1);
                }
                b'$' => match simple_var_end(s, i, s.len()) {
                    Some(end) => {
                        o.push(seg, i, Token::String);
                        o.push(i, end, Token::Variable);
                        seg = end;
                        i = end;
                    }
                    None => i += 1,
                },
                _ => i += 1,
            }
        }
        o.push(seg, s.len(), Token::String);
        None
    }
}

mod shell {
    use super::*;

    // 状态的低 4 位是模式，跨行的引号和 heredoc 正文
    const MODE: u32 = 0xF;
    const SINGLE: u32 = 1;
    const DOUBLE: u32 = 2;
    const ANSI: u32 = 3;
    const HEREDOC: u32 = 4;
    /// `<<-`：结束行前面的制表符不算。
    const STRIP_TABS: u32 = 1 << 4;
    /// 结束词带引号：正文里的变量不展开。
    const LITERAL: u32 = 1 << 5;
    /// 上一行以反斜杠结尾：这一行接着上一条命令，开头不是命令位置。
    const CONTINUED: u32 = 1 << 6;
    /// 续行是在 `&&`、`;`、`then` 这类后面断开的：开头还是命令位置。
    const COMMAND_NEXT: u32 = 1 << 7;
    /// heredoc 结束词的指纹（`fingerprint`）放在第 8～27 位。
    const HASH_SHIFT: u32 = 8;
    const HASH_MASK: u32 = 0xF_FFFF;
    /// shell 自己用到的位，更高的几位是 Dockerfile 的。
    const SHELL_BITS: u32 = (1 << 28) - 1;

    /// 下一个词处在什么位置。
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Ctx {
        /// 命令名的位置：关键字、`NAME=value` 赋值只在这儿认。
        Command,
        /// 命令的参数。
        Args,
        /// export / local / declare 这类的参数（Dockerfile 的 ENV / ARG / LABEL 也是）：`NAME=value` 照样是赋值。
        Decl,
    }

    /// 命令位置上的关键字和内建命令，以及它后面那个词在什么位置。
    enum After {
        Ctx(Ctx),
        /// for / select / case：后面等一个 in。
        WantIn,
        /// function：后面是函数名。
        FunctionName,
    }

    fn keyword(word: &str) -> Option<After> {
        Some(match word {
            "if" | "then" | "else" | "elif" | "while" | "until" | "do" | "time" | "eval" | "exec" => {
                After::Ctx(Ctx::Command)
            }
            "fi" | "done" | "esac" | "unset" | "source" | "alias" | "return" | "exit" | "break" | "continue"
            | "shift" | "trap" | "set" => After::Ctx(Ctx::Args),
            "export" | "local" | "readonly" | "declare" | "typeset" => After::Ctx(Ctx::Decl),
            "for" | "select" | "case" => After::WantIn,
            "function" => After::FunctionName,
            _ => return None,
        })
    }

    pub(super) fn lex(state: LineState, line: &str, o: &mut Out) -> LineState {
        let st = state.0 & SHELL_BITS;
        let ctx = if st & CONTINUED != 0 && st & COMMAND_NEXT == 0 { Ctx::Args } else { Ctx::Command };
        LineState(scan(st & !(CONTINUED | COMMAND_NEXT), line, 0, ctx, o))
    }

    /// 从 `from` 扫到行尾，返回下一行的 shell 状态。
    fn scan(st: u32, line: &str, from: usize, mut ctx: Ctx, o: &mut Out) -> u32 {
        let s = line.as_bytes();
        let n = s.len();
        let mut i = from;
        // 这个位置之后没有 `}`（上次找过），`${` 不用再找
        let mut no_brace_from = usize::MAX;
        // 接上一行没收尾的引号：收尾之后还在同一个词里
        let mut word_start = true;
        match st & MODE {
            HEREDOC => return heredoc_line(st, s, o, &mut no_brace_from),
            SINGLE | ANSI => match quoted_end(s, i, b'\'', st & MODE == ANSI) {
                Some(end) => {
                    o.push(i, end, Token::String);
                    i = end;
                    word_start = false;
                }
                None => {
                    o.push(i, n, Token::String);
                    return st & MODE;
                }
            },
            DOUBLE => match interpolated(s, i, i, Some(b'"'), o, &mut no_brace_from) {
                Some(end) => {
                    i = end;
                    word_start = false;
                }
                None => return DOUBLE,
            },
            _ => {}
        }
        if !word_start && ctx == Ctx::Command {
            ctx = Ctx::Args;
        }
        let mut want_in = false;
        let mut function_name = false;
        // 见过 `((`：算术里的 `<<` 是移位，不是 heredoc
        let mut arith = false;
        // 这一行上第一个 heredoc，下一行起是它的正文
        let mut heredoc = 0;
        let mut continued = false;
        while i < n {
            let b = s[i];
            // 引号、$、反斜杠开头的词：命令位置上的这个词就是命令（行尾续行的反斜杠不算词）
            let begins_word = word_start && (matches!(b, b'\'' | b'"' | b'$') || (b == b'\\' && i + 1 < n));
            if begins_word {
                function_name = false;
                if ctx == Ctx::Command {
                    ctx = Ctx::Args;
                }
            }
            match b {
                b' ' | b'\t' => {
                    i += 1;
                    word_start = true;
                    continue;
                }
                // 词首的 # 才是注释：`$#`、`a#b` 都不是
                b'#' if word_start => {
                    o.push(i, n, Token::Comment);
                    break;
                }
                b'\\' => {
                    if i + 1 >= n {
                        continued = true;
                        break;
                    }
                    i = next_char(s, i + 1);
                }
                b'\'' => match quoted_end(s, i + 1, b'\'', false) {
                    Some(end) => {
                        o.push(i, end, Token::String);
                        i = end;
                    }
                    None => {
                        o.push(i, n, Token::String);
                        return SINGLE;
                    }
                },
                b'"' => match interpolated(s, i + 1, i, Some(b'"'), o, &mut no_brace_from) {
                    Some(end) => i = end,
                    None => return DOUBLE,
                },
                b'$' => match s.get(i + 1) {
                    // $'…'：带转义的字符串
                    Some(b'\'') => match quoted_end(s, i + 2, b'\'', true) {
                        Some(end) => {
                            o.push(i, end, Token::String);
                            i = end;
                        }
                        None => {
                            o.push(i, n, Token::String);
                            return ANSI;
                        }
                    },
                    Some(b'"') => match interpolated(s, i + 2, i, Some(b'"'), o, &mut no_brace_from) {
                        Some(end) => i = end,
                        None => return DOUBLE,
                    },
                    // $( 命令替换：里面又是命令位置；$(( 是算术
                    Some(b'(') => {
                        if s.get(i + 2) == Some(&b'(') {
                            o.push(i, i + 3, Token::Variable);
                            arith = true;
                            i += 3;
                        } else {
                            o.push(i, i + 2, Token::Variable);
                            ctx = Ctx::Command;
                            i += 2;
                        }
                        word_start = true;
                        continue;
                    }
                    _ => match var_end(s, i, &mut no_brace_from) {
                        Some(end) => {
                            o.push(i, end, Token::Variable);
                            i = end;
                        }
                        None => i += 1,
                    },
                },
                b'`' => {
                    ctx = Ctx::Command;
                    i += 1;
                    word_start = true;
                    continue;
                }
                b';' | b'&' | b'|' => {
                    ctx = Ctx::Command;
                    want_in = false;
                    i += 1;
                    word_start = true;
                    continue;
                }
                b'(' => {
                    if s.get(i + 1) == Some(&b'(') {
                        arith = true;
                        ctx = Ctx::Args;
                        i += 2;
                    } else {
                        ctx = Ctx::Command;
                        i += 1;
                    }
                    word_start = true;
                    continue;
                }
                b')' => {
                    // case 的模式（`start)`）后面是命令
                    ctx = Ctx::Command;
                    i += 1;
                    word_start = true;
                    continue;
                }
                b'<' if !arith && s[i..].starts_with(b"<<") && !s[i..].starts_with(b"<<<") => {
                    let (end, found) = heredoc_start(s, i + 2);
                    if heredoc == 0 {
                        heredoc = found;
                    }
                    i = end;
                    word_start = true;
                    continue;
                }
                b'<' | b'>' => {
                    i += 1;
                    word_start = true;
                    continue;
                }
                _ => {
                    let end = chunk_end(s, i);
                    if word_start {
                        let word = &line[i..end];
                        // 后面是空白、操作符或行尾：整个词就是这一段（`do"x"` 不是关键字）
                        let whole = end == n || matches!(s[end], b' ' | b'\t' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>');
                        if std::mem::take(&mut function_name) {
                            o.push(i, end, Token::Name);
                            ctx = Ctx::Args;
                        } else {
                            match ctx {
                                Ctx::Command => {
                                    if let Some(name_end) = assignment(s, i, end) {
                                        // 赋值之后还是命令位置：`FOO=1 cmd`
                                        o.push(i, name_end, Token::Variable);
                                    } else if let Some(after) = keyword(word).filter(|_| whole) {
                                        o.push(i, end, Token::Keyword);
                                        match after {
                                            After::Ctx(next) => ctx = next,
                                            After::WantIn => {
                                                ctx = Ctx::Args;
                                                want_in = true;
                                            }
                                            After::FunctionName => {
                                                ctx = Ctx::Args;
                                                function_name = true;
                                            }
                                        }
                                    } else if whole && matches!(word, "{" | "!") {
                                        // `{ …; }` 和 `! cmd` 后面还是命令
                                    } else if s[end..].starts_with(b"()") {
                                        o.push(i, end, Token::Name);
                                        ctx = Ctx::Args;
                                    } else {
                                        ctx = Ctx::Args;
                                    }
                                }
                                Ctx::Decl => {
                                    if let Some(name_end) = assignment(s, i, end) {
                                        o.push(i, name_end, Token::Variable);
                                    }
                                }
                                Ctx::Args => {
                                    if want_in && whole && word == "in" {
                                        o.push(i, end, Token::Keyword);
                                        want_in = false;
                                    } else if whole && word == "{" {
                                        ctx = Ctx::Command;
                                    }
                                }
                            }
                        }
                    }
                    i = end;
                }
            }
            word_start = false;
        }
        if heredoc != 0 {
            heredoc
        } else if continued {
            CONTINUED | if ctx == Ctx::Command { COMMAND_NEXT } else { 0 }
        } else {
            0
        }
    }

    /// 普通的一段字：到空白、操作符、引号、`$`、反斜杠为止（`#`、`{`、`=` 都在词里）。
    fn chunk_end(s: &[u8], mut i: usize) -> usize {
        while i < s.len()
            && !matches!(
                s[i],
                b' ' | b'\t' | b';' | b'&' | b'|' | b'(' | b')' | b'<' | b'>' | b'\'' | b'"' | b'`' | b'$' | b'\\'
            )
        {
            i += 1;
        }
        i
    }

    /// `NAME=…` / `NAME+=…` 开头的词：返回变量名的结尾。
    fn assignment(s: &[u8], i: usize, end: usize) -> Option<usize> {
        if !(s[i].is_ascii_alphabetic() || s[i] == b'_') {
            return None;
        }
        let mut j = i + 1;
        while j < end && (s[j].is_ascii_alphanumeric() || s[j] == b'_') {
            j += 1;
        }
        let rest = &s[j..end];
        (rest.starts_with(b"=") || rest.starts_with(b"+=")).then_some(j)
    }

    /// `$name`、`${…}`、`$1`、`$@ $# $? $$ $! $- $*` 的结尾；别的 `$` 返回 None。
    /// `${…}` 到第一个 `}` 为止（嵌套的 `${a:-${b}}` 只着到里面那个收尾）；找过一次没找到，后面的就不再找。
    fn var_end(s: &[u8], i: usize, no_brace_from: &mut usize) -> Option<usize> {
        let next = *s.get(i + 1)?;
        match next {
            b'{' => {
                if i + 2 < *no_brace_from
                    && let Some(close) = s[i + 2..].iter().position(|&b| b == b'}')
                {
                    return Some(i + 2 + close + 1);
                }
                *no_brace_from = (*no_brace_from).min(i + 2);
                Some(i + 2)
            }
            b if b.is_ascii_alphabetic() || b == b'_' => {
                let mut j = i + 2;
                while j < s.len() && (s[j].is_ascii_alphanumeric() || s[j] == b'_') {
                    j += 1;
                }
                Some(j)
            }
            b'0'..=b'9' | b'@' | b'#' | b'?' | b'$' | b'!' | b'-' | b'*' => Some(i + 2),
            _ => None,
        }
    }

    /// 字符串里（`close` 是收尾的引号）或 heredoc 正文里（`close` 为 None）：变量和 `$(` 单独着色，其余是字符串，
    /// 这一段从 `seg` 起。返回收尾引号之后的位置，这行没收尾（heredoc 总是）返回 None。
    fn interpolated(
        s: &[u8],
        from: usize,
        mut seg: usize,
        close: Option<u8>,
        o: &mut Out,
        no_brace_from: &mut usize,
    ) -> Option<usize> {
        let mut i = from;
        while i < s.len() {
            match s[i] {
                b'\\' => i += 2,
                b if Some(b) == close => {
                    o.push(seg, i + 1, Token::String);
                    return Some(i + 1);
                }
                b'$' => {
                    let end = if s.get(i + 1) == Some(&b'(') { Some(i + 2) } else { var_end(s, i, no_brace_from) };
                    match end {
                        Some(end) => {
                            o.push(seg, i, Token::String);
                            o.push(i, end, Token::Variable);
                            seg = end;
                            i = end;
                        }
                        None => i += 1,
                    }
                }
                _ => i += 1,
            }
        }
        o.push(seg, s.len(), Token::String);
        None
    }

    /// `<<` 后面（`from` 指着 `<<` 之后）：认出结束词就返回（结束词之后的位置，heredoc 的状态），认不出状态是 0。
    /// 结束词要字母或下划线开头（`EOF`、`'EOF'`、`"END"`、`\EOF`），`1 << 2` 这类不算。
    fn heredoc_start(s: &[u8], from: usize) -> (usize, u32) {
        let mut j = from;
        let mut flags = HEREDOC;
        if s.get(j) == Some(&b'-') {
            flags |= STRIP_TABS;
            j += 1;
        }
        j = skip_blank(s, j);
        let (word, after) = match s.get(j) {
            Some(&q @ (b'\'' | b'"')) => match quoted_end(s, j + 1, q, false) {
                Some(end) => {
                    flags |= LITERAL;
                    (&s[j + 1..end - 1], end)
                }
                None => return (j, 0),
            },
            Some(b'\\') => {
                flags |= LITERAL;
                let end = delimiter_end(s, j + 1);
                (&s[j + 1..end], end)
            }
            _ => {
                let end = delimiter_end(s, j);
                (&s[j..end], end)
            }
        };
        if word.first().is_some_and(|&b| b.is_ascii_alphabetic() || b == b'_') {
            (after, flags | (fingerprint(word) << HASH_SHIFT))
        } else {
            (j, 0)
        }
    }

    fn delimiter_end(s: &[u8], mut i: usize) -> usize {
        while i < s.len() && (s[i].is_ascii_alphanumeric() || matches!(s[i], b'_' | b'-' | b'.')) {
            i += 1;
        }
        i
    }

    /// heredoc 里的一行：是结束行就回到普通状态，否则整行是字符串（结束词没带引号时变量照样着色）。
    fn heredoc_line(st: u32, s: &[u8], o: &mut Out, no_brace_from: &mut usize) -> u32 {
        let mut start = 0;
        if st & STRIP_TABS != 0 {
            while start < s.len() && s[start] == b'\t' {
                start += 1;
            }
        }
        let rest = &s[start..];
        if !rest.is_empty() && fingerprint(rest) == (st >> HASH_SHIFT) & HASH_MASK {
            o.push(start, s.len(), Token::String);
            return 0;
        }
        if st & LITERAL != 0 {
            o.push(0, s.len(), Token::String);
        } else {
            interpolated(s, 0, 0, None, o, no_brace_from);
        }
        st
    }

    // ---- Dockerfile：指令是关键字，参数照 shell 的规则（RUN 的参数是命令）。

    /// 上一行以反斜杠结尾（Docker 允许反斜杠后面还有空白），这一行接着上一条指令。
    const DOCKER_CONTINUED: u32 = 1 << 28;
    /// 这条指令的参数是命令（RUN / CMD / ENTRYPOINT / SHELL）。
    const DOCKER_COMMAND: u32 = 1 << 29;
    /// 这条指令的参数是 NAME=value（ENV / ARG / LABEL）。
    const DOCKER_DECL: u32 = 1 << 30;
    const DOCKER_CLASS: u32 = DOCKER_COMMAND | DOCKER_DECL;

    fn class_ctx(class: u32) -> Ctx {
        if class & DOCKER_COMMAND != 0 {
            Ctx::Command
        } else if class & DOCKER_DECL != 0 {
            Ctx::Decl
        } else {
            Ctx::Args
        }
    }

    /// 指令（已转小写）的参数是哪一类；不是指令返回 None。
    fn instruction(word: &str) -> Option<u32> {
        Some(match word {
            "run" | "cmd" | "entrypoint" | "shell" => DOCKER_COMMAND,
            "env" | "arg" | "label" => DOCKER_DECL,
            "from" | "maintainer" | "expose" | "add" | "copy" | "volume" | "user" | "workdir" | "onbuild"
            | "stopsignal" | "healthcheck" => 0,
            _ => return None,
        })
    }

    pub(super) fn lex_dockerfile(state: LineState, line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let st = state.0;
        let shell = st & SHELL_BITS & !(CONTINUED | COMMAND_NEXT);
        let class = st & DOCKER_CLASS;
        // Docker 认反斜杠后面还有空白的续行：交给 shell 的那段去掉这些空白，它才看得出续行
        let trimmed = line.trim_end_matches([' ', '\t']);
        let line = if trimmed.ends_with('\\') { trimmed } else { line };
        // heredoc 正文、没收尾的引号：整行交给 shell 接着扫
        if shell & MODE != 0 {
            let next = scan(shell, line, 0, Ctx::Args, o);
            return LineState(finish(next, line, class));
        }
        let i = skip_blank(s, 0);
        // 空行、注释行不打断续行（Docker 也是先去掉它们再拼行）
        if i == s.len() {
            return state;
        }
        if s[i] == b'#' {
            o.push(i, s.len(), Token::Comment);
            return state;
        }
        if st & DOCKER_CONTINUED != 0 {
            // 接着上一行：在 `&&` 这类后面断开的开头是命令，否则是参数；ENV 这类接着是 NAME=value
            let ctx = if class & DOCKER_DECL != 0 {
                Ctx::Decl
            } else if st & COMMAND_NEXT != 0 {
                Ctx::Command
            } else {
                Ctx::Args
            };
            let next = scan(0, line, i, ctx, o);
            return LineState(finish(next, line, class));
        }
        LineState(instruction_line(line, i, o))
    }

    /// 一条指令开头的这一行。ONBUILD、HEALTHCHECK 后面还是指令（`ONBUILD RUN …`、`HEALTHCHECK CMD …`），接着认。
    fn instruction_line(line: &str, mut i: usize, o: &mut Out) -> u32 {
        let s = line.as_bytes();
        loop {
            let end = word_end(s, i);
            let mut buf = [0u8; 16];
            let word = lower(&line[i..end], &mut buf);
            let Some(class) = instruction(word) else {
                let next = scan(0, line, i, Ctx::Args, o);
                return finish(next, line, 0);
            };
            o.push(i, end, Token::Keyword);
            match word {
                "onbuild" => i = skip_blank(s, end),
                "healthcheck" => i = skip_blank(s, flags(s, end, o)),
                "from" => {
                    from_args(s, flags(s, end, o), o);
                    return finish(0, line, 0);
                }
                _ => {
                    let next = scan(0, line, flags(s, end, o), class_ctx(class), o);
                    return finish(next, line, class);
                }
            }
        }
    }

    /// 指令后面的 `--from=builder`、`--chown=app:app`：选项名是名字，值里的变量着色。返回选项之后的位置。
    fn flags(s: &[u8], mut i: usize, o: &mut Out) -> usize {
        loop {
            let k = skip_blank(s, i);
            if !s[k..].starts_with(b"--") {
                return i;
            }
            let end = (k..s.len()).find(|&p| is_blank(s[p])).unwrap_or(s.len());
            let name_end = (k..end).find(|&p| s[p] == b'=').unwrap_or(end);
            o.push(k, name_end, Token::Name);
            word_vars(s, name_end, end, o);
            i = end;
        }
    }

    /// FROM 的参数：镜像名里的变量，`AS` 是关键字。
    fn from_args(s: &[u8], mut i: usize, o: &mut Out) {
        while i < s.len() {
            let k = skip_blank(s, i);
            let end = (k..s.len()).find(|&p| is_blank(s[p])).unwrap_or(s.len());
            if s[k..end].eq_ignore_ascii_case(b"as") {
                o.push(k, end, Token::Keyword);
            } else {
                word_vars(s, k, end, o);
            }
            i = end;
        }
    }

    fn word_vars(s: &[u8], mut i: usize, end: usize, o: &mut Out) {
        let mut no_brace_from = end;
        while i < end {
            if s[i] == b'$'
                && let Some(var) = var_end(&s[..end], i, &mut no_brace_from)
            {
                o.push(i, var, Token::Variable);
                i = var;
            } else {
                i += 1;
            }
        }
    }

    /// 一行扫完：还在引号或 heredoc 里就带着指令类别；否则看行尾的反斜杠定续行。
    fn finish(shell: u32, line: &str, class: u32) -> u32 {
        let command_next = shell & COMMAND_NEXT;
        let shell = shell & !(CONTINUED | COMMAND_NEXT);
        if shell & MODE != 0 {
            return shell | class;
        }
        if line.trim_end_matches([' ', '\t']).ends_with('\\') {
            shell | class | DOCKER_CONTINUED | command_next
        } else {
            shell
        }
    }
}

mod yaml {
    use super::*;

    /// 块标量（`|`、`>`）的正文。附带的数是父节点的缩进 + 1：缩进不小于它的行都是正文。
    const BLOCK: u32 = 1;

    pub(super) fn lex(state: LineState, line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let n = s.len();
        let indent = skip_blank(s, 0);
        if state.mode() == BLOCK {
            // 空行留在块里
            if indent == n {
                return state;
            }
            if indent >= state.data() as usize && !(indent == 0 && is_doc_marker(s)) {
                o.push(indent, n, Token::String);
                return state;
            }
        }
        if indent == 0 && is_doc_marker(s) {
            o.push(0, 3, Token::Keyword);
            return value(s, 3, 0, o);
        }
        // %YAML、%TAG 指令
        if indent == 0 && s.first() == Some(&b'%') {
            let end = (0..n).find(|&p| is_blank(s[p])).unwrap_or(n);
            o.push(0, end, Token::Keyword);
            return LineState::NORMAL;
        }
        if indent == n {
            return LineState::NORMAL;
        }
        if s[indent] == b'#' {
            o.push(indent, n, Token::Comment);
            return LineState::NORMAL;
        }
        let mut i = indent;
        // 块标量的父节点：键的列，`- |` 是短横线的列
        let mut parent = indent;
        while i < n && s[i] == b'-' && (i + 1 == n || is_blank(s[i + 1])) {
            parent = i;
            i = skip_blank(s, i + 1);
        }
        if let Some((key_end, colon)) = key(s, i) {
            o.push(i, key_end, Token::Name);
            parent = i;
            i = colon + 1;
        }
        value(s, i, parent + 1, o)
    }

    /// 行首的 `---` / `...`（后面是空白或行尾）。
    fn is_doc_marker(s: &[u8]) -> bool {
        (s.starts_with(b"---") || s.starts_with(b"...")) && (s.len() == 3 || is_blank(s[3]))
    }

    /// 映射的键：引号里的或平的标量，后面跟冒号再跟空白或行尾。返回（键的结尾，冒号的位置）。
    fn key(s: &[u8], i: usize) -> Option<(usize, usize)> {
        let n = s.len();
        match *s.get(i)? {
            q @ (b'"' | b'\'') => {
                let end = quoted_end(s, i + 1, q, q == b'"')?;
                let colon = skip_blank(s, end);
                (colon < n && s[colon] == b':' && (colon + 1 == n || is_blank(s[colon + 1]))).then_some((end, colon))
            }
            // 这些开头的是值（流式集合、锚点、别名、标签、块标量…），不是平的键
            b'[' | b'{' | b'&' | b'*' | b'!' | b'|' | b'>' | b'%' | b'@' | b'`' | b'#' | b',' | b'?' => None,
            _ => {
                let mut j = i;
                while j < n {
                    match s[j] {
                        b':' if j + 1 == n || is_blank(s[j + 1]) => {
                            let mut end = j;
                            while end > i && is_blank(s[end - 1]) {
                                end -= 1;
                            }
                            return (end > i).then_some((end, j));
                        }
                        b'#' if is_blank(s[j - 1]) => return None,
                        _ => j += 1,
                    }
                }
                None
            }
        }
    }

    /// 键后面、`- ` 后面的值。块标量返回它的状态（父节点缩进 + 1 是 `parent1`）。
    fn value(s: &[u8], mut i: usize, parent1: usize, o: &mut Out) -> LineState {
        let n = s.len();
        loop {
            i = skip_blank(s, i);
            if i >= n {
                return LineState::NORMAL;
            }
            match s[i] {
                b'#' if i == 0 || is_blank(s[i - 1]) => {
                    o.push(i, n, Token::Comment);
                    return LineState::NORMAL;
                }
                // 锚点、别名，标签
                b'&' | b'*' | b'!' => {
                    let end = (i..n).find(|&p| is_blank(s[p])).unwrap_or(n);
                    o.push(i, end, if s[i] == b'!' { Token::Keyword } else { Token::Variable });
                    i = end;
                }
                q @ (b'"' | b'\'') => {
                    let end = quoted_end(s, i + 1, q, q == b'"').unwrap_or(n);
                    o.push(i, end, Token::String);
                    i = end;
                }
                b'|' | b'>' => {
                    let mut j = i + 1;
                    while j < n && (matches!(s[j], b'-' | b'+') || s[j].is_ascii_digit()) {
                        j += 1;
                    }
                    let rest = skip_blank(s, j);
                    if rest == n || (s[rest] == b'#' && rest > j) {
                        o.push(rest, n, Token::Comment);
                        return LineState::new(BLOCK, parent1.min(0xFF_FFFF) as u32);
                    }
                    plain(s, i, o);
                    return LineState::NORMAL;
                }
                b'[' | b'{' => {
                    flow(s, i, o);
                    return LineState::NORMAL;
                }
                _ => {
                    plain(s, i, o);
                    return LineState::NORMAL;
                }
            }
        }
    }

    /// 平的标量值：到「空白 + #」或行尾；整个值是常量（布尔、null、数）才着色。
    fn plain(s: &[u8], i: usize, o: &mut Out) {
        let n = s.len();
        let comment = (i + 1..n).find(|&p| s[p] == b'#' && is_blank(s[p - 1])).unwrap_or(n);
        let mut end = comment;
        while end > i && is_blank(s[end - 1]) {
            end -= 1;
        }
        if is_constant(&s[i..end]) {
            o.push(i, end, Token::Constant);
        }
        o.push(comment, n, Token::Comment);
    }

    /// 一行里的流式集合（`[a, 1, "b"]`、`{k: v}`）：字符串、常量、锚点、标签，`{}` 里冒号前面的是键。
    fn flow(s: &[u8], mut i: usize, o: &mut Out) {
        let n = s.len();
        let stop = |b: u8| matches!(b, b',' | b'[' | b']' | b'{' | b'}');
        while i < n {
            match s[i] {
                b' ' | b'\t' | b',' | b'[' | b']' | b'{' | b'}' => i += 1,
                b'#' if is_blank(s[i - 1]) => {
                    o.push(i, n, Token::Comment);
                    return;
                }
                q @ (b'"' | b'\'') => {
                    let end = quoted_end(s, i + 1, q, q == b'"').unwrap_or(n);
                    o.push(i, end, Token::String);
                    i = end;
                }
                b'&' | b'*' | b'!' => {
                    let end = (i..n).find(|&p| is_blank(s[p]) || stop(s[p])).unwrap_or(n);
                    o.push(i, end, if s[i] == b'!' { Token::Keyword } else { Token::Variable });
                    i = end;
                }
                _ => {
                    let mut j = i;
                    while j < n
                        && !stop(s[j])
                        && !(s[j] == b':' && (j + 1 == n || is_blank(s[j + 1]) || stop(s[j + 1])))
                        && !(s[j] == b'#' && is_blank(s[j - 1]))
                    {
                        j += 1;
                    }
                    let mut end = j;
                    while end > i && is_blank(s[end - 1]) {
                        end -= 1;
                    }
                    if j < n && s[j] == b':' {
                        o.push(i, end, Token::Name);
                        j += 1;
                    } else if is_constant(&s[i..end]) {
                        o.push(i, end, Token::Constant);
                    }
                    i = j.max(i + 1);
                }
            }
        }
    }

    fn is_constant(v: &[u8]) -> bool {
        matches!(
            v,
            b"true" | b"True" | b"TRUE" | b"false" | b"False" | b"FALSE" | b"yes" | b"Yes" | b"YES" | b"no"
                | b"No" | b"NO" | b"on" | b"On" | b"ON" | b"off" | b"Off" | b"OFF" | b"null" | b"Null"
                | b"NULL" | b"~"
        ) || is_number(v)
    }

    /// YAML 的数：整数、小数、指数、0x / 0o、.inf / .nan（1.1 的下划线分隔也认）。`1.2.3`、`08:30` 不是。
    fn is_number(v: &[u8]) -> bool {
        if matches!(v, b".nan" | b".NaN" | b".NAN") {
            return true;
        }
        let v = match v.first() {
            Some(b'+' | b'-') => &v[1..],
            _ => v,
        };
        if matches!(v, b".inf" | b".Inf" | b".INF") {
            return true;
        }
        if let Some(hex) = v.strip_prefix(b"0x") {
            return !hex.is_empty() && hex.iter().all(|b| b.is_ascii_hexdigit() || *b == b'_');
        }
        if let Some(oct) = v.strip_prefix(b"0o") {
            return !oct.is_empty() && oct.iter().all(|b| matches!(b, b'0'..=b'7'));
        }
        let n = v.len();
        let mut i = 0;
        let mut digits = 0;
        while i < n && (v[i].is_ascii_digit() || v[i] == b'_') {
            digits += usize::from(v[i] != b'_');
            i += 1;
        }
        if i < n && v[i] == b'.' {
            i += 1;
            while i < n && (v[i].is_ascii_digit() || v[i] == b'_') {
                digits += usize::from(v[i] != b'_');
                i += 1;
            }
        }
        if digits == 0 {
            return false;
        }
        if i < n {
            match exponent(v, i, b'e') {
                Some(end) => i = end,
                None => return false,
            }
        }
        i == n
    }
}

/// 数字开头的一段：是数就着成常量，不是（`1abc`）就整段跳过。返回下一个位置。
fn number(s: &[u8], i: usize, suffixes: &[u8], hex_float: bool, o: &mut Out) -> usize {
    match number_end(s, i, suffixes, hex_float) {
        Some(end) => {
            o.push(i, end, Token::Constant);
            end
        }
        None => word_end(s, i + 1),
    }
}

/// `.5` 这样以小数点开头的数（前面是标识符或点的不算：`a.5`、Lua 的 `1..2`）。
fn starts_fraction(s: &[u8], i: usize) -> bool {
    s[i] == b'.' && s.get(i + 1).is_some_and(u8::is_ascii_digit) && (i == 0 || !(is_word(s[i - 1]) || s[i - 1] == b'.'))
}

/// `/* … */`：从 `from`（`/*` 的位置）着成注释；返回注释之后的位置，这行没收尾返回 None。
fn block_comment(s: &[u8], from: usize, o: &mut Out) -> Option<usize> {
    match find(s, from + 2, b"*/") {
        Some(p) => {
            o.push(from, p + 2, Token::Comment);
            Some(p + 2)
        }
        None => {
            o.push(from, s.len(), Token::Comment);
            None
        }
    }
}

/// 接着上一行没收尾的块注释：返回收尾之后的位置，还没收尾返回 None。
fn block_comment_rest(s: &[u8], o: &mut Out) -> Option<usize> {
    match find(s, 0, b"*/") {
        Some(p) => {
            o.push(0, p + 2, Token::Comment);
            Some(p + 2)
        }
        None => {
            o.push(0, s.len(), Token::Comment);
            None
        }
    }
}

mod json {
    use super::*;

    const BLOCK_COMMENT: u32 = 1;

    pub(super) fn lex(state: LineState, line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let n = s.len();
        let mut i = 0;
        if state.mode() == BLOCK_COMMENT {
            match block_comment_rest(s, o) {
                Some(end) => i = end,
                None => return state,
            }
        }
        while i < n {
            match s[i] {
                // 后面跟冒号的字符串是键（json5 也有单引号）
                q @ (b'"' | b'\'') => {
                    let end = quoted_end(s, i + 1, q, true).unwrap_or(n);
                    let after = skip_blank(s, end);
                    let token = if after < n && s[after] == b':' { Token::Name } else { Token::String };
                    o.push(i, end, token);
                    i = end;
                }
                b'/' if s.get(i + 1) == Some(&b'/') => {
                    o.push(i, n, Token::Comment);
                    break;
                }
                b'/' if s.get(i + 1) == Some(&b'*') => match block_comment(s, i, o) {
                    Some(end) => i = end,
                    None => return LineState::new(BLOCK_COMMENT, 0),
                },
                b'-' | b'+' if s.get(i + 1).is_some_and(|b| b.is_ascii_digit()) => {
                    match number_end(s, i + 1, b"", false) {
                        Some(end) => {
                            o.push(i, end, Token::Constant);
                            i = end;
                        }
                        None => i = word_end(s, i + 1),
                    }
                }
                b'0'..=b'9' => i = number(s, i, b"", false, o),
                b'.' if starts_fraction(s, i) => i = number(s, i, b"", false, o),
                b if is_word_start(b) || b == b'$' => {
                    let end = word_end(s, i + 1);
                    let word = &line[i..end];
                    if matches!(word, "true" | "false" | "null" | "Infinity" | "NaN") {
                        o.push(i, end, Token::Constant);
                    } else {
                        // json5 不带引号的键
                        let after = skip_blank(s, end);
                        if after < n && s[after] == b':' {
                            o.push(i, end, Token::Name);
                        }
                    }
                    i = end;
                }
                _ => i = next_char(s, i),
            }
        }
        LineState::NORMAL
    }
}

mod ini {
    use super::*;

    /// .ini / .conf / systemd 单元 / .env / sshd_config / crontab 这类「键 值」配置，没有跨行的东西。
    pub(super) fn lex(line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let n = s.len();
        let mut i = skip_blank(s, 0);
        if i == n {
            return LineState::NORMAL;
        }
        match s[i] {
            b'#' | b';' => {
                o.push(i, n, Token::Comment);
                return LineState::NORMAL;
            }
            b'[' => {
                section(s, i, o);
                return LineState::NORMAL;
            }
            _ => {}
        }
        // .env 里的 `export KEY=value`
        if s[i..].starts_with(b"export") && s.get(i + 6).is_some_and(|&b| is_blank(b)) {
            let k = skip_blank(s, i + 6);
            let end = (k..n).find(|&p| !(s[p].is_ascii_alphanumeric() || s[p] == b'_')).unwrap_or(n);
            if end > k && end < n && s[end] == b'=' {
                o.push(i, i + 6, Token::Keyword);
                i = k;
            }
        }
        let value_from = match separator(s, i) {
            Some((key_end, sep)) => {
                o.push(i, key_end, Token::Name);
                sep + 1
            }
            // 没有 = 和 :（sshd_config 的 `Port 22`）：第一个词是键；不是字母开头的（crontab 的 `*/5`、数字）不算
            None if s[i].is_ascii_alphabetic() || s[i] == b'_' => {
                let end = (i..n).find(|&p| is_blank(s[p])).unwrap_or(n);
                o.push(i, end, Token::Name);
                end
            }
            None => i,
        };
        value(s, value_from, o);
        LineState::NORMAL
    }

    /// `[section]`、`[section "sub"]`、`[[array]]`：整个括号是关键字，后面可以跟注释。
    fn section(s: &[u8], i: usize, o: &mut Out) {
        let n = s.len();
        let mut j = i + 1;
        while j < n {
            match s[j] {
                b'"' => j = quoted_end(s, j + 1, b'"', true).unwrap_or(n),
                b']' => {
                    let end = if s.get(j + 1) == Some(&b']') { j + 2 } else { j + 1 };
                    o.push(i, end, Token::Keyword);
                    let k = skip_blank(s, end);
                    if k < n && matches!(s[k], b'#' | b';') {
                        o.push(k, n, Token::Comment);
                    }
                    return;
                }
                _ => j += 1,
            }
        }
    }

    /// 找键和分隔符：`key = value`、`key=value`；`key: value` 只在冒号前面没有 = 、键里没有空白时算。
    /// 键里有空白的（samba 的 `log file = …`）只能是字母数字和 `_ - .`，不然像 `*/5 * * * * cmd a=1` 会整段当键。
    fn separator(s: &[u8], i: usize) -> Option<(usize, usize)> {
        let n = s.len();
        let mut colon = None;
        let mut j = i;
        while j < n && s[j] != b'=' {
            if s[j] == b':' && colon.is_none() {
                colon = Some(j);
            }
            j += 1;
        }
        let trim = |mut end: usize| {
            while end > i && is_blank(s[end - 1]) {
                end -= 1;
            }
            end
        };
        if let Some(c) = colon
            && c < j
        {
            let key_end = trim(c);
            let spaced = s[i..key_end].iter().any(|&b| is_blank(b));
            if key_end > i && !spaced && (c + 1 == n || is_blank(s[c + 1])) {
                return Some((key_end, c));
            }
        }
        if j == n {
            return None;
        }
        let key_end = trim(j);
        let key = &s[i..key_end];
        let ok = if key.iter().any(|&b| is_blank(b)) {
            key.iter().all(|&b| is_word(b) || matches!(b, b'-' | b'.' | b' ' | b'\t'))
        } else {
            key.iter().all(|&b| is_word(b) || matches!(b, b'-' | b'.' | b'[' | b']' | b'@' | b'/' | b':' | b'%' | b'+'))
        };
        (key_end > i && ok).then_some((key_end, j))
    }

    /// 值：引号里的字符串、整个词是数或 true / yes / on / none 这类、`$VAR` / `${VAR}`、systemd 的 `%i`，空白后面的 # 是注释。
    fn value(s: &[u8], mut i: usize, o: &mut Out) {
        let n = s.len();
        let mut word_start = true;
        while i < n {
            let b = s[i];
            match b {
                b' ' | b'\t' | b',' => {
                    i += 1;
                    word_start = true;
                    continue;
                }
                b'#' if i > 0 && is_blank(s[i - 1]) => {
                    o.push(i, n, Token::Comment);
                    return;
                }
                // 引号只在词首或 = : 后面才算（`format:'%h'`），`don't` 里的不算
                b'"' | b'\'' if word_start || matches!(s[i - 1], b'=' | b':') => {
                    let end = quoted_end(s, i + 1, b, b == b'"').unwrap_or(n);
                    o.push(i, end, Token::String);
                    i = end;
                }
                b'$' => match simple_var_end(s, i, n) {
                    Some(end) => {
                        o.push(i, end, Token::Variable);
                        i = end;
                    }
                    None => i += 1,
                },
                b'%' => match s.get(i + 1) {
                    Some(c) if c.is_ascii_alphabetic() => {
                        o.push(i, i + 2, Token::Variable);
                        i += 2;
                    }
                    Some(b'%') => i += 2,
                    _ => i += 1,
                },
                _ => {
                    let end = (i + 1..n)
                        .find(|&p| matches!(s[p], b' ' | b'\t' | b',' | b'$' | b'%' | b'"' | b'\''))
                        .unwrap_or(n);
                    let whole = word_start && (end == n || matches!(s[end], b' ' | b'\t' | b','));
                    if whole && is_constant(&s[i..end]) {
                        o.push(i, end, Token::Constant);
                    }
                    i = end;
                }
            }
            word_start = false;
        }
    }

    fn is_constant(word: &[u8]) -> bool {
        let unsigned = word.strip_prefix(b"-").unwrap_or(word);
        if is_number_with_unit(unsigned) {
            return true;
        }
        let mut buf = [0u8; 16];
        let lowered = std::str::from_utf8(word).map(|w| lower(w, &mut buf)).unwrap_or("");
        matches!(lowered, "true" | "false" | "yes" | "no" | "on" | "off" | "none" | "null")
    }
}

mod toml {
    use super::*;

    const BASIC: u32 = 1;
    const LITERAL: u32 = 2;

    pub(super) fn lex(state: LineState, line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let n = s.len();
        if matches!(state.mode(), BASIC | LITERAL) {
            let basic = state.mode() == BASIC;
            return match triple_end(s, 0, if basic { b'"' } else { b'\'' }, basic) {
                Some(end) => {
                    o.push(0, end, Token::String);
                    values(s, end, o)
                }
                None => {
                    o.push(0, n, Token::String);
                    state
                }
            };
        }
        let mut i = skip_blank(s, 0);
        if i == n {
            return LineState::NORMAL;
        }
        if s[i] == b'#' {
            o.push(i, n, Token::Comment);
            return LineState::NORMAL;
        }
        // [table] / [[array]]：里面得是键、后面只能跟注释，多行数组里的 `[1, 2],` 不算
        if s[i] == b'[' {
            let inner = if s.get(i + 1) == Some(&b'[') { i + 2 } else { i + 1 };
            if let Some((_, after)) = dotted_key(s, skip_blank(s, inner))
                && s.get(after) == Some(&b']')
            {
                let mut end = after + 1;
                if inner == i + 2 && s.get(end) == Some(&b']') {
                    end += 1;
                }
                let k = skip_blank(s, end);
                if k == n || s[k] == b'#' {
                    o.push(i, end, Token::Keyword);
                    o.push(k, n, Token::Comment);
                    return LineState::NORMAL;
                }
            }
        }
        if let Some((key_end, after)) = dotted_key(s, i)
            && s.get(after) == Some(&b'=')
        {
            o.push(i, key_end, Token::Name);
            i = after + 1;
        }
        values(s, i, o)
    }

    /// 键：`a.b."c d"`，每段是裸键或引号里的。返回（键的结尾，键后面第一个不是空白的位置）。
    fn dotted_key(s: &[u8], mut i: usize) -> Option<(usize, usize)> {
        loop {
            let end = match *s.get(i)? {
                q @ (b'"' | b'\'') => quoted_end(s, i + 1, q, q == b'"')?,
                _ => {
                    let end = (i..s.len())
                        .find(|&p| !(s[p].is_ascii_alphanumeric() || matches!(s[p], b'_' | b'-')))
                        .unwrap_or(s.len());
                    if end == i {
                        return None;
                    }
                    end
                }
            };
            let after = skip_blank(s, end);
            if s.get(after) == Some(&b'.') {
                i = skip_blank(s, after + 1);
            } else {
                return Some((end, after));
            }
        }
    }

    /// `"""` / `'''` 的收尾（basic 的反斜杠转义）。收尾的三个引号前面最多还能多两个引号，算在内容里。
    fn triple_end(s: &[u8], from: usize, q: u8, escapes: bool) -> Option<usize> {
        let n = s.len();
        let mut i = from;
        while i < n {
            if escapes && s[i] == b'\\' {
                i += 2;
            } else if s[i..].starts_with(&[q, q, q]) {
                let mut end = i + 3;
                while end < n && end < i + 5 && s[end] == q {
                    end += 1;
                }
                return Some(end);
            } else {
                i += 1;
            }
        }
        None
    }

    /// 值：字符串、数、布尔、日期时间；行内表 `{ k = v }` 里的键也着色。
    fn values(s: &[u8], mut i: usize, o: &mut Out) -> LineState {
        let n = s.len();
        let mut depth = 0usize;
        let mut expect_key = false;
        while i < n {
            let b = s[i];
            if expect_key && !is_blank(b) {
                expect_key = false;
                if let Some((key_end, after)) = dotted_key(s, i)
                    && s.get(after) == Some(&b'=')
                {
                    o.push(i, key_end, Token::Name);
                    i = after + 1;
                    continue;
                }
            }
            match b {
                b' ' | b'\t' | b'[' | b']' => i += 1,
                b'{' => {
                    depth += 1;
                    expect_key = true;
                    i += 1;
                }
                b'}' => {
                    depth = depth.saturating_sub(1);
                    i += 1;
                }
                b',' => {
                    expect_key = depth > 0;
                    i += 1;
                }
                b'#' => {
                    o.push(i, n, Token::Comment);
                    break;
                }
                q @ (b'"' | b'\'') => {
                    if s[i..].starts_with(&[q, q, q]) {
                        match triple_end(s, i + 3, q, q == b'"') {
                            Some(end) => {
                                o.push(i, end, Token::String);
                                i = end;
                            }
                            None => {
                                o.push(i, n, Token::String);
                                return LineState::new(if q == b'"' { BASIC } else { LITERAL }, 0);
                            }
                        }
                    } else {
                        let end = quoted_end(s, i + 1, q, q == b'"').unwrap_or(n);
                        o.push(i, end, Token::String);
                        i = end;
                    }
                }
                _ => {
                    let end = (i + 1..n)
                        .find(|&p| matches!(s[p], b' ' | b'\t' | b',' | b']' | b'}' | b'[' | b'{' | b'#' | b'"' | b'\''))
                        .unwrap_or(n);
                    if is_constant(&s[i..end]) {
                        o.push(i, end, Token::Constant);
                    }
                    i = end;
                }
            }
        }
        LineState::NORMAL
    }

    /// 布尔、inf / nan、整数（0x / 0o / 0b、下划线）、小数、日期时间（`1979-05-27T07:32:00Z`、`07:32:00`）。
    fn is_constant(word: &[u8]) -> bool {
        if matches!(word, b"true" | b"false") {
            return true;
        }
        let unsigned = match word.first() {
            Some(b'+' | b'-') => &word[1..],
            _ => word,
        };
        if matches!(unsigned, b"inf" | b"nan") {
            return true;
        }
        if unsigned.first().is_some_and(u8::is_ascii_digit) {
            if number_end(unsigned, 0, b"", false) == Some(unsigned.len()) {
                return true;
            }
            // 日期时间只有数字和 - : . T Z +
            return word.len() == unsigned.len()
                && unsigned.iter().any(|b| matches!(b, b'-' | b':'))
                && unsigned.iter().all(|b| b.is_ascii_digit() || matches!(b, b'-' | b':' | b'.' | b'T' | b't' | b'Z' | b'z' | b'+'));
        }
        false
    }
}

/// 单行字符串（带反斜杠转义）的收尾。行尾是转义用的反斜杠（续行）时给 `continued` 这个状态，否则字符串到行尾为止。
fn line_string(s: &[u8], from: usize, q: u8, continued: u32) -> Result<usize, LineState> {
    let mut i = from;
    while i < s.len() {
        match s[i] {
            b'\\' => i += 2,
            b if b == q => return Ok(i + 1),
            _ => i += 1,
        }
    }
    // 反斜杠吃掉了行尾：i 停在行尾后面一格
    Err(if i > s.len() { LineState::new(continued, 0) } else { LineState::NORMAL })
}

mod python {
    use super::*;

    const TRIPLE_SINGLE: u32 = 1;
    const TRIPLE_DOUBLE: u32 = 2;
    const CONTINUED_SINGLE: u32 = 3;
    const CONTINUED_DOUBLE: u32 = 4;

    fn is_keyword(word: &str) -> bool {
        matches!(
            word,
            "and" | "as" | "assert" | "async" | "await" | "break" | "class" | "continue" | "def" | "del" | "elif"
                | "else" | "except" | "finally" | "for" | "from" | "global" | "if" | "import" | "in" | "is"
                | "lambda" | "nonlocal" | "not" | "or" | "pass" | "raise" | "return" | "try" | "while" | "with"
                | "yield"
        )
    }

    /// 字符串前缀：r b u f t 和 r 与 b / f / t 的组合，不分大小写。
    fn is_prefix(word: &str) -> bool {
        let mut buf = [0u8; 16];
        matches!(lower(word, &mut buf), "r" | "u" | "b" | "f" | "t" | "br" | "rb" | "fr" | "rf" | "tr" | "rt")
    }

    pub(super) fn lex(state: LineState, line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let n = s.len();
        let mut i = 0;
        let mode = state.mode();
        if (TRIPLE_SINGLE..=CONTINUED_DOUBLE).contains(&mode) {
            let q = if matches!(mode, TRIPLE_SINGLE | CONTINUED_SINGLE) { b'\'' } else { b'"' };
            match string_rest(s, 0, q, mode <= TRIPLE_DOUBLE) {
                Ok(end) => {
                    o.push(0, end, Token::String);
                    i = end;
                }
                Err(next) => {
                    o.push(0, n, Token::String);
                    return next;
                }
            }
        }
        // 语句开头（装饰器、match / case 只在这儿认）；接着上一行字符串的行没有
        let first = if i == 0 { skip_blank(s, 0) } else { usize::MAX };
        // match / case 是软关键字：先当关键字放上，这行代码不是以冒号结尾再撤掉（`match = re.match(…)`）
        let mut soft = None;
        let mut code_end = n;
        let mut want_name = false;
        // 这行结尾还在字符串里：下一行的状态
        let mut open_string = None;
        while i < n {
            let b = s[i];
            if is_blank(b) {
                i += 1;
                continue;
            }
            let name = std::mem::take(&mut want_name);
            match b {
                b'#' => {
                    o.push(i, n, Token::Comment);
                    code_end = i;
                    break;
                }
                b'@' if i == first => {
                    let mut end = word_end(s, i + 1);
                    while end > i + 1 && s.get(end) == Some(&b'.') && s.get(end + 1).is_some_and(|&c| is_word_start(c)) {
                        end = word_end(s, end + 1);
                    }
                    if end > i + 1 {
                        o.push(i, end, Token::Variable);
                    }
                    i = end.max(i + 1);
                }
                b'\'' | b'"' => match string(s, i, i, o) {
                    Ok(end) => i = end,
                    Err(next) => {
                        open_string = Some(next);
                        break;
                    }
                },
                b'0'..=b'9' => i = number(s, i, b"jJ", false, o),
                b'.' if starts_fraction(s, i) => i = number(s, i, b"jJ", false, o),
                b if is_word_start(b) => {
                    let end = word_end(s, i);
                    let word = &line[i..end];
                    if end < n && matches!(s[end], b'\'' | b'"') && is_prefix(word) {
                        match string(s, i, end, o) {
                            Ok(after) => i = after,
                            Err(next) => {
                                open_string = Some(next);
                                break;
                            }
                        }
                        continue;
                    }
                    if name {
                        o.push(i, end, Token::Name);
                    } else if matches!(word, "True" | "False" | "None") {
                        o.push(i, end, Token::Constant);
                    } else if is_keyword(word) {
                        o.push(i, end, Token::Keyword);
                        want_name = matches!(word, "def" | "class");
                    } else if matches!(word, "match" | "case") && i == first {
                        soft = Some(o.mark());
                        o.push(i, end, Token::Keyword);
                    }
                    i = end;
                }
                _ => i = next_char(s, i),
            }
        }
        if let Some(at) = soft {
            let mut end = code_end;
            while end > 0 && is_blank(s[end - 1]) {
                end -= 1;
            }
            if open_string.is_some() || end == 0 || s[end - 1] != b':' {
                o.retract(at);
            }
        }
        open_string.unwrap_or(LineState::NORMAL)
    }

    /// 字符串：`start` 是前缀的开头，`q` 是引号的位置。着色到收尾；这行没收尾时返回下一行的状态。
    fn string(s: &[u8], start: usize, q: usize, o: &mut Out) -> Result<usize, LineState> {
        let quote = s[q];
        let triple = s[q..].starts_with(&[quote; 3]);
        match string_rest(s, if triple { q + 3 } else { q + 1 }, quote, triple) {
            Ok(end) => {
                o.push(start, end, Token::String);
                Ok(end)
            }
            Err(next) => {
                o.push(start, s.len(), Token::String);
                Err(next)
            }
        }
    }

    /// 从 `from` 起找字符串的收尾（反斜杠转义，raw 字符串里反斜杠也挡住引号，所以一样）。
    /// 没收尾：三引号接着是字符串；单引号只有行尾的反斜杠续行才接着，否则到行尾为止。
    fn string_rest(s: &[u8], from: usize, q: u8, triple: bool) -> Result<usize, LineState> {
        if !triple {
            let continued = if q == b'\'' { CONTINUED_SINGLE } else { CONTINUED_DOUBLE };
            return line_string(s, from, q, continued);
        }
        let mut i = from;
        while i < s.len() {
            match s[i] {
                b'\\' => i += 2,
                b if b == q && s[i..].starts_with(&[q; 3]) => return Ok(i + 3),
                _ => i += 1,
            }
        }
        Err(LineState::new(if q == b'\'' { TRIPLE_SINGLE } else { TRIPLE_DOUBLE }, 0))
    }
}

mod js {
    use super::*;

    const BLOCK_COMMENT: u32 = 1;
    const TEMPLATE: u32 = 2;
    const CONTINUED_SINGLE: u32 = 3;
    const CONTINUED_DOUBLE: u32 = 4;

    fn is_reserved(word: &str) -> bool {
        matches!(
            word,
            "break" | "case" | "catch" | "class" | "const" | "continue" | "debugger" | "default" | "delete" | "do"
                | "else" | "enum" | "export" | "extends" | "finally" | "for" | "function" | "if" | "import" | "in"
                | "instanceof" | "let" | "new" | "return" | "super" | "switch" | "this" | "throw" | "try"
                | "typeof" | "var" | "void" | "while" | "with" | "yield" | "await"
        )
    }

    /// 只在某些位置才是关键字的词（`type`、`get`、`of`…）：常被拿来当变量名、属性名。
    fn is_contextual(word: &str) -> bool {
        matches!(
            word,
            "async" | "of" | "static" | "get" | "set" | "from" | "as" | "interface" | "type" | "implements"
                | "private" | "protected" | "public" | "readonly" | "declare" | "namespace" | "abstract"
        )
    }

    /// 这些词后面的 `/` 是正则的开头，不是除号。
    fn before_regex(word: &str) -> bool {
        matches!(
            word,
            "return" | "typeof" | "case" | "do" | "else" | "in" | "of" | "new" | "delete" | "void" | "throw"
                | "instanceof" | "yield" | "await"
        )
    }

    fn ident_end(s: &[u8], mut i: usize) -> usize {
        while i < s.len() && (is_word(s[i]) || s[i] == b'$') {
            i += 1;
        }
        i
    }

    pub(super) fn lex(state: LineState, line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let n = s.len();
        let mut i = 0;
        match state.mode() {
            BLOCK_COMMENT => match block_comment_rest(s, o) {
                Some(end) => i = end,
                None => return state,
            },
            TEMPLATE => match quoted_end(s, 0, b'`', true) {
                Some(end) => {
                    o.push(0, end, Token::String);
                    i = end;
                }
                None => {
                    o.push(0, n, Token::String);
                    return state;
                }
            },
            mode @ (CONTINUED_SINGLE | CONTINUED_DOUBLE) => {
                let q = if mode == CONTINUED_SINGLE { b'\'' } else { b'"' };
                match line_string(s, 0, q, mode) {
                    Ok(end) => {
                        o.push(0, end, Token::String);
                        i = end;
                    }
                    Err(next) => {
                        o.push(0, n, Token::String);
                        return next;
                    }
                }
            }
            _ => {}
        }
        // 上一个记号的最后一个字（0 = 行首）：判断 `/` 是除号还是正则、`.` 后面的属性名
        let mut prev = 0u8;
        let mut prev_before_regex = false;
        let mut want_name = false;
        // 这行有过一次没收尾的「正则」：后面的 / 都当除号，免得每个 / 都往行尾扫一遍
        let mut regex_failed = false;
        while i < n {
            let b = s[i];
            if is_blank(b) {
                i += 1;
                continue;
            }
            let name = std::mem::take(&mut want_name);
            let mut regex_next = false;
            match b {
                b'/' if s.get(i + 1) == Some(&b'/') => {
                    o.push(i, n, Token::Comment);
                    break;
                }
                b'/' if s.get(i + 1) == Some(&b'*') => {
                    match block_comment(s, i, o) {
                        Some(end) => i = end,
                        None => return LineState::new(BLOCK_COMMENT, 0),
                    }
                    // 注释不算记号
                    want_name = name;
                    continue;
                }
                b'/' if !regex_failed && (prev_before_regex || regex_may_follow(prev)) => match regex_end(s, i + 1) {
                    Some(end) => {
                        o.push(i, end, Token::String);
                        i = end;
                    }
                    None => {
                        regex_failed = true;
                        i += 1;
                    }
                },
                b'#' if i == 0 && s.get(1) == Some(&b'!') => {
                    o.push(0, n, Token::Comment);
                    break;
                }
                q @ (b'\'' | b'"') => {
                    let continued = if q == b'\'' { CONTINUED_SINGLE } else { CONTINUED_DOUBLE };
                    match line_string(s, i + 1, q, continued) {
                        Ok(end) => {
                            o.push(i, end, Token::String);
                            i = end;
                        }
                        Err(next) => {
                            o.push(i, n, Token::String);
                            return next;
                        }
                    }
                }
                // 模板字符串：`${…}` 里的也当字符串
                b'`' => match quoted_end(s, i + 1, b'`', true) {
                    Some(end) => {
                        o.push(i, end, Token::String);
                        i = end;
                    }
                    None => {
                        o.push(i, n, Token::String);
                        return LineState::new(TEMPLATE, 0);
                    }
                },
                b'0'..=b'9' => i = number(s, i, b"n", false, o),
                b'.' if starts_fraction(s, i) => i = number(s, i, b"n", false, o),
                b if is_word_start(b) || b == b'$' => {
                    let end = ident_end(s, i);
                    let word = &line[i..end];
                    // `obj.default`、`promise.catch` 是属性
                    if prev == b'.' {
                    } else if name {
                        o.push(i, end, Token::Name);
                    } else if matches!(word, "true" | "false" | "null" | "undefined" | "NaN" | "Infinity") {
                        o.push(i, end, Token::Constant);
                    } else if is_reserved(word) || (is_contextual(word) && contextual_here(word, s, end)) {
                        o.push(i, end, Token::Keyword);
                        want_name = matches!(word, "function" | "class");
                        regex_next = before_regex(word);
                    }
                    i = end;
                }
                // `function*`
                b'*' if name => {
                    want_name = true;
                    i += 1;
                }
                _ => i = next_char(s, i),
            }
            prev = s[i - 1];
            prev_before_regex = regex_next;
        }
        LineState::NORMAL
    }

    /// 这些字后面（和行首）的 `/` 是正则的开头；标识符、`)`、`]` 后面的是除号。
    fn regex_may_follow(prev: u8) -> bool {
        matches!(
            prev,
            0 | b'(' | b',' | b'=' | b':' | b'[' | b'!' | b'&' | b'|' | b'?' | b'{' | b'}' | b';' | b'+' | b'-' | b'*'
                | b'%' | b'<' | b'>' | b'~' | b'^'
        )
    }

    /// 这个词后面像是跟着它管的东西（名字、字符串、`{`、`*`…）才算关键字：`type: 1`、`x.get` 不算。
    /// 跟着括号的多半是调用或方法名（RxJS 的 `of(…)`、`static of(x)`），只有 `async (x) =>` 算；
    /// `[` 要隔着空白（`static [Symbol.iterator]`，`type[0]` 是下标）。
    fn contextual_here(word: &str, s: &[u8], end: usize) -> bool {
        let next = skip_blank(s, end);
        let Some(&b) = s.get(next) else { return false };
        match b {
            b'(' => word == "async",
            b'[' => next > end,
            b'$' | b'{' | b'*' | b'\'' | b'"' | b'`' | b'#' | b'@' => true,
            b => is_word_start(b),
        }
    }

    /// 正则字面量（`from` 在开头的 `/` 后面）：到收尾的 `/` 和标志为止，`[…]` 里的 `/` 不算。这行没收尾就不是正则。
    fn regex_end(s: &[u8], from: usize) -> Option<usize> {
        let mut i = from;
        let mut class = false;
        while i < s.len() {
            match s[i] {
                b'\\' => i += 2,
                b'[' => {
                    class = true;
                    i += 1;
                }
                b']' => {
                    class = false;
                    i += 1;
                }
                b'/' if !class => {
                    return (i > from).then(|| word_end(s, i + 1));
                }
                _ => i += 1,
            }
        }
        None
    }
}

/// heredoc 结束词的指纹（FNV-1a 折成 20 位）：状态里放不下结束词本身，撞上的机会是百万分之一。
fn fingerprint(word: &[u8]) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for &b in word {
        h = (h ^ u32::from(b)).wrapping_mul(0x0100_0193);
    }
    (h ^ (h >> 20)) & 0xF_FFFF
}

mod php {
    use super::*;

    /// 默认（0）是 PHP 标签外面：不带 `<?php` 开头的文件先当 HTML，不着色。
    const CODE: u32 = 1;
    const BLOCK_COMMENT: u32 = 2;
    const SINGLE: u32 = 3;
    const DOUBLE: u32 = 4;
    const BACKTICK: u32 = 5;
    /// heredoc / nowdoc 正文，附带结束词的指纹。
    const HEREDOC: u32 = 6;
    const NOWDOC: u32 = 7;

    fn is_keyword(word: &str) -> bool {
        matches!(
            word,
            "abstract" | "and" | "array" | "as" | "break" | "callable" | "case" | "catch" | "class" | "clone"
                | "const" | "continue" | "declare" | "default" | "do" | "echo" | "else" | "elseif" | "empty"
                | "enddeclare" | "endfor" | "endforeach" | "endif" | "endswitch" | "endwhile" | "enum"
                | "extends" | "final" | "finally" | "fn" | "for" | "foreach" | "function" | "global" | "goto"
                | "if" | "implements" | "include" | "include_once" | "instanceof" | "insteadof" | "interface"
                | "isset" | "list" | "match" | "namespace" | "new" | "or" | "print" | "private" | "protected"
                | "public" | "readonly" | "require" | "require_once" | "return" | "static" | "switch" | "throw"
                | "trait" | "try" | "unset" | "use" | "var" | "while" | "xor" | "yield"
        )
    }

    pub(super) fn lex(state: LineState, line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let n = s.len();
        let mut i = 0;
        let mut mode = state.mode();
        match mode {
            BLOCK_COMMENT => match block_comment_rest(s, o) {
                Some(end) => {
                    i = end;
                    mode = CODE;
                }
                None => return state,
            },
            SINGLE | BACKTICK => match quoted_end(s, 0, if mode == SINGLE { b'\'' } else { b'`' }, true) {
                Some(end) => {
                    o.push(0, end, Token::String);
                    i = end;
                    mode = CODE;
                }
                None => {
                    o.push(0, n, Token::String);
                    return state;
                }
            },
            DOUBLE => match interpolated(s, 0, 0, Some(b'"'), o) {
                Some(end) => {
                    i = end;
                    mode = CODE;
                }
                None => return state,
            },
            HEREDOC | NOWDOC => {
                // 结束行：（可以缩进的）结束词，后面不能紧跟标识符
                let k = skip_blank(s, 0);
                let end = word_end(s, k);
                if end > k && fingerprint(&s[k..end]) == state.data() {
                    o.push(k, end, Token::String);
                    i = end;
                    mode = CODE;
                } else {
                    if mode == NOWDOC {
                        o.push(0, n, Token::String);
                    } else {
                        interpolated(s, 0, 0, None, o);
                    }
                    return state;
                }
            }
            _ => {}
        }
        // 这行开了 heredoc：下一行起是正文
        let mut heredoc = None;
        let mut want_name = false;
        // 上一个记号是 -> / ::：后面的词是属性、方法（`$q->list`、`Foo::class`）
        let mut member = false;
        while i < n {
            if mode != CODE {
                // PHP 标签外面：找 <?php / <?=
                let Some(p) = find(s, i, b"<?") else { break };
                let end = if s.len() >= p + 5 && s[p + 2..p + 5].eq_ignore_ascii_case(b"php") {
                    p + 5
                } else if s.get(p + 2) == Some(&b'=') {
                    p + 3
                } else {
                    i = p + 2;
                    continue;
                };
                o.push(p, end, Token::Keyword);
                i = end;
                mode = CODE;
                continue;
            }
            let b = s[i];
            if is_blank(b) {
                i += 1;
                continue;
            }
            let name = std::mem::take(&mut want_name);
            let after_member = std::mem::take(&mut member);
            match b {
                b'?' if s.get(i + 1) == Some(&b'>') => {
                    o.push(i, i + 2, Token::Keyword);
                    i += 2;
                    mode = 0;
                }
                // #[Attribute]
                b'#' if s.get(i + 1) == Some(&b'[') => i += 2,
                b'#' => i = line_comment(s, i, o),
                b'/' if s.get(i + 1) == Some(&b'/') => i = line_comment(s, i, o),
                b'/' if s.get(i + 1) == Some(&b'*') => match block_comment(s, i, o) {
                    Some(end) => i = end,
                    None => return LineState::new(BLOCK_COMMENT, 0),
                },
                q @ (b'\'' | b'`') => match quoted_end(s, i + 1, q, true) {
                    Some(end) => {
                        o.push(i, end, Token::String);
                        i = end;
                    }
                    None => {
                        o.push(i, n, Token::String);
                        return LineState::new(if q == b'\'' { SINGLE } else { BACKTICK }, 0);
                    }
                },
                b'"' => match interpolated(s, i + 1, i, Some(b'"'), o) {
                    Some(end) => i = end,
                    None => return LineState::new(DOUBLE, 0),
                },
                b'<' if s[i..].starts_with(b"<<<") => {
                    let (end, found) = heredoc_start(s, i + 3);
                    heredoc = heredoc.or(found);
                    i = end;
                }
                b'$' => {
                    let mut end = i + 1;
                    while end < n && s[end] == b'$' {
                        end += 1;
                    }
                    if end < n && is_word_start(s[end]) {
                        end = word_end(s, end);
                        o.push(i, end, Token::Variable);
                    }
                    // 后面不是名字：这一串 $ 里哪个开头都不是变量，整串跳过（逐个重扫会变成平方）
                    i = end;
                }
                b'-' if s.get(i + 1) == Some(&b'>') => {
                    member = true;
                    i += 2;
                }
                b':' if s.get(i + 1) == Some(&b':') => {
                    member = true;
                    i += 2;
                }
                b'0'..=b'9' => i = number(s, i, b"", false, o),
                b'.' if starts_fraction(s, i) => i = number(s, i, b"", false, o),
                b if is_word_start(b) => {
                    let end = word_end(s, i);
                    let mut buf = [0u8; 16];
                    let word = lower(&line[i..end], &mut buf);
                    if after_member {
                    } else if name {
                        o.push(i, end, Token::Name);
                    } else if matches!(word, "true" | "false" | "null") {
                        o.push(i, end, Token::Constant);
                    } else if is_keyword(word) {
                        o.push(i, end, Token::Keyword);
                        want_name = matches!(word, "function" | "class" | "interface" | "trait" | "enum");
                    }
                    i = end;
                }
                // `function &getRef()`
                b'&' if name => {
                    want_name = true;
                    i += 1;
                }
                _ => i = next_char(s, i),
            }
        }
        match heredoc {
            Some((heredoc_mode, print)) if mode == CODE => LineState::new(heredoc_mode, print),
            _ => LineState::new(mode, 0),
        }
    }

    /// `//`、`#` 注释到行尾，或者到 `?>`（PHP 的单行注释在那儿结束）。返回注释之后的位置。
    fn line_comment(s: &[u8], i: usize, o: &mut Out) -> usize {
        let end = find(s, i, b"?>").unwrap_or(s.len());
        o.push(i, end, Token::Comment);
        end
    }

    /// `<<<` 后面（`from` 指着 `<<<` 之后）：`ID`、`"ID"` 是 heredoc，`'ID'` 是 nowdoc。返回（结束词之后的位置，状态）。
    fn heredoc_start(s: &[u8], from: usize) -> (usize, Option<(u32, u32)>) {
        let mut j = skip_blank(s, from);
        let quote = match s.get(j) {
            Some(&q @ (b'\'' | b'"')) => {
                j += 1;
                Some(q)
            }
            _ => None,
        };
        if !s.get(j).is_some_and(|&b| b.is_ascii_alphabetic() || b == b'_') {
            return (j, None);
        }
        let end = word_end(s, j);
        let mut after = end;
        if let Some(q) = quote {
            if s.get(end) != Some(&q) {
                return (end, None);
            }
            after += 1;
        }
        let mode = if quote == Some(b'\'') { NOWDOC } else { HEREDOC };
        (after, Some((mode, fingerprint(&s[j..end]))))
    }

    /// 双引号字符串（`close` 是收尾的引号）或 heredoc 正文（`close` 为 None）：`$name`、`${name}` 单独着色。
    /// 返回收尾引号之后的位置，这行没收尾返回 None。
    fn interpolated(s: &[u8], from: usize, mut seg: usize, close: Option<u8>, o: &mut Out) -> Option<usize> {
        let mut i = from;
        while i < s.len() {
            match s[i] {
                b'\\' => i += 2,
                b if Some(b) == close => {
                    o.push(seg, i + 1, Token::String);
                    return Some(i + 1);
                }
                b'$' => {
                    let end = match s.get(i + 1) {
                        Some(&c) if is_word_start(c) => Some(word_end(s, i + 1)),
                        Some(b'{') => simple_var_end(s, i, s.len()),
                        _ => None,
                    };
                    match end {
                        Some(end) => {
                            o.push(seg, i, Token::String);
                            o.push(i, end, Token::Variable);
                            seg = end;
                            i = end;
                        }
                        None => i += 1,
                    }
                }
                _ => i += 1,
            }
        }
        o.push(seg, s.len(), Token::String);
        None
    }
}

mod sql {
    use super::*;

    const BLOCK_COMMENT: u32 = 1;
    const STRING: u32 = 2;

    fn is_keyword(word: &str) -> bool {
        matches!(
            word,
            "select" | "from" | "where" | "and" | "or" | "not" | "insert" | "into" | "values" | "update" | "set"
                | "delete" | "create" | "alter" | "drop" | "table" | "index" | "view" | "database" | "schema"
                | "if" | "exists" | "primary" | "key" | "foreign" | "references" | "unique" | "default"
                | "join" | "left" | "right" | "inner" | "outer" | "full" | "cross" | "on" | "as" | "group"
                | "by" | "order" | "having" | "limit" | "offset" | "union" | "all" | "distinct" | "case"
                | "when" | "then" | "else" | "end" | "begin" | "commit" | "rollback" | "transaction" | "grant"
                | "revoke" | "to" | "with" | "returning" | "like" | "ilike" | "in" | "between" | "is" | "asc"
                | "desc" | "auto_increment" | "constraint" | "check" | "engine" | "charset" | "collate" | "use"
                | "show" | "describe" | "explain" | "truncate" | "replace" | "procedure" | "function"
                | "trigger" | "return" | "declare"
        )
    }

    pub(super) fn lex(state: LineState, line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let n = s.len();
        let mut i = 0;
        match state.mode() {
            BLOCK_COMMENT => match block_comment_rest(s, o) {
                Some(end) => i = end,
                None => return state,
            },
            STRING => match string_end(s, 0) {
                Some(end) => {
                    o.push(0, end, Token::String);
                    i = end;
                }
                None => {
                    o.push(0, n, Token::String);
                    return state;
                }
            },
            _ => {}
        }
        while i < n {
            match s[i] {
                b' ' | b'\t' => i += 1,
                b'-' if s.get(i + 1) == Some(&b'-') => {
                    o.push(i, n, Token::Comment);
                    break;
                }
                // MySQL 的 # 注释；PostgreSQL 的 #> #- ## 是运算符
                b'#' if !matches!(s.get(i + 1), Some(b'>' | b'-' | b'#')) => {
                    o.push(i, n, Token::Comment);
                    break;
                }
                b'/' if s.get(i + 1) == Some(&b'*') => match block_comment(s, i, o) {
                    Some(end) => i = end,
                    None => return LineState::new(BLOCK_COMMENT, 0),
                },
                b'\'' => match string_end(s, i + 1) {
                    Some(end) => {
                        o.push(i, end, Token::String);
                        i = end;
                    }
                    None => {
                        o.push(i, n, Token::String);
                        return LineState::new(STRING, 0);
                    }
                },
                // 引起来的标识符
                q @ (b'"' | b'`') => {
                    let end = quoted_end(s, i + 1, q, false).unwrap_or(n);
                    o.push(i, end, Token::Name);
                    i = end;
                }
                // @var、@@session.var
                b'@' => {
                    let at = if s.get(i + 1) == Some(&b'@') { i + 2 } else { i + 1 };
                    let end = word_end(s, at);
                    if end > at {
                        o.push(i, end, Token::Variable);
                        i = end;
                    } else {
                        i += 1;
                    }
                }
                b'0'..=b'9' => i = number(s, i, b"", false, o),
                b'.' if starts_fraction(s, i) => i = number(s, i, b"", false, o),
                b if is_word_start(b) => {
                    let end = word_end(s, i);
                    // N'…'、E'…'、X'…'、B'…'
                    if end == i + 1 && s.get(end) == Some(&b'\'') && matches!(b | 0x20, b'n' | b'e' | b'x' | b'b') {
                        match string_end(s, end + 1) {
                            Some(after) => {
                                o.push(i, after, Token::String);
                                i = after;
                            }
                            None => {
                                o.push(i, n, Token::String);
                                return LineState::new(STRING, 0);
                            }
                        }
                        continue;
                    }
                    let mut buf = [0u8; 16];
                    let word = lower(&line[i..end], &mut buf);
                    if matches!(word, "true" | "false" | "null") {
                        o.push(i, end, Token::Constant);
                    } else if is_keyword(word) {
                        o.push(i, end, Token::Keyword);
                    }
                    i = end;
                }
                _ => i = next_char(s, i),
            }
        }
        LineState::NORMAL
    }

    /// 单引号字符串的收尾：`''` 是一个引号，反斜杠转义（MySQL）。
    fn string_end(s: &[u8], from: usize) -> Option<usize> {
        let mut i = from;
        while i < s.len() {
            match s[i] {
                b'\\' => i += 2,
                b'\'' if s.get(i + 1) == Some(&b'\'') => i += 2,
                b'\'' => return Some(i + 1),
                _ => i += 1,
            }
        }
        None
    }
}

mod xml {
    use super::*;

    const COMMENT: u32 = 1;
    const CDATA: u32 = 2;
    /// 标签里：属性可以写到下面几行。
    const TAG: u32 = 3;
    const TAG_DOUBLE: u32 = 4;
    const TAG_SINGLE: u32 = 5;
    /// `<script>`、`<style>` 的内容：原样的文本（`a < b` 不是标签），到对应的结束标签为止。
    const SCRIPT: u32 = 6;
    const STYLE: u32 = 7;
    // 标签里的附加位
    /// `<!DOCTYPE …>` 这类声明：里面的词不是属性名。
    const DECL: u32 = 1;
    const OPENS_SCRIPT: u32 = 2;
    const OPENS_STYLE: u32 = 4;

    fn is_name_start(b: u8) -> bool {
        b.is_ascii_alphabetic() || b == b'_' || b == b':' || b >= 0x80
    }

    fn name_end(s: &[u8], mut i: usize) -> usize {
        while i < s.len() && (is_word(s[i]) || matches!(s[i], b':' | b'.' | b'-')) {
            i += 1;
        }
        i
    }

    pub(super) fn lex(state: LineState, line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let n = s.len();
        let mut mode = state.mode();
        let mut flags = state.data();
        let mut i = 0;
        while i < n {
            match mode {
                COMMENT => match find(s, i, b"-->") {
                    Some(p) => {
                        o.push(i, p + 3, Token::Comment);
                        i = p + 3;
                        mode = 0;
                    }
                    None => {
                        o.push(i, n, Token::Comment);
                        i = n;
                    }
                },
                CDATA => match find(s, i, b"]]>") {
                    Some(p) => {
                        i = p + 3;
                        mode = 0;
                    }
                    None => i = n,
                },
                SCRIPT | STYLE => {
                    let close: &[u8] = if mode == SCRIPT { b"</script" } else { b"</style" };
                    match find_ignore_case(s, i, close) {
                        Some(p) => {
                            i = p;
                            mode = 0;
                        }
                        None => i = n,
                    }
                }
                TAG_DOUBLE | TAG_SINGLE => {
                    match quoted_end(s, i, if mode == TAG_DOUBLE { b'"' } else { b'\'' }, false) {
                        Some(end) => {
                            o.push(i, end, Token::String);
                            i = end;
                            mode = TAG;
                        }
                        None => {
                            o.push(i, n, Token::String);
                            i = n;
                        }
                    }
                }
                TAG => match s[i] {
                    b' ' | b'\t' => i += 1,
                    b'>' => {
                        i += 1;
                        mode = if flags & OPENS_SCRIPT != 0 {
                            SCRIPT
                        } else if flags & OPENS_STYLE != 0 {
                            STYLE
                        } else {
                            0
                        };
                        flags = 0;
                    }
                    b'/' | b'?' if s.get(i + 1) == Some(&b'>') => {
                        i += 2;
                        mode = 0;
                        flags = 0;
                    }
                    q @ (b'"' | b'\'') => match quoted_end(s, i + 1, q, false) {
                        Some(end) => {
                            o.push(i, end, Token::String);
                            i = end;
                        }
                        None => {
                            o.push(i, n, Token::String);
                            i = n;
                            mode = if q == b'"' { TAG_DOUBLE } else { TAG_SINGLE };
                        }
                    },
                    // 不带引号的值（`<td width=10>`）
                    b'=' => {
                        let k = skip_blank(s, i + 1);
                        if k < n && !matches!(s[k], b'"' | b'\'' | b'>') {
                            let end = (k..n).find(|&p| is_blank(s[p]) || s[p] == b'>').unwrap_or(n);
                            o.push(k, end, Token::String);
                            i = end;
                        } else {
                            i = k.max(i + 1);
                        }
                    }
                    b if is_name_start(b) => {
                        let end = name_end(s, i);
                        if flags & DECL == 0 {
                            o.push(i, end, Token::Name);
                        }
                        i = end;
                    }
                    _ => i = next_char(s, i),
                },
                _ => match s[i] {
                    b'<' => {
                        if s[i..].starts_with(b"<!--") {
                            match find(s, i + 4, b"-->") {
                                Some(p) => {
                                    o.push(i, p + 3, Token::Comment);
                                    i = p + 3;
                                }
                                None => {
                                    o.push(i, n, Token::Comment);
                                    i = n;
                                    mode = COMMENT;
                                }
                            }
                        } else if s[i..].starts_with(b"<![CDATA[") {
                            i += 9;
                            mode = CDATA;
                        } else {
                            // <name、</name、<!DOCTYPE、<?xml：名字是关键字，< > 不着色
                            let (start, opening, decl) = match s.get(i + 1) {
                                Some(b'/' | b'?') => (i + 2, false, false),
                                Some(b'!') => (i + 2, false, true),
                                _ => (i + 1, true, false),
                            };
                            if start < n && is_name_start(s[start]) {
                                let end = name_end(s, start);
                                o.push(start, end, Token::Keyword);
                                let name = &s[start..end];
                                flags = if decl { DECL } else { 0 };
                                if opening && name.eq_ignore_ascii_case(b"script") {
                                    flags |= OPENS_SCRIPT;
                                } else if opening && name.eq_ignore_ascii_case(b"style") {
                                    flags |= OPENS_STYLE;
                                }
                                mode = TAG;
                                i = end;
                            } else {
                                i += 1;
                            }
                        }
                    }
                    b'&' => match entity_end(s, i) {
                        Some(end) => {
                            o.push(i, end, Token::Constant);
                            i = end;
                        }
                        None => i += 1,
                    },
                    _ => i = (i + 1..n).find(|&p| matches!(s[p], b'<' | b'&')).unwrap_or(n),
                },
            }
        }
        if !matches!(mode, TAG | TAG_DOUBLE | TAG_SINGLE) {
            flags = 0;
        }
        LineState::new(mode, flags)
    }

    /// `&amp;`、`&#160;`、`&#x1F600;`：返回分号之后的位置。
    fn entity_end(s: &[u8], i: usize) -> Option<usize> {
        let mut j = i + 1;
        let ok: fn(u8) -> bool = if s.get(j) == Some(&b'#') {
            j += 1;
            if s.get(j).is_some_and(|&b| b | 0x20 == b'x') {
                j += 1;
                |b| b.is_ascii_hexdigit()
            } else {
                |b| b.is_ascii_digit()
            }
        } else {
            |b| b.is_ascii_alphanumeric()
        };
        let start = j;
        while j < s.len() && ok(s[j]) {
            j += 1;
        }
        (j > start && s.get(j) == Some(&b';')).then_some(j + 1)
    }

    fn find_ignore_case(s: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
        if from >= s.len() {
            return None;
        }
        s[from..].windows(pat.len()).position(|w| w.eq_ignore_ascii_case(pat)).map(|p| p + from)
    }
}

mod markdown {
    use super::*;

    /// 围栏代码块里。附带的数：最低位是围栏字符（0 = `，1 = ~），其余是围栏的长度。
    const FENCE: u32 = 1;

    fn run_len(s: &[u8], i: usize, ch: u8) -> usize {
        s[i.min(s.len())..].iter().take_while(|&&b| b == ch).count()
    }

    pub(super) fn lex(state: LineState, line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let n = s.len();
        let first = skip_blank(s, 0);
        if state.mode() == FENCE {
            let ch = if state.data() & 1 == 0 { b'`' } else { b'~' };
            let run = run_len(s, first, ch);
            o.push(first, n, Token::String);
            // 收尾的围栏：同一种字符、不比开头短、后面只有空白
            if run >= ((state.data() >> 1) as usize).max(3) && skip_blank(s, first + run) == n {
                return LineState::NORMAL;
            }
            return state;
        }
        if first == n {
            return LineState::NORMAL;
        }
        // 围栏可以在列表里缩进得更深；反引号围栏的信息串里不能有反引号（那是行内代码）
        for ch in *b"`~" {
            let run = run_len(s, first, ch);
            if run >= 3 && (ch == b'~' || !s[first + run..].contains(&b'`')) {
                o.push(first, n, Token::String);
                return LineState::new(FENCE, ((run.min(0x7F_FFFF) as u32) << 1) | u32::from(ch == b'~'));
            }
        }
        // 标题、引用最多缩进三格，再深是缩进的代码
        let shallow = first <= 3;
        if shallow {
            let hashes = run_len(s, first, b'#');
            if (1..=6).contains(&hashes) && (first + hashes == n || is_blank(s[first + hashes])) {
                let mut end = n;
                while end > first && is_blank(s[end - 1]) {
                    end -= 1;
                }
                o.push(first, end, Token::Keyword);
                return LineState::NORMAL;
            }
            if is_break(&s[first..]) {
                return LineState::NORMAL;
            }
        }
        let mut i = first;
        if shallow {
            while i < n && s[i] == b'>' {
                o.push(i, i + 1, Token::Name);
                i = skip_blank(s, i + 1);
            }
        }
        // 列表标记：- * + 或 1. 1)，嵌套的列表可以缩进得更深
        if i < n && matches!(s[i], b'-' | b'*' | b'+') && (i + 1 == n || is_blank(s[i + 1])) {
            o.push(i, i + 1, Token::Name);
            i += 1;
        } else {
            let digits = run_digits(s, i);
            let d = i + digits;
            if (1..=9).contains(&digits) && d < n && matches!(s[d], b'.' | b')') && (d + 1 == n || is_blank(s[d + 1])) {
                o.push(i, d + 1, Token::Name);
                i = d + 1;
            }
        }
        inline(s, i, o);
        LineState::NORMAL
    }

    fn run_digits(s: &[u8], i: usize) -> usize {
        s[i.min(s.len())..].iter().take_while(|b| b.is_ascii_digit()).count()
    }

    /// 分隔线：`***`、`- - -`、`___`（三个以上同一种字符，中间可以有空白）。
    fn is_break(s: &[u8]) -> bool {
        let Some(&ch) = s.first() else { return false };
        matches!(ch, b'-' | b'*' | b'_')
            && s.iter().all(|&b| b == ch || is_blank(b))
            && s.iter().filter(|&&b| b == ch).count() >= 3
    }

    /// 行内：`代码`（几个反引号开头就要几个收尾）、链接 `](地址)` 里的地址。
    fn inline(s: &[u8], mut i: usize, o: &mut Out) {
        let n = s.len();
        // 同 cmark：记下每种长度的反引号串最后见到的位置（位置 + 1，0 = 没见过）。往后找收尾找到行尾一次之后，
        // 这张表就是全的：没有收尾的开头直接查表放弃，一行最多多扫一遍
        let mut last_run = [0usize; 64];
        let mut scanned_to_end = false;
        while i < n {
            match s[i] {
                b'`' => {
                    let run = run_len(s, i, b'`');
                    let hopeless = run >= last_run.len() || (scanned_to_end && last_run[run] <= i + 1);
                    let close = if hopeless { None } else { closing_run(s, i + run, run, &mut last_run) };
                    match close {
                        Some(end) => {
                            o.push(i, end, Token::String);
                            i = end;
                        }
                        None => {
                            scanned_to_end |= !hopeless;
                            i += run;
                        }
                    }
                }
                b']' if s.get(i + 1) == Some(&b'(') => {
                    let from = i + 2;
                    match (from..n).find(|&p| s[p] == b')' || is_blank(s[p])) {
                        Some(end) => {
                            o.push(from, end, Token::String);
                            i = end;
                        }
                        None => i = n,
                    }
                }
                b'\\' => i += 2,
                _ => i += 1,
            }
        }
    }

    /// 正好 `run` 个反引号的一串：返回它之后的位置。路上见到的反引号串都记进 `last_run`。
    fn closing_run(s: &[u8], mut j: usize, run: usize, last_run: &mut [usize; 64]) -> Option<usize> {
        while j < s.len() {
            if s[j] == b'`' {
                let r = run_len(s, j, b'`');
                if r == run {
                    return Some(j + r);
                }
                // 取大的：前面一次扫到行尾时记下的是更靠后的那串，这次扫得短，不能拿前面的盖掉
                if r < last_run.len() {
                    last_run[r] = last_run[r].max(j + 1);
                }
                j += r;
            } else {
                j += 1;
            }
        }
        None
    }
}

mod lua {
    use super::*;

    /// 长字符串 `[==[ … ]==]`、长注释 `--[[ … ]]`，附带的数是等号的个数。
    const LONG_STRING: u32 = 1;
    const LONG_COMMENT: u32 = 2;

    fn is_keyword(word: &str) -> bool {
        matches!(
            word,
            "and" | "break" | "do" | "else" | "elseif" | "end" | "for" | "function" | "goto" | "if" | "in"
                | "local" | "not" | "or" | "repeat" | "return" | "then" | "until" | "while"
        )
    }

    pub(super) fn lex(state: LineState, line: &str, o: &mut Out) -> LineState {
        let s = line.as_bytes();
        let n = s.len();
        let mut i = 0;
        if matches!(state.mode(), LONG_STRING | LONG_COMMENT) {
            let token = if state.mode() == LONG_STRING { Token::String } else { Token::Comment };
            match long_close(s, 0, state.data() as usize) {
                Some(end) => {
                    o.push(0, end, token);
                    i = end;
                }
                None => {
                    o.push(0, n, token);
                    return state;
                }
            }
        }
        let mut want_name = false;
        while i < n {
            let b = s[i];
            if is_blank(b) {
                i += 1;
                continue;
            }
            let name = std::mem::take(&mut want_name);
            match b {
                b'-' if s.get(i + 1) == Some(&b'-') => match long_open(s, i + 2) {
                    Some((level, body)) => match long_close(s, body, level) {
                        Some(end) => {
                            o.push(i, end, Token::Comment);
                            i = end;
                        }
                        None => {
                            o.push(i, n, Token::Comment);
                            return LineState::new(LONG_COMMENT, level.min(0xFF_FFFF) as u32);
                        }
                    },
                    None => {
                        o.push(i, n, Token::Comment);
                        break;
                    }
                },
                b'[' => match long_open(s, i) {
                    Some((level, body)) => match long_close(s, body, level) {
                        Some(end) => {
                            o.push(i, end, Token::String);
                            i = end;
                        }
                        None => {
                            o.push(i, n, Token::String);
                            return LineState::new(LONG_STRING, level.min(0xFF_FFFF) as u32);
                        }
                    },
                    None => i += 1,
                },
                q @ (b'\'' | b'"') => {
                    let end = quoted_end(s, i + 1, q, true).unwrap_or(n);
                    o.push(i, end, Token::String);
                    i = end;
                }
                b'0'..=b'9' => i = number(s, i, b"", true, o),
                b'.' if starts_fraction(s, i) => i = number(s, i, b"", true, o),
                b if is_word_start(b) => {
                    let mut end = word_end(s, i);
                    let word = &line[i..end];
                    if name {
                        // function M.util:helper
                        while end + 1 < n && matches!(s[end], b'.' | b':') && is_word_start(s[end + 1]) {
                            end = word_end(s, end + 1);
                        }
                        o.push(i, end, Token::Name);
                    } else if matches!(word, "true" | "false" | "nil") {
                        o.push(i, end, Token::Constant);
                    } else if is_keyword(word) {
                        o.push(i, end, Token::Keyword);
                        want_name = word == "function";
                    }
                    i = end;
                }
                _ => i = next_char(s, i),
            }
        }
        LineState::NORMAL
    }

    /// `[[`、`[==[`：返回（等号个数，内容开头的位置）。
    fn long_open(s: &[u8], i: usize) -> Option<(usize, usize)> {
        if s.get(i) != Some(&b'[') {
            return None;
        }
        let level = s[i + 1..].iter().take_while(|&&b| b == b'=').count();
        (s.get(i + 1 + level) == Some(&b'[')).then_some((level, i + 2 + level))
    }

    /// 等号个数和开头一样的 `]==]`：返回它之后的位置。等号串里没有 `]`，没对上就从它后面接着找，一行只走一遍。
    fn long_close(s: &[u8], from: usize, level: usize) -> Option<usize> {
        let mut i = from;
        while i < s.len() {
            if s[i] == b']' {
                let eq = s[i + 1..].iter().take_while(|&&b| b == b'=').count();
                let j = i + 1 + eq;
                if eq == level && s.get(j) == Some(&b']') {
                    return Some(j + 1);
                }
                i = j;
            } else {
                i += 1;
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const K: Token = Token::Keyword;
    const N: Token = Token::Name;
    const S: Token = Token::String;
    const C: Token = Token::Constant;
    const V: Token = Token::Variable;
    const M: Token = Token::Comment;

    /// 守约定：按位置排好、不重叠、不空、在这一行里（不含行尾的 \r）、落在字符边界上。
    fn check(line: &str, out: &[(Range<usize>, Token)]) {
        let len = line.strip_suffix('\r').unwrap_or(line).len();
        let mut last = 0;
        for (range, _) in out {
            assert!(range.start < range.end, "空片段 {range:?}：{line:?}");
            assert!(range.start >= last, "片段重叠或没排好 {range:?}：{line:?}");
            assert!(range.end <= len, "片段出了这一行或包进了行尾的 \\r {range:?}：{line:?}");
            assert!(
                line.is_char_boundary(range.start) && line.is_char_boundary(range.end),
                "片段不在字符边界上 {range:?}：{line:?}"
            );
            last = range.end;
        }
    }

    /// 扫一行，片段换成（字，角色）方便看。
    fn lex(lang: Lang, state: LineState, line: &str) -> (Vec<(&str, Token)>, LineState) {
        let mut out = Vec::new();
        let next = lex_line(lang, state, line, &mut out);
        check(line, &out);
        (out.into_iter().map(|(range, token)| (&line[range], token)).collect(), next)
    }

    /// 从普通状态扫一行。
    fn one(lang: Lang, line: &str) -> Vec<(&str, Token)> {
        lex(lang, LineState::default(), line).0
    }

    /// 一行一行接着状态扫下去。
    fn lex_lines<'a>(lang: Lang, lines: &[&'a str]) -> Vec<Vec<(&'a str, Token)>> {
        let mut state = LineState::default();
        lines
            .iter()
            .map(|line| {
                let (tokens, next) = lex(lang, state, line);
                state = next;
                tokens
            })
            .collect()
    }

    /// 逐行比，出错时说是第几行。
    fn assert_lines(lang: Lang, lines: &[&str], expected: &[&[(&str, Token)]]) {
        assert_eq!(lines.len(), expected.len(), "测试写错了：行数对不上");
        for (n, (got, want)) in lex_lines(lang, lines).iter().zip(expected).enumerate() {
            assert_eq!(got.as_slice(), *want, "{lang:?} 第 {} 行：{:?}", n + 1, lines[n]);
        }
    }

    const NGINX_SAMPLE: &[&str] = &[
        "server {",
        "    listen 80;",
        "    server_name acme.example.com;",
        "    return 301 https://$host$request_uri;",
        "}",
        "",
        "server {",
        "    listen 443 ssl;",
        "    http2 on;",
        "    server_name acme.example.com;",
        "",
        "    ssl_certificate     /etc/letsencrypt/live/acme.example.com/fullchain.pem;",
        "    ssl_certificate_key /etc/letsencrypt/live/acme.example.com/privkey.pem;",
        "",
        "    root /var/www/acme/current/public;",
        "    index index.html;",
        "    client_max_body_size 20m;",
        "",
        "    location / {",
        "        try_files $uri $uri/ /index.html;",
        "    }",
        "",
        "    location /api/ {",
        "        proxy_pass http://127.0.0.1:3000;",
        "        proxy_set_header Host $host;",
        "        proxy_set_header X-Real-IP $remote_addr;",
        "        proxy_read_timeout 120s;",
        "    }",
        "",
        "    # 静态资源缓存 30 天",
        "    location ~* \\.(js|css|png|svg|woff2)$ {",
        "        expires 30d;",
        "        add_header Cache-Control \"public, immutable\";",
        "    }",
        "}",
    ];

    #[test]
    fn nginx_design_sample() {
        assert_lines(
            Lang::Nginx,
            NGINX_SAMPLE,
            &[
                &[("server", K)],
                &[("listen", N), ("80", C)],
                &[("server_name", N)],
                &[("return", N), ("301", C), ("$host", V), ("$request_uri", V)],
                &[],
                &[],
                &[("server", K)],
                &[("listen", N), ("443", C)],
                &[("http2", N), ("on", C)],
                &[("server_name", N)],
                &[],
                &[("ssl_certificate", N)],
                &[("ssl_certificate_key", N)],
                &[],
                &[("root", N)],
                &[("index", N)],
                &[("client_max_body_size", N), ("20m", C)],
                &[],
                &[("location", K)],
                &[("try_files", N), ("$uri", V), ("$uri", V)],
                &[],
                &[],
                &[("location", K)],
                &[("proxy_pass", N)],
                &[("proxy_set_header", N), ("$host", V)],
                &[("proxy_set_header", N), ("$remote_addr", V)],
                &[("proxy_read_timeout", N), ("120s", C)],
                &[],
                &[],
                &[("# 静态资源缓存 30 天", M)],
                &[("location", K), ("~*", K), ("\\.(js|css|png|svg|woff2)$", S)],
                &[("expires", N), ("30d", C)],
                &[("add_header", N), ("\"public, immutable\"", S)],
                &[],
                &[],
            ],
        );
    }

    #[test]
    fn nginx_variables_inside_strings_and_words() {
        assert_eq!(
            one(Lang::Nginx, "add_header X-Debug \"a $host ${request_uri}b\";"),
            [("add_header", N), ("\"a ", S), ("$host", V), (" ", S), ("${request_uri}", V), ("b\"", S)]
        );
        assert_eq!(
            one(Lang::Nginx, "if ($http_upgrade = \"websocket\") {"),
            [("if", K), ("$http_upgrade", V), ("\"websocket\"", S)]
        );
        assert_eq!(one(Lang::Nginx, "rewrite ^/(.*)$ /$1 permanent;"), [("rewrite", N), ("$1", V)]);
        assert_eq!(one(Lang::Nginx, "set $a ${b}c$;"), [("set", N), ("$a", V), ("${b}", V)]);
    }

    #[test]
    fn nginx_location_modifiers() {
        assert_eq!(one(Lang::Nginx, "location = /50x.html {"), [("location", K), ("=", K)]);
        assert_eq!(one(Lang::Nginx, "location ^~ /images/ {"), [("location", K), ("^~", K)]);
        assert_eq!(one(Lang::Nginx, "location =/50x.html {"), [("location", K), ("=", K)]);
        assert_eq!(one(Lang::Nginx, "location ~\\.php$ {"), [("location", K), ("~", K), ("\\.php$", S)]);
        assert_eq!(
            one(Lang::Nginx, "location ~ \"^/a{2}$\" {"),
            [("location", K), ("~", K), ("\"^/a{2}$\"", S)]
        );
        assert_eq!(one(Lang::Nginx, "location @fallback {"), [("location", K)]);
    }

    #[test]
    fn nginx_constants_and_plain_words() {
        assert_eq!(one(Lang::Nginx, "proxy_http_version 1.1;"), [("proxy_http_version", N), ("1.1", C)]);
        assert_eq!(one(Lang::Nginx, "listen 443 ssl http2 default_server;"), [("listen", N), ("443", C)]);
        assert_eq!(one(Lang::Nginx, "keepalive_timeout 1h30m;"), [("keepalive_timeout", N), ("1h30m", C)]);
        assert_eq!(one(Lang::Nginx, "gzip off; sendfile on;"), [("gzip", N), ("off", C), ("sendfile", N), ("on", C)]);
        assert_eq!(one(Lang::Nginx, "proxy_pass http://upstream#frag;"), [("proxy_pass", N)]);
        assert_eq!(one(Lang::Nginx, "allow 10.0.0.0/8; # 内网"), [("allow", N), ("# 内网", M)]);
        // types 块里的键不是指令
        assert_eq!(one(Lang::Nginx, "types { text/html html; }"), [("types", K)]);
    }

    #[test]
    fn nginx_statement_and_string_continue_on_next_line() {
        assert_lines(
            Lang::Nginx,
            &[
                "server_name localhost",
                "            backend;",
                "log_format main '$remote_addr - '",
                "                '\"$request\"';",
                "return 200 \"abc",
                "def $host\";",
                "root /x;",
            ],
            &[
                &[("server_name", N)],
                &[],
                &[("log_format", N), ("'", S), ("$remote_addr", V), (" - '", S)],
                &[("'\"", S), ("$request", V), ("\"'", S)],
                &[("return", N), ("200", C), ("\"abc", S)],
                &[("def ", S), ("$host", V), ("\"", S)],
                &[("root", N)],
            ],
        );
    }

    #[test]
    fn detects_language_from_path_and_shebang() {
        let cases = [
            ("/etc/nginx/sites-available/acme", "", Lang::Nginx),
            ("/etc/nginx/nginx.conf", "", Lang::Nginx),
            ("/etc/nginx/conf.d/default.conf", "", Lang::Nginx),
            ("/etc/nginx/sites-enabled/example.com", "", Lang::Nginx),
            ("/usr/local/openresty/nginx/conf/nginx.conf", "", Lang::Nginx),
            ("/home/u/site.nginx", "", Lang::Nginx),
            ("/usr/share/nginx/html/index.html", "", Lang::Xml),
            ("/usr/local/openresty/lualib/resty/core.lua", "", Lang::Lua),
            ("/var/log/nginx/access.log", "", Lang::Plain),
            ("/etc/logrotate.d/nginx", "", Lang::Plain),
            ("/srv/app/docker-compose.yml", "", Lang::Yaml),
            ("/srv/app/CONFIG.YAML", "", Lang::Yaml),
            ("/etc/systemd/system/app.service", "", Lang::Ini),
            ("/etc/systemd/journald.conf", "", Lang::Ini),
            ("/home/u/.env.production", "", Lang::Ini),
            ("/home/u/.env", "", Lang::Ini),
            ("/etc/ssh/sshd_config", "", Lang::Ini),
            ("/home/u/.ssh/config", "", Lang::Ini),
            ("/srv/repo/.git/config", "", Lang::Ini),
            ("/srv/repo/.gitmodules", "", Lang::Ini),
            ("/etc/gitconfig", "", Lang::Ini),
            ("/home/u/.config/git/config", "", Lang::Ini),
            ("/srv/git/project.git/config", "", Lang::Ini),
            ("/srv/app/config", "", Lang::Plain),
            ("/etc/supervisor/conf.d/app.conf", "", Lang::Ini),
            ("/etc/php/8.2/fpm/pool.d/www.conf", "", Lang::Ini),
            ("/etc/php/8.2/fpm/php.ini", "", Lang::Ini),
            ("/etc/mysql/my.cnf", "", Lang::Ini),
            ("/var/spool/cron/crontab", "", Lang::Ini),
            ("/srv/app/Dockerfile", "", Lang::Dockerfile),
            ("/srv/app/Dockerfile.prod", "", Lang::Dockerfile),
            ("/srv/app/api.dockerfile", "", Lang::Dockerfile),
            ("/srv/app/Containerfile", "", Lang::Dockerfile),
            ("/usr/local/bin/deploy", "#!/usr/bin/env bash", Lang::Shell),
            ("/usr/local/bin/deploy", "#! /bin/sh -e", Lang::Shell),
            ("/opt/x/run", "#!/usr/bin/python3", Lang::Python),
            ("/opt/x/run", "#!/usr/bin/env python3.12", Lang::Python),
            ("/opt/x/tool", "#!/usr/bin/env -S deno run --allow-net", Lang::JavaScript),
            ("/opt/x/tool", "#!/usr/bin/env node\r", Lang::JavaScript),
            ("/opt/x/tool", "#!/usr/bin/php8.2", Lang::Php),
            ("/opt/x/tool", "#!/usr/bin/env lua5.4", Lang::Lua),
            ("/opt/x/tool", "#!/usr/bin/perl", Lang::Plain),
            ("/etc/hosts", "127.0.0.1 localhost", Lang::Plain),
            ("/root/.bashrc", "", Lang::Shell),
            ("/home/u/.zshrc", "", Lang::Shell),
            ("/srv/a/install.SH", "", Lang::Shell),
            ("/var/www/wp-config.php", "", Lang::Php),
            ("/srv/app/composer.lock", "", Lang::Json),
            ("/srv/app/tsconfig.json", "", Lang::Json),
            ("/srv/app/Cargo.toml", "", Lang::Toml),
            ("/srv/app/main.py", "", Lang::Python),
            ("/srv/app/index.tsx", "", Lang::JavaScript),
            ("/srv/db/schema.sql", "", Lang::Sql),
            ("/srv/app/README.md", "", Lang::Markdown),
            ("/srv/app/logo.svg", "", Lang::Xml),
            ("/srv/app/App.vue", "", Lang::Plain),
            ("relative.yml", "", Lang::Yaml),
        ];
        for (path, first_line, lang) in cases {
            assert_eq!(Lang::detect(path, first_line), lang, "{path} / {first_line:?}");
        }
    }

    #[test]
    fn language_names_round_trip() {
        for lang in ALL_LANGS {
            assert_eq!(Lang::from_name(lang.name()), Some(lang));
        }
        assert_eq!(Lang::Nginx.name(), "nginx");
        assert_eq!(Lang::JavaScript.name(), "javascript");
        assert_eq!(Lang::from_name("cobol"), None);
        let styles = [K, N, S, C, V, M].map(Token::style_name);
        assert_eq!(styles, ["keyword", "name", "string", "constant", "variable", "comment"]);
    }

    #[test]
    fn plain_colors_nothing() {
        let mut out = Vec::new();
        let next = lex_line(Lang::Plain, LineState::default(), "if \"x\" # 1", &mut out);
        assert!(out.is_empty());
        assert_eq!(next, LineState::default());
    }

    #[test]
    fn shell_keywords_only_in_command_position() {
        assert_eq!(one(Lang::Shell, "if [ -f x ]; then echo done; fi"), [("if", K), ("then", K), ("fi", K)]);
        assert_eq!(one(Lang::Shell, "for f in *.txt; do"), [("for", K), ("in", K), ("do", K)]);
        assert_eq!(one(Lang::Shell, "echo in set time"), []);
        assert_eq!(one(Lang::Shell, "case \"$1\" in"), [("case", K), ("\"", S), ("$1", V), ("\"", S), ("in", K)]);
        assert_eq!(one(Lang::Shell, "  start|stop) exit 1 ;;"), [("exit", K)]);
        assert_eq!(one(Lang::Shell, "done < input.txt"), [("done", K)]);
        assert_eq!(one(Lang::Shell, "set -euo pipefail"), [("set", K)]);
        assert_eq!(one(Lang::Shell, "x && return 0 || exit"), [("return", K), ("exit", K)]);
    }

    #[test]
    fn shell_variables_assignments_and_functions() {
        assert_eq!(
            one(Lang::Shell, "export PATH=\"$HOME/bin:$PATH\""),
            [("export", K), ("PATH", V), ("\"", S), ("$HOME", V), ("/bin:", S), ("$PATH", V), ("\"", S)]
        );
        assert_eq!(one(Lang::Shell, "FOO=1 BAR+=2 make install"), [("FOO", V), ("BAR", V)]);
        assert_eq!(one(Lang::Shell, "make FOO=1"), []);
        assert_eq!(one(Lang::Shell, "local x=1 y"), [("local", K), ("x", V)]);
        assert_eq!(
            one(Lang::Shell, "echo $# $? ${#arr[@]} $(date) $0 # note"),
            [("$#", V), ("$?", V), ("${#arr[@]}", V), ("$(", V), ("$0", V), ("# note", M)]
        );
        assert_eq!(one(Lang::Shell, "echo a#b 'it''s' $'\\n'"), [("'it'", S), ("'s'", S), ("$'\\n'", S)]);
        assert_eq!(one(Lang::Shell, "echo \\$HOME \\# not a comment"), []);
        assert_eq!(one(Lang::Shell, "greet() {"), [("greet", N)]);
        assert_eq!(one(Lang::Shell, "function greet {"), [("function", K), ("greet", N)]);
        // 没收尾的 `${` 只着它自己，孤零零的 `$` 不着色
        assert_eq!(one(Lang::Shell, "echo $ ${ $中"), [("${", V)]);
    }

    #[test]
    fn shell_strings_span_lines() {
        assert_lines(
            Lang::Shell,
            &["echo \"line one", "$HOME two\" # c", "echo 'a", "b' done", "fi"],
            &[
                &[("\"line one", S)],
                &[("$HOME", V), (" two\"", S), ("# c", M)],
                &[("'a", S)],
                &[("b'", S)],
                &[("fi", K)],
            ],
        );
    }

    #[test]
    fn shell_heredoc_body_is_string_until_its_delimiter() {
        assert_lines(
            Lang::Shell,
            &["cat <<EOF > /tmp/x", "It's $HOME", "EOF", "cat <<-'END'", "\tno $vars here", "\tEND", "echo $1"],
            &[
                &[],
                &[("It's ", S), ("$HOME", V)],
                &[("EOF", S)],
                &[],
                &[("\tno $vars here", S)],
                &[("END", S)],
                &[("$1", V)],
            ],
        );
        // 算术里的 << 是移位
        assert_lines(
            Lang::Shell,
            &["x=$(( 1 << n ))", "echo 'a'"],
            &[&[("x", V), ("$((", V)], &[("'a'", S)]],
        );
    }

    #[test]
    fn shell_backslash_continues_the_command() {
        assert_lines(Lang::Shell, &["apt-get install \\", "  if", "if"], &[&[], &[], &[("if", K)]]);
        // 在 `&&`、`;` 后面断开的：下一行开头还是命令位置
        assert_lines(
            Lang::Shell,
            &["make && \\", "  if true; then :; fi; \\", "  done"],
            &[&[], &[("if", K), ("then", K), ("fi", K)], &[("done", K)]],
        );
    }

    #[test]
    fn dockerfile_instructions_and_shell_arguments() {
        assert_eq!(
            one(Lang::Dockerfile, "FROM --platform=$BUILDPLATFORM node:20-alpine AS build"),
            [("FROM", K), ("--platform", N), ("$BUILDPLATFORM", V), ("AS", K)]
        );
        assert_eq!(one(Lang::Dockerfile, "# syntax=docker/dockerfile:1"), [("# syntax=docker/dockerfile:1", M)]);
        assert_eq!(
            one(Lang::Dockerfile, "ENV NODE_ENV=production PORT=3000"),
            [("ENV", K), ("NODE_ENV", V), ("PORT", V)]
        );
        assert_eq!(
            one(Lang::Dockerfile, "RUN if [ -f x ]; then echo \"$HOME\"; fi"),
            [("RUN", K), ("if", K), ("then", K), ("\"", S), ("$HOME", V), ("\"", S), ("fi", K)]
        );
        assert_eq!(
            one(Lang::Dockerfile, "CMD [\"node\", \"server.js\"]"),
            [("CMD", K), ("\"node\"", S), ("\"server.js\"", S)]
        );
        assert_eq!(one(Lang::Dockerfile, "copy --chown=app:app . /app"), [("copy", K), ("--chown", N)]);
        assert_eq!(
            one(Lang::Dockerfile, "HEALTHCHECK --interval=30s CMD curl -f http://localhost/ || exit 1"),
            [("HEALTHCHECK", K), ("--interval", N), ("CMD", K), ("exit", K)]
        );
        assert_eq!(one(Lang::Dockerfile, "ONBUILD RUN make"), [("ONBUILD", K), ("RUN", K)]);
        assert_eq!(one(Lang::Dockerfile, "EXPOSE 80/tcp"), [("EXPOSE", K)]);
    }

    #[test]
    fn dockerfile_continuation_keeps_command_position() {
        // 反斜杠后面还有空白也算续行（Docker 认）
        assert_lines(
            Lang::Dockerfile,
            &["RUN npm ci && \\  ", "    for f in a; do echo $f; done && \\", "    user add x"],
            &[
                &[("RUN", K)],
                &[("for", K), ("in", K), ("do", K), ("$f", V), ("done", K)],
                &[],
            ],
        );
    }

    #[test]
    fn dockerfile_continuation_line_is_not_an_instruction() {
        assert_lines(
            Lang::Dockerfile,
            &[
                "FROM node:20 AS build",
                "RUN apt-get update \\",
                "    # 注释行不打断续行",
                "    && echo FROM \\  ",
                "    RUN",
                "ENV A=1 \\",
                "    B=2",
                "COPY --from=build /a /b",
            ],
            &[
                &[("FROM", K), ("AS", K)],
                &[("RUN", K)],
                &[("# 注释行不打断续行", M)],
                &[],
                &[],
                &[("ENV", K), ("A", V)],
                &[("B", V)],
                &[("COPY", K), ("--from", N)],
            ],
        );
    }

    #[test]
    fn dockerfile_heredoc_and_multiline_string() {
        assert_lines(
            Lang::Dockerfile,
            &["RUN <<EOF", "FROM is text $X", "EOF", "RUN echo 'a", "FROM'", "USER app"],
            &[
                &[("RUN", K)],
                &[("FROM is text ", S), ("$X", V)],
                &[("EOF", S)],
                &[("RUN", K), ("'a", S)],
                &[("FROM'", S)],
                &[("USER", K)],
            ],
        );
    }

    #[test]
    fn yaml_keys_values_and_comments() {
        assert_eq!(one(Lang::Yaml, "key: value"), [("key", N)]);
        assert_eq!(one(Lang::Yaml, "  - name: web"), [("name", N)]);
        assert_eq!(one(Lang::Yaml, "enabled: true  # 开着"), [("enabled", N), ("true", C), ("# 开着", M)]);
        assert_eq!(one(Lang::Yaml, "port: 8080"), [("port", N), ("8080", C)]);
        assert_eq!(one(Lang::Yaml, "ratio: -0.5e3"), [("ratio", N), ("-0.5e3", C)]);
        assert_eq!(one(Lang::Yaml, "mask: 0x1F"), [("mask", N), ("0x1F", C)]);
        assert_eq!(one(Lang::Yaml, "top: -.inf"), [("top", N), ("-.inf", C)]);
        assert_eq!(one(Lang::Yaml, "nothing: ~"), [("nothing", N), ("~", C)]);
        assert_eq!(one(Lang::Yaml, "version: 1.2.3"), [("version", N)]);
        assert_eq!(one(Lang::Yaml, "base: &base"), [("base", N), ("&base", V)]);
        assert_eq!(one(Lang::Yaml, "<<: *base"), [("<<", N), ("*base", V)]);
        assert_eq!(one(Lang::Yaml, "bucket: !Ref MyBucket"), [("bucket", N), ("!Ref", K)]);
        assert_eq!(one(Lang::Yaml, "tag: !!str 123"), [("tag", N), ("!!str", K), ("123", C)]);
        assert_eq!(one(Lang::Yaml, "\"quoted key\": 'v'"), [("\"quoted key\"", N), ("'v'", S)]);
        assert_eq!(one(Lang::Yaml, "url: http://example.com:8080/x"), [("url", N)]);
        assert_eq!(one(Lang::Yaml, "msg: it's # not a key: here"), [("msg", N), ("# not a key: here", M)]);
        assert_eq!(one(Lang::Yaml, "# 整行注释"), [("# 整行注释", M)]);
        assert_eq!(one(Lang::Yaml, "- true"), [("true", C)]);
        assert_eq!(one(Lang::Yaml, "---"), [("---", K)]);
        assert_eq!(one(Lang::Yaml, "..."), [("...", K)]);
        assert_eq!(one(Lang::Yaml, "%YAML 1.2"), [("%YAML", K)]);
        assert_eq!(
            one(Lang::Yaml, "list: [a, 1, \"b\", true]"),
            [("list", N), ("1", C), ("\"b\"", S), ("true", C)]
        );
        assert_eq!(one(Lang::Yaml, "map: {a: 1, b: x}"), [("map", N), ("a", N), ("1", C), ("b", N)]);
    }

    #[test]
    fn yaml_block_scalar_ends_by_indentation() {
        assert_lines(
            Lang::Yaml,
            &["script: |", "  echo \"hi: there\"", "  # still text", "", "  done", "next: true"],
            &[
                &[("script", N)],
                &[("echo \"hi: there\"", S)],
                &[("# still text", S)],
                &[],
                &[("done", S)],
                &[("next", N), ("true", C)],
            ],
        );
        assert_lines(
            Lang::Yaml,
            &["steps:", "  - run: >- # 折叠", "      npm ci", "      npm test", "    name: build", "  - |", "    x: 1", "  - y"],
            &[
                &[("steps", N)],
                &[("run", N), ("# 折叠", M)],
                &[("npm ci", S)],
                &[("npm test", S)],
                &[("name", N)],
                &[],
                &[("x: 1", S)],
                &[],
            ],
        );
    }

    #[test]
    fn json_keys_strings_numbers_and_comments() {
        assert_eq!(
            one(Lang::Json, "{\"name\": \"sshl\", \"n\": -1.5e3, \"ok\": true, \"x\": null}"),
            [
                ("\"name\"", N),
                ("\"sshl\"", S),
                ("\"n\"", N),
                ("-1.5e3", C),
                ("\"ok\"", N),
                ("true", C),
                ("\"x\"", N),
                ("null", C)
            ]
        );
        assert_eq!(one(Lang::Json, "  \"a\\\"b\" : [1, \"c\"], // 注释"), [("\"a\\\"b\"", N), ("1", C), ("\"c\"", S), ("// 注释", M)]);
        assert_eq!(one(Lang::Json, "{ unquoted: 'json5', n: .5 }"), [("unquoted", N), ("'json5'", S), ("n", N), (".5", C)]);
        assert_lines(
            Lang::Json,
            &["{ /* a", "b */ \"k\": [1, true] }"],
            &[&[("/* a", M)], &[("b */", M), ("\"k\"", N), ("1", C), ("true", C)]],
        );
    }

    #[test]
    fn ini_sections_keys_and_values() {
        assert_eq!(one(Lang::Ini, "[Unit]"), [("[Unit]", K)]);
        assert_eq!(one(Lang::Ini, "[remote \"origin\"] ; 注释"), [("[remote \"origin\"]", K), ("; 注释", M)]);
        assert_eq!(one(Lang::Ini, "Description=My app # x"), [("Description", N), ("# x", M)]);
        assert_eq!(one(Lang::Ini, "ExecStart=/usr/bin/node /srv/%i.js"), [("ExecStart", N), ("%i", V)]);
        assert_eq!(one(Lang::Ini, "Restart=on-failure"), [("Restart", N)]);
        assert_eq!(one(Lang::Ini, "RestartSec=5"), [("RestartSec", N), ("5", C)]);
        assert_eq!(
            one(Lang::Ini, "Environment=\"NODE_ENV=production\""),
            [("Environment", N), ("\"NODE_ENV=production\"", S)]
        );
        assert_eq!(one(Lang::Ini, "PermitRootLogin no"), [("PermitRootLogin", N), ("no", C)]);
        assert_eq!(one(Lang::Ini, "Port 22"), [("Port", N), ("22", C)]);
        assert_eq!(one(Lang::Ini, "export API_KEY=abc"), [("export", K), ("API_KEY", N)]);
        assert_eq!(one(Lang::Ini, "DATABASE_URL=postgres://u:p@db:5432/app"), [("DATABASE_URL", N)]);
        assert_eq!(one(Lang::Ini, "PATH=/usr/local/bin:${HOME}/bin:$PATH"), [("PATH", N), ("${HOME}", V), ("$PATH", V)]);
        assert_eq!(one(Lang::Ini, "; comment"), [("; comment", M)]);
        assert_eq!(one(Lang::Ini, "  # comment"), [("# comment", M)]);
        assert_eq!(one(Lang::Ini, "log file = /var/log/samba/log.%m"), [("log file", N), ("%m", V)]);
        assert_eq!(one(Lang::Ini, "memory_limit = 128M"), [("memory_limit", N), ("128M", C)]);
        assert_eq!(one(Lang::Ini, "ProxyCommand ssh -W %h:%p jump"), [("ProxyCommand", N), ("%h", V), ("%p", V)]);
        assert_eq!(one(Lang::Ini, "lg = log --pretty=format:'%h %s'"), [("lg", N), ("'%h %s'", S)]);
        assert_eq!(one(Lang::Ini, "desc = don't stop, TRUE"), [("desc", N), ("TRUE", C)]);
        assert_eq!(one(Lang::Ini, "name: value"), [("name", N)]);
        // crontab：时间字段不是键，整段也不当键
        assert_eq!(one(Lang::Ini, "*/5 * * * * root /usr/bin/backup --level=2"), []);
        assert_eq!(one(Lang::Ini, "0 3 * * * /usr/bin/x"), [("0", C), ("3", C)]);
        assert_eq!(one(Lang::Ini, "MAILTO=root"), [("MAILTO", N)]);
    }

    #[test]
    fn toml_tables_keys_and_values() {
        assert_eq!(one(Lang::Toml, "[package]"), [("[package]", K)]);
        assert_eq!(one(Lang::Toml, "[[bin]] # 可执行文件"), [("[[bin]]", K), ("# 可执行文件", M)]);
        assert_eq!(one(Lang::Toml, "[tool.\"poetry\".deps]"), [("[tool.\"poetry\".deps]", K)]);
        assert_eq!(one(Lang::Toml, "name = \"sshl\""), [("name", N), ("\"sshl\"", S)]);
        assert_eq!(one(Lang::Toml, "a.b.\"c d\" = 1 # x"), [("a.b.\"c d\"", N), ("1", C), ("# x", M)]);
        assert_eq!(
            one(Lang::Toml, "dt = 1979-05-27T07:32:00Z"),
            [("dt", N), ("1979-05-27T07:32:00Z", C)]
        );
        assert_eq!(
            one(Lang::Toml, "nums = [+1_000, 0xDEAD_BEEF, -3.14e2, inf, true, 'lit']"),
            [("nums", N), ("+1_000", C), ("0xDEAD_BEEF", C), ("-3.14e2", C), ("inf", C), ("true", C), ("'lit'", S)]
        );
        assert_eq!(
            one(Lang::Toml, "serde = { version = \"1\", features = [\"derive\"] }"),
            [("serde", N), ("version", N), ("\"1\"", S), ("features", N), ("\"derive\"", S)]
        );
        assert_lines(
            Lang::Toml,
            &["matrix = [", "  [1, 2],", "  \"x\",", "]"],
            &[&[("matrix", N)], &[("1", C), ("2", C)], &[("\"x\"", S)], &[]],
        );
    }

    #[test]
    fn toml_multiline_strings() {
        assert_lines(
            Lang::Toml,
            &["desc = \"\"\"", "multi = \"x\" # no", "end\"\"\"\" # yes", "raw = '''a", "b'''", "n = 1"],
            &[
                &[("desc", N), ("\"\"\"", S)],
                &[("multi = \"x\" # no", S)],
                &[("end\"\"\"\"", S), ("# yes", M)],
                &[("raw", N), ("'''a", S)],
                &[("b'''", S)],
                &[("n", N), ("1", C)],
            ],
        );
    }

    #[test]
    fn python_tokens() {
        assert_eq!(one(Lang::Python, "def main(argv=None):"), [("def", K), ("main", N), ("None", C)]);
        assert_eq!(one(Lang::Python, "class Foo(Base):"), [("class", K), ("Foo", N)]);
        assert_eq!(one(Lang::Python, "@app.route(\"/x\")"), [("@app.route", V), ("\"/x\"", S)]);
        assert_eq!(one(Lang::Python, "x = a @ b"), []);
        assert_eq!(
            one(Lang::Python, "x = rb'\\x00' + f\"{y}\" + 0x_ff + 1_000.5e-3 + 10j  # c"),
            [("rb'\\x00'", S), ("f\"{y}\"", S), ("0x_ff", C), ("1_000.5e-3", C), ("10j", C), ("# c", M)]
        );
        assert_eq!(one(Lang::Python, "return not x is None"), [("return", K), ("not", K), ("is", K), ("None", C)]);
        assert_eq!(one(Lang::Python, "self.value = True"), [("True", C)]);
        assert_eq!(one(Lang::Python, "ur = r + b"), []);
    }

    #[test]
    fn python_match_case_only_as_statements() {
        assert_eq!(one(Lang::Python, "match = re.match(p, s)"), []);
        assert_eq!(one(Lang::Python, "match command.split():  # 分派"), [("match", K), ("# 分派", M)]);
        assert_eq!(one(Lang::Python, "    case [x, y]:"), [("case", K)]);
        assert_eq!(one(Lang::Python, "    case _:"), [("case", K)]);
        assert_eq!(one(Lang::Python, "case(1)"), [("1", C)]);
        assert_eq!(one(Lang::Python, "match \"abc"), [("\"abc", S)]);
    }

    #[test]
    fn python_strings_span_lines() {
        assert_lines(
            Lang::Python,
            &["x = \"\"\"first", "still 'string' # not comment", "end\"\"\" + y  # c", "s = 'a\\", "b' + '''", "'''"],
            &[
                &[("\"\"\"first", S)],
                &[("still 'string' # not comment", S)],
                &[("end\"\"\"", S), ("# c", M)],
                &[("'a\\", S)],
                &[("b'", S), ("'''", S)],
                &[("'''", S)],
            ],
        );
        // 没有续行的单引号字符串到行尾为止
        assert_lines(Lang::Python, &["s = 'oops", "pass"], &[&[("'oops", S)], &[("pass", K)]]);
    }

    #[test]
    fn javascript_tokens() {
        assert_eq!(
            one(Lang::JavaScript, "export default async function* gen() {}"),
            [("export", K), ("default", K), ("async", K), ("function", K), ("gen", N)]
        );
        assert_eq!(one(Lang::JavaScript, "class A extends B {"), [("class", K), ("A", N), ("extends", K)]);
        assert_eq!(one(Lang::JavaScript, "const x = { type: 'a', get: 1 };"), [("const", K), ("'a'", S), ("1", C)]);
        // 跟着括号的多半是调用、方法名（RxJS 的 of(…)）；async 例外（箭头函数）
        assert_eq!(
            one(Lang::JavaScript, "static of(x) { return of(1, type[0]); }"),
            [("static", K), ("return", K), ("1", C), ("0", C)]
        );
        assert_eq!(one(Lang::JavaScript, "const f = async (x) => x;"), [("const", K), ("async", K)]);
        assert_eq!(
            one(Lang::JavaScript, "for (const k of [1]) static [Symbol.iterator]() {}"),
            [("for", K), ("const", K), ("of", K), ("1", C), ("static", K)]
        );
        assert_eq!(one(Lang::JavaScript, "obj.delete(); obj?.default"), []);
        assert_eq!(
            one(Lang::JavaScript, "import type { A } from \"./a\";"),
            [("import", K), ("type", K), ("from", K), ("\"./a\"", S)]
        );
        assert_eq!(
            one(Lang::JavaScript, "let re = /a\\/b[/]c/gi.test(s) / 2;"),
            [("let", K), ("/a\\/b[/]c/gi", S), ("2", C)]
        );
        assert_eq!(one(Lang::JavaScript, "return /x/.test(a)"), [("return", K), ("/x/", S)]);
        assert_eq!(
            one(Lang::JavaScript, "const n = 10n + 0xFF + 1_000 + .5;"),
            [("const", K), ("10n", C), ("0xFF", C), ("1_000", C), (".5", C)]
        );
        assert_eq!(one(Lang::JavaScript, "x = null ?? undefined"), [("null", C), ("undefined", C)]);
        assert_eq!(one(Lang::JavaScript, "#!/usr/bin/env node"), [("#!/usr/bin/env node", M)]);
        assert_eq!(one(Lang::JavaScript, "a = b / c / d"), []);
    }

    #[test]
    fn javascript_template_and_block_comment_span_lines() {
        assert_lines(
            Lang::JavaScript,
            &["const a = `x", "${y} // no", "z` + 1; /* start", "still comment", "end */ let b = 'c\\", "d';"],
            &[
                &[("const", K), ("`x", S)],
                &[("${y} // no", S)],
                &[("z`", S), ("1", C), ("/* start", M)],
                &[("still comment", M)],
                &[("end */", M), ("let", K), ("'c\\", S)],
                &[("d'", S)],
            ],
        );
    }

    #[test]
    fn php_tokens() {
        assert_eq!(
            one(Lang::Php, "<?php function &getRef(array $a): ?Foo { return $this->list; }"),
            [("<?php", K), ("function", K), ("getRef", N), ("array", K), ("$a", V), ("return", K), ("$this", V)]
        );
        assert_eq!(
            lex(Lang::Php, LineState::new(1, 0), "echo 'a' . \"b {$c} ${d}\"; // x ?> <b>").0,
            [
                ("echo", K),
                ("'a'", S),
                ("\"b {", S),
                ("$c", V),
                ("} ", S),
                ("${d}", V),
                ("\"", S),
                ("// x ", M),
                ("?>", K)
            ]
        );
        assert_eq!(
            lex(Lang::Php, LineState::new(1, 0), "#[Attr] $x = TRUE; # c").0,
            [("$x", V), ("TRUE", C), ("# c", M)]
        );
        assert_eq!(lex(Lang::Php, LineState::new(1, 0), "Foo::class; new Bar();").0, [("new", K)]);
        // 没有 <?php 之前是 HTML，不着色
        assert_eq!(one(Lang::Php, "<div>$notvar if</div>"), []);
    }

    #[test]
    fn php_html_strings_and_heredoc_span_lines() {
        assert_lines(
            Lang::Php,
            &[
                "<h1><?= $title ?></h1>",
                "<?php",
                "$s = 'multi",
                "line';",
                "echo \"Hi $name\";",
                "$h = <<<EOT",
                "Hi $name it's",
                "  EOT;",
                "$t = 1; /* a",
                "b */ ?>",
                "<p>$x</p>",
            ],
            &[
                &[("<?=", K), ("$title", V), ("?>", K)],
                &[("<?php", K)],
                &[("$s", V), ("'multi", S)],
                &[("line'", S)],
                &[("echo", K), ("\"Hi ", S), ("$name", V), ("\"", S)],
                &[("$h", V)],
                &[("Hi ", S), ("$name", V), (" it's", S)],
                &[("EOT", S)],
                &[("$t", V), ("1", C), ("/* a", M)],
                &[("b */", M), ("?>", K)],
                &[],
            ],
        );
    }

    #[test]
    fn sql_tokens() {
        assert_eq!(
            one(Lang::Sql, "SELECT id, \"name\", `x` FROM users WHERE active = TRUE AND n > 1.5 -- c"),
            [
                ("SELECT", K),
                ("\"name\"", N),
                ("`x`", N),
                ("FROM", K),
                ("WHERE", K),
                ("TRUE", C),
                ("AND", K),
                ("1.5", C),
                ("-- c", M)
            ]
        );
        assert_eq!(
            one(Lang::Sql, "insert into t values ('it''s', N'x', NULL); # c"),
            [("insert", K), ("into", K), ("values", K), ("'it''s'", S), ("N'x'", S), ("NULL", C), ("# c", M)]
        );
        assert_eq!(one(Lang::Sql, "SET @n = @@session.sql_mode;"), [("SET", K), ("@n", V), ("@@session", V)]);
    }

    #[test]
    fn sql_comment_and_string_span_lines() {
        assert_lines(
            Lang::Sql,
            &["SELECT 1; /* a", "DROP TABLE x;", "*/ SELECT 'a", "b' AS t;"],
            &[
                &[("SELECT", K), ("1", C), ("/* a", M)],
                &[("DROP TABLE x;", M)],
                &[("*/", M), ("SELECT", K), ("'a", S)],
                &[("b'", S), ("AS", K)],
            ],
        );
    }

    #[test]
    fn xml_tags_attributes_and_entities() {
        assert_eq!(
            one(Lang::Xml, "<?xml version=\"1.0\" encoding=\"UTF-8\"?>"),
            [("xml", K), ("version", N), ("\"1.0\"", S), ("encoding", N), ("\"UTF-8\"", S)]
        );
        assert_eq!(one(Lang::Xml, "<!DOCTYPE html>"), [("DOCTYPE", K)]);
        assert_eq!(
            one(Lang::Xml, "<a href=\"/x?a=1&amp;b=2\" class=btn>Fish &amp; Chips &#169; &x</a>"),
            [
                ("a", K),
                ("href", N),
                ("\"/x?a=1&amp;b=2\"", S),
                ("class", N),
                ("btn", S),
                ("&amp;", C),
                ("&#169;", C),
                ("a", K)
            ]
        );
        assert_eq!(one(Lang::Xml, "<script>if (a<b) x();</script> <b>"), [("script", K), ("script", K), ("b", K)]);
        assert_eq!(one(Lang::Xml, "<![CDATA[ <not> ]]> <b/>"), [("b", K)]);
        assert_eq!(one(Lang::Xml, "1 < 2 & 3"), []);
    }

    #[test]
    fn xml_comment_and_tag_span_lines() {
        assert_lines(
            Lang::Xml,
            &["<!-- a", "<b> -->", "<img", "  src=\"a.png\"", "  alt='x", "y'/><i>", "<style", ">a<b</style>"],
            &[
                &[("<!-- a", M)],
                &[("<b> -->", M)],
                &[("img", K)],
                &[("src", N), ("\"a.png\"", S)],
                &[("alt", N), ("'x", S)],
                &[("y'", S), ("i", K)],
                &[("style", K)],
                &[("style", K)],
            ],
        );
    }

    #[test]
    fn markdown_blocks_and_inline() {
        assert_eq!(one(Lang::Markdown, "## Install  "), [("## Install", K)]);
        assert_eq!(one(Lang::Markdown, "#hashtag"), []);
        assert_eq!(
            one(Lang::Markdown, "> - item with `code` and [link](https://x.y/z \"t\")"),
            [(">", N), ("-", N), ("`code`", S), ("https://x.y/z", S)]
        );
        assert_eq!(one(Lang::Markdown, "12. step"), [("12.", N)]);
        assert_eq!(one(Lang::Markdown, "    * nested"), [("*", N)]);
        assert_eq!(one(Lang::Markdown, "---"), []);
        assert_eq!(one(Lang::Markdown, "* * *"), []);
        assert_eq!(one(Lang::Markdown, "`` a ` b `` and ` x"), [("`` a ` b ``", S)]);
        assert_eq!(one(Lang::Markdown, "*emphasis* is plain"), []);
        // 开头的 ``` 没收尾（扫到行尾记下各串的位置），中间一段代码扫得短，后面的 ` e ` 照样认
        assert_eq!(one(Lang::Markdown, "``` a `` b ` c `` d ` e ` f"), [("`` b ` c ``", S), ("` e `", S)]);
        // 转义的反引号不算开头
        assert_eq!(one(Lang::Markdown, "\\`a` b`"), [("` b`", S)]);
    }

    #[test]
    fn markdown_fenced_code_until_closing_fence() {
        assert_lines(
            Lang::Markdown,
            &["# Title", "```sh", "# not a heading", "```", "after `code`", "~~~~", "~~~", "~~~~~", "- x"],
            &[
                &[("# Title", K)],
                &[("```sh", S)],
                &[("# not a heading", S)],
                &[("```", S)],
                &[("`code`", S)],
                &[("~~~~", S)],
                &[("~~~", S)],
                &[("~~~~~", S)],
                &[("-", N)],
            ],
        );
    }

    #[test]
    fn lua_tokens() {
        assert_eq!(one(Lang::Lua, "function M.util:helper(a)"), [("function", K), ("M.util:helper", N)]);
        assert_eq!(one(Lang::Lua, "local function f() end"), [("local", K), ("function", K), ("f", N), ("end", K)]);
        assert_eq!(
            one(Lang::Lua, "local x = nil or 0x1p4 + 3.5e-1 -- c"),
            [("local", K), ("nil", C), ("or", K), ("0x1p4", C), ("3.5e-1", C), ("-- c", M)]
        );
        assert_eq!(
            one(Lang::Lua, "print(\"a\" .. 'b' .. [[c]], 1..2)"),
            [("\"a\"", S), ("'b'", S), ("[[c]]", S), ("1", C), ("2", C)]
        );
        assert_eq!(one(Lang::Lua, "t[ [=[x]=] ] = 1"), [("[=[x]=]", S), ("1", C)]);
    }

    #[test]
    fn lua_long_brackets_keep_their_level() {
        assert_lines(
            Lang::Lua,
            &["local s = [==[", "a ]] b ]=] c", "]==] .. \"x\"", "--[[ note", "still ]=]", "]] return"],
            &[
                &[("local", K), ("[==[", S)],
                &[("a ]] b ]=] c", S)],
                &[("]==]", S), ("\"x\"", S)],
                &[("--[[ note", M)],
                &[("still ]=]", M)],
                &[("]]", M), ("return", K)],
            ],
        );
    }

    /// 各种容易出错的行：没收尾的引号、孤零零的 $ 和 \、各语言跨行的开头、中文和 emoji、\r。
    const NASTY: &[&str] = &[
        "", " ", "\t", "\r", "\\", "\\\r", "$", "${", "${a", "$(", "$((", "$'", "$\"", "\"", "'", "`", "```", "~~~",
        "\"\"\"", "'''", "<", "<!--", "-->", "<![CDATA[", "<a b=\"c", "<a\tb='😀", "</", "<!", "<?", "<?php", "<?=",
        "?>", "&", "&#", "&#x;", "&amp", "[==[", "]==]", "[[", "]]", "--[[", "--[=[", "/*", "*/", "//", "#", "# 注释",
        "--", "key:", "key: |", "- ", "-", "|", ">-", "&a", "*a", "!", "@", "%", "%%", "%中", "0x", "0x1p", "1e",
        "1e+", ".5", "1_", "..", "{{", "}}", "{", "}", ";", "\\中", "'\\中'", "x = \"未闭合", "名字 = '值",
        "😀 = \"😀$😀\"", "echo \"$(😀\" `", "location ~* 中文$ {", "location", "~", "${中}", "$中文", "a\\", "<<EOF",
        "<<-'E O'", "cat <<\"中\"", "<<<X", "<<<'中'", "FROM", "RUN \\", "ENV A=1 \\ ", "def 名字():", "match", "case 中:",
        "function", "function*", "/re[/]x/", "/", "[section", "[a.\"b\"]", "a.b = \"\"\"x", "x = '''", "#!/bin/sh",
        "\u{feff}key = 1", "é", "\u{1F600}\u{200D}\u{2764}\u{FE0F}", "<script", "<style>", "</script>", "= \"",
        "a: [b, {c: 'd", "1979-05-27T", "0x_", "\\\"", "'\\'", "\"\\\"", "<<", "<<-", "\\\\", "N'", "@@", "#[",
        "?->", "::", "--[==[", "]=]", "[=", "-- ", "> > -", "1.", "1)", "[x](", "](", "``", "`` x `",
    ];

    /// 一行扫两遍（同一个开头状态）结果一样，并且守约定。
    fn lex_checked(lang: Lang, state: LineState, line: &str) -> LineState {
        let mut first = Vec::new();
        let next = lex_line(lang, state, line, &mut first);
        check(line, &first);
        let mut second = Vec::new();
        assert_eq!(lex_line(lang, state, line, &mut second), next, "{lang:?} 同一行两次的状态不一样：{line:?}");
        assert_eq!(first, second, "{lang:?} 同一行两次的结果不一样：{line:?}");
        next
    }

    #[test]
    fn nasty_lines_never_break_the_contract() {
        let mut lines: Vec<String> = NASTY.iter().map(|s| s.to_string()).collect();
        for a in NASTY {
            for b in NASTY {
                lines.push(format!("{a}{b}"));
                lines.push(format!("{a} {b}"));
            }
        }
        let odd_states = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 15, 0x10, 0x14, 0x34, 0x44, 0x1FF, 0xFFFF_FF01, 0xFFFF_FFFF, 0x7000_0004, 0x1000_0000, 0x5000_0001];
        for lang in ALL_LANGS {
            // 接着状态一行行扫，收集见过的状态
            let mut seen = vec![LineState::default()];
            let mut state = LineState::default();
            for line in &lines {
                state = lex_checked(lang, state, line);
                if !seen.contains(&state) && seen.len() < 64 {
                    seen.push(state);
                }
            }
            seen.extend(odd_states.map(LineState));
            for &state in &seen {
                for line in NASTY {
                    lex_checked(lang, state, line);
                }
            }
        }
    }

    /// 随机拼出来的行（引号、反斜杠、$、括号、尖括号、注释符、多字节字混在一起，比上面两两拼的长）接着状态扫下去：
    /// 专抓切片越界、切进多字节字中间这类上面那些行没碰到的。随机数是固定种子的 xorshift，每次一样。
    #[test]
    fn random_lines_never_break_the_contract() {
        const PIECES: &[&str] = &[
            "\"", "'", "`", "\\", "$", "{", "}", "(", ")", "[", "]", "<", ">", "#", "/", "*", "-", "=", ":", ";", ",", "!", "?", "%", "@",
            "&", "|", "~", "^", ".", "0", "9", "x", "e", "E", "_", "a", "if", "end", "EOF", "<<", "--", "//", "/*", "*/", "<!--", "-->",
            "\"\"\"", "${", "$(", "```", "[[", "]]", "<?", "?>", " ", "  ", "\t", "é", "中", "😀", "\u{301}", "\r",
        ];
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut next = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let lines: Vec<String> = (0..3000)
            .map(|_| {
                let len = (next() % 24) as usize;
                (0..len).map(|_| PIECES[(next() % PIECES.len() as u64) as usize]).collect()
            })
            .collect();
        for lang in ALL_LANGS {
            let mut state = LineState::default();
            for line in &lines {
                state = lex_checked(lang, state, line);
            }
        }
    }

    #[test]
    fn carriage_return_at_line_end_is_never_colored() {
        let samples = [
            "key = \"value\"", "# comment", "\"unterminated", "x: |", "<a b=\"c\">", "```", "SELECT 'a'", "--[[ x",
            "$HOME", "def f(): pass", "`tpl", "/* c", "[s]", "a\\",
        ];
        for lang in ALL_LANGS {
            for sample in samples {
                let with_cr = format!("{sample}\r");
                let (plain, plain_next) = lex(lang, LineState::default(), sample);
                let (crlf, crlf_next) = lex(lang, LineState::default(), &with_cr);
                assert_eq!(plain, crlf, "{lang:?} 行尾的 \\r 改变了结果：{sample:?}");
                assert_eq!(plain_next, crlf_next, "{lang:?} 行尾的 \\r 改变了状态：{sample:?}");
            }
        }
    }

    #[test]
    fn long_pathological_lines_stay_linear() {
        let pieces = [
            "${", "`", "[=[", "]=", "\"\\", "<!--", "&#", "$", "'", "/*", "<<E ", "--[[", "@", "](", "``a", "(/[", "\\``x",
            "{a ", "[a ", "a: [", "\"a\": ", "a=", "<a b=", "f'", "`${", "<<<E ", "$(", "((", "~ ", "N'", "%",
        ];
        // 每行约 60 KB：线性的扫一遍几毫秒，平方的要几秒
        let mut lines: Vec<String> = pieces.iter().map(|piece| piece.repeat(60_000 / piece.len())).collect();
        // 长度一个比一个长的反引号串，都没有收尾
        lines.push((1..300).map(|k| "`".repeat(k) + "a").collect());
        for line in &lines {
            let piece = &line[..line.len().min(8)];
            for lang in ALL_LANGS {
                // 第二个状态：PHP 是代码里、其他语言多半是字符串或注释里
                for state in [LineState::default(), LineState(1)] {
                    let started = std::time::Instant::now();
                    lex_checked(lang, state, line);
                    let took = started.elapsed();
                    assert!(took.as_millis() < 1000, "{lang:?} 从 {state:?} 扫 {piece:?}… 这一长行用了 {took:?}");
                }
            }
        }
    }
}

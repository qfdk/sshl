//! nginx 配置的格式化：没有现成的格式化器，自己按大括号重排缩进。不递归（一行一行扫，层数是个计数），嵌套多深都不会把栈撑爆。

use crate::{Error, Indent};

/// nginx 配置：只重排每行的缩进（按大括号的层数），去掉行尾空白，别的一个字不动——指令之间对齐用的空格、注释、空行都照留。
/// 大括号照 nginx 自己的读法认（`ngx_conf_read_token`）：引号里的、注释里的、`${变量}` 的不算，词中间的 `}` 也不算。
/// 没写完的一条指令（log_format 换行接着写的几行）跟着第一行挪，相对的对齐不变；引号里跨行的字符串一个字都不碰。
/// `*_by_lua_block { }` 里是 Lua：大括号按 Lua 的字符串、注释认（同 lua-nginx-module），整块跟着开块那一行挪，里面的缩进不改。
pub(crate) fn format(text: &str, indent: Indent) -> Result<String, Error> {
    let step = indent.width.max(1);
    let mut scan = NginxScanner::default();
    let mut out = String::with_capacity(text.len() + text.len() / 16);
    // 没写完的那条指令：第一行原来的、现在的缩进（列）
    let mut statement: Option<(usize, usize)> = None;
    // Lua 块里的行挪多少列
    let mut lua_shift = 0isize;
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            out.push('\n');
        }
        let starts_in_string = scan.in_string();
        let starts_in_lua = scan.in_lua();
        let depth_before = scan.depth;
        let body = line.trim_start_matches([' ', '\t']);
        let leading = line.len() - body.len();
        let old = columns(&line[..leading], step);
        let scanned = scan.line(line, index + 1)?;
        if starts_in_string {
            out.push_str(line);
            continue;
        }
        // 行尾停在字符串里：结尾的空白是字符串的一部分
        let body = if scan.in_string() { body } else { body.trim_end_matches([' ', '\t']) };
        if body.is_empty() {
            continue;
        }
        let new = if starts_in_lua && scanned.lua_closed_at != Some(leading) {
            old.saturating_add_signed(lua_shift)
        } else if body.starts_with('}') {
            depth_before.saturating_sub(leading_closers(body)) * step
        } else if let Some((first_old, first_new)) = statement {
            if body.starts_with('{') {
                first_new
            } else if old > first_old {
                first_new + (old - first_old)
            } else {
                first_new + step
            }
        } else {
            depth_before * step
        };
        out.push_str(&indentation(new, indent));
        out.push_str(body);
        if scanned.lua_opened {
            lua_shift = new as isize - old as isize;
        }
        statement = if scan.unfinished() { statement.or(Some((old, new))) } else { None };
    }
    if let Some(line) = scan.quote_line() {
        return Err(Error::UnclosedQuote(line));
    }
    if scan.depth > 0 {
        return Err(Error::MissingBraces(scan.depth));
    }
    Ok(out)
}

/// 行首有几个 `}`（这一行先退几层）。
fn leading_closers(body: &str) -> usize {
    body.bytes().take_while(|&b| matches!(b, b'}' | b' ' | b'\t')).filter(|&b| b == b'}').count()
}

/// 行首空白占几列（制表符按缩进宽度算）。
fn columns(whitespace: &str, tab_width: usize) -> usize {
    whitespace.chars().map(|c| if c == '\t' { tab_width } else { 1 }).sum()
}

/// 缩进 `columns` 列：用制表符的文件先用制表符，零头用空格。
fn indentation(columns: usize, indent: Indent) -> String {
    if indent.tabs {
        let width = indent.width.max(1);
        let mut out = "\t".repeat(columns / width);
        out.push_str(&" ".repeat(columns % width));
        out
    } else {
        " ".repeat(columns)
    }
}

/// `[[`、`[==[`（Lua 的长字符串、长注释的开头）：返回等号的个数。
fn long_bracket_open(bytes: &[u8]) -> Option<usize> {
    if bytes.first() != Some(&b'[') {
        return None;
    }
    let level = bytes[1..].iter().take_while(|&&b| b == b'=').count();
    (bytes.get(1 + level) == Some(&b'[')).then_some(level)
}

fn long_bracket_closes(bytes: &[u8], level: usize) -> bool {
    bytes.len() >= level + 2 && bytes[0] == b']' && bytes[1..=level].iter().all(|&b| b == b'=') && bytes[level + 1] == b']'
}

#[derive(Default)]
struct NginxScanner {
    depth: usize,
    /// 在 nginx 的引号字符串里：引号和它从第几行开始
    quote: Option<(u8, usize)>,
    /// 这一条指令到现在有几个词、第一个词（看是不是 `*_by_lua_block`）
    words: usize,
    first: String,
    /// 在 `*_by_lua_block` 里
    lua: Option<LuaBlock>,
}

struct LuaBlock {
    depth: usize,
    open: LuaOpen,
}

enum LuaOpen {
    Code,
    Quote(u8),
    /// 长字符串或长注释，等号的个数
    Long(usize),
}

#[derive(Default)]
struct Scanned {
    lua_opened: bool,
    /// Lua 块在这一行的第几个字节结束
    lua_closed_at: Option<usize>,
}

impl NginxScanner {
    fn in_lua(&self) -> bool {
        self.lua.is_some()
    }

    fn in_string(&self) -> bool {
        self.quote.is_some() || self.lua.as_ref().is_some_and(|lua| !matches!(lua.open, LuaOpen::Code))
    }

    fn quote_line(&self) -> Option<usize> {
        self.quote.map(|(_, line)| line)
    }

    /// 还有一条指令没写完（后面没有 `;` `{` `}`）。
    fn unfinished(&self) -> bool {
        self.words > 0
    }

    fn end_statement(&mut self) {
        self.words = 0;
        self.first.clear();
    }

    fn line(&mut self, line: &str, number: usize) -> Result<Scanned, Error> {
        let bytes = line.as_bytes();
        let mut scanned = Scanned::default();
        // 是不是在词的边界上（换行也是空白）
        let mut boundary = true;
        let mut i = 0;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(lua) = self.lua.as_mut() {
                match lua.open {
                    LuaOpen::Quote(quote) => {
                        if b == quote {
                            lua.open = LuaOpen::Code;
                        }
                        i += if b == b'\\' { 2 } else { 1 };
                    }
                    LuaOpen::Long(level) => {
                        if long_bracket_closes(&bytes[i..], level) {
                            lua.open = LuaOpen::Code;
                            i += level + 2;
                        } else {
                            i += 1;
                        }
                    }
                    LuaOpen::Code => match b {
                        b'-' if bytes.get(i + 1) == Some(&b'-') => match long_bracket_open(&bytes[i + 2..]) {
                            Some(level) => {
                                lua.open = LuaOpen::Long(level);
                                i += 2 + level + 2;
                            }
                            // 行注释
                            None => break,
                        },
                        b'[' if long_bracket_open(&bytes[i..]).is_some() => {
                            let level = long_bracket_open(&bytes[i..]).unwrap_or_default();
                            lua.open = LuaOpen::Long(level);
                            i += level + 2;
                        }
                        b'"' | b'\'' => {
                            lua.open = LuaOpen::Quote(b);
                            i += 1;
                        }
                        b'{' => {
                            lua.depth += 1;
                            i += 1;
                        }
                        b'}' => {
                            lua.depth -= 1;
                            if lua.depth == 0 {
                                self.lua = None;
                                self.depth -= 1;
                                scanned.lua_closed_at = Some(i);
                                boundary = true;
                            }
                            i += 1;
                        }
                        _ => i += 1,
                    },
                }
                continue;
            }
            if let Some((quote, _)) = self.quote {
                if b == quote {
                    self.quote = None;
                }
                i += if b == b'\\' { 2 } else { 1 };
                continue;
            }
            match b {
                b' ' | b'\t' | b'\r' => boundary = true,
                b'#' if boundary => break,
                b'"' | b'\'' if boundary => {
                    self.quote = Some((b, number));
                    self.words += 1;
                    boundary = false;
                }
                b';' => {
                    self.end_statement();
                    boundary = true;
                }
                // `${name}` 里的不是块
                b'{' if !(i > 0 && bytes[i - 1] == b'$') => {
                    if self.first.ends_with("_by_lua_block") {
                        self.lua = Some(LuaBlock { depth: 1, open: LuaOpen::Code });
                        scanned.lua_opened = true;
                    }
                    self.depth += 1;
                    self.end_statement();
                    boundary = true;
                }
                b'}' if boundary => {
                    if self.depth == 0 {
                        return Err(Error::ExtraBrace(number));
                    }
                    self.depth -= 1;
                    self.end_statement();
                }
                _ => {
                    if boundary {
                        self.words += 1;
                    }
                    if self.words == 1 {
                        self.first.push(b as char);
                    }
                    boundary = false;
                    if b == b'\\' {
                        i += 1;
                    }
                }
            }
            i += 1;
        }
        Ok(scanned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOUR: Indent = Indent { width: 4, tabs: false };
    const TWO: Indent = Indent { width: 2, tabs: false };

    #[test]
    fn nginx_is_reindented_by_its_braces() {
        let text = "http {\nserver {\n  listen 80;\n        location / {\n    root /var/www;   \n}\n}\n}\n";
        assert_eq!(
            format(text, FOUR).unwrap(),
            "http {\n    server {\n        listen 80;\n        location / {\n            root /var/www;\n        }\n    }\n}\n"
        );
    }

    /// 默认 nginx.conf 里的 log_format：接着写的几行跟着第一行挪，对齐不变。
    #[test]
    fn nginx_continuation_lines_keep_their_alignment() {
        let text = "http {\n        log_format  main  '$remote_addr - $remote_user '\n                          '\"$request\" $status';\n  access_log  /var/log/nginx/access.log  main;\n}\n";
        assert_eq!(
            format(text, FOUR).unwrap(),
            "http {\n    log_format  main  '$remote_addr - $remote_user '\n                      '\"$request\" $status';\n    access_log  /var/log/nginx/access.log  main;\n}\n"
        );
    }

    /// 引号里、注释里、`${变量}` 的大括号不算；词中间的 `}` 也不算。
    #[test]
    fn nginx_braces_are_read_the_way_nginx_reads_them() {
        let text = "server {\n# 注释 {\nreturn 200 \"{ok}\";\nset $a ${host}x}y;\nlocation ~ \"^/a{2}$\" {\nreturn 404;\n}\n}\n";
        assert_eq!(
            format(text, TWO).unwrap(),
            "server {\n  # 注释 {\n  return 200 \"{ok}\";\n  set $a ${host}x}y;\n  location ~ \"^/a{2}$\" {\n    return 404;\n  }\n}\n"
        );
    }

    /// 跨行的字符串一个字都不碰（行首行尾的空白都是字符串的一部分）。
    #[test]
    fn nginx_multiline_strings_are_left_alone() {
        let text = "location / {\nreturn 200 'line one  \n   line two';\n}\n";
        assert_eq!(format(text, FOUR).unwrap(), "location / {\n    return 200 'line one  \n   line two';\n}\n");
    }

    /// Lua 块整块跟着挪，里面的缩进不改；Lua 字符串、注释里的大括号不算。
    #[test]
    fn nginx_lua_blocks_move_as_a_whole() {
        let text = "server {\n        location / {\n            content_by_lua_block {\n                local t = { a = \"}\" } -- }\n                if t then\n                    ngx.say([[ } ]])\n                end\n            }\n        }\n}\n";
        assert_eq!(
            format(text, FOUR).unwrap(),
            "server {\n    location / {\n        content_by_lua_block {\n            local t = { a = \"}\" } -- }\n            if t then\n                ngx.say([[ } ]])\n            end\n        }\n    }\n}\n"
        );
    }

    #[test]
    fn nginx_allman_braces_and_tabs() {
        let text = "server\n{\nlisten 80;\n}\n";
        assert_eq!(format(text, FOUR).unwrap(), "server\n{\n    listen 80;\n}\n");
        let tabs = Indent { width: 4, tabs: true };
        assert_eq!(format("a {\n  b {\n c;\n }\n}\n", tabs).unwrap(), "a {\n\tb {\n\t\tc;\n\t}\n}\n");
    }

    #[test]
    fn unbalanced_nginx_is_an_error() {
        assert_eq!(format("a {\n}\n}\n", FOUR), Err(Error::ExtraBrace(3)));
        assert_eq!(format("a {\nb {\n", FOUR), Err(Error::MissingBraces(2)));
        assert_eq!(format("a 'b;\n", FOUR), Err(Error::UnclosedQuote(1)));
    }

    /// 已经排好的配置格式化后一个字节都不变。
    #[test]
    fn formatted_nginx_stays_the_same() {
        let text = "user nginx;\n\nevents {\n    worker_connections 1024;\n}\n\nhttp {\n    server {\n        listen 443 ssl;\n        location / {\n            proxy_pass http://127.0.0.1:3000;\n        }\n    }\n}\n";
        assert_eq!(format(text, FOUR).unwrap(), text);
    }
}

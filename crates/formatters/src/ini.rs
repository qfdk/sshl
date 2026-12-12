//! 「键 = 值」这一类配置（INI 一家）的格式化，自己写的：没有现成的，各家的规矩也不一样（`Dialect`）。
//! 只动读它的程序不看的空白：git、systemd、OpenSSH 不看行首缩进、`=` 两边和行尾的空白，照它们自己的写法排
//! （规矩照各自读配置的源码：git 的 config.c、systemd 的 conf-parser.c、OpenSSH 的 readconf.c）；
//! 别的 INI（php.ini、my.cnf、supervisor……）连缩进都不动：Python 的 configparser 里比键缩进得多的行是上一个值的续行。
//! 原样不动的：续行（行尾的 `\`、configparser 缩进的续行、跨行的引号、TOML 的多行字符串，里面的空白是值的一部分）、读的程序会报错的行。
//! 注释只去行尾空白：被注释掉的设置常故意顶格写（`#   ForwardAgent no`，去掉 # 正好对齐）。
//! `=` 两边照文件里多的写法，对齐用的空白（`pid-file\t= …` 的制表符）留着，只补没有的。多个空行并成一个，开头结尾的空行去掉，最后一行带换行。
//! 空白只认空格、制表符、回车（`blank`）。

use std::borrow::Cow;
use std::cmp::Ordering;

use sshl_format::Indent;

/// 哪一家的配置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dialect {
    /// git 的配置：变量缩进一格（照缩进了的变量多用的那种，一个都没缩进的用制表符，同 `git config` 写出来的），`名 = 值`。
    Git,
    /// systemd 的单元和配置：一律顶格，`键=值`。
    Systemd,
    /// OpenSSH 的 ssh_config / sshd_config：`Host`、`Match` 顶格，下面的设置缩进一格。
    Ssh,
    /// 别的：有 `[节]` 的补齐 `=` 两边的空白；连节都没有的（不知道是哪一家的）只收拾行尾空白和空行。
    Ini,
}

pub fn format(dialect: Dialect, text: &str, indent: Indent) -> String {
    match dialect {
        Dialect::Git => git(text),
        Dialect::Systemd => systemd(text),
        Dialect::Ssh => ssh(text, indent),
        Dialect::Ini => ini(text),
    }
}

/// 排的时候一行是什么。
enum Item<'a> {
    /// 空行：多个并成一个，开头结尾的去掉。
    Blank,
    /// 原样留着（续行、读的程序会报错的行），空的也不并。
    Kept(&'a str),
    /// 排好了的。
    Text(Cow<'a, str>),
    /// `键 = 值`：等整个文件看完、定了 `=` 两边的写法再写。
    Entry(Entry<'a>),
}

/// 一行 `键 = 值`：缩进、键、`=` 左右的空白、值（前面的空白去掉了，后面能去的去掉了）。只有键没有 `=` 的（git 的布尔值）`bare`。
struct Entry<'a> {
    lead: &'a str,
    key: &'a str,
    left: &'a str,
    right: &'a str,
    value: &'a str,
    bare: bool,
}

/// `=` 两边的写法。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Spacing {
    /// `键 = 值`
    Spaced,
    /// `键=值`
    Tight,
    /// 照原样（文件里两种一样多）。
    AsIs,
}

impl Entry<'_> {
    /// 这一行是哪种写法；只有一边有空白的不算。
    fn spacing(&self) -> Option<Spacing> {
        if self.bare {
            None
        } else if !self.left.is_empty() && (!self.right.is_empty() || self.value.is_empty()) {
            Some(Spacing::Spaced)
        } else if self.left.is_empty() && self.right.is_empty() {
            Some(Spacing::Tight)
        } else {
            None
        }
    }

    fn render(&self, lead: &str, spacing: Spacing) -> String {
        if self.bare {
            return format!("{lead}{}", self.key);
        }
        let (left, right) = match spacing {
            Spacing::Tight => ("", ""),
            // 左边原来有空白的留着（可能是对齐用的），右边一个空格
            Spacing::Spaced => (if self.left.is_empty() { " " } else { self.left }, " "),
            Spacing::AsIs => (self.left, self.right),
        };
        let right = if self.value.is_empty() { "" } else { right };
        format!("{lead}{}{left}={right}{}", self.key, self.value)
    }
}

/// 写出来：`Entry` 按文件里多的写法（一样多用 `tie`），缩进由 `lead` 给。
fn render<'a, 'b>(items: Vec<Item<'a>>, tie: Spacing, lead: impl Fn(&Entry<'a>) -> &'b str) -> String {
    let (mut spaced, mut tight) = (0usize, 0usize);
    for item in &items {
        if let Item::Entry(entry) = item {
            match entry.spacing() {
                Some(Spacing::Spaced) => spaced += 1,
                Some(Spacing::Tight) => tight += 1,
                _ => {}
            }
        }
    }
    let spacing = match spaced.cmp(&tight) {
        Ordering::Greater => Spacing::Spaced,
        Ordering::Less => Spacing::Tight,
        Ordering::Equal => tie,
    };
    let mut out = String::new();
    let mut blank = false;
    for item in items {
        let line = match item {
            Item::Blank => {
                blank = !out.is_empty();
                continue;
            }
            Item::Kept(line) => Cow::Borrowed(line),
            Item::Text(line) => line,
            Item::Entry(entry) => Cow::Owned(entry.render(lead(&entry), spacing)),
        };
        if blank {
            out.push('\n');
            blank = false;
        }
        out.push_str(&line);
        out.push('\n');
    }
    out
}

/// 行首行尾算空白的：空格、制表符、回车，几家都跳过的只有这几个。换页、竖制表符 git、systemd 当成字，
/// 全角空格、不换行空格更是值的一部分，不动。
fn blank(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\r')
}

/// 出现得最多的那个，一样多的取先出现的。
fn majority<'a>(all: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    let mut counts: Vec<(&str, usize)> = Vec::new();
    for one in all {
        match counts.iter_mut().find(|(seen, _)| *seen == one) {
            Some((_, count)) => *count += 1,
            None => counts.push((one, 1)),
        }
    }
    // max_by_key 一样大时取最后一个，所以倒着找
    counts.into_iter().rev().max_by_key(|&(_, count)| count).map(|(one, _)| one)
}

/// 行尾是不是一个没被转义的 `\`（接着下一行）：结尾连着的反斜杠是奇数个。
fn continues(line: &str) -> bool {
    line.bytes().rev().take_while(|&b| b == b'\\').count() % 2 == 1
}

/// 去掉行尾空白；去掉后会变成续行的（`\` 后面跟着空白，读的程序不当续行）不去，返回 None。
fn trim_end(line: &str) -> Option<&str> {
    let trimmed = line.trim_end_matches(blank);
    (continues(trimmed) == continues(line)).then_some(trimmed)
}

/// 行首空白有多长。
fn lead_len(line: &str) -> usize {
    line.len() - line.trim_start_matches(blank).len()
}

/// `键 = 值` 拆开（`eq` 是 `=` 在 `body` 里的位置，`body` 行尾已经去掉了空白）。
fn split_entry<'a>(lead: &'a str, body: &'a str, eq: usize) -> Entry<'a> {
    let key_part = &body[..eq];
    let key = key_part.trim_end_matches(blank);
    let after = &body[eq + 1..];
    let value = after.trim_start_matches(blank);
    Entry { lead, key, left: &key_part[key.len()..], right: &after[..after.len() - value.len()], value, bare: false }
}

/// git 的值读到行尾的样子（同 git 的 parse_value）。
#[derive(PartialEq, Eq)]
enum GitEnd {
    Done,
    /// 行尾的 `\`：下一行接着是这个值。
    Continues,
    /// git 会报错：引号没配上就换行了、不认识的转义（`\` 后面跟着空格这些）。
    Broken,
}

/// 读一行值；`quote` 是这一行开头在不在引号里（续行接着上一行的）。
fn git_value(value: &str, quote: &mut bool) -> GitEnd {
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => match chars.next() {
                None => return GitEnd::Continues,
                Some('t' | 'b' | 'n' | '\\' | '"') => {}
                Some(_) => return GitEnd::Broken,
            },
            '"' => *quote = !*quote,
            // 注释：后面的都不算，行尾的 `\` 也不接下一行
            '#' | ';' if !*quote => return GitEnd::Done,
            _ => {}
        }
    }
    if *quote { GitEnd::Broken } else { GitEnd::Done }
}

/// `[节 "子节"]` 的 `]` 后面那个位置（子节在引号里，可以有转义）。
fn section_end(body: &str) -> Option<usize> {
    let mut quote = false;
    let mut chars = body.char_indices().skip(1);
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' if quote => {
                chars.next();
            }
            '"' => quote = !quote,
            ']' if !quote => return Some(i + 1),
            _ => {}
        }
    }
    None
}

/// git 的一行变量：`名`（布尔值）或 `名 = 值`，名字是字母开头的字母、数字、`-`。读不懂的（git 会报错）是 None。
/// 返回变量、值是不是接着下一行、行尾在不在引号里。
fn git_entry<'a>(lead: &'a str, body: &'a str) -> Option<(Entry<'a>, bool, bool)> {
    let name_end = body.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-')).unwrap_or(body.len());
    let (key, after) = body.split_at(name_end);
    // 名字和 `=` 之间 git 只跳过空格、制表符
    let rest = after.trim_start_matches([' ', '\t']);
    let left = &after[..after.len() - rest.len()];
    if rest.is_empty() {
        return Some((Entry { lead, key, left: "", right: "", value: "", bare: true }, false, false));
    }
    let value_part = rest.strip_prefix('=')?;
    let value = value_part.trim_start_matches([' ', '\t', '\r']);
    let right = &value_part[..value_part.len() - value.len()];
    let mut quote = false;
    let (value, continues) = match git_value(value, &mut quote) {
        GitEnd::Broken => return None,
        GitEnd::Continues => (value, true),
        GitEnd::Done => (value.trim_end_matches([' ', '\t', '\r']), false),
    };
    Some((Entry { lead, key, left, right, value, bare: false }, continues, quote))
}

/// git：节顶格，变量缩进一格，`名 = 值`（一样多时）。
fn git(text: &str) -> String {
    let mut items = Vec::new();
    let mut continued = false;
    let mut quote = false;
    let mut in_section = false;
    for line in text.lines() {
        if continued {
            // 续行：开头的空白也是值的一部分
            continued = git_value(line, &mut quote) == GitEnd::Continues;
            items.push(Item::Kept(line));
            continue;
        }
        let body = line.trim_start_matches(blank);
        let lead = &line[..line.len() - body.len()];
        match body.chars().next() {
            None => items.push(Item::Blank),
            Some('#' | ';') => items.push(Item::Text(Cow::Borrowed(line.trim_end_matches(blank)))),
            Some('[') => match section_end(body) {
                Some(end) => {
                    in_section = true;
                    let after = body[end..].trim_start_matches(blank);
                    if after.is_empty() || after.starts_with(['#', ';']) {
                        items.push(Item::Text(Cow::Borrowed(body.trim_end_matches(blank))));
                    } else {
                        // 节后面同一行接着写了变量（git 认）：原样留着，看它的值接不接下一行
                        items.push(Item::Kept(line));
                        quote = false;
                        continued = after.split_once('=').is_some_and(|(_, value)| git_value(value, &mut quote) == GitEnd::Continues);
                    }
                }
                None => items.push(Item::Kept(line)),
            },
            Some(c) if c.is_ascii_alphabetic() && in_section => match git_entry(lead, body) {
                Some((entry, continues, open)) => {
                    continued = continues;
                    quote = open;
                    items.push(Item::Entry(entry));
                }
                None => items.push(Item::Kept(line)),
            },
            // 节外面的变量、别的字符开头的：git 会报错，不动
            Some(_) => items.push(Item::Kept(line)),
        }
    }
    // 缩进一格是什么：缩进了的变量多用的那种。不看编辑器量的：它把续行也算进去，续行的空白是值的一部分、不跟着变，
    // 续行多的文件排完再排一遍会换一种缩进。一个变量都没缩进的用制表符，同 `git config` 写的。
    let unit = majority(items.iter().filter_map(|item| match item {
        Item::Entry(entry) if !entry.lead.is_empty() => Some(entry.lead),
        _ => None,
    }))
    .unwrap_or("\t");
    render(items, Spacing::Spaced, |_| unit)
}

/// systemd：一律顶格，`键=值`（一样多时）。
fn systemd(text: &str) -> String {
    let mut items = Vec::new();
    let mut continued = false;
    for line in text.lines() {
        let body = line.trim_matches(blank);
        if continued {
            // 续行：夹在中间的注释行 systemd 跳过，第一行不是注释的接到上一行后面（连开头的空白）
            items.push(Item::Kept(line));
            if !body.starts_with(['#', ';']) {
                continued = continues(line);
            }
            continue;
        }
        if body.is_empty() {
            items.push(Item::Blank);
            continue;
        }
        if body.starts_with(['#', ';']) {
            items.push(Item::Text(Cow::Borrowed(line.trim_end_matches(blank))));
            continue;
        }
        let Some(trimmed) = trim_end(line) else {
            items.push(Item::Kept(line));
            continue;
        };
        continued = continues(trimmed);
        let body = trimmed.trim_start_matches(blank);
        match body.find('=') {
            Some(eq) if !body.starts_with('[') => items.push(Item::Entry(split_entry("", body, eq))),
            _ => items.push(Item::Text(Cow::Borrowed(body))),
        }
    }
    render(items, Spacing::Tight, |_| "")
}

/// OpenSSH：`Host`、`Match` 顶格，它们下面的设置缩进一格，第一个之前的（全局的）顶格。
fn ssh(text: &str, indent: Indent) -> String {
    // 缩进一格：照编辑器按 Tab 插的（这里没有续行，编辑器量的就是设置行的缩进）
    let unit = if indent.tabs { "\t".to_string() } else { " ".repeat(indent.width.max(1)) };
    let mut items = Vec::new();
    let mut in_block = false;
    for line in text.lines() {
        let body = line.trim_matches(blank);
        if body.is_empty() {
            items.push(Item::Blank);
        } else if body.starts_with('#') {
            items.push(Item::Text(Cow::Borrowed(line.trim_end_matches(blank))));
        } else {
            let keyword = body.split([' ', '\t', '=']).next().unwrap_or(body);
            let opens = keyword.eq_ignore_ascii_case("host") || keyword.eq_ignore_ascii_case("match");
            in_block |= opens;
            items.push(Item::Text(if in_block && !opens { Cow::Owned(format!("{unit}{body}")) } else { Cow::Borrowed(body) }));
        }
    }
    render(items, Spacing::AsIs, |_| "")
}

/// configparser 的注释行（去掉空白后 `#`、`;` 开头）。它把注释当空行跳过：夹在多行的值中间也不打断这个值。
fn ini_comment(body: &str) -> bool {
    body.starts_with(['#', ';'])
}

/// configparser 认的节：`[` 开头、隔至少一个字后面还有 `]`（它的正则是 `\[(?P<header>.+)\]`，后面可以跟着别的字）。
fn ini_header(body: &str) -> bool {
    body.starts_with('[') && body.rfind(']').is_some_and(|end| end >= 2)
}

/// 三个双引号、三个单引号（TOML 的多行字符串）或没转义的双引号（PHP 的 ini 里引号里的字可以跨行）在这行里出现几次。
fn quotes(line: &str, quote: &str) -> usize {
    if quote != "\"" {
        return line.matches(quote).count();
    }
    let mut count = 0;
    let mut escaped = false;
    for c in line.chars() {
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            count += 1;
        }
    }
    count
}

/// 这行开了没配上的引号（字跨到了下一行）：是哪种，到它再出现奇数次为止。
fn open_quote(line: &str) -> Option<&'static str> {
    ["\"\"\"", "'''", "\""].into_iter().find(|&quote| quotes(line, quote) % 2 == 1)
}

/// 哪些行在跨行的引号里（PHP 的 ini 里引号里的字可以跨行，TOML 的多行字符串）：从开了引号的那行到配上的那行，
/// 连行尾的空白都是字。注释行开不了引号；在引号里的行照样数（那时 `#` 开头的也是字）。
fn in_quotes(lines: &[&str]) -> Vec<bool> {
    let mut inside = vec![false; lines.len()];
    let mut open: Option<&str> = None;
    for (i, line) in lines.iter().enumerate() {
        match open {
            Some(quote) => {
                inside[i] = true;
                if quotes(line, quote) % 2 == 1 {
                    open = None;
                }
            }
            None if !ini_comment(line.trim_start_matches(blank)) => {
                open = open_quote(line);
                inside[i] = open.is_some();
            }
            None => {}
        }
    }
    inside
}

/// configparser（setup.cfg、tox.ini、supervisor）把哪些行连进上一个值：比上一个键缩进得多的续行，和后面还接着续行的空行
/// （它把空行连进值里，值末尾的空行最后去掉）。注释它当空行跳过，不打断多行的值；节打断。它不认引号、不认行尾的 `\`，
/// 所以每一行都要过一遍，别的原因原样留着的行也算。
fn in_values(lines: &[&str]) -> Vec<bool> {
    let mut inside = vec![false; lines.len()];
    let mut key_lead: Option<usize> = None;
    // 还没定的空行：后面接着续行的话算在值里
    let mut blanks = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let body = line.trim_matches(blank);
        if body.is_empty() {
            blanks.push(i);
            continue;
        }
        if ini_comment(body) {
            continue;
        }
        let lead = lead_len(line);
        if key_lead.is_some_and(|key| lead > key) {
            inside[i] = true;
            for blank in blanks.drain(..) {
                inside[blank] = true;
            }
            continue;
        }
        blanks.clear();
        key_lead = if ini_header(body) { None } else { Some(lead) };
    }
    inside
}

/// 别的 INI。
fn ini(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    // 原样留着的行，各有各的道理，哪个说留就留：行尾的 `\`、跨行的引号、configparser 的多行值（只看有节的文件）
    let continued: Vec<bool> = (0..lines.len()).map(|i| i > 0 && continues(lines[i - 1])).collect();
    let in_quote = in_quotes(&lines);
    // 有没有节：接在 `\` 后面的、引号里的不算（.htaccess 折到下一行的 `[NC]`）
    let sectioned = lines.iter().enumerate().any(|(i, line)| {
        let body = line.trim_matches(blank);
        !continued[i] && !in_quote[i] && body.starts_with('[') && body.ends_with(']')
    });
    let in_value = if sectioned { in_values(&lines) } else { vec![false; lines.len()] };
    let mut items = Vec::new();
    for (i, &line) in lines.iter().enumerate() {
        if continued[i] || in_value[i] || in_quote[i] {
            items.push(Item::Kept(line));
            continue;
        }
        let body = line.trim_matches(blank);
        if body.is_empty() {
            items.push(Item::Blank);
            continue;
        }
        let Some(trimmed) = trim_end(line) else {
            items.push(Item::Kept(line));
            continue;
        };
        if !sectioned || ini_comment(body) || ini_header(body) {
            items.push(Item::Text(Cow::Borrowed(trimmed)));
            continue;
        }
        // 分隔符是第一个 `=` 或 `:`（configparser 两个都认）。不动的：`:` 分隔的；键里有空白的（Ansible 清单的主机行
        // `web1 ansible_host=…`，`=` 两边加了空格就成了别的）、带引号的（TOML 的 "a.b" = 1）
        let lead = lead_len(line);
        let entry = body
            .find(['=', ':'])
            .filter(|&eq| body[eq..].starts_with('='))
            .map(|eq| split_entry(&trimmed[..lead], &trimmed[lead..], eq))
            .filter(|entry| !entry.key.is_empty() && !entry.key.contains([' ', '\t', '\r', '"', '\'']));
        items.push(match entry {
            Some(entry) => Item::Entry(entry),
            None => Item::Text(Cow::Borrowed(trimmed)),
        });
    }
    render(items, Spacing::AsIs, |entry| entry.lead)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOUR: Indent = Indent { width: 4, tabs: false };
    const TAB: Indent = Indent { width: 4, tabs: true };

    /// 排一遍得到 `expected`，再排一遍不变（`again`：编辑器第二遍量出来的缩进）。
    fn check(dialect: Dialect, indent: Indent, again: Indent, text: &str, expected: &str) {
        let once = format(dialect, text, indent);
        assert_eq!(once, expected);
        assert_eq!(format(dialect, &once, again), once, "排第二遍还要一样");
    }

    /// 文件里的变量都没缩进：缩进一个制表符（同 `git config` 写出来的）。`名 = 值` 照文件里多的写法，多余的空行并掉，行尾空白去掉。
    #[test]
    fn git_config_like_git_writes_it() {
        let text = "\n\n[user]\nname=qfdk\nemail = a@example.com   \n\n\n[alias]\nco = checkout\nbare\n";
        let expected = "[user]\n\tname = qfdk\n\temail = a@example.com\n\n[alias]\n\tco = checkout\n\tbare\n";
        check(Dialect::Git, FOUR, TAB, text, expected);
        // 续行用空格缩进的：变量照样缩进制表符，再排一遍也不变（这时编辑器量出来的缩进是续行的空格）
        let text = "[alias]\nlg = log --graph \\\n    --oneline \\\n    --decorate\n";
        check(Dialect::Git, FOUR, FOUR, text, "[alias]\n\tlg = log --graph \\\n    --oneline \\\n    --decorate\n");
    }

    /// 文件自己缩进了变量的，照变量多用的那种缩进（不看编辑器量的：续行的空白不算）；排好的文件一个字不变（用户的 .gitconfig 就是这样）。
    #[test]
    fn git_config_keeps_the_files_own_indentation() {
        let tidy = "[user]\n    email = qfdk@example.com\n    name = qfdk\n";
        check(Dialect::Git, FOUR, FOUR, tidy, tidy);
        let text = "  [user]  \n    email=x\n\tname = y   \nco =checkout\n    editor = vim\n";
        check(Dialect::Git, TAB, TAB, text, "[user]\n    email = x\n    name = y\n    co = checkout\n    editor = vim\n");
    }

    /// 对齐用的空白留着（`co  = checkout`），只补没有的。
    #[test]
    fn git_config_keeps_aligned_equals_signs() {
        let text = "[alias]\n\tco  = checkout\n\tst  = status\n\tbr=branch\n";
        check(Dialect::Git, TAB, TAB, text, "[alias]\n\tco  = checkout\n\tst  = status\n\tbr = branch\n");
    }

    /// 续行（行尾的 `\`）里的空白是值的一部分，一个字不动；引号里的、注释、git 会报错的行也不动。
    #[test]
    fn git_config_leaves_values_comments_and_broken_lines_alone() {
        let text = concat!(
            "[alias]\n",
            "lg = log --graph \\\n",
            "     --oneline   \\\n",
            "\tgraph  \n",
            "#\tst = status   \n",
            "s = \"a  b\"   ; note  \n",
            "q = \"a \\\n",
            "  b\"\n",
            "[remote \"origin\"] fetch = +refs/*\n",
            "u = \"unterminated  \n",
            "bad = a \\ \n",
            "name # comment\n",
            "= orphan\n",
        );
        let expected = concat!(
            "[alias]\n",
            "\tlg = log --graph \\\n",
            "     --oneline   \\\n",
            "\tgraph  \n",
            "#\tst = status\n",
            "\ts = \"a  b\"   ; note\n",
            "\tq = \"a \\\n",
            "  b\"\n",
            "[remote \"origin\"] fetch = +refs/*\n",
            "u = \"unterminated  \n",
            "bad = a \\ \n",
            "name # comment\n",
            "= orphan\n",
        );
        check(Dialect::Git, FOUR, TAB, text, expected);
    }

    /// 节名原样（子节在引号里，大小写算数），只去前后的空白；变量写在节外面（git 会报错）的不动。
    #[test]
    fn git_config_sections() {
        let text = "early = 1\n   [branch \"Main\"]   # x\nremote = origin\n  [branch \"a]b\"]\n  [branch \"a\\\"]x\"]\n[core]\n";
        check(Dialect::Git, FOUR, TAB, text, "early = 1\n[branch \"Main\"]   # x\n\tremote = origin\n[branch \"a]b\"]\n[branch \"a\\\"]x\"]\n[core]\n");
    }

    /// systemd：一律顶格、`键=值`（一样多时）；续行（中间夹着的注释行 systemd 跳过）原样，`\` 后面跟着空白的（systemd 不当续行）不去空白。
    #[test]
    fn systemd_units() {
        let text = concat!(
            "  [Unit]\n",
            "Description = My app  \n",
            "\n\n",
            "[Service]\n",
            "  ExecStart=/usr/bin/node \\\n",
            "# skipped by systemd\n",
            "      /srv/app.js --port=80\n",
            "    # a comment  \n",
            "Environment = \"A=1\"\n",
            "Restart=always\n",
            "ExecStop=/bin/kill \\  \n",
            "User=www\n",
        );
        let expected = concat!(
            "[Unit]\n",
            "Description=My app\n",
            "\n",
            "[Service]\n",
            "ExecStart=/usr/bin/node \\\n",
            "# skipped by systemd\n",
            "      /srv/app.js --port=80\n",
            "    # a comment\n",
            "Environment=\"A=1\"\n",
            "Restart=always\n",
            "ExecStop=/bin/kill \\  \n",
            "User=www\n",
        );
        check(Dialect::Systemd, FOUR, FOUR, text, expected);
    }

    /// OpenSSH：`Host`、`Match`（大小写都认，`Host=x` 也算）顶格，下面的设置缩进一格；之前的全局设置顶格。
    /// 注释照原样（发行版的配置把被注释掉的设置顶格写：`#   ForwardAgent no`）。
    #[test]
    fn ssh_config_blocks() {
        let text = concat!(
            "# global\n",
            "  Include /etc/ssh/ssh_config.d/*.conf\n",
            "\n",
            "Host web\n",
            "HostName 1.2.3.4\n",
            "  User root   \n",
            "#   ForwardAgent no\n",
            "  host=db\n",
            "\tPort 2222\n",
            "\n\n\n",
            "Match user git\n",
            "PasswordAuthentication no\n",
        );
        let expected = concat!(
            "# global\n",
            "Include /etc/ssh/ssh_config.d/*.conf\n",
            "\n",
            "Host web\n",
            "    HostName 1.2.3.4\n",
            "    User root\n",
            "#   ForwardAgent no\n",
            "host=db\n",
            "    Port 2222\n",
            "\n",
            "Match user git\n",
            "    PasswordAuthentication no\n",
        );
        check(Dialect::Ssh, FOUR, FOUR, text, expected);
    }

    /// 别的 INI（my.cnf）：缩进不动，`=` 两边照多的那种补齐，对齐用的制表符留着；没有 `=` 的行（`skip-name-resolve`、`!includedir`）不动。
    #[test]
    fn ini_follows_the_files_spacing() {
        let text = "[mysqld]\npid-file\t= /run/mysqld.pid\nsocket\t\t= /run/mysqld.sock\n; say \"hi\nbind-address=127.0.0.1\nskip-name-resolve\n!includedir /etc/mysql/conf.d/\n";
        let expected = "[mysqld]\npid-file\t= /run/mysqld.pid\nsocket\t\t= /run/mysqld.sock\n; say \"hi\nbind-address = 127.0.0.1\nskip-name-resolve\n!includedir /etc/mysql/conf.d/\n";
        check(Dialect::Ini, FOUR, FOUR, text, expected);
        // 多数是 `键=值` 的（supervisor）
        let text = "[program:app]\ncommand=/usr/bin/node app.js --port=80\nautorestart = true\nuser=www\n";
        check(Dialect::Ini, FOUR, FOUR, text, "[program:app]\ncommand=/usr/bin/node app.js --port=80\nautorestart=true\nuser=www\n");
        // 一样多：不改
        let text = "[a]\nx=1\ny = 2\n";
        check(Dialect::Ini, FOUR, FOUR, text, text);
        // 节之后缩进的是新的键，不是上一节最后那个值的续行
        let text = "[a]\nk = 1\nj = 2\n[b]\n  x=1\n";
        check(Dialect::Ini, FOUR, FOUR, text, "[a]\nk = 1\nj = 2\n[b]\n  x = 1\n");
        // 键里有空白的（Ansible 清单的主机行）不动：`=` 两边加了空格就成了别的
        let text = "[web]\nweb1 ansible_host=10.0.0.1\n[web:vars]\nansible_user = root\nansible_port = 22\n";
        check(Dialect::Ini, FOUR, FOUR, text, text);
    }

    /// configparser（setup.cfg、tox.ini）：比键缩进得多的行是上一个值的续行，原样留着；值中间夹着的空行、注释不打断它
    /// （空行连进值里，不并）。`:` 分隔的、键带引号的（TOML）不动；TOML 的多行字符串、跨行的引号（PHP 的 ini）整段不动，开头那行也不动。
    #[test]
    fn ini_leaves_multi_line_values_alone() {
        let text = concat!(
            "[options]\n",
            "install_requires =\n",
            "    requests  >=2\n",
            "    click\n",
            "\n",
            "\n",
            "# a comment in the value\n",
            "    rich=13\n",
            "python_requires = >=3.8\n",
            "url: http://x/?a=b\n",
            "\n",
            "\n",
            "[engine]\n",
            "env = \"\"\"\n",
            "a=b\n",
            "he said \"hi\n",
            "\"\"\"\n",
            "\"k=v\"=1\n",
            "motd = \"Welcome   \n",
            "\n",
            "\n",
            "x=1\"\n",
            "z=3\n",
            "w = 4\n",
        );
        let expected = concat!(
            "[options]\n",
            "install_requires =\n",
            "    requests  >=2\n",
            "    click\n",
            "\n",
            "\n",
            "# a comment in the value\n",
            "    rich=13\n",
            "python_requires = >=3.8\n",
            "url: http://x/?a=b\n",
            "\n",
            "[engine]\n",
            "env = \"\"\"\n",
            "a=b\n",
            "he said \"hi\n",
            "\"\"\"\n",
            "\"k=v\"=1\n",
            "motd = \"Welcome   \n",
            "\n",
            "\n",
            "x=1\"\n",
            "z = 3\n",
            "w = 4\n",
        );
        check(Dialect::Ini, FOUR, FOUR, text, expected);
    }

    /// 引号整段不动的那几行，configparser 照样一行行读（它不认引号）：`b="q"` 是新的键，后面比它缩进得多的是它的续行，
    /// 空行连进值里。随机测试拿 configparser 比出来的两个例子。
    #[test]
    fn ini_regions_do_not_hide_what_configparser_reads() {
        let text = "[s]\n  a = \"open\nb=\"q\"\n\t[x]\n\nc: \"close\n  d  =  x\n";
        check(Dialect::Ini, FOUR, FOUR, text, text);
        let text = "[s]\n  url = \"open\nKey : \"open\n  \n\n  x-y = 1\n";
        check(Dialect::Ini, FOUR, FOUR, text, text);
    }

    /// 只有空格、制表符、回车算空白：换页、竖制表符 git、systemd 都当成字，去掉就改了值（或者把读不了的行变成读得了的）。
    #[test]
    fn only_spaces_tabs_and_returns_are_blank() {
        assert_eq!(format(Dialect::Systemd, "[Unit]\nDescription=a\x0c\n", FOUR), "[Unit]\nDescription=a\x0c\n");
        assert_eq!(format(Dialect::Git, "[core]\n\x0bbare = true\n", FOUR), "[core]\n\x0bbare = true\n");
    }

    /// 连 `[节]` 都没有的（haproxy.cfg、redis.conf、crontab、.htaccess）：不知道是哪一家的，只收拾空白——行尾空白、多余的空行；
    /// 缩进、`=` 都不动（modprobe 的 `options snd model=auto` 两边加空格就成了别的参数）。
    #[test]
    fn ini_without_sections_only_tidies_whitespace() {
        let text = "\nglobal\n    log /dev/log local0   \n    maxconn 4096\n\n\n\ndefaults\n    mode http\noptions snd model=auto\nRewriteCond %{HTTP_HOST} ^a \\\n        [NC]   \nRewriteRule ^a$ /b \\  \n\n";
        let expected = "global\n    log /dev/log local0\n    maxconn 4096\n\ndefaults\n    mode http\noptions snd model=auto\nRewriteCond %{HTTP_HOST} ^a \\\n        [NC]   \nRewriteRule ^a$ /b \\  \n";
        check(Dialect::Ini, FOUR, FOUR, text, expected);
    }

    /// 空文件、只有空白的文件排出来是空的；最后一行没有换行的补上。
    #[test]
    fn empty_and_unterminated_files() {
        for dialect in [Dialect::Git, Dialect::Systemd, Dialect::Ssh, Dialect::Ini] {
            assert_eq!(format(dialect, "", FOUR), "");
            assert_eq!(format(dialect, " \n\t\n", FOUR), "");
        }
        assert_eq!(format(Dialect::Systemd, "[Unit]\nDescription=x", FOUR), "[Unit]\nDescription=x\n");
    }
}

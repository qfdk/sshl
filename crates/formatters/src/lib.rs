//! SSHL 编辑器的「格式化文档」（右键菜单、⇧⌘F；用户 2026-12-12：「JavaScript、JSON 这样的东西都可以格式化」，
//! 同日又要「sh 文件也要可以格式化」「go 这样的语言……很多都可以格式化才对」）：按文件类型交给对应的格式化器，都是各语言公认的那一个。
//! JSON、JavaScript / TypeScript、TOML、Markdown、SQL、Dockerfile 用 dprint 的插件，YAML、CSS、网页（HTML / Vue / Svelte）用 pretty_yaml、malva、markup_fmt
//! （Deno 的 `deno fmt` 用的就是这一套），Python 用 Ruff，PHP 用 Mago，Lua 用 StyLua；Go（gofmt）和 shell 脚本（shfmt）是 Go 写的，
//! 在另一个子程序 sshl-format-go 里（`Kind::program`）。nginx 没有现成的，自己按大括号重排缩进（`nginx.rs`）；XML 自己只重排元素之间的缩进（`xml.rs`）；
//! INI 这一类（git、systemd、ssh 的配置、php.ini……，用户 2026-12-12 拿 .gitconfig 试了说「不大行啊」）也没有现成的，按各家的规矩自己排（`ini.rs`）。
//! 缩进照文件自己的（同编辑器按 Tab 插的）；引号、分号这类几种写法都对的，照文件里多的那种，格式化后改动少。
//! 格式化器认不出的语法报错，一个字都不改。
//! 宁可不格式化也别改坏：markup_fmt 的 XML 会去掉文本两边的空白（plist 里 `<string> a </string>` 的值就变了），所以 XML 自己写；
//! .env（Docker 连值后面的空格都留着）、Java 的 .properties 值里的空白算数，不格式化。
//!
//! 格式化在单独的进程（`sshl-format`，见 sshl-format 的 `process.rs`）里跑，不在 SSHL 里：这些格式化器碰到嵌套很深的输入会卡住不动、把栈撑爆、
//! 或者吃掉几十 GB 内存，在 SSHL 里跑的话整个程序连同所有会话一起没了。SSHL 自己只链接 sshl-format（种类、起子程序），不链接这个包。

mod ini;
mod nginx;
mod xml;

use std::borrow::Cow;
use std::path::Path;

use sshl_format::{CappedAllocator, Error, Formatter, Indent, Kind};

/// 格式化子程序 sshl-format 里干活的（`sshl_format::child_main` 用）：这个包里的格式化器，内存由 `CappedAllocator` 数着。
pub const FORMATTER: Formatter = Formatter { format, limit_memory: CappedAllocator::set_limit };

/// 一行最多这么宽（同 Prettier 的默认）。
const LINE_WIDTH: usize = 80;

/// 格式化 `text`（编辑器里的字，行尾只有 \n），`path` 是服务器上的路径（报错里用它的名字、按扩展名认 TypeScript / JSX、Python 的 .pyi）。
/// 只在格式化子程序里调（和测试）：SSHL 里用 `run`。Go、shell 不在这里（`Kind::program`）。
pub fn format(kind: Kind, path: &str, text: &str, indent: Indent) -> Result<String, Error> {
    let name = path.rsplit('/').next().unwrap_or(path);
    match kind {
        Kind::Json => json(name, text, indent),
        Kind::Script => script(name, text, indent, LINE_WIDTH),
        Kind::Yaml => yaml(text, indent),
        Kind::Toml => toml(name, text, indent),
        Kind::Markdown => markdown(text),
        Kind::Css => css(text, malva::Syntax::Css, indent, LINE_WIDTH),
        Kind::Scss => css(text, malva::Syntax::Scss, indent, LINE_WIDTH),
        Kind::Sass => css(text, malva::Syntax::Sass, indent, LINE_WIDTH),
        Kind::Less => css(text, malva::Syntax::Less, indent, LINE_WIDTH),
        Kind::Html => markup(text, markup_fmt::Language::Html, indent),
        Kind::Vue => markup(text, markup_fmt::Language::Vue, indent),
        Kind::Svelte => markup(text, markup_fmt::Language::Svelte, indent),
        Kind::Nginx => nginx::format(text, indent),
        Kind::Xml => xml::format(text, indent),
        Kind::Python => python(name, text, indent),
        Kind::Php => php(text, indent),
        Kind::Lua => lua(text, indent),
        Kind::Sql => sql(name, text, indent),
        Kind::Dockerfile => dockerfile(name, text),
        Kind::GitConfig => Ok(ini::format(ini::Dialect::Git, text, indent)),
        Kind::Systemd => Ok(ini::format(ini::Dialect::Systemd, text, indent)),
        Kind::SshConfig => Ok(ini::format(ini::Dialect::Ssh, text, indent)),
        Kind::Ini => Ok(ini::format(ini::Dialect::Ini, text, indent)),
        Kind::Go | Kind::Shell => unreachable!("{kind:?} 在 sshl-format-go 里格式化"),
    }
}

/// 报错给用户看的那句：去掉代码摘录（dprint 空一行后接带 `~~~~` 的摘录，YAML 是 `1 | …` 这样的行，都按等宽字体对齐，
/// 在提示框里对不齐）和 `file:///` 前缀。
fn syntax(error: impl std::fmt::Display) -> Error {
    Error::Syntax(readable(error))
}

fn readable(error: impl std::fmt::Display) -> String {
    let text = error.to_string().replace("file:///", "");
    let first = text.split("\n\n").next().unwrap_or(&text);
    let excerpt = |line: &str| line.trim_start_matches(|c: char| c.is_ascii_digit()).trim_start().starts_with('|');
    first.lines().map(str::trim).filter(|line| !line.is_empty() && !excerpt(line)).collect::<Vec<_>>().join(": ")
}

/// 报错本身不带位置的（Ruff、Mago、XML）：补上出错处（`text` 里的字节位置）是第几行第几列，写法同 dprint 的。
fn at(text: &str, offset: usize, error: impl std::fmt::Display) -> Error {
    let before = &text[..text.floor_char_boundary(offset)];
    let line = before.matches('\n').count() + 1;
    let column = before.rsplit('\n').next().unwrap_or_default().chars().count() + 1;
    Error::Syntax(format!("Line {line}, column {column}: {}", readable(error)))
}

/// 文件里单引号比双引号多：多半是单引号的写法。
fn prefers_single_quotes(text: &str) -> bool {
    let count = |quote| text.bytes().filter(|&b| b == quote).count();
    count(b'\'') > count(b'"')
}

/// JSON：每个对象、数组都展开成一行一项（同 VS Code、`jq .`），注释（JSONC）、末尾逗号照留。
fn json(name: &str, text: &str, indent: Indent) -> Result<String, Error> {
    let config = dprint_plugin_json::configuration::ConfigurationBuilder::new()
        .line_width(LINE_WIDTH as u32)
        .use_tabs(indent.tabs)
        .indent_width(indent.width as u8)
        .build();
    let format = |text: &str| dprint_plugin_json::format_text(Path::new(name), text, &config, &Default::default());
    let expanded = expand_json(text);
    match format(&expanded) {
        Ok(result) => Ok(result.unwrap_or(expanded)),
        // 报错里的行号按原文算：插了换行的那份对不上用户看到的行
        Err(error) => Err(syntax(format(text).err().unwrap_or(error))),
    }
}

/// 在每个不空的 `{` `[` 后面插一个换行：dprint 的 JSON 格式化照原来的换行走，一行里写完的对象（压缩过的 JSON）原样留在一行，
/// 开括号后面有换行的才展开。字符串、注释里的括号不算。
fn expand_json(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len() + text.len() / 8);
    let mut start = 0;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() && bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'/') => {
                while i < bytes.len() && bytes[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < bytes.len() && !(bytes[i] == b'*' && bytes.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i += 1;
            }
            open @ (b'{' | b'[') => {
                let close = if open == b'{' { b'}' } else { b']' };
                let next = bytes[i + 1..].iter().position(|b| !b.is_ascii_whitespace()).map(|n| bytes[i + 1 + n]);
                if next.is_some_and(|next| next != close) && !bytes[i + 1..].starts_with(b"\n") {
                    out.push_str(&text[start..=i]);
                    out.push('\n');
                    start = i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    out.push_str(&text[start.min(text.len())..]);
    out
}

/// JavaScript / TypeScript：单双引号、写不写分号照文件里多的那种（standard 风格的不写分号）。
fn script(name: &str, text: &str, indent: Indent, line_width: usize) -> Result<String, Error> {
    use dprint_plugin_typescript::configuration::{ConfigurationBuilder, JsxQuoteStyle, QuoteStyle, Semicolons};

    let mut builder = ConfigurationBuilder::new();
    builder
        .line_width(line_width as u32)
        .use_tabs(indent.tabs)
        .indent_width(indent.width as u8)
        .quote_style(if prefers_single_quotes(text) { QuoteStyle::PreferSingle } else { QuoteStyle::PreferDouble })
        .jsx_quote_style(JsxQuoteStyle::PreferDouble)
        .semicolons(if omits_semicolons(text) { Semicolons::Asi } else { Semicolons::Prefer });
    let config = builder.build();
    // 没有扩展名的（`#!/usr/bin/env node` 的脚本）按 .js 解析
    let extension = name.rsplit_once('.').is_none().then_some("js");
    let memory = dprint_plugin_typescript::FormatMemory::new();
    let result = dprint_plugin_typescript::format_text(dprint_plugin_typescript::FormatTextOptions {
        path: Path::new(name),
        extension,
        text,
        config: &config,
        external_formatter: None,
        memory: &memory,
    })
    .map_err(syntax)?;
    Ok(result.unwrap_or_else(|| text.to_string()))
}

/// 不写分号的写法（standard）：分号比行数的一成还少。压缩过的脚本一行里一堆分号，不算。
fn omits_semicolons(text: &str) -> bool {
    let lines = text.lines().filter(|line| !line.trim().is_empty()).count();
    let semicolons = text.bytes().filter(|&b| b == b';').count();
    lines >= 3 && semicolons * 10 < lines
}

fn yaml(text: &str, indent: Indent) -> Result<String, Error> {
    use pretty_yaml::config::{FormatOptions, LanguageOptions, LayoutOptions, Quotes};

    let options = FormatOptions {
        // YAML 不能用制表符缩进
        layout: LayoutOptions { print_width: LINE_WIDTH, indent_width: indent.width, ..Default::default() },
        language: LanguageOptions {
            quotes: if prefers_single_quotes(text) { Quotes::PreferSingle } else { Quotes::PreferDouble },
            ..Default::default()
        },
    };
    pretty_yaml::format_text(text, &options).map_err(syntax)
}

fn toml(name: &str, text: &str, indent: Indent) -> Result<String, Error> {
    let config = dprint_plugin_toml::configuration::ConfigurationBuilder::new()
        .line_width(LINE_WIDTH as u32)
        .use_tabs(indent.tabs)
        .indent_width(indent.width as u8)
        .build();
    let result = dprint_plugin_toml::format_text(Path::new(name), text, &config, &Default::default()).map_err(syntax)?;
    Ok(result.unwrap_or_else(|| text.to_string()))
}

/// Markdown：段落不重新折行，代码块原样不动。
fn markdown(text: &str) -> Result<String, Error> {
    let config = dprint_plugin_markdown::configuration::ConfigurationBuilder::new().line_width(LINE_WIDTH as u32).build();
    let result = dprint_plugin_markdown::format_text(text, &config, &Default::default(), |_, _, _| Ok(None)).map_err(syntax)?;
    Ok(result.unwrap_or_else(|| text.to_string()))
}

fn css(text: &str, syntax_kind: malva::Syntax, indent: Indent, line_width: usize) -> Result<String, Error> {
    use malva::config::{FormatOptions, LanguageOptions, LayoutOptions, Quotes};

    let options = FormatOptions {
        layout: LayoutOptions { print_width: line_width, use_tabs: indent.tabs, indent_width: indent.width, ..Default::default() },
        language: LanguageOptions {
            quotes: if prefers_single_quotes(text) { Quotes::PreferSingle } else { Quotes::PreferDouble },
            ..Default::default()
        },
    };
    malva::format_text(text, syntax_kind, &options).map_err(syntax)
}

/// Python：同 Ruff（Black 的写法，一行最多 88 个字）。引号照文件里多的那种（三引号不算：文档字符串一律是 \"\"\"）。
fn python(name: &str, text: &str, indent: Indent) -> Result<String, Error> {
    use ruff_formatter::{IndentStyle, IndentWidth};
    use ruff_python_formatter::{PyFormatOptions, QuoteStyle, format_module_source};

    let plain = text.replace("\"\"\"", "").replace("'''", "");
    let options = PyFormatOptions::from_extension(Path::new(name))
        .with_indent_style(if indent.tabs { IndentStyle::Tab } else { IndentStyle::Space })
        .with_indent_width(IndentWidth::try_from(indent.width as u8).unwrap_or_default())
        .with_quote_style(if prefers_single_quotes(&plain) { QuoteStyle::Single } else { QuoteStyle::Double });
    match format_module_source(text, options) {
        Ok(printed) => Ok(printed.into_code()),
        Err(error) => Err(match error.range() {
            Some(range) => at(text, usize::from(range.start()), error),
            None => syntax(error),
        }),
    }
}

/// PHP：同 Mago（PER-CS 的写法，一行最多 120 个字）。按 PHP 7.0 排：不加 7.3、8.0 起才认的调用、参数末尾的逗号，服务器上的老 PHP 照样能跑。
/// heredoc 里的字原样不动（缩进了的话 7.3 以前的 PHP 不认），文件末尾的 `?>` 留着，引号照文件里多的那种。
fn php(text: &str, indent: Indent) -> Result<String, Error> {
    use mago_formatter::settings::FormatSettings;
    use mago_span::HasSpan;

    let arena = mago_allocator::LocalArena::default();
    let settings = FormatSettings {
        use_tabs: indent.tabs,
        tab_width: indent.width,
        single_quote: prefers_single_quotes(text),
        indent_heredoc: false,
        remove_trailing_close_tag: false,
        ..FormatSettings::default()
    };
    let formatter = mago_formatter::Formatter::new(&arena, mago_php_version::PHPVersion::PHP70, settings);
    match formatter.format_code(Cow::Borrowed(b"file.php"), Cow::Owned(text.as_bytes().to_vec())) {
        Ok(formatted) => Ok(String::from_utf8_lossy(formatted).into_owned()),
        Err(error) => Err(at(text, error.span().start.offset as usize, error)),
    }
}

/// Lua：同 StyLua（一行最多 120 个字），5.1 到 5.4、LuaJIT 的写法都认。调用的括号照写的（`require "cjson"` 不改成 `require("cjson")`），
/// 引号照文件里多的那种。排完再读一遍、比一遍语法树（StyLua 自己的检查），对不上就报错、不改。
fn lua(text: &str, indent: Indent) -> Result<String, Error> {
    use stylua_lib::{CallParenType, Config, IndentType, OutputVerification, QuoteStyle};

    let config = Config {
        indent_type: if indent.tabs { IndentType::Tabs } else { IndentType::Spaces },
        indent_width: indent.width,
        quote_style: if prefers_single_quotes(text) { QuoteStyle::AutoPreferSingle } else { QuoteStyle::AutoPreferDouble },
        call_parentheses: CallParenType::Input,
        ..Config::default()
    };
    stylua_lib::format_code(text, config, None, OutputVerification::Full).map_err(syntax)
}

/// SQL：同 dprint 的 SQL 插件，关键字大小写照写的。字符串、注释原样，函数体（`LANGUAGE sql / plpgsql`、`DO`）里的 SQL 也排。
fn sql(name: &str, text: &str, indent: Indent) -> Result<String, Error> {
    use dprint_plugin_sql::configuration::{ConfigurationBuilder, UppercaseKind};

    let config = ConfigurationBuilder::new()
        .dialect(sql_dialect(text))
        .casing(UppercaseKind::Preserve)
        .use_tabs(indent.tabs)
        .indent_width(indent.width as u8)
        .build();
    let result = dprint_plugin_sql::format_text(Path::new(name), text, &config).map_err(syntax)?;
    Ok(result.unwrap_or_else(|| text.to_string()))
}

/// 猜 SQL 是哪家的：各家的字符串读法不一样（MySQL 里 `\'` 是转义，PostgreSQL 有 `$$ … $$`），读错了就会把字符串里面的空白也重排。
/// MySQL 的迹象（mysqldump 导出的就有）优先：反引号、`\'`、`/*!` 版本注释、`#` 注释、`ENGINE=`、`AUTO_INCREMENT`；
/// 其次 PostgreSQL：`$$`、`::`、pg_dump 的 `COPY … FROM stdin`、plpgsql；都没有就按通用的（各家不冲突的写法都认，反斜杠不算转义）。
fn sql_dialect(text: &str) -> dprint_plugin_sql::configuration::Dialect {
    use dprint_plugin_sql::configuration::Dialect;

    let lower = text.to_ascii_lowercase();
    let mysql = ["`", "\\'", "/*!", "engine=", "auto_increment"].iter().any(|sign| lower.contains(sign))
        || lower.lines().any(|line| line.trim_start().starts_with('#'));
    let postgres = ["$$", "::", "from stdin", "plpgsql"].iter().any(|sign| lower.contains(sign));
    match (mysql, postgres) {
        (true, _) => Dialect::MySql,
        (false, true) => Dialect::PostgreSql,
        (false, false) => Dialect::Generic,
    }
}

/// Dockerfile：同 dprint 的 Dockerfile 插件（指令一行一条，续行、heredoc、引号里的原样）。
fn dockerfile(name: &str, text: &str) -> Result<String, Error> {
    let config = dprint_plugin_dockerfile::configuration::ConfigurationBuilder::new().build();
    let pool = dprint_core::formatting::ArenaPool::default();
    let result = dprint_plugin_dockerfile::format_text(Path::new(name), text, &config, &pool).map_err(syntax)?;
    Ok(result.unwrap_or_else(|| text.to_string()))
}

/// 网页。`<script>`、`<style>` 里的也格式化（格式化不了的原样留着，不让整页失败），属性里的表达式不动。
fn markup(text: &str, language: markup_fmt::Language, indent: Indent) -> Result<String, Error> {
    use markup_fmt::config::{FormatOptions, LayoutOptions};

    let options = FormatOptions {
        layout: LayoutOptions { print_width: LINE_WIDTH, use_tabs: indent.tabs, indent_width: indent.width, ..Default::default() },
        ..Default::default()
    };
    markup_fmt::format_text(text, language, &options, |code, hints| {
        if hints.attr {
            return Ok(Cow::Borrowed(code));
        }
        let width = hints.print_width.saturating_sub(hints.indent_level as usize * indent.width).max(40);
        let formatted = match hints.ext {
            "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => script(&format!("embedded.{}", hints.ext), code, indent, width),
            "css" => css(code, malva::Syntax::Css, indent, width),
            "scss" => css(code, malva::Syntax::Scss, indent, width),
            "less" => css(code, malva::Syntax::Less, indent, width),
            "sass" => css(code, malva::Syntax::Sass, indent, width),
            "json" => json("embedded.json", code, indent),
            _ => return Ok(Cow::Borrowed(code)),
        };
        Ok(formatted.map_or(Cow::Borrowed(code), Cow::Owned))
    })
    .map_err(syntax)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FOUR: Indent = Indent { width: 4, tabs: false };
    const TWO: Indent = Indent { width: 2, tabs: false };

    fn syntax_error(result: Result<String, Error>) -> String {
        match result {
            Err(Error::Syntax(message)) => message,
            other => panic!("not a syntax error: {other:?}"),
        }
    }

    #[test]
    fn minified_json_is_fully_expanded() {
        let out = format(Kind::Json, "a.json", r#"{"name":"app","files":["dist"],"deps":{"a":"1"},"empty":{},"list":[]}"#, TWO).unwrap();
        assert_eq!(
            out,
            "{\n  \"name\": \"app\",\n  \"files\": [\n    \"dist\"\n  ],\n  \"deps\": {\n    \"a\": \"1\"\n  },\n  \"empty\": {},\n  \"list\": []\n}\n"
        );
    }

    #[test]
    fn json_keeps_comments_and_brackets_inside_strings() {
        let text = "{\n// 注释 {\n\"a\": \"[x]{y}\", /* [ */ \"b\": [1,2]\n}\n";
        let out = format(Kind::Json, "settings.jsonc", text, FOUR).unwrap();
        assert_eq!(out, "{\n    // 注释 {\n    \"a\": \"[x]{y}\", /* [ */\n    \"b\": [\n        1,\n        2\n    ]\n}\n");
    }

    #[test]
    fn broken_json_reports_where() {
        let error = syntax_error(format(Kind::Json, "a.json", "{\"a\": 1,, }", FOUR));
        assert!(error.starts_with("Line 1, column 9"), "{error}");
    }

    #[test]
    fn javascript_follows_the_files_quotes_and_semicolons() {
        let single = "const a = {b:'x',c:\"y\"}\nfunction f(){return a}\nconsole.log( 'hi' )\n";
        assert_eq!(format(Kind::Script, "a.js", single, TWO).unwrap(), "const a = { b: 'x', c: 'y' }\nfunction f() {\n  return a\n}\nconsole.log('hi')\n");
        let double = "const a = {b:\"x\"};\nfunction f(){return a;}\n";
        assert_eq!(format(Kind::Script, "a.js", double, FOUR).unwrap(), "const a = { b: \"x\" };\nfunction f() {\n    return a;\n}\n");
    }

    #[test]
    fn minified_javascript_keeps_its_semicolons() {
        let out = format(Kind::Script, "app.min.js", "var a=1;function f(x){return x*2};f(a);", TWO).unwrap();
        assert_eq!(out, "var a = 1;\nfunction f(x) {\n  return x * 2;\n}\nf(a);\n");
    }

    #[test]
    fn scripts_without_an_extension_and_typescript() {
        let out = format(Kind::Script, "tool", "#!/usr/bin/env node\nconsole.log( 1 );\n", TWO).unwrap();
        assert_eq!(out, "#!/usr/bin/env node\nconsole.log(1);\n");
        let out = format(Kind::Script, "a.ts", "let x:number=1;\n", TWO).unwrap();
        assert_eq!(out, "let x: number = 1;\n");
        let out = format(Kind::Script, "a.jsx", "const e=<div className='x'>{a}</div>;\n", TWO).unwrap();
        assert_eq!(out, "const e = <div className=\"x\">{a}</div>;\n");
    }

    #[test]
    fn errors_are_one_readable_sentence() {
        assert_eq!(syntax_error(format(Kind::Script, "a.js", "const a = {\n  b: 1,\n  c: \n}\n", TWO)), "Unexpected token at a.js:4:1");
        assert_eq!(syntax_error(format(Kind::Yaml, "a.yml", "a: [1, 2\nb: 3\n", TWO)), "parse error at line 1, column 4: expected `...`");
        let error = syntax_error(format(Kind::Css, "a.css", "a { color: red;\n", TWO));
        assert!(error.starts_with("syntax error at line 2"), "{error}");
    }

    #[test]
    fn yaml_css_html_toml_markdown() {
        assert_eq!(format(Kind::Yaml, "a.yml", "a:   1\nb:\n- x\n- 'y'\n", TWO).unwrap(), "a: 1\nb:\n  - x\n  - 'y'\n");
        assert_eq!(format(Kind::Css, "a.css", "a{color:red;margin:0 auto}\n", TWO).unwrap(), "a {\n  color: red;\n  margin: 0 auto;\n}\n");
        let html = "<html><body><div><p>hi</p></div><script>const a={b:1}</script></body></html>\n";
        let out = format(Kind::Html, "index.html", html, TWO).unwrap();
        assert!(out.contains("const a = { b: 1 }"), "{out}");
        assert!(out.contains("\n    <div>"), "{out}");
        assert_eq!(format(Kind::Toml, "a.toml", "[a]\nb=1\n", TWO).unwrap(), "[a]\nb = 1\n");
        assert_eq!(format(Kind::Markdown, "a.md", "# T\n\n*  a\n*  b\n", TWO).unwrap(), "# T\n\n- a\n- b\n");
    }

    #[test]
    fn errors_without_a_position_get_one() {
        assert_eq!(at("ab\n中文x", 9, "bad"), Error::Syntax("Line 2, column 3: bad".into()));
        // 落在多字节字中间：算在那个字上
        assert_eq!(at("中文", 4, "bad"), Error::Syntax("Line 1, column 2: bad".into()));
        assert_eq!(at("a", 99, "bad"), Error::Syntax("Line 1, column 2: bad".into()));
    }

    #[test]
    fn python_like_ruff() {
        let text = "import os\ndef f(a,b = 1):\n  '''Doc.'''\n  s = '''keep\n     this'''\n  return {'a':a,\"b\" : b, 'c': s}\nclass C(object): pass\n";
        let out = format(Kind::Python, "/srv/app/a.py", text, FOUR).unwrap();
        assert_eq!(
            out,
            "import os\n\n\ndef f(a, b=1):\n    \"\"\"Doc.\"\"\"\n    s = \"\"\"keep\n     this\"\"\"\n    return {'a': a, 'b': b, 'c': s}\n\n\nclass C(object):\n    pass\n"
        );
        let double = "x = {\"a\":'b'}\n";
        assert_eq!(format(Kind::Python, "a.py", double, FOUR).unwrap(), "x = {\"a\": \"b\"}\n");
        // 文档字符串的 \"\"\" 不算：普通字符串都是单引号
        let docstrings = "def f():\n    \"\"\"Doc.\"\"\"\n    return 'a'\n";
        assert_eq!(format(Kind::Python, "a.py", docstrings, FOUR).unwrap(), docstrings);
        let error = syntax_error(format(Kind::Python, "a.py", "def f(:\n    pass\n", FOUR));
        assert!(error.starts_with("Line 1, column 7: "), "{error}");
    }

    #[test]
    fn php_like_mago_but_safe_for_old_php() {
        let text = "<?php\nfunction f($aaaaaaaaaaaaaaaaaaaaaaaaaaaa, $bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb, $cccccccccccccccccccccccccccccc, $dddddddddddddddddd){return \"x\";}\n$a = <<<EOT\n  keep   this\nEOT;\n?>\n<p>html  stays</p>\n<?php echo 'y', 'z' ?>\n";
        let out = format(Kind::Php, "/var/www/a.php", text, FOUR).unwrap();
        assert!(out.contains("<<<EOT\n  keep   this\nEOT;"), "heredoc 原样：{out}");
        assert!(out.contains("<p>html  stays</p>"), "{out}");
        assert!(out.trim_end().ends_with("?>"), "结尾的 ?> 留着：{out}");
        // PHP 7.0 不认参数末尾的逗号
        assert!(out.contains("$dddddddddddddddddd\n) {"), "{out}");
        assert!(out.contains("return 'x';"), "单引号多：{out}");
        // 文件末尾的 ?> 后面还有空行时，去掉它会少输出一个换行
        let template = "<ul>\n<?php foreach ($rows as $r): ?>\n<li><?= $r ?></li>\n<?php endforeach; ?>\n\n";
        assert!(format(Kind::Php, "a.php", template, FOUR).unwrap().contains("endforeach; ?>"));
        let error = syntax_error(format(Kind::Php, "a.php", "<?php\nfunction (\n", FOUR));
        assert!(error.starts_with("Line 2, column 11: "), "{error}");
    }

    #[test]
    fn lua_keeps_call_style_and_long_strings() {
        let text = "local cjson = require \"cjson\"\nlocal t = {a=1,b={1,2}}\nlocal s = [[keep\n   this]]\nif ngx.var.x then ngx.say( \"hi\" ) end\n";
        let out = format(Kind::Lua, "/usr/local/openresty/a.lua", text, TWO).unwrap();
        assert_eq!(out, "local cjson = require \"cjson\"\nlocal t = { a = 1, b = { 1, 2 } }\nlocal s = [[keep\n   this]]\nif ngx.var.x then\n  ngx.say(\"hi\")\nend\n");
        assert!(syntax_error(format(Kind::Lua, "a.lua", "if x then\n", TWO)).contains("end"));
    }

    #[test]
    fn sql_guesses_the_dialect_and_keeps_strings() {
        use dprint_plugin_sql::configuration::Dialect;
        assert_eq!(sql_dialect("INSERT INTO `t` VALUES (1,'c\\'d');"), Dialect::MySql);
        assert_eq!(sql_dialect("# dump\nselect 1;"), Dialect::MySql);
        assert_eq!(sql_dialect("select $$a  b$$, x::text from t;"), Dialect::PostgreSql);
        assert_eq!(sql_dialect("select a from t where b = 'x';"), Dialect::Generic);
        let mysql = "insert into `t` values (1,'a  b'),(2,'c\\'d  e');\nselect \"dq  str\" from t;\n";
        assert_eq!(format(Kind::Sql, "dump.sql", mysql, FOUR).unwrap(), "insert into `t`\nvalues (1, 'a  b'), (2, 'c\\'d  e');\nselect \"dq  str\"\nfrom t;\n");
        let postgres = "select $$a  b$$, 'it''s  ok' from t where x=1;\n";
        assert_eq!(format(Kind::Sql, "q.sql", postgres, FOUR).unwrap(), "select $$a  b$$, 'it''s  ok'\nfrom t\nwhere x = 1;\n");
    }

    #[test]
    fn dockerfile_one_instruction_a_line() {
        let text = "from alpine\nRUN apk add \\\n    curl  # tool\nCMD [\"node\",\"server.js\"]\nRUN <<EOT\n  keep   this\nEOT\n";
        let out = format(Kind::Dockerfile, "/srv/Dockerfile", text, FOUR).unwrap();
        assert_eq!(out, "FROM alpine\nRUN apk add \\\n    curl # tool\nCMD [\"node\", \"server.js\"]\nRUN <<EOT\n  keep   this\nEOT\n");
    }

    #[test]
    fn xml_reindents_only_elements_without_text() {
        let text = "<?xml version=\"1.0\"?>\n<!-- c --><project><deps><dep><id>a</id></dep>\n<dep  x='1'/></deps>\n<name>  spaced  </name><empty></empty><blank>\n</blank></project>\n";
        let out = format(Kind::Xml, "/srv/pom.xml", text, TWO).unwrap();
        assert_eq!(
            out,
            "<?xml version=\"1.0\"?>\n<!-- c -->\n<project>\n  <deps>\n    <dep>\n      <id>a</id>\n    </dep>\n    <dep  x='1'/>\n  </deps>\n  <name>  spaced  </name>\n  <empty></empty>\n  <blank>\n</blank>\n</project>\n"
        );
        // 混着字的、xml:space="preserve" 的整段原样
        let mixed = "<doc><p>Hello <b>big</b>\n <i>world</i></p><pre xml:space=\"preserve\"><a/>  <b/></pre><![CDATA[x]]></doc>";
        assert_eq!(format(Kind::Xml, "a.xml", mixed, TWO).unwrap(), format!("{mixed}\n"));
        let preserve = "<doc><pre xml:space=\"preserve\"><a/>  <b/></pre><x><y/></x></doc>";
        assert_eq!(
            format(Kind::Xml, "a.xml", preserve, TWO).unwrap(),
            "<doc>\n  <pre xml:space=\"preserve\"><a/>  <b/></pre>\n  <x>\n    <y/>\n  </x>\n</doc>\n"
        );
        let plist = "<plist><dict>\n<key>A</key>\n<string> a </string>\n<array><string>x</string></array></dict></plist>";
        assert_eq!(
            format(Kind::Xml, "a.plist", plist, Indent { width: 4, tabs: true }).unwrap(),
            "<plist>\n\t<dict>\n\t\t<key>A</key>\n\t\t<string> a </string>\n\t\t<array>\n\t\t\t<string>x</string>\n\t\t</array>\n\t</dict>\n</plist>\n"
        );
    }

    #[test]
    fn broken_xml_reports_where() {
        let error = syntax_error(format(Kind::Xml, "a.xml", "<a>\n  <b></c>\n</a>", TWO));
        assert!(error.starts_with("Line 2, column 6: "), "{error}");
        assert_eq!(syntax_error(format(Kind::Xml, "a.xml", "<a>\n  <b>\n</b>", TWO)), "Line 1, column 1: `<a>` is never closed");
    }

    /// 几十万层也不递归，不会把栈撑爆（放在混着字的元素里，原样照抄；要重排的话每层多缩进一截，输出是平方级的，
    /// 那由子程序的内存上限拦下，见 app 的 tests/format_process.rs）。
    #[test]
    fn deep_xml_does_not_recurse() {
        let text = format!("<p>x{}{}</p>", "<a>".repeat(200_000), "</a>".repeat(200_000));
        assert_eq!(format(Kind::Xml, "a.xml", &text, TWO).unwrap(), format!("{text}\n"));
    }
}

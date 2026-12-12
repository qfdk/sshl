//! SSHL 编辑器的「格式化文档」（右键菜单、⇧⌘F；用户 2026-12-12：「JavaScript、JSON 这样的东西都可以格式化」）：按文件类型交给对应的格式化器。
//! JSON、JavaScript / TypeScript、TOML、Markdown 用 dprint 的插件，YAML、CSS、网页（HTML / Vue / Svelte）用 pretty_yaml、malva、markup_fmt
//! （Deno 的 `deno fmt` 用的就是这一套），nginx 没有现成的，自己按大括号重排缩进（`nginx.rs`）。
//! 缩进照文件自己的（同编辑器按 Tab 插的）；引号、分号这类几种写法都对的，照文件里多的那种，格式化后改动少。
//! 格式化器认不出的语法报错，一个字都不改。
//! 宁可不格式化也别改坏：XML（markup_fmt 一律去掉文本两边的空白，plist 里 `<string> a </string>` 的值就变了）、
//! SQL（sqlformat 把 PostgreSQL `$$ … $$` 字符串里面也重排了）不格式化。
//!
//! 格式化在单独的进程（`sshl-format`，见 `process.rs`）里跑，不在 SSHL 里：这些格式化器碰到嵌套很深的输入会卡住不动、把栈撑爆、
//! 或者吃掉几十 GB 内存，在 SSHL 里跑的话整个程序连同所有会话一起没了。SSHL 自己只调 `run`，链接时格式化器都被去掉（主程序小 6 MB）。

mod nginx;
mod process;

use std::borrow::Cow;
use std::path::Path;

pub use process::{CappedAllocator, Failure, LIMITS, Limits, child_main, run};

/// 一行最多这么宽（同 Prettier 的默认）。
const LINE_WIDTH: usize = 80;

/// 能格式化的几类文件。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Json,
    /// JavaScript / TypeScript（含 JSX）。
    Script,
    Yaml,
    Toml,
    Markdown,
    Css,
    Scss,
    Sass,
    Less,
    Html,
    Vue,
    Svelte,
    Nginx,
}

impl Kind {
    const ALL: [Kind; 13] = [
        Kind::Json,
        Kind::Script,
        Kind::Yaml,
        Kind::Toml,
        Kind::Markdown,
        Kind::Css,
        Kind::Scss,
        Kind::Sass,
        Kind::Less,
        Kind::Html,
        Kind::Vue,
        Kind::Svelte,
        Kind::Nginx,
    ];

    /// 传给格式化子程序的名字。
    fn name(self) -> &'static str {
        match self {
            Kind::Json => "json",
            Kind::Script => "script",
            Kind::Yaml => "yaml",
            Kind::Toml => "toml",
            Kind::Markdown => "markdown",
            Kind::Css => "css",
            Kind::Scss => "scss",
            Kind::Sass => "sass",
            Kind::Less => "less",
            Kind::Html => "html",
            Kind::Vue => "vue",
            Kind::Svelte => "svelte",
            Kind::Nginx => "nginx",
        }
    }

    fn from_name(name: &str) -> Option<Kind> {
        Self::ALL.into_iter().find(|kind| kind.name() == name)
    }
}

/// 按 Tab 时插什么、制表符显示多宽（编辑器照文件自己的认出来），格式化也按它缩进。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indent {
    pub width: usize,
    pub tabs: bool,
}

/// 格式化不了：多半是文件里有语法错误。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// 格式化器的报错（英文）：哪一行哪一列、什么错。
    Syntax(String),
    /// nginx：第几行多了一个右大括号。
    ExtraBrace(usize),
    /// nginx：少了几个右大括号。
    MissingBraces(usize),
    /// nginx：第几行的引号没有配对。
    UnclosedQuote(usize),
}

impl Error {
    /// 格式化子程序写给 SSHL 的样子：第一个词是哪种错。
    fn encode(&self) -> String {
        match self {
            Error::Syntax(message) => format!("syntax {message}"),
            Error::ExtraBrace(line) => format!("extra-brace {line}"),
            Error::MissingBraces(count) => format!("missing-braces {count}"),
            Error::UnclosedQuote(line) => format!("unclosed-quote {line}"),
        }
    }

    fn decode(text: &str) -> Option<Error> {
        let (code, rest) = text.split_once(' ').unwrap_or((text, ""));
        let number = || rest.parse().ok();
        Some(match code {
            "syntax" => Error::Syntax(rest.to_string()),
            "extra-brace" => Error::ExtraBrace(number()?),
            "missing-braces" => Error::MissingBraces(number()?),
            "unclosed-quote" => Error::UnclosedQuote(number()?),
            _ => return None,
        })
    }
}

/// 格式化 `text`（编辑器里的字，行尾只有 \n），`path` 是服务器上的路径（报错里用它的名字、按扩展名认 TypeScript / JSX）。
/// 只在格式化子程序里调（和测试）：SSHL 里用 `run`。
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
    }
}

/// 报错给用户看的那句：去掉代码摘录（dprint 空一行后接带 `~~~~` 的摘录，YAML 是 `1 | …` 这样的行，都按等宽字体对齐，
/// 在提示框里对不齐）和 `file:///` 前缀。
fn syntax(error: impl std::fmt::Display) -> Error {
    let text = error.to_string().replace("file:///", "");
    let first = text.split("\n\n").next().unwrap_or(&text);
    let excerpt = |line: &str| line.trim_start_matches(|c: char| c.is_ascii_digit()).trim_start().starts_with('|');
    Error::Syntax(first.lines().map(str::trim).filter(|line| !line.is_empty() && !excerpt(line)).collect::<Vec<_>>().join(": "))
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
    fn kinds_and_errors_survive_the_trip_to_the_formatting_process() {
        for kind in Kind::ALL {
            assert_eq!(Kind::from_name(kind.name()), Some(kind));
        }
        assert_eq!(Kind::from_name("xml"), None);
        for error in [Error::Syntax("Line 1, column 9: Expected ...".into()), Error::ExtraBrace(3), Error::MissingBraces(2), Error::UnclosedQuote(1)] {
            assert_eq!(Error::decode(&error.encode()), Some(error));
        }
        assert_eq!(Error::decode("syntax "), Some(Error::Syntax(String::new())));
        assert_eq!(Error::decode("extra-brace x"), None);
        assert_eq!(Error::decode("something"), None);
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
}

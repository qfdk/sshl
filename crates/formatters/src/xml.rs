//! XML：只重排元素之间的缩进，别的一个字不动（同 xmllint --format）。只有子元素、没有字的元素（`<dependencies>` 下面一个个
//! `<dependency>`、plist 的 `<dict>`）才把子元素各放一行、按层缩进；里面有字的（`<string> a </string>`、`<p>你好 <b>世界</b></p>`）
//! 连同它下面的整段原样留着：字两边的空白可能就是值的一部分（plist 的字符串），混着字的元素之间的空白要显示出来。
//! `xml:space="preserve"` 下面的也原样留着。标签（属性的换行、引号）、注释、CDATA、处理指令都按原文照抄。
//! 不递归：几十万层也只是一个栈。

use std::ops::Range;

use quick_xml::events::Event;
use quick_xml::reader::Reader;

use crate::{Error, Indent, at};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Piece {
    Start,
    End,
    Empty,
    /// 字（含 CDATA、`&amp;` 这样的引用）。
    Text,
    /// 注释、处理指令、`<?xml …?>`、DOCTYPE。
    Other,
}

struct Token {
    piece: Piece,
    range: Range<usize>,
    /// 只有空白的字。
    blank: bool,
    /// 开始标签上写的 `xml:space`：`preserve` 是 Some(true)，`default` 是 Some(false)。
    preserve: Option<bool>,
}

pub fn format(text: &str, indent: Indent) -> Result<String, Error> {
    let tokens = tokenize(text)?;
    let relayout = plan(&tokens);
    let unit = if indent.tabs { "\t".to_string() } else { " ".repeat(indent.width) };
    let mut out = String::with_capacity(text.len() + text.len() / 4);
    // 没闭合的各个元素：它的内容重不重排。最外面（文档这一层）总是重排：开头的声明、注释、根元素各占一行
    let mut open: Vec<bool> = Vec::new();
    let line = |out: &mut String, level: usize| {
        if !out.is_empty() {
            out.push('\n');
        }
        for _ in 0..level {
            out.push_str(&unit);
        }
    };
    for (i, token) in tokens.iter().enumerate() {
        let raw = &text[token.range.clone()];
        if !open.last().copied().unwrap_or(true) {
            // 原样留着的元素里面：照抄
            out.push_str(raw);
            match token.piece {
                Piece::Start => open.push(false),
                Piece::End => {
                    open.pop();
                }
                _ => {}
            }
            continue;
        }
        match token.piece {
            // 子元素之间的空白换成换行加缩进
            Piece::Text if token.blank => {}
            Piece::End => {
                open.pop();
                line(&mut out, open.len());
                out.push_str(raw);
            }
            piece => {
                line(&mut out, open.len());
                out.push_str(raw);
                if piece == Piece::Start {
                    open.push(relayout[i]);
                }
            }
        }
    }
    out.push('\n');
    Ok(out)
}

/// 按原文切成一段段（每段的字节范围），顺便查标签配不配对。
fn tokenize(text: &str) -> Result<Vec<Token>, Error> {
    let mut reader = Reader::from_str(text);
    reader.config_mut().trim_text(false);
    let mut tokens = Vec::new();
    // 没闭合的开始标签在哪儿（报「没闭合」用）
    let mut open = Vec::new();
    loop {
        let start = reader.buffer_position() as usize;
        let event = reader.read_event().map_err(|error| at(text, reader.error_position() as usize, error))?;
        let range = start..reader.buffer_position() as usize;
        let (piece, preserve) = match &event {
            Event::Eof => break,
            Event::Start(tag) => {
                open.push(range.start);
                let space = tag.try_get_attribute("xml:space").ok().flatten();
                (Piece::Start, space.map(|space| space.value.as_ref() == b"preserve"))
            }
            Event::End(_) => {
                open.pop();
                (Piece::End, None)
            }
            Event::Empty(_) => (Piece::Empty, None),
            Event::Text(_) | Event::CData(_) | Event::GeneralRef(_) => (Piece::Text, None),
            Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) => (Piece::Other, None),
        };
        let blank = matches!(event, Event::Text(_)) && text[range.clone()].bytes().all(|b| matches!(b, b' ' | b'\t' | b'\n' | b'\r'));
        tokens.push(Token { piece, range, blank, preserve });
    }
    if let Some(&start) = open.last() {
        let name = text[start + 1..].split(|c: char| c.is_whitespace() || c == '>' || c == '/').next().unwrap_or_default();
        return Err(at(text, start, format_args!("`<{name}>` is never closed")));
    }
    Ok(tokens)
}

/// 每个开始标签（按位置）：它的内容重不重排——有子元素、没有字、不在 `xml:space="preserve"` 里。
fn plan(tokens: &[Token]) -> Vec<bool> {
    struct Open {
        at: usize,
        elements: bool,
        text: bool,
        preserve: bool,
    }
    let mut relayout = vec![false; tokens.len()];
    let mut open: Vec<Open> = Vec::new();
    for (i, token) in tokens.iter().enumerate() {
        match token.piece {
            Piece::Start => {
                let inherited = open.last().is_some_and(|parent| parent.preserve);
                if let Some(parent) = open.last_mut() {
                    parent.elements = true;
                }
                open.push(Open { at: i, elements: false, text: false, preserve: token.preserve.unwrap_or(inherited) });
            }
            Piece::Empty => {
                if let Some(parent) = open.last_mut() {
                    parent.elements = true;
                }
            }
            Piece::Text if !token.blank => {
                if let Some(parent) = open.last_mut() {
                    parent.text = true;
                }
            }
            Piece::End => {
                if let Some(element) = open.pop() {
                    relayout[element.at] = element.elements && !element.text && !element.preserve;
                }
            }
            _ => {}
        }
    }
    relayout
}

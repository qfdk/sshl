//! 终端的字形缓存：每个字（按粗体 / 斜体）只排一次版，记下排出来的字形，之后每帧按格子直接画（`Window::paint_glyph`）。
//!
//! 原来每帧把同样式的一段格子交给 CoreText 排一遍（`shape_line`）、再把每个字挪回自己那一格（`snap_to_cells`），
//! 每段还自己开一个绘制层；整屏重画（Claude Code、vim、htop）时这些占了主线程一半以上。终端是一格一个字、
//! 每个字都摆在自己那一格的左边上，连字也关着，所以一个字单独排出来的字形和放在一段里排出来的一样：
//! 字体回退（JetBrains Mono → Menlo → 系统的）也是 CoreText 按这个字选的，基线只看请求的那款字体（同 GPUI 排一行时）。
//! 要看上下文才排得对的字（组合附加符号、从右往左的文字、要拼合的南亚 / 东南亚文字，`needs_context`）不走这里，
//! 照旧整段排；一格里有好几个码点的（组合字符、emoji 修饰）整格一起排一次，也缓存起来。

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};
use std::sync::Arc;

use gpui::{Font, FontFallbacks, FontFeatures, FontId, FontStyle, FontWeight, Global, GlyphId, Pixels, TextRun, WindowTextSystem, black, font};

use super::frame::{Cell, flags};

/// 一个字排出来的一个字形：相对这一格左边、基线的位置。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CellGlyph {
    pub font_id: FontId,
    pub id: GlyphId,
    pub x: Pixels,
    pub y: Pixels,
    pub emoji: bool,
}

/// 一格里的字排出来的样子。
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Shaped {
    pub glyphs: Box<[CellGlyph]>,
    /// 请求的那款字体（不是回退到的）的上伸、下伸：基线和下划线的位置按它算，同 GPUI 排一行时。
    pub ascent: Pixels,
    pub descent: Pixels,
}

impl Shaped {
    /// 行高 `line_height` 时基线离这一行顶边多远（同 GPUI 的 `paint_line`）。
    pub fn baseline(&self, line_height: Pixels) -> Pixels {
        (line_height - self.ascent - self.descent) / 2. + self.ascent
    }
}

/// 连字关掉：`===`、`->` 一格一个字（同 Ghostty 的 `font-feature = -calt` / `-liga`）。编辑器的字同终端，也用这个。
pub fn without_ligatures() -> FontFeatures {
    FontFeatures(Arc::new(vec![("calt".into(), 0), ("liga".into(), 0)]))
}

/// 终端用的四种字重 / 斜体。
pub(super) struct Fonts {
    pub regular: Font,
    pub bold: Font,
    pub italic: Font,
    pub bold_italic: Font,
}

impl Fonts {
    pub fn new(family: &str) -> Self {
        let features = without_ligatures();
        // 字体里没有的字依次在这几个里找，再往后才是系统按语言给的回退列表。那份列表前面是苹方、冬青黑体：
        // 中文字体里的符号是全角的（▱ 一个 em 宽），按格子放就叠到下一格上（Claude Code 进度条 ▰▰▱▱ 里的 ▱，用户报过）。
        // 所以先找 Menlo：每台 Mac 都有的等宽字体，一格 0.602 em（JetBrains Mono 0.6），同 Ghostty 主字体没有的字先找等宽字体。
        // 它没有中文和全角标点，中文照旧走苹方。
        let fallbacks = [crate::settings::DEFAULT_FONT_FAMILY, "Apple Color Emoji", "Menlo"];
        let regular = Font {
            features,
            fallbacks: Some(FontFallbacks::from_fonts(fallbacks.map(String::from).to_vec())),
            ..font(family.to_string())
        };
        let bold = Font { weight: FontWeight::BOLD, ..regular.clone() };
        let italic = Font { style: FontStyle::Italic, ..regular.clone() };
        let bold_italic = Font { style: FontStyle::Italic, ..bold.clone() };
        Self { regular, bold, italic, bold_italic }
    }

    pub fn pick(&self, cell_flags: u16) -> &Font {
        match style_index(cell_flags) {
            0 => &self.regular,
            1 => &self.bold,
            2 => &self.italic,
            _ => &self.bold_italic,
        }
    }
}

/// 粗体 1、斜体 2。
fn style_index(cell_flags: u16) -> usize {
    usize::from(cell_flags & flags::BOLD != 0) | usize::from(cell_flags & flags::ITALIC != 0) << 1
}

/// 要看上下文才排得对的字：组合附加符号、从右往左的文字（希伯来文、阿拉伯文…）、字母要拼合的南亚 / 东南亚文字、
/// 朝鲜文字母（Jamo 拼成音节）、零宽和方向格式字符、变体选择符。这些照旧整段交给 CoreText 排。
/// 别的——拉丁 / 希腊 / 西里尔字母、标点符号、框线、盲文、中日韩、朝鲜文音节、表情、Nerd Font 图标——一个字单独排和放在一段里排一样。
pub(super) fn needs_context(ch: char) -> bool {
    let code = u32::from(ch);
    code >= 0x0300
        && matches!(code,
        0x0300..=0x036F             // 组合附加符号
        | 0x0483..=0x0489           // 西里尔组合符号
        | 0x0591..=0x08FF           // 希伯来、阿拉伯、叙利亚、它拿、西非书面…
        | 0x0900..=0x0DFF           // 天城文 … 僧伽罗文
        | 0x0E00..=0x0FFF           // 泰文、老挝文、藏文
        | 0x1000..=0x109F           // 缅甸文
        | 0x1100..=0x11FF           // 朝鲜文字母
        | 0x1700..=0x18AF           // 菲律宾诸文、高棉文、蒙古文
        | 0x1900..=0x1DFF           // 林布文 … 组合附加符号补充
        | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x206F // 零宽、方向格式字符
        | 0x20D0..=0x20FF           // 符号用组合附加符号
        | 0x302A..=0x302F | 0x3099..=0x309A // 中日韩、假名的组合符号
        | 0xA800..=0xABFF           // 婆罗米系文字补充
        | 0xD7B0..=0xD7FF           // 朝鲜文字母扩展 B
        | 0xFB1D..=0xFDFF           // 希伯来、阿拉伯表现形式 A
        | 0xFE00..=0xFE0F           // 变体选择符
        | 0xFE20..=0xFE2F           // 组合半符号
        | 0xFE70..=0xFEFF           // 阿拉伯表现形式 B
        | 0x10000..=0x1EFFF         // 增补平面里的古文字（多是要拼合的）
        | 0xE0000..=0xE0FFF         // 标签、变体选择符补充
        )
}

/// 一个字的缓存键：码点和字重 / 斜体（`style_index`）。
fn char_key(ch: char, style: usize) -> u32 {
    u32::from(ch) << 2 | style as u32
}

/// 字的缓存键已经是散开的整数，不用 SipHash（每帧上万次查找）。
#[derive(Default)]
struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = (self.0.rotate_left(5) ^ u64::from(byte)).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
        }
    }

    fn write_u32(&mut self, value: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(value)).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

/// 缓存里最多记这么多个不同的字（不算 ASCII）：程序打出一大堆随机字符时不至于一直长下去，满了清空重来。
const MAX_ENTRIES: usize = 20_000;

/// 每个窗口共用一份（字体、字号是全局设置，所有终端一样）。
pub(super) struct GlyphCache {
    family: String,
    font_size: Pixels,
    cell_width: Pixels,
    fonts: Fonts,
    /// ASCII 直接按（字重 / 斜体，码点）查表。
    ascii: Vec<Option<Shaped>>,
    chars: HashMap<u32, Shaped, BuildHasherDefault<KeyHasher>>,
    /// 一格里好几个码点的（组合字符、emoji 修饰）和要看上下文的宽字符：（整格的字，字重 / 斜体 + 宽字符）。
    clusters: HashMap<(Box<str>, u8), Shaped>,
}

impl Global for GlyphCache {}

impl Default for GlyphCache {
    fn default() -> Self {
        Self {
            family: String::new(),
            font_size: Pixels::ZERO,
            cell_width: Pixels::ZERO,
            fonts: Fonts::new(crate::settings::DEFAULT_FONT_FAMILY),
            ascii: vec![None; 4 * 128],
            chars: HashMap::default(),
            clusters: HashMap::new(),
        }
    }
}

impl GlyphCache {
    /// 每帧画之前：字体、字号、格宽（换到别的缩放比例的屏幕上）变了就清空重排。
    pub fn prepare(&mut self, family: &str, font_size: Pixels, cell_width: Pixels) {
        if self.family == family && self.font_size == font_size && self.cell_width == cell_width {
            return;
        }
        if self.family != family {
            self.family = family.to_string();
            self.fonts = Fonts::new(family);
        }
        self.font_size = font_size;
        self.cell_width = cell_width;
        self.ascii.iter_mut().for_each(|entry| *entry = None);
        self.chars.clear();
        self.clusters.clear();
    }

    pub fn fonts(&self) -> &Fonts {
        &self.fonts
    }

    /// 这种字重 / 斜体的字体的上伸、下伸（下划线、删除线的位置按它算）。
    pub fn metrics(&mut self, text_system: &WindowTextSystem, cell_flags: u16) -> (Pixels, Pixels) {
        let Self { fonts, font_size, ascii, .. } = self;
        let space = ascii[style_index(cell_flags) * 128 + usize::from(b' ')]
            .get_or_insert_with(|| shape(text_system, fonts.pick(cell_flags), " ", *font_size, None, true));
        (space.ascent, space.descent)
    }

    /// 这一格的字形。要看上下文的字（`needs_context`，又不是宽字符）返回 None：调用方把它和后面同样的字整段排。
    pub fn cell(&mut self, text_system: &WindowTextSystem, cell: &Cell) -> Option<&Shaped> {
        let style = style_index(cell.flags);
        let wide = cell.has(flags::WIDE);
        if cell.extra.is_some() || (wide && needs_context(cell.ch)) {
            return Some(self.cluster(text_system, cell, style, wide));
        }
        if needs_context(cell.ch) {
            return None;
        }
        let Self { fonts, font_size, ascii, chars, .. } = self;
        if cell.ch.is_ascii() {
            let slot = &mut ascii[style * 128 + cell.ch as usize];
            return Some(slot.get_or_insert_with(|| shape(text_system, fonts.pick(cell.flags), cell.ch.encode_utf8(&mut [0; 4]), *font_size, None, true)));
        }
        let key = char_key(cell.ch, style);
        if !chars.contains_key(&key) {
            if chars.len() >= MAX_ENTRIES {
                chars.clear();
            }
            chars.insert(key, shape(text_system, fonts.pick(cell.flags), cell.ch.encode_utf8(&mut [0; 4]), *font_size, None, true));
        }
        chars.get(&key)
    }

    /// 整格一起排（同原来的做法：按一格或两格的宽度排，`force_width`）。
    fn cluster(&mut self, text_system: &WindowTextSystem, cell: &Cell, style: usize, wide: bool) -> &Shaped {
        let mut text = String::with_capacity(8);
        text.push(cell.ch);
        if let Some(extra) = &cell.extra {
            text.push_str(extra);
        }
        let key = (text.into_boxed_str(), style as u8 | u8::from(wide) << 2);
        if !self.clusters.contains_key(&key) {
            if self.clusters.len() >= MAX_ENTRIES {
                self.clusters.clear();
            }
            let width = if wide { self.cell_width * 2. } else { self.cell_width };
            let shaped = shape(text_system, self.fonts.pick(cell.flags), &key.0, self.font_size, Some(width), false);
            self.clusters.insert(key.clone(), shaped);
        }
        &self.clusters[&key]
    }
}

/// 排一个字（或一格的字形簇）。`relative`：字形位置从第一个字形算起（同 `snap_to_cells` 把字的第一个字形放在格子左边上），
/// 否则照排出来的位置（同原来按格宽排的整格）。
fn shape(text_system: &WindowTextSystem, font: &Font, text: &str, font_size: Pixels, force_width: Option<Pixels>, relative: bool) -> Shaped {
    let run = TextRun { len: text.len(), font: font.clone(), color: black(), background_color: None, underline: None, strikethrough: None };
    let layout = text_system.layout_line(text, font_size, &[run], force_width);
    let origin = if relative { layout.runs.iter().find_map(|run| run.glyphs.first()).map_or(Pixels::ZERO, |glyph| glyph.position.x) } else { Pixels::ZERO };
    let glyphs = layout
        .runs
        .iter()
        .flat_map(|run| {
            run.glyphs.iter().map(move |glyph| CellGlyph {
                font_id: run.font_id,
                id: glyph.id,
                x: glyph.position.x - origin,
                y: glyph.position.y,
                emoji: glyph.is_emoji,
            })
        })
        .collect();
    Shaped { glyphs, ascent: layout.ascent, descent: layout.descent }
}

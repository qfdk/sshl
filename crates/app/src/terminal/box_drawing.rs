//! 框线字符（U+2500–U+257F 里的细线、粗线、双线、虚线、圆角：─ │ ┌ ┼ ═ ╔ ╭ ┄ ╴ 这些）按格子自己画，不用字体的字形（同 Ghostty 的 sprite font）。
//! 字体里的线伸出格子外一点（JetBrains Mono 的 ─ 从 -20 画到 620、字宽 600，│ 上下各多出 0.1 em），相邻两格的字形在接缝处叠着：
//! 暗淡（SGR 2）的字带透明度，叠着的地方画了两遍、亮一截，整条边框成了一串珠子（Mistral Vibe 的边框全是这样，用户 2026-12-01 报过）。
//! 自己画的话线正好画到格子边上，拼起来是一条匀称的线。直线、拐角、分叉照搬 Ghostty 的画法（`font/sprite/draw/box.zig` 的 `linesChar`，
//! 细 / 粗 / 双线混搭的接头规则都在里面）。Ghostty 画在一张遮罩上，块和块叠着没关系；这里一块块涂半透明色，叠着就亮，
//! 所以先合成设备像素的遮罩，再切成互不重叠的矩形（[`disjoint`]），按格子大小缓存。
//! 线宽同 Ghostty：细线是字体建议的下划线粗细（0.05 em）向上取整到设备像素，粗线是它的两倍，双线是两条细线、中间隔一条细线宽。
//! 斜线（╱ ╲ ╳）不是横平竖直，还交给字体。

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{Bounds, Pixels, Point, point, px};

/// 细线占字号的多少（JetBrains Mono 的 underlineThickness 是 50 / 1000）。
const LIGHT_EM: f32 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Weight {
    None,
    Light,
    Heavy,
    Double,
}

/// 一个自己画的框线字符。
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum BoxChar {
    /// 从格子中心往上、右、下、左伸出去的四条臂。
    Lines([Weight; 4]),
    /// 虚线：竖的还是横的、几段、粗不粗。
    Dashes { vertical: bool, count: u8, heavy: bool },
    /// 圆角：弧线连着的两条边（下 / 上，右 / 左）。
    Arc { down: bool, right: bool },
}

/// 怎么画：几块矩形，或者一条（直线 + 四分之一圆 + 直线）的描边。
#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Rects(Vec<Bounds<Pixels>>),
    Arc { from: Point<Pixels>, arc_start: Point<Pixels>, arc_end: Point<Pixels>, to: Point<Pixels>, radius: Pixels, sweep: bool, width: Pixels },
}

/// U+2500–U+254B、U+2550–U+256C 和 U+2574–U+257F 的四条臂（上、右、下、左；0 没有、1 细、2 粗、3 双线），顺序同 Unicode；虚线另算，这里占个位。
const LINES: [[u8; 4]; 76] = [
    [0, 1, 0, 1], [0, 2, 0, 2], [1, 0, 1, 0], [2, 0, 2, 0], // ─ ━ │ ┃
    [0; 4], [0; 4], [0; 4], [0; 4], [0; 4], [0; 4], [0; 4], [0; 4], // ┄ ┅ ┆ ┇ ┈ ┉ ┊ ┋
    [0, 1, 1, 0], [0, 2, 1, 0], [0, 1, 2, 0], [0, 2, 2, 0], // ┌ ┍ ┎ ┏
    [0, 0, 1, 1], [0, 0, 1, 2], [0, 0, 2, 1], [0, 0, 2, 2], // ┐ ┑ ┒ ┓
    [1, 1, 0, 0], [1, 2, 0, 0], [2, 1, 0, 0], [2, 2, 0, 0], // └ ┕ ┖ ┗
    [1, 0, 0, 1], [1, 0, 0, 2], [2, 0, 0, 1], [2, 0, 0, 2], // ┘ ┙ ┚ ┛
    [1, 1, 1, 0], [1, 2, 1, 0], [2, 1, 1, 0], [1, 1, 2, 0], // ├ ┝ ┞ ┟
    [2, 1, 2, 0], [2, 2, 1, 0], [1, 2, 2, 0], [2, 2, 2, 0], // ┠ ┡ ┢ ┣
    [1, 0, 1, 1], [1, 0, 1, 2], [2, 0, 1, 1], [1, 0, 2, 1], // ┤ ┥ ┦ ┧
    [2, 0, 2, 1], [2, 0, 1, 2], [1, 0, 2, 2], [2, 0, 2, 2], // ┨ ┩ ┪ ┫
    [0, 1, 1, 1], [0, 1, 1, 2], [0, 2, 1, 1], [0, 2, 1, 2], // ┬ ┭ ┮ ┯
    [0, 1, 2, 1], [0, 1, 2, 2], [0, 2, 2, 1], [0, 2, 2, 2], // ┰ ┱ ┲ ┳
    [1, 1, 0, 1], [1, 1, 0, 2], [1, 2, 0, 1], [1, 2, 0, 2], // ┴ ┵ ┶ ┷
    [2, 1, 0, 1], [2, 1, 0, 2], [2, 2, 0, 1], [2, 2, 0, 2], // ┸ ┹ ┺ ┻
    [1, 1, 1, 1], [1, 1, 1, 2], [1, 2, 1, 1], [1, 2, 1, 2], // ┼ ┽ ┾ ┿
    [2, 1, 1, 1], [1, 1, 2, 1], [2, 1, 2, 1], [2, 1, 1, 2], // ╀ ╁ ╂ ╃
    [2, 2, 1, 1], [1, 1, 2, 2], [1, 2, 2, 1], [2, 2, 1, 2], // ╄ ╅ ╆ ╇
    [1, 2, 2, 2], [2, 1, 2, 2], [2, 2, 2, 1], [2, 2, 2, 2], // ╈ ╉ ╊ ╋
];

const DOUBLE_LINES: [[u8; 4]; 29] = [
    [0, 3, 0, 3], [3, 0, 3, 0], // ═ ║
    [0, 3, 1, 0], [0, 1, 3, 0], [0, 3, 3, 0], // ╒ ╓ ╔
    [0, 0, 1, 3], [0, 0, 3, 1], [0, 0, 3, 3], // ╕ ╖ ╗
    [1, 3, 0, 0], [3, 1, 0, 0], [3, 3, 0, 0], // ╘ ╙ ╚
    [1, 0, 0, 3], [3, 0, 0, 1], [3, 0, 0, 3], // ╛ ╜ ╝
    [1, 3, 1, 0], [3, 1, 3, 0], [3, 3, 3, 0], // ╞ ╟ ╠
    [1, 0, 1, 3], [3, 0, 3, 1], [3, 0, 3, 3], // ╡ ╢ ╣
    [0, 3, 1, 3], [0, 1, 3, 1], [0, 3, 3, 3], // ╤ ╥ ╦
    [1, 3, 0, 3], [3, 1, 0, 1], [3, 3, 0, 3], // ╧ ╨ ╩
    [1, 3, 1, 3], [3, 1, 3, 1], [3, 3, 3, 3], // ╪ ╫ ╬
];

const HALF_LINES: [[u8; 4]; 12] = [
    [0, 0, 0, 1], [1, 0, 0, 0], [0, 1, 0, 0], [0, 0, 1, 0], // ╴ ╵ ╶ ╷
    [0, 0, 0, 2], [2, 0, 0, 0], [0, 2, 0, 0], [0, 0, 2, 0], // ╸ ╹ ╺ ╻
    [0, 2, 0, 1], [1, 0, 2, 0], [0, 1, 0, 2], [2, 0, 1, 0], // ╼ ╽ ╾ ╿
];

fn arms(code: [u8; 4]) -> BoxChar {
    BoxChar::Lines(code.map(|w| match w {
        0 => Weight::None,
        1 => Weight::Light,
        2 => Weight::Heavy,
        _ => Weight::Double,
    }))
}

/// 是自己画的框线字符就给出画法，别的字符交给字体。
pub fn box_char(ch: char) -> Option<BoxChar> {
    let dashes = |vertical, count, heavy| Some(BoxChar::Dashes { vertical, count, heavy });
    match ch as u32 {
        0x2504 => dashes(false, 3, false),
        0x2505 => dashes(false, 3, true),
        0x2506 => dashes(true, 3, false),
        0x2507 => dashes(true, 3, true),
        0x2508 => dashes(false, 4, false),
        0x2509 => dashes(false, 4, true),
        0x250A => dashes(true, 4, false),
        0x250B => dashes(true, 4, true),
        0x254C => dashes(false, 2, false),
        0x254D => dashes(false, 2, true),
        0x254E => dashes(true, 2, false),
        0x254F => dashes(true, 2, true),
        code @ 0x2500..=0x254B => Some(arms(LINES[(code - 0x2500) as usize])),
        code @ 0x2550..=0x256C => Some(arms(DOUBLE_LINES[(code - 0x2550) as usize])),
        0x256D => Some(BoxChar::Arc { down: true, right: true }),
        0x256E => Some(BoxChar::Arc { down: true, right: false }),
        0x256F => Some(BoxChar::Arc { down: false, right: false }),
        0x2570 => Some(BoxChar::Arc { down: false, right: true }),
        code @ 0x2574..=0x257F => Some(arms(HALF_LINES[(code - 0x2574) as usize])),
        _ => None,
    }
}

/// 细线几个设备像素。
pub fn light_px(font_size: Pixels, scale: f32) -> i32 {
    (f32::from(font_size) * LIGHT_EM * scale).ceil().max(1.) as i32
}

/// 一段从 `start` 开始、`thickness` 粗、在 `total` 里居中的带子（设备像素）。
fn band(total: i32, thickness: i32) -> (i32, i32) {
    let start = (total - thickness).max(0) / 2;
    (start, (start + thickness).min(total))
}

/// （四条臂, 格宽, 格高, 线宽）→ 要涂的矩形（设备像素）。
type LineCache = HashMap<([Weight; 4], i32, i32, i32), Rc<[[i32; 4]]>>;

thread_local! {
    /// 画法只和（四条臂, 格宽, 格高, 线宽）有关：满屏边框每帧都要画，算一次就记着（字号、缩放就那么几种）。
    static LINE_CACHE: RefCell<LineCache> = RefCell::new(HashMap::new());
}

/// 直线、拐角、分叉要涂的几块（左、上、右、下，设备像素，可能互相叠着），照搬 Ghostty 的 `linesChar`：
/// 每条臂从格子边伸到中间，伸到哪儿看另外几条臂是什么（粗的、双线的接头处让开或盖住），双线的内外两条各自拐弯。
fn line_boxes([up, right, down, left]: [Weight; 4], width: i32, height: i32, light: i32) -> Vec<[i32; 4]> {
    use Weight::{Double, Heavy, Light, None};
    let heavy = light * 2;
    let h_light_top = (height - light).max(0) / 2;
    let h_light_bottom = h_light_top + light;
    let h_heavy_top = (height - heavy).max(0) / 2;
    let h_heavy_bottom = h_heavy_top + heavy;
    let h_double_top = (h_light_top - light).max(0);
    let h_double_bottom = (h_light_bottom + light).min(height);
    let v_light_left = (width - light).max(0) / 2;
    let v_light_right = v_light_left + light;
    let v_heavy_left = (width - heavy).max(0) / 2;
    let v_heavy_right = v_heavy_left + heavy;
    let v_double_left = (v_light_left - light).max(0);
    let v_double_right = (v_light_right + light).min(width);

    // 竖线往中间伸到哪儿：横的有粗线就到粗线的边；两边不一样（或上下一样）时到横线（双线的外边）的另一边；没有横线到中心；
    // 两边一样、上下不一样时停在横线这一边（让另一头的竖线穿过去）
    let up_bottom = if left == Heavy || right == Heavy {
        h_heavy_bottom
    } else if left != right || down == up {
        if left == Double || right == Double { h_double_bottom } else { h_light_bottom }
    } else if left == None && right == None {
        h_light_bottom
    } else {
        h_light_top
    };
    let down_top = if left == Heavy || right == Heavy {
        h_heavy_top
    } else if left != right || up == down {
        if left == Double || right == Double { h_double_top } else { h_light_top }
    } else if left == None && right == None {
        h_light_top
    } else {
        h_light_bottom
    };
    let left_right = if up == Heavy || down == Heavy {
        v_heavy_right
    } else if up != down || left == right {
        if up == Double || down == Double { v_double_right } else { v_light_right }
    } else if up == None && down == None {
        v_light_right
    } else {
        v_light_left
    };
    let right_left = if up == Heavy || down == Heavy {
        v_heavy_left
    } else if up != down || right == left {
        if up == Double || down == Double { v_double_left } else { v_light_left }
    } else if up == None && down == None {
        v_light_left
    } else {
        v_light_right
    };

    let mut boxes = Vec::new();
    match up {
        None => {}
        Light => boxes.push([v_light_left, 0, v_light_right, up_bottom]),
        Heavy => boxes.push([v_heavy_left, 0, v_heavy_right, up_bottom]),
        Double => {
            boxes.push([v_double_left, 0, v_light_left, if left == Double { h_light_top } else { up_bottom }]);
            boxes.push([v_light_right, 0, v_double_right, if right == Double { h_light_top } else { up_bottom }]);
        }
    }
    match right {
        None => {}
        Light => boxes.push([right_left, h_light_top, width, h_light_bottom]),
        Heavy => boxes.push([right_left, h_heavy_top, width, h_heavy_bottom]),
        Double => {
            boxes.push([if up == Double { v_light_right } else { right_left }, h_double_top, width, h_light_top]);
            boxes.push([if down == Double { v_light_right } else { right_left }, h_light_bottom, width, h_double_bottom]);
        }
    }
    match down {
        None => {}
        Light => boxes.push([v_light_left, down_top, v_light_right, height]),
        Heavy => boxes.push([v_heavy_left, down_top, v_heavy_right, height]),
        Double => {
            boxes.push([v_double_left, if left == Double { h_light_bottom } else { down_top }, v_light_left, height]);
            boxes.push([v_light_right, if right == Double { h_light_bottom } else { down_top }, v_double_right, height]);
        }
    }
    match left {
        None => {}
        Light => boxes.push([0, h_light_top, left_right, h_light_bottom]),
        Heavy => boxes.push([0, h_heavy_top, left_right, h_heavy_bottom]),
        Double => {
            boxes.push([0, h_double_top, if up == Double { v_light_left } else { left_right }, h_light_top]);
            boxes.push([0, h_light_bottom, if down == Double { v_light_left } else { left_right }, h_double_bottom]);
        }
    }
    boxes
}

/// 把可能叠着的几块合成一张 `width` × `height` 的遮罩，再切成互不重叠的矩形：每行连着的一段是一块，上下几行一模一样的段并成一块。
fn disjoint(boxes: &[[i32; 4]], width: i32, height: i32) -> Vec<[i32; 4]> {
    let (w, h) = (width.max(0) as usize, height.max(0) as usize);
    let mut mask = vec![false; w * h];
    for &[x0, y0, x1, y1] in boxes {
        for y in y0.clamp(0, height)..y1.clamp(0, height) {
            for x in x0.clamp(0, width)..x1.clamp(0, width) {
                mask[y as usize * w + x as usize] = true;
            }
        }
    }
    let mut rects: Vec<[i32; 4]> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    for y in 0..h {
        let mut next = Vec::new();
        let mut x = 0;
        while x < w {
            if !mask[y * w + x] {
                x += 1;
                continue;
            }
            let start = x;
            while x < w && mask[y * w + x] {
                x += 1;
            }
            let (x0, x1) = (start as i32, x as i32);
            match open.iter().copied().find(|&i| rects[i][0] == x0 && rects[i][2] == x1) {
                Some(i) => {
                    rects[i][3] = y as i32 + 1;
                    next.push(i);
                }
                Option::None => {
                    rects.push([x0, y as i32, x1, y as i32 + 1]);
                    next.push(rects.len() - 1);
                }
            }
        }
        open = next;
    }
    rects
}

impl BoxChar {
    /// 在 `cell` 这一格里怎么画。位置按设备像素算，`cell` 的边原样用，所以和相邻格子拼得上。
    pub fn shape(self, cell: Bounds<Pixels>, scale: f32, light: i32) -> Shape {
        let width = (f32::from(cell.size.width) * scale).round() as i32;
        let height = (f32::from(cell.size.height) * scale).round() as i32;
        let to_px = |v: f32| px(v / scale);
        let at = |x: f32, y: f32| point(cell.origin.x + to_px(x), cell.origin.y + to_px(y));
        let rect = |x0: i32, y0: i32, x1: i32, y1: i32| Bounds::from_corners(at(x0 as f32, y0 as f32), at(x1 as f32, y1 as f32));
        match self {
            BoxChar::Lines(arms) => {
                let rects = LINE_CACHE.with(|cache| {
                    cache.borrow_mut().entry((arms, width, height, light)).or_insert_with(|| disjoint(&line_boxes(arms, width, height, light), width, height).into()).clone()
                });
                Shape::Rects(rects.iter().map(|&[x0, y0, x1, y1]| rect(x0, y0, x1, y1)).collect())
            }
            BoxChar::Dashes { vertical, count, heavy } => {
                let thickness = if heavy { light * 2 } else { light };
                let (length, across) = if vertical { (height, width) } else { (width, height) };
                let (c0, c1) = band(across, thickness);
                let count = i32::from(count);
                // 段与段之间的空当同 Ghostty：至少 4 个设备像素（细线宽过 4 时同线宽），但不超过每段的一半
                let gap = light.max(4).min(length / (2 * count)).max(1);
                let rects = (0..count)
                    .map(|i| {
                        let a = ((i * length) as f32 / count as f32 + gap as f32 / 2.).round() as i32;
                        let b = (((i + 1) * length) as f32 / count as f32 - gap as f32 / 2.).round() as i32;
                        if vertical { rect(c0, a, c1, b) } else { rect(a, c0, b, c1) }
                    })
                    .collect();
                Shape::Rects(rects)
            }
            BoxChar::Arc { down, right } => {
                // 线的中心线同直线（细线那条带子的正中），这样和隔壁格子的 ─ │ 正好对上
                let (x0, _) = band(width, light);
                let (y0, _) = band(height, light);
                let cx = x0 as f32 + light as f32 / 2.;
                let cy = y0 as f32 + light as f32 / 2.;
                let horizontal_room = if right { width as f32 - cx } else { cx };
                let vertical_room = if down { height as f32 - cy } else { cy };
                let radius = horizontal_room.min(vertical_room);
                let dx = if right { 1. } else { -1. };
                let dy = if down { 1. } else { -1. };
                let edge_y = if down { height as f32 } else { 0. };
                let edge_x = if right { width as f32 } else { 0. };
                // 从上 / 下边沿着竖线走到弧的起点，弧拐到横线上，再走到左 / 右边；
                // 圆心在 (cx + dx·r, cy + dy·r)，起点在它左右、终点在它上下：叉积为正是顺时针（y 朝下）
                let start = (cx, cy + dy * radius);
                let end = (cx + dx * radius, cy);
                let center = (cx + dx * radius, cy + dy * radius);
                let (sx, sy) = (start.0 - center.0, start.1 - center.1);
                let (ex, ey) = (end.0 - center.0, end.1 - center.1);
                Shape::Arc {
                    from: at(cx, edge_y),
                    arc_start: at(start.0, start.1),
                    arc_end: at(end.0, end.1),
                    to: at(edge_x, cy),
                    radius: to_px(radius),
                    sweep: sx * ey - sy * ex > 0.,
                    width: to_px(light as f32),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCALE: f32 = 2.;
    /// 16pt 字在 2 倍屏上的一格：19 × 42 个设备像素，细线 2 个。
    const W: i32 = 19;
    const H: i32 = 42;
    const LIGHT: i32 = 2;

    fn cell() -> Bounds<Pixels> {
        Bounds::new(point(px(100.), px(50.)), gpui::size(px(W as f32 / SCALE), px(H as f32 / SCALE)))
    }

    /// 每个设备像素被几块矩形盖住。
    fn coverage(ch: char) -> Vec<Vec<u8>> {
        let Shape::Rects(rects) = box_char(ch).unwrap().shape(cell(), SCALE, LIGHT) else { panic!("{ch} 不是矩形") };
        let mut grid = vec![vec![0u8; W as usize]; H as usize];
        for r in rects {
            let x0 = ((f32::from(r.origin.x) - 100.) * SCALE).round() as i32;
            let y0 = ((f32::from(r.origin.y) - 50.) * SCALE).round() as i32;
            let x1 = x0 + (f32::from(r.size.width) * SCALE).round() as i32;
            let y1 = y0 + (f32::from(r.size.height) * SCALE).round() as i32;
            assert!(x0 >= 0 && y0 >= 0 && x1 <= W && y1 <= H, "{ch}: 画出了格子 {x0},{y0}–{x1},{y1}");
            for row in grid.iter_mut().take(y1 as usize).skip(y0 as usize) {
                for px in row.iter_mut().take(x1 as usize).skip(x0 as usize) {
                    *px += 1;
                }
            }
        }
        grid
    }

    fn lines() -> impl Iterator<Item = (char, [Weight; 4])> {
        (0x2500..=0x257F).filter_map(char::from_u32).filter_map(|ch| match box_char(ch) {
            Some(BoxChar::Lines(arms)) => Some((ch, arms)),
            _ => None,
        })
    }

    #[test]
    fn every_box_character_but_the_diagonals_is_drawn_by_hand() {
        let drawn: String = (0x2500..=0x257F).filter_map(char::from_u32).filter(|&ch| box_char(ch).is_some()).collect();
        assert_eq!(drawn.chars().count(), 0x80 - 3, "斜线 3 个交给字体");
        for ch in "╱╲╳".chars() {
            assert_eq!(box_char(ch), None, "{ch}");
        }
        for ch in "─│┌┐└┘├┤┬┴┼━┃┏╋┄┊╌╭╮╯╰╴╿═║╔╗╚╝╠╣╦╩╬╒╓╪╫".chars() {
            assert!(box_char(ch).is_some(), "{ch}");
        }
        assert_eq!(box_char('▀'), None, "方块字符归 blocks");
        assert_eq!(box_char('a'), None);
    }

    /// 暗淡的字带透明度：同一个像素画两遍就亮一截。一格里的几块矩形不能叠，也不能画出格子（叠到隔壁）。
    #[test]
    fn no_pixel_is_painted_twice() {
        for (ch, _) in lines() {
            for (y, row) in coverage(ch).iter().enumerate() {
                assert!(row.iter().all(|&n| n <= 1), "{ch} 第 {y} 行有像素画了两遍: {row:?}");
            }
        }
        for ch in "┄┅┆┇┈┉┊┋╌╍╎╏".chars() {
            assert!(coverage(ch).iter().flatten().all(|&n| n <= 1), "{ch}");
        }
    }

    /// 每条臂伸到格子边上，粗细对：边上那一列 / 一行盖住的正是那条臂的带子（和隔壁格子的线对得上）；没有臂的边上什么都没有。
    #[test]
    fn each_arm_reaches_its_edge_at_the_shared_position() {
        for (ch, [up, right, down, left]) in lines() {
            let grid = coverage(ch);
            let column = |x: usize| (0..H as usize).filter(|&y| grid[y][x] > 0).collect::<Vec<_>>();
            let row = |y: usize| (0..W as usize).filter(|&x| grid[y][x] > 0).collect::<Vec<_>>();
            // 细线、粗线是居中的一条带子；双线是细线那条带子上下（左右）各一条细线
            let expect = |total: i32, w: Weight| {
                let (a, b) = band(total, LIGHT);
                let (c, d) = band(total, LIGHT * 2);
                let pixels: Vec<i32> = match w {
                    Weight::None => Vec::new(),
                    Weight::Light => (a..b).collect(),
                    Weight::Heavy => (c..d).collect(),
                    Weight::Double => (a - LIGHT..a).chain(b..b + LIGHT).collect(),
                };
                pixels.into_iter().map(|p| p as usize).collect::<Vec<_>>()
            };
            assert_eq!(column(W as usize - 1), expect(H, right), "{ch} 右边");
            assert_eq!(column(0), expect(H, left), "{ch} 左边");
            assert_eq!(row(0), expect(W, up), "{ch} 上边");
            assert_eq!(row(H as usize - 1), expect(W, down), "{ch} 下边");
        }
    }

    /// 画出来的有几笔（上下左右连着的算一笔）。
    fn pieces(ch: char) -> usize {
        let grid = coverage(ch);
        let mut seen = vec![vec![false; W as usize]; H as usize];
        let mut pieces = 0;
        for y0 in 0..H as usize {
            for x0 in 0..W as usize {
                if grid[y0][x0] == 0 || seen[y0][x0] {
                    continue;
                }
                pieces += 1;
                let mut stack = vec![(x0, y0)];
                while let Some((x, y)) = stack.pop() {
                    if seen[y][x] || grid[y][x] == 0 {
                        continue;
                    }
                    seen[y][x] = true;
                    if x > 0 { stack.push((x - 1, y)); }
                    if y > 0 { stack.push((x, y - 1)); }
                    if x + 1 < W as usize { stack.push((x + 1, y)); }
                    if y + 1 < H as usize { stack.push((x, y + 1)); }
                }
            }
        }
        pieces
    }

    /// 没有双线的是连成一片的一笔（拐角、分叉处没有缺口）；双线的内外两条各是一笔，十字处断开，单线穿过双线时连成一片。
    #[test]
    fn lines_connect_where_they_should() {
        for (ch, arms) in lines() {
            if !arms.contains(&Weight::Double) {
                assert_eq!(pieces(ch), 1, "{ch} 断成了几块");
            }
        }
        for (ch, count) in [('═', 2), ('║', 2), ('╔', 2), ('╝', 2), ('╠', 3), ('╦', 3), ('╬', 4), ('╪', 1), ('╫', 1), ('╒', 1), ('╓', 1), ('╞', 1), ('╤', 2), ('╥', 1)] {
            assert_eq!(pieces(ch), count, "{ch}");
        }
    }

    #[test]
    fn dashes_have_the_right_number_of_segments() {
        for (ch, count, vertical) in [('┄', 3, false), ('┈', 4, false), ('╌', 2, false), ('┆', 3, true), ('┊', 4, true), ('╎', 2, true)] {
            let grid = coverage(ch);
            let line: Vec<bool> = if vertical { (0..H as usize).map(|y| grid[y][W as usize / 2] > 0).collect() } else { (0..W as usize).map(|x| grid[H as usize / 2][x] > 0).collect() };
            let segments = line.windows(2).filter(|w| !w[0] && w[1]).count() + usize::from(line[0]);
            assert_eq!(segments, count, "{ch}: {line:?}");
        }
    }

    /// 圆角两头落在格子边上、正对着隔壁格子直线的中心线；弧是四分之一圆，拐的方向对。
    #[test]
    fn rounded_corners_meet_the_straight_lines() {
        let to = |p: Point<Pixels>| ((f32::from(p.x) - 100.) * SCALE, (f32::from(p.y) - 50.) * SCALE);
        let (x0, _) = band(W, LIGHT);
        let (y0, _) = band(H, LIGHT);
        let (cx, cy) = (x0 as f32 + 1., y0 as f32 + 1.);
        for (ch, down, right) in [('╭', true, true), ('╮', true, false), ('╯', false, false), ('╰', false, true)] {
            let Shape::Arc { from, arc_start, arc_end, to: end, radius, sweep, width } = box_char(ch).unwrap().shape(cell(), SCALE, LIGHT) else { panic!() };
            assert_eq!(to(from), (cx, if down { H as f32 } else { 0. }), "{ch} 竖的一头");
            assert_eq!(to(end), (if right { W as f32 } else { 0. }, cy), "{ch} 横的一头");
            assert_eq!(f32::from(width) * SCALE, LIGHT as f32);
            let r = f32::from(radius) * SCALE;
            assert_eq!(to(arc_start), (cx, cy + if down { r } else { -r }));
            assert_eq!(to(arc_end), (cx + if right { r } else { -r }, cy));
            // ╭ 和 ╯ 顺时针（y 朝下），╮ 和 ╰ 逆时针
            assert_eq!(sweep, down == right, "{ch}");
        }
    }
}

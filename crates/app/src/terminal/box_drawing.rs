//! 框线字符（U+2500–U+257F 里的细线、粗线、虚线、圆角：─ │ ┌ ┼ ╭ ┄ ╴ 这些）按格子自己画，不用字体的字形（同 Ghostty 的 sprite font）。
//! 字体里的线伸出格子外一点（JetBrains Mono 的 ─ 从 -20 画到 620、字宽 600，│ 上下各多出 0.1 em），相邻两格的字形在接缝处叠着：
//! 暗淡（SGR 2）的字带透明度，叠着的地方画了两遍、亮一截，整条边框成了一串珠子（Mistral Vibe 的边框全是这样，用户 2026-12-01 报过）。
//! 自己画的话线正好画到格子边上，拐角、分叉处的几块互不重叠，拼起来是一条匀称的线。
//! 线宽同 Ghostty：细线是字体建议的下划线粗细（0.05 em）向上取整到设备像素，粗线是它的两倍。
//! 双线（═ ║ ╔ ╬，U+2550–U+256C）的接头规则复杂，斜线（╱ ╲ ╳）不是横平竖直，这些还交给字体。

use gpui::{Bounds, Pixels, Point, point, px};

/// 细线占字号的多少（JetBrains Mono 的 underlineThickness 是 50 / 1000）。
const LIGHT_EM: f32 = 0.05;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Weight {
    None,
    Light,
    Heavy,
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

/// U+2500–U+254B 和 U+2574–U+257F 的四条臂（上、右、下、左；0 没有、1 细、2 粗），顺序同 Unicode；虚线另算，这里占个位。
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

const HALF_LINES: [[u8; 4]; 12] = [
    [0, 0, 0, 1], [1, 0, 0, 0], [0, 1, 0, 0], [0, 0, 1, 0], // ╴ ╵ ╶ ╷
    [0, 0, 0, 2], [2, 0, 0, 0], [0, 2, 0, 0], [0, 0, 2, 0], // ╸ ╹ ╺ ╻
    [0, 2, 0, 1], [1, 0, 2, 0], [0, 1, 0, 2], [2, 0, 1, 0], // ╼ ╽ ╾ ╿
];

fn arms(code: [u8; 4]) -> BoxChar {
    BoxChar::Lines(code.map(|w| match w {
        0 => Weight::None,
        1 => Weight::Light,
        _ => Weight::Heavy,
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

impl BoxChar {
    /// 在 `cell` 这一格里怎么画。位置按设备像素算，`cell` 的边原样用，所以和相邻格子拼得上。
    pub fn shape(self, cell: Bounds<Pixels>, scale: f32, light: i32) -> Shape {
        let width = (f32::from(cell.size.width) * scale).round() as i32;
        let height = (f32::from(cell.size.height) * scale).round() as i32;
        let to_px = |v: f32| px(v / scale);
        let at = |x: f32, y: f32| point(cell.origin.x + to_px(x), cell.origin.y + to_px(y));
        let rect = |x0: i32, y0: i32, x1: i32, y1: i32| Bounds::from_corners(at(x0 as f32, y0 as f32), at(x1 as f32, y1 as f32));
        let thick = |w: Weight| match w {
            Weight::None => 0,
            Weight::Light => light,
            Weight::Heavy => light * 2,
        };
        match self {
            BoxChar::Lines([up, right, down, left]) => {
                let mut rects = Vec::new();
                let horizontal = right.max(left);
                let vertical = up.max(down);
                // 横的两条臂：一样粗就一整条；有竖线时粗的那条盖住交叉的那一块，细的接在它边上（不重叠）；
                // 没有竖线时两条不一样粗的在中间接上，只有一条的伸到中心
                if horizontal != Weight::None {
                    let row = |w: Weight| band(height, thick(w));
                    if right == left {
                        let (y0, y1) = row(left);
                        rects.push(rect(0, y0, width, y1));
                    } else if vertical == Weight::None {
                        let middle = width / 2;
                        if left != Weight::None && right != Weight::None {
                            let (y0, y1) = row(left);
                            rects.push(rect(0, y0, middle, y1));
                            let (y0, y1) = row(right);
                            rects.push(rect(middle, y0, width, y1));
                        } else if left != Weight::None {
                            let (y0, y1) = row(left);
                            rects.push(rect(0, y0, band(width, thick(left)).1, y1));
                        } else {
                            let (y0, y1) = row(right);
                            rects.push(rect(band(width, thick(right)).0, y0, width, y1));
                        }
                    } else {
                        let (column_left, column_right) = band(width, thick(vertical));
                        if left > right {
                            let (y0, y1) = row(left);
                            rects.push(rect(0, y0, column_right, y1));
                            if right != Weight::None {
                                let (y0, y1) = row(right);
                                rects.push(rect(column_right, y0, width, y1));
                            }
                        } else {
                            let (y0, y1) = row(right);
                            rects.push(rect(column_left, y0, width, y1));
                            if left != Weight::None {
                                let (y0, y1) = row(left);
                                rects.push(rect(0, y0, column_left, y1));
                            }
                        }
                    }
                }
                // 竖的两条臂：有横线时停在最粗那条横线的上下边上（交叉处已经画了）；没有横线时同上
                if vertical != Weight::None {
                    let column = |w: Weight| band(width, thick(w));
                    if horizontal != Weight::None {
                        let (top, bottom) = band(height, thick(horizontal));
                        if up != Weight::None {
                            let (x0, x1) = column(up);
                            rects.push(rect(x0, 0, x1, top));
                        }
                        if down != Weight::None {
                            let (x0, x1) = column(down);
                            rects.push(rect(x0, bottom, x1, height));
                        }
                    } else if up == down {
                        let (x0, x1) = column(up);
                        rects.push(rect(x0, 0, x1, height));
                    } else if up != Weight::None && down != Weight::None {
                        let middle = height / 2;
                        let (x0, x1) = column(up);
                        rects.push(rect(x0, 0, x1, middle));
                        let (x0, x1) = column(down);
                        rects.push(rect(x0, middle, x1, height));
                    } else if up != Weight::None {
                        let (x0, x1) = column(up);
                        rects.push(rect(x0, 0, x1, band(height, thick(up)).1));
                    } else {
                        let (x0, x1) = column(down);
                        rects.push(rect(x0, band(height, thick(down)).0, x1, height));
                    }
                }
                Shape::Rects(rects)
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
    fn exactly_the_single_line_box_characters_are_drawn_by_hand() {
        let drawn: String = (0x2500..=0x257F).filter_map(char::from_u32).filter(|&ch| box_char(ch).is_some()).collect();
        assert_eq!(drawn.chars().count(), 0x80 - 29 - 3, "双线 29 个、斜线 3 个交给字体");
        for ch in "═║╔╗╚╝╠╣╦╩╬╒╓╱╲╳".chars() {
            assert_eq!(box_char(ch), None, "{ch}");
        }
        for ch in "─│┌┐└┘├┤┬┴┼━┃┏╋┄┊╌╭╮╯╰╴╿".chars() {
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
        let thick = |w: Weight| match w {
            Weight::None => 0,
            Weight::Light => LIGHT,
            Weight::Heavy => LIGHT * 2,
        };
        for (ch, [up, right, down, left]) in lines() {
            let grid = coverage(ch);
            let column = |x: usize| (0..H as usize).filter(|&y| grid[y][x] > 0).collect::<Vec<_>>();
            let row = |y: usize| (0..W as usize).filter(|&x| grid[y][x] > 0).collect::<Vec<_>>();
            let expect = |total: i32, w: Weight| {
                let (a, b) = band(total, thick(w));
                (a as usize..b as usize).collect::<Vec<_>>()
            };
            assert_eq!(column(W as usize - 1), expect(H, right), "{ch} 右边");
            assert_eq!(column(0), expect(H, left), "{ch} 左边");
            assert_eq!(row(0), expect(W, up), "{ch} 上边");
            assert_eq!(row(H as usize - 1), expect(W, down), "{ch} 下边");
        }
    }

    /// 画出来的是连成一片的一笔（拐角、分叉处没有缺口）。
    #[test]
    fn every_line_character_is_one_connected_piece() {
        for (ch, _) in lines() {
            let grid = coverage(ch);
            let painted: Vec<(usize, usize)> = (0..H as usize).flat_map(|y| (0..W as usize).map(move |x| (x, y))).filter(|&(x, y)| grid[y][x] > 0).collect();
            let mut seen = vec![vec![false; W as usize]; H as usize];
            let mut stack = vec![painted[0]];
            let mut count = 0;
            while let Some((x, y)) = stack.pop() {
                if seen[y][x] || grid[y][x] == 0 {
                    continue;
                }
                seen[y][x] = true;
                count += 1;
                if x > 0 { stack.push((x - 1, y)); }
                if y > 0 { stack.push((x, y - 1)); }
                if x + 1 < W as usize { stack.push((x + 1, y)); }
                if y + 1 < H as usize { stack.push((x, y + 1)); }
            }
            assert_eq!(count, painted.len(), "{ch} 断成了几块");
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

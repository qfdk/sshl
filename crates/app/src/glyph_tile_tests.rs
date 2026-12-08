//! vendor/gpui-pre 的第二个补丁（见 vendor/README.md）：一帧里再画同一个字形时，栅格边界和图集位置从窗口自己的表里取，
//! 不再每个字形都去文字系统、图集各查一次（各带一把锁），颜色的亮度级别也只在换颜色时算。整屏重画时每帧几千个字形，
//! 原来这几样占了主线程的四分之一。表每帧开头清空：不依赖图集永远不丢字形。
//! 用真实的 CoreText：测试平台默认的文字系统不出字形，`paint_glyph` 直接跳过。

use std::sync::Arc;

use gpui::{
    Context, FontId, GlyphId, Hsla, IntoElement, MonochromeSprite, PlatformTextSystem, Render, Styled, TestAppContext,
    TestDispatcher, Window, canvas, font, hsla, point, px,
};

/// 按顺序画的字形：（字形，x，颜色），都在同一条基线上。
struct Glyphs {
    font_id: FontId,
    items: Vec<(GlyphId, f32, Hsla)>,
}

impl Render for Glyphs {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let (font_id, items) = (self.font_id, self.items.clone());
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                for &(glyph, x, color) in &items {
                    window.paint_glyph(point(px(x), px(20.)), font_id, glyph, px(16.), color).unwrap();
                }
            },
        )
        .size_full()
    }
}

/// 真实的 CoreText 文字系统（Menlo 每台 Mac 都有）和测试应用。
fn app() -> (Arc<gpui_apple::AppleTextSystem>, FontId, TestAppContext) {
    let text_system = Arc::new(gpui_apple::AppleTextSystem::new());
    let font_id = text_system.font_id(&font("Menlo")).unwrap();
    let cx = TestAppContext::build_with_text_system(TestDispatcher::new(0), None, text_system.clone());
    (text_system, font_id, cx)
}

/// 两个字形 × 四档子像素位置（测试窗口是 2 倍屏，x 每 1/8 pt 一档）× 三种亮度的颜色（亮度级别不同，图集里是不同的字形），
/// 同一帧里交错着画三遍：每个字形的图集位置和它单独一帧画时（第一次画，走文字系统和图集）一样；
/// 图集位置相同当且仅当字形、档位、亮度级别都相同（亮度级别用平台自己的算法单独算，不经过补丁）。
#[test]
fn a_glyph_painted_again_in_a_frame_gets_the_sprite_it_gets_alone() {
    let (text_system, font_id, mut app) = app();
    let glyph = |ch| text_system.glyph_for_char(font_id, ch).unwrap();
    let (view, cx) = app.add_window_view(|_, _| Glyphs { font_id, items: Vec::new() });
    let mut combos = Vec::new();
    for ch in ['a', 'g'] {
        for x in [10., 10.125, 10.25, 10.375] {
            for color in [hsla(0., 0., 0., 1.), hsla(0., 0., 0.5, 1.), hsla(0., 0., 1., 1.)] {
                combos.push((glyph(ch), x, color));
            }
        }
    }
    let alone: Vec<MonochromeSprite> = combos
        .iter()
        .map(|&combo| {
            view.update(cx, |view, cx| {
                view.items = vec![combo];
                cx.notify();
            });
            cx.run_until_parked();
            let sprites = cx.update(|window, _| window.painted_monochrome_sprites());
            assert_eq!(sprites.len(), 1);
            sprites[0]
        })
        .collect();

    view.update(cx, |view, cx| {
        view.items = combos.iter().chain(&combos).chain(&combos).copied().collect();
        cx.notify();
    });
    cx.run_until_parked();
    let together = cx.update(|window, _| window.painted_monochrome_sprites());
    assert_eq!(together.len(), combos.len() * 3);
    let key = |(glyph, x, color): (GlyphId, f32, Hsla)| (glyph, (x * 2. * 4.) as u32 % 4, text_system.glyph_dilation_for_color(color));
    for (i, sprite) in together.iter().enumerate() {
        let combo = combos[i % combos.len()];
        let expected = alone[i % combos.len()];
        assert_eq!((sprite.tile, sprite.bounds), (expected.tile, expected.bounds), "第 {i} 个（{combo:?}）和单独画时不一样");
        for (j, other) in together.iter().enumerate() {
            let other_combo = combos[j % combos.len()];
            assert_eq!(sprite.tile == other.tile, key(combo) == key(other_combo), "{combo:?} 和 {other_combo:?}");
        }
    }
}

/// 一帧里同一个字形画一百遍，只去文字系统和图集查一次；下一帧重新查一次（表每帧清空）。
#[test]
fn a_frame_looks_each_glyph_up_once() {
    let (text_system, font_id, mut app) = app();
    let glyph = text_system.glyph_for_char(font_id, 'a').unwrap();
    let (view, cx) = app.add_window_view(|_, _| Glyphs { font_id, items: Vec::new() });
    for frame in 0..2 {
        view.update(cx, |view, cx| {
            view.items = vec![(glyph, 10., hsla(0., 0., 0.2, 1.)); 100];
            cx.notify();
        });
        cx.run_until_parked();
        let (sprites, lookups) = cx.update(|window, _| (window.painted_monochrome_sprites().len(), window.glyph_lookups_for_tests()));
        assert_eq!((sprites, lookups), (100, 1), "第 {frame} 帧");
    }
}

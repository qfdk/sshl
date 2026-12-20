//! 启动时窗口开在哪、多大。屏幕：鼠标此刻所在的那块（多屏时在哪块屏幕上点开就开在哪块）。
//! 大小和位置：用户摆过（挪过、改过大小）的照上次的，没摆过的铺满那块屏幕的可用区域。

use std::rc::Rc;
use std::time::Duration;

use gpui::{App, Bounds, Context, DisplayId, Pixels, PlatformDisplay, Size, Subscription, Task, Window, point, px, size};
use serde::{Deserialize, Serialize};

use crate::settings;

/// 窗口最小多大（开窗时交给系统，用户拉不到更小）。
pub const MIN_SIZE: Size<Pixels> = size(px(900.), px(600.));

/// 窗口停下来这么久才记：拖着改大小、挪位置时每一步都有通知。
const SETTLE: Duration = Duration::from_millis(400);

/// 屏幕配置变了（插拔显示器、改分辨率、从睡眠里醒来重新认显示器）之后这么久以内，窗口的变化算系统摆的。
/// 真机上（副屏改分辨率）系统先改窗口，屏幕的通知晚 20–40ms 到，再过约 0.3 秒还有一批窗口通知；
/// 插拔时系统摆得更久，所以留得比 `SETTLE` 长得多。
const REARRANGE: Duration = Duration::from_secs(3);

/// 用户摆过的窗口（`settings.window_frame`）：左上角离所在屏幕的左上角多远、多大，逻辑像素。
/// 不记是哪块屏幕：下次照旧开在鼠标所在的那块上，位置按那块屏幕算。
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// 开窗时窗口摆在哪。`visible` 是那块屏幕的可用区域（让出菜单栏和程序坞）：没摆过就铺满它（不进原生全屏）；
/// 摆过的照记的大小和位置，放不下（换了小屏幕、改了分辨率、程序坞挪了地方）就收进可用区域里。
pub fn opening_bounds(saved: Option<Frame>, visible: Bounds<Pixels>) -> Bounds<Pixels> {
    let Some(frame) = saved else { return visible };
    // 一个方向上：长度收在「最小大小 … 可用区域」之间，起点再收到放得下的范围里。
    // 用 max / min 一步步收，不用 clamp：它在下限比上限大时直接崩，而「起点 + 余量」算出来会比起点小一个舍入误差
    let fit = |start: f32, length: f32, min: Pixels, from: Pixels, room: Pixels| {
        let (min, from, room) = (f32::from(min), f32::from(from), f32::from(room));
        let length = length.max(min).min(room);
        (px(start.min(from + room - length).max(from)), px(length))
    };
    let (x, width) = fit(frame.x, frame.width, MIN_SIZE.width, visible.origin.x, visible.size.width);
    let (y, height) = fit(frame.y, frame.height, MIN_SIZE.height, visible.origin.y, visible.size.height);
    Bounds::new(point(x, y), size(width, height))
}

/// 窗口现在这样摆着，要记成什么：和屏幕的可用区域一样大（没动过、又拉满了、双击标题栏放大了）就不记，
/// 下次照旧铺满打开时所在的那块屏幕；别的记下来。
///
/// 差不到 2pt 算一样大：有程序坞的屏幕上，经辅助功能接口改大小的窗口（Rectangle 这类窗口管理工具走的就是这个接口）
/// 底边停在程序坞上方 1pt，比可用区域矮 1pt（真机实测 2048×981 对 2048×982；没有程序坞的屏幕上正好）。
fn frame_to_keep(bounds: Bounds<Pixels>, visible: Bounds<Pixels>) -> Option<Frame> {
    let same = |a: Pixels, b: Pixels| (f32::from(a) - f32::from(b)).abs() < 2.;
    if same(bounds.size.width, visible.size.width) && same(bounds.size.height, visible.size.height) {
        return None;
    }
    Some(Frame { x: bounds.origin.x.into(), y: bounds.origin.y.into(), width: bounds.size.width.into(), height: bounds.size.height.into() })
}

/// 记住窗口摆在哪：用户挪了、改了大小，停下来之后写进设置（`settings.window_frame`），下次打开照这样摆。工作区留着它。
pub struct FrameMemory {
    /// 上次看到窗口摆在哪。没挪没改大小的通知（换了缩放比例、屏幕设置变了）不算摆过：
    /// 在小屏幕上打开时，记着的大小是收小了摆的，这种通知不能把记着的冲掉。
    seen: Bounds<Pixels>,
    /// 屏幕刚变过（插拔显示器、改了分辨率），还在 `REARRANGE` 那几秒里：这时是系统自己把窗口挪到剩下的屏幕上、改它的大小，不是用户摆的。
    screens_changed: bool,
    settle: Option<Task<()>>,
    rearranged: Option<Task<()>>,
    _subscriptions: [Subscription; 2],
}

impl FrameMemory {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let bounds = cx.observe_window_bounds(window, |this, window, cx| this.wait(window, cx));
        let (handle, this) = (window.window_handle(), cx.weak_entity());
        let screens = cx.observe_displays(move |_, cx| {
            let _ = handle.update(cx, |_, window, cx| this.update(cx, |this, cx| this.rearranging(window, cx)));
        });
        Self { seen: window.bounds(), screens_changed: false, settle: None, rearranged: None, _subscriptions: [bounds, screens] }
    }

    /// 窗口刚变过：停下 `SETTLE` 再看，途中又变就重新等。
    fn wait(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settle = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = this.update_in(cx, |this, window, cx| this.settled(window, cx));
        }));
    }

    /// 屏幕刚变过：接下来 `REARRANGE` 这么久，窗口怎么变都算系统摆的；到点以窗口那时的样子为准，之后再变才算用户的。
    /// 途中屏幕又变就重新算。只从屏幕的通知算起、不跟着窗口的通知往后延：用户正拖着窗口时到点的，松手后照记。
    fn rearranging(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.screens_changed = true;
        self.rearranged = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(REARRANGE).await;
            let _ = this.update_in(cx, |this, window, _| {
                this.screens_changed = false;
                // 全屏里的大小不拿来比：退出全屏回到原来的大小时，照旧和进全屏之前的比
                if !window.is_fullscreen() {
                    this.seen = window.bounds();
                }
            });
        }));
    }

    fn settled(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // 屏幕刚变过：系统摆的。原生全屏里的大小不是用户摆的（退出后回到原来的）。
        // 测试口开着的实例是自动化测试起的，用的是真的设置文件，也不记
        if self.screens_changed || window.is_fullscreen() || crate::test_hook_on() {
            return;
        }
        let bounds = window.bounds();
        let moved = std::mem::replace(&mut self.seen, bounds) != bounds;
        if !moved {
            return;
        }
        let Some(display) = window.display(cx) else { return };
        let frame = frame_to_keep(bounds, display.visible_bounds());
        if settings::get(cx).window_frame != frame {
            settings::update(cx, |s| s.window_frame = frame);
        }
    }
}

/// 鼠标所在的屏幕；读不到时返回 None（调用方退回主屏）。
pub fn display_under_mouse(cx: &App) -> Option<Rc<dyn PlatformDisplay>> {
    let id = DisplayId::new(u64::from(mouse::display_id()?));
    cx.displays().into_iter().find(|display| display.id() == id)
}

#[cfg(target_os = "macos")]
mod mouse {
    use std::ffi::c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGPoint {
        x: f64,
        y: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreate(source: *const c_void) -> *mut c_void;
        fn CGEventGetLocation(event: *mut c_void) -> CGPoint;
        fn CGGetDisplaysWithPoint(point: CGPoint, max: u32, displays: *mut u32, count: *mut u32) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const c_void);
    }

    /// 鼠标所在屏幕的 CGDirectDisplayID（GPUI 的 DisplayId 就是它）。
    pub fn display_id() -> Option<u32> {
        // SAFETY: CGEventCreate(NULL) 取一个反映当前鼠标位置的事件，用完 CFRelease；
        // CGGetDisplaysWithPoint 只往给定的缓冲区写最多 1 个 id。
        unsafe {
            let event = CGEventCreate(std::ptr::null());
            if event.is_null() {
                return None;
            }
            let at = CGEventGetLocation(event);
            CFRelease(event);
            let (mut id, mut count) = (0u32, 0u32);
            (CGGetDisplaysWithPoint(at, 1, &mut id, &mut count) == 0 && count > 0).then_some(id)
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod mouse {
    pub fn display_id() -> Option<u32> {
        None
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext, IntoElement, Render, VisualTestContext, div};

    use super::*;
    use crate::settings::{Language, Settings};

    /// 一块 1512×982 的屏幕：菜单栏 38pt，程序坞在底下占 70pt。
    fn laptop() -> Bounds<Pixels> {
        Bounds::new(point(px(0.), px(38.)), size(px(1512.), px(874.)))
    }

    fn bounds(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
    }

    /// 没摆过窗口：铺满鼠标所在那块屏幕的可用区域（用户 2026-11-09 定的，不进原生全屏）。
    #[test]
    fn a_window_nobody_placed_fills_the_screen() {
        assert_eq!(opening_bounds(None, laptop()), laptop());
    }

    /// 摆过的照上次的大小和位置开（V2EX 上有人报：调了大小，下次启动还是铺满的）。
    #[test]
    fn a_placed_window_opens_where_it_was_left() {
        let frame = Frame { x: 120., y: 80., width: 1100., height: 700. };
        assert_eq!(opening_bounds(Some(frame), laptop()), bounds(120., 80., 1100., 700.));
    }

    /// 这次的屏幕放不下记着的（换了小屏幕、改了分辨率、程序坞挪了）：收进可用区域里，大小尽量不变。
    #[test]
    fn a_placed_window_is_brought_inside_a_smaller_screen() {
        let visible = laptop();
        // 在大屏幕上摆在右下角：大小放得下，位置挪进来
        let far = Frame { x: 1900., y: 900., width: 1100., height: 700. };
        assert_eq!(opening_bounds(Some(far), visible), bounds(412., 212., 1100., 700.));
        // 比这块屏幕还大：收到正好铺满
        let huge = Frame { x: 200., y: 100., width: 3000., height: 1600. };
        assert_eq!(opening_bounds(Some(huge), visible), visible);
        // 一半在屏幕外面（左边、菜单栏上面）：挪回来
        let outside = Frame { x: -400., y: -50., width: 1000., height: 650. };
        assert_eq!(opening_bounds(Some(outside), visible), bounds(0., 38., 1000., 650.));
    }

    /// settings.json 里手改坏了的数：照样开出一个在屏幕里、不小于最小大小的窗口。
    #[test]
    fn a_broken_frame_still_gives_a_usable_window() {
        let visible = laptop();
        for frame in [
            Frame { x: 0., y: 0., width: 10., height: -5. },
            Frame { x: f32::INFINITY, y: f32::NEG_INFINITY, width: f32::INFINITY, height: 0. },
            Frame { x: 1e9, y: -1e9, width: 1e9, height: 1e9 },
        ] {
            let opened = opening_bounds(Some(frame), visible);
            assert!(opened.size.width >= MIN_SIZE.width && opened.size.height >= MIN_SIZE.height, "{frame:?} → {opened:?}");
            assert!(opened.left() >= visible.left() && opened.right() <= visible.right(), "{frame:?} → {opened:?}");
            assert!(opened.top() >= visible.top() && opened.bottom() <= visible.bottom(), "{frame:?} → {opened:?}");
        }
        // 屏幕比最小大小还小：有多大用多大
        let tiny = bounds(0., 25., 800., 500.);
        assert_eq!(opening_bounds(Some(Frame { x: 50., y: 50., width: 100., height: 100. }), tiny), tiny);
    }

    /// 可用区域的坐标不是整数时（f32 里 30.3 + 981.7 - 981.7 比 30.3 小一点），和它一样高的窗口照样开得出来。
    /// 用 clamp 收位置的话，下限比上限大这么一点就直接崩：一启动就崩，要删了设置文件才起得来。
    #[test]
    fn rounding_in_the_screen_area_does_not_stop_the_window_from_opening() {
        let visible = bounds(0., 30.3, 1512., 981.7);
        let as_tall = Frame { x: 100., y: 30.3, width: 1000., height: 981.7 };
        assert_eq!(opening_bounds(Some(as_tall), visible), bounds(100., 30.3, 1000., 981.7));
        let taller = Frame { x: 100., y: 0., width: 1000., height: 2000. };
        assert_eq!(opening_bounds(Some(taller), visible), bounds(100., 30.3, 1000., 981.7));
    }

    /// 和屏幕可用区域一样大的窗口不记：下次照旧铺满打开时所在的那块屏幕，而不是带着这块屏幕的大小去别的屏幕。
    #[test]
    fn only_a_window_that_does_not_fill_the_screen_is_kept() {
        let visible = laptop();
        assert_eq!(frame_to_keep(visible, visible), None, "没动过");
        assert_eq!(frame_to_keep(bounds(0., 38., 1511.5, 874.), visible), None, "差不到一个点");
        // 真机上量的：有程序坞的屏幕可用区域 2048×982，经辅助功能接口拉满的窗口是 2048×981
        let beside_the_dock = bounds(0., 30., 2048., 982.);
        assert_eq!(frame_to_keep(bounds(0., 30., 2048., 981.), beside_the_dock), None, "窗口管理工具拉满的，底边离程序坞 1pt");
        assert_eq!(
            frame_to_keep(bounds(0., 30., 2048., 980.), beside_the_dock),
            Some(Frame { x: 0., y: 30., width: 2048., height: 980. }),
            "再矮就是自己摆的"
        );
        assert_eq!(
            frame_to_keep(bounds(120., 80., 1100., 700.), visible),
            Some(Frame { x: 120., y: 80., width: 1100., height: 700. })
        );
        assert_eq!(
            frame_to_keep(bounds(0., 38., 1512., 600.), visible),
            Some(Frame { x: 0., y: 38., width: 1512., height: 600. }),
            "只有宽度一样不算铺满"
        );
    }

    struct Holder;
    impl Render for Holder {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    /// 测试窗口开出来铺满 1920×1080 的测试屏幕。`saved` 是设置里记着的。
    fn window_with_memory(saved: Option<Frame>, cx: &mut gpui::TestAppContext) -> (gpui::Entity<FrameMemory>, &mut VisualTestContext) {
        cx.update(|cx| cx.set_global(Settings { language: Language::Zh, window_frame: saved, ..Settings::default() }));
        let (_, cx) = cx.add_window_view(|_, _| Holder);
        let memory = cx.update(|window, cx| cx.new(|cx| FrameMemory::new(window, cx)));
        (memory, cx)
    }

    fn kept(cx: &mut VisualTestContext) -> Option<Frame> {
        cx.update(|_, cx| settings::get(cx).window_frame)
    }

    fn settle(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(SETTLE);
        cx.run_until_parked();
    }

    /// 改了窗口大小：停下来之后记进设置；拖的途中每一步都有通知，不一步一记。又拉满了就不再记着。
    #[gpui::test]
    fn a_resized_window_is_remembered_once_it_settles(cx: &mut gpui::TestAppContext) {
        let (_memory, cx) = window_with_memory(None, cx);
        cx.simulate_resize(size(px(1500.), px(900.)));
        cx.executor().advance_clock(SETTLE / 2);
        cx.simulate_resize(size(px(1200.), px(800.)));
        cx.executor().advance_clock(SETTLE / 2);
        cx.run_until_parked();
        assert_eq!(kept(cx), None, "还在拖：不记");
        settle(cx);
        assert_eq!(kept(cx), Some(Frame { x: 0., y: 0., width: 1200., height: 800. }));

        cx.simulate_resize(size(px(1920.), px(1080.)));
        settle(cx);
        assert_eq!(kept(cx), None, "又和屏幕一样大了：下次照旧铺满");
    }

    /// 原生全屏里的大小不是用户摆的：记着的不动，退出全屏回到原来的大小也不用再记。
    #[gpui::test]
    fn the_size_in_native_full_screen_is_not_remembered(cx: &mut gpui::TestAppContext) {
        let (_memory, cx) = window_with_memory(None, cx);
        cx.simulate_resize(size(px(1200.), px(800.)));
        settle(cx);
        let placed = Some(Frame { x: 0., y: 0., width: 1200., height: 800. });
        assert_eq!(kept(cx), placed);

        cx.update(|window, _| window.toggle_fullscreen());
        cx.simulate_resize(size(px(1920.), px(1080.)));
        settle(cx);
        assert_eq!(kept(cx), placed, "全屏里：不记，也不当成又铺满了");

        cx.update(|window, _| window.toggle_fullscreen());
        cx.simulate_resize(size(px(1200.), px(800.)));
        settle(cx);
        assert_eq!(kept(cx), placed);
    }

    /// 屏幕变了之后，系统摆窗口的那几秒过去。
    fn rearranged(cx: &mut VisualTestContext) {
        cx.executor().advance_clock(REARRANGE);
        cx.run_until_parked();
    }

    /// 插拔显示器、改分辨率时，系统自己把窗口挪到剩下的屏幕上、改它的大小：不是用户摆的，不记
    /// （SSHL 常驻，天天跟着笔记本插拔扩展坞；记了的话铺满的窗口从此按那次被系统改成的大小开）。之后用户自己动的照记。
    #[gpui::test]
    fn a_window_the_system_moved_when_the_screens_changed_is_not_remembered(cx: &mut gpui::TestAppContext) {
        let (_memory, cx) = window_with_memory(None, cx);
        // 真机上的顺序（副屏改分辨率）：窗口先变，屏幕的通知晚几十毫秒到
        cx.simulate_resize(size(px(1280.), px(690.)));
        cx.executor().advance_clock(Duration::from_millis(30));
        cx.simulate_display_added(DisplayId::new(7), None);
        settle(cx);
        assert_eq!(kept(cx), None);
        // 系统摆得比窗口停稳的时间久（重新插上显示器、从睡眠里醒来）：窗口已经停过一回了，后面这一下还是它摆的
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.simulate_resize(size(px(1512.), px(900.)));
        settle(cx);
        assert_eq!(kept(cx), None);
        // 反过来：屏幕的通知先到，窗口后变
        rearranged(cx);
        cx.simulate_display_removed(DisplayId::new(7));
        cx.simulate_resize(size(px(1400.), px(850.)));
        settle(cx);
        assert_eq!(kept(cx), None);

        // 系统摆完了，窗口没再动：过后来的通知不会把系统摆的那一下补记上
        rearranged(cx);
        cx.simulate_resize(size(px(1400.), px(850.)));
        settle(cx);
        assert_eq!(kept(cx), None);
        // 之后用户自己改的照记
        cx.simulate_resize(size(px(1300.), px(800.)));
        settle(cx);
        assert_eq!(kept(cx), Some(Frame { x: 0., y: 0., width: 1300., height: 800. }));
    }

    /// 系统摆窗口的那几秒只从屏幕变了算起：屏幕变了、窗口没跟着动的，过了那几秒用户改的照记；
    /// 用户拖着窗口时那几秒到了的，以后来松手时的为准。
    #[gpui::test]
    fn once_the_screens_have_settled_what_the_user_does_is_remembered(cx: &mut gpui::TestAppContext) {
        let (_memory, cx) = window_with_memory(None, cx);
        cx.simulate_display_added(DisplayId::new(7), None);
        rearranged(cx);
        cx.simulate_resize(size(px(1300.), px(800.)));
        settle(cx);
        assert_eq!(kept(cx), Some(Frame { x: 0., y: 0., width: 1300., height: 800. }));

        cx.simulate_display_removed(DisplayId::new(7));
        cx.executor().advance_clock(REARRANGE - SETTLE / 2);
        cx.simulate_resize(size(px(1250.), px(780.)));
        cx.executor().advance_clock(SETTLE / 2);
        cx.run_until_parked();
        assert_eq!(kept(cx), Some(Frame { x: 0., y: 0., width: 1300., height: 800. }), "那几秒里摆的分不清是谁：不记");
        cx.simulate_resize(size(px(1200.), px(760.)));
        settle(cx);
        assert_eq!(kept(cx), Some(Frame { x: 0., y: 0., width: 1200., height: 760. }));
    }

    /// 全屏时屏幕变了：系统摆窗口的那几秒过去时，全屏里的大小不拿来当「窗口原来的样子」。
    /// 不然退出全屏回到原来的大小就成了「用户改的」：在小屏幕上，大屏幕上记着的就被这个收小了的冲掉。
    #[gpui::test]
    fn screens_changing_during_full_screen_keep_what_was_remembered(cx: &mut gpui::TestAppContext) {
        let on_the_big_screen = Some(Frame { x: 300., y: 200., width: 2200., height: 1300. });
        let (_memory, cx) = window_with_memory(on_the_big_screen, cx);
        cx.update(|window, _| window.toggle_fullscreen());
        cx.simulate_resize(size(px(1920.), px(1200.)));
        cx.simulate_display_added(DisplayId::new(7), None);
        rearranged(cx);
        cx.update(|window, _| window.toggle_fullscreen());
        cx.simulate_resize(size(px(1920.), px(1080.)));
        settle(cx);
        assert_eq!(kept(cx), on_the_big_screen);
    }

    /// 没挪没改大小的通知不算摆过。在小屏幕上打开时，大屏幕上记着的大小是收小了摆的（这里正好铺满）：
    /// 这种通知把它当成「铺满」的话，记着的就被冲掉了，回到大屏幕上也成了铺满。
    #[gpui::test]
    fn a_notice_without_a_change_keeps_what_was_remembered(cx: &mut gpui::TestAppContext) {
        let on_the_big_screen = Some(Frame { x: 300., y: 200., width: 2200., height: 1300. });
        let (_memory, cx) = window_with_memory(on_the_big_screen, cx);
        cx.simulate_resize(size(px(1920.), px(1080.)));
        settle(cx);
        assert_eq!(kept(cx), on_the_big_screen);

        // 用户真的动了窗口：照现在的记
        cx.simulate_resize(size(px(1000.), px(700.)));
        settle(cx);
        assert_eq!(kept(cx), Some(Frame { x: 0., y: 0., width: 1000., height: 700. }));
    }
}

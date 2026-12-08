//! 工作区上的侧栏、顶栏各自单独缓存（GPUI 的 `AnyView::cached`）：终端是工作区的子视图，它每出一帧工作区都跟着重画，
//! 侧栏（展开时两百来个元素）和顶栏原来每帧整个重建、重新排版，比画终端里的字还费。缓存起来以后它们照抄上一帧画的，
//! 只在自己画到的状态变了时重画。
//!
//! 缓存视图照抄上一帧时，它的无障碍节点、焦点、无障碍动作要靠 vendor 里 GPUI 的补丁补回来（`a11y_cache_tests`）。

use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, Context, Div, Element, ElementId, Empty, Entity, GlobalElementId, InspectorElementId, IntoElement, LayoutId,
    ParentElement, Pixels, Render, Style, Styled, Subscription, WeakEntity, Window, canvas, div, point, px, relative, size,
};

/// 父视图上的一块（工作区的侧栏、顶栏），画法是父视图的一个方法（`Workspace::sidebar`），单独成一个视图好让 GPUI 缓存它。
///
/// 什么时候重画：父视图 notify 时（这一块画的都是父视图的状态）；GPUI 整窗刷新时（设置变了的 `refresh_windows`、
/// 焦点变了、拖动中、窗口激活、改大小）；它里面的东西通知它时（悬停样式、滚动、气泡提示，里面的输入框自己是子视图）。
/// 父视图因为别的子视图（终端每帧出字）重画时，这一块照抄上一帧。
///
/// 所以改这一块画到的状态，改完要 notify 父视图，不然这里一直是旧的（以前整个工作区每帧重建，哪儿改了都会顺带画上）。
/// 父视图正在画的时候（render、prepaint 里）notify 不算：GPUI 那时不叫观察者。画到了别的视图的状态（顶栏上终端断没断开），
/// 用 [`notify_when_changed`] 盯着它。
pub(crate) struct CachedPart<T: 'static> {
    parent: WeakEntity<T>,
    render: fn(&mut T, &mut Window, &mut Context<T>) -> AnyElement,
    _parent_changed: Subscription,
}

impl<T: 'static> CachedPart<T> {
    pub(crate) fn new(parent: &Entity<T>, render: fn(&mut T, &mut Window, &mut Context<T>) -> AnyElement, cx: &mut Context<Self>) -> Self {
        Self { parent: parent.downgrade(), render, _parent_changed: cx.observe(parent, |_, _, cx| cx.notify()) }
    }
}

impl<T: 'static> Render for CachedPart<T> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let render = self.render;
        self.parent.update(cx, |parent, cx| render(parent, window, cx)).unwrap_or_else(|_| Empty.into_any_element())
    }
}

/// 缓存的那一块画到了别的视图的状态时（顶栏的标签画了终端断没断开、在不在问密码），盯着那个视图：
/// 它每次 notify（终端每出一帧都会）都取一次 `state`，和上次不一样才通知父视图，那一块跟着重画。
pub(crate) fn notify_when_changed<T: 'static, V: 'static, S: PartialEq + 'static>(
    other: &Entity<V>,
    state: fn(&V) -> S,
    cx: &mut Context<T>,
) -> Subscription {
    let mut shown = state(other.read(cx));
    cx.observe(other, move |_, other, cx| {
        let now = state(other.read(cx));
        if now != shown {
            shown = now;
            cx.notify();
        }
    })
}

/// 上下两块：上面 `top`（顶栏）按内容的自然高度，下面 `rest`（页面）铺满剩下的，中间隔 `gap`。自己是 flex 行里的一项
/// （同原来那一列的 `flex_1().min_w_0()`，高度由行撑满）。
///
/// 上面那块是缓存视图，而 GPUI 缓存视图的大小只由样式定（照抄上一帧时根本不排版它的内容），顶栏的高度却跟着内容走
/// （标签多了换行、紧凑标题栏、侧栏收起时的上边距），没法写在样式里。所以排版时给它整块的大小（它的内容照常按自然高度排），
/// 内容自己量出高度放进 `height`（[`measured`]），接着就按这个高度把下面那块排在它下面：高度变了当帧就对，不会先错一帧
/// （先错一帧的话终端会先按错的高度改一次尺寸）。上面那块照抄上一帧时内容没变，`height` 里还是上一帧量的。
pub(crate) struct Stacked {
    top: AnyElement,
    height: Rc<Cell<Pixels>>,
    gap: Pixels,
    rest: AnyElement,
}

pub(crate) fn stacked(top: AnyElement, height: Rc<Cell<Pixels>>, gap: Pixels, rest: AnyElement) -> Stacked {
    Stacked { top, height, gap, rest }
}

/// 给 [`Stacked`] 上面那块的内容包一层，量出内容的高度放进 `height`。只在内容重新排版时量（照抄上一帧时不跑）。
pub(crate) fn measured(height: Rc<Cell<Pixels>>, content: impl IntoElement) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .relative()
        .child(content)
        .child(canvas(move |bounds, _, _| height.set(bounds.size.height), |_, _, _, _| {}).absolute().size_full())
}

impl IntoElement for Stacked {
    type Element = Self;

    fn into_element(self) -> Self::Element {
        self
    }
}

impl Element for Stacked {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style { flex_grow: 1., flex_shrink: 1., flex_basis: relative(0.).into(), ..Style::default() };
        style.min_size.width = px(0.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        self.top.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
        let below = self.height.get() + self.gap;
        let rest = size(bounds.size.width, (bounds.size.height - below).max(px(0.)));
        self.rest.prepaint_as_root(point(bounds.origin.x, bounds.origin.y + below), rest.into(), window, cx);
    }

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        self.top.paint(window, cx);
        self.rest.paint(window, cx);
    }
}

#[cfg(test)]
mod tests {
    use gpui::{AnyView, AppContext as _, InteractiveElement, Role, SharedString, StatefulInteractiveElement, StyleRefinement, VisualTestContext, div};

    use super::*;

    /// 一直在变的子视图（终端）：它 notify 时宿主跟着重画。
    struct Ticker;

    impl Render for Ticker {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    /// 被盯着的另一个视图（终端的连接状态）：`frames` 每帧都变，`state` 偶尔变。
    struct Watched {
        frames: usize,
        state: bool,
    }

    impl Render for Watched {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    /// 宿主（工作区）：上面缓存一块（顶栏，`rows` 行、每行 20px，写着 `label`），下面铺满剩下的（页面，里面是 Ticker）。
    /// 每一帧记下页面排在哪儿、和这一帧上面那块量出来的高度。
    struct Host {
        label: SharedString,
        rows: usize,
        part_renders: usize,
        part: Entity<CachedPart<Host>>,
        ticker: Entity<Ticker>,
        height: Rc<Cell<Pixels>>,
        frames: Rc<std::cell::RefCell<Vec<(Pixels, Pixels)>>>,
        _watch: Option<Subscription>,
    }

    impl Host {
        fn part(&mut self, _: &mut Window, _: &mut Context<Self>) -> AnyElement {
            self.part_renders += 1;
            let rows = (0..self.rows).map(|row| div().id(row).role(Role::Button).aria_label(format!("{} {row}", self.label)).h(px(20.)));
            measured(self.height.clone(), div().flex().flex_col().children(rows)).into_any_element()
        }
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let part = AnyView::from(self.part.clone()).cached(StyleRefinement::default().size_full()).into_any_element();
            let (frames, height) = (self.frames.clone(), self.height.clone());
            let page = div()
                .size_full()
                .relative()
                .child(canvas(move |bounds, _, _| frames.borrow_mut().push((bounds.origin.y, height.get())), |_, _, _, _| {}).absolute().size_full())
                .child(self.ticker.clone())
                .into_any_element();
            div().size_full().flex().child(stacked(part, self.height.clone(), px(10.), page))
        }
    }

    fn host(cx: &mut gpui::TestAppContext) -> (Entity<Host>, &mut VisualTestContext) {
        cx.add_window_view(|_, cx| {
            let me = cx.entity();
            let part = cx.new(|cx| CachedPart::new(&me, Host::part, cx));
            Host {
                label: "a".into(),
                rows: 1,
                part_renders: 0,
                part,
                ticker: cx.new(|_| Ticker),
                height: Rc::default(),
                frames: Rc::default(),
                _watch: None,
            }
        })
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    /// 宿主因为终端出字每帧重画时，缓存的那一块照抄上一帧；宿主 notify（它的状态变了）时那一块重画，
    /// 高度变了的话下面那块当帧就排到新的高度下面。
    #[gpui::test]
    fn a_cached_part_redraws_only_when_its_parent_changes(cx: &mut gpui::TestAppContext) {
        let (host, cx) = host(cx);
        let read = |cx: &mut VisualTestContext| cx.update(|_, cx| (host.read(cx).part_renders, host.read(cx).frames.borrow().last().expect("画过").0));
        draw(cx);
        assert_eq!(read(cx), (1, px(20. + 10.)), "一行 20px，隔 10px");

        let ticker = cx.update(|_, cx| host.read(cx).ticker.clone());
        for _ in 0..3 {
            cx.update(|_, cx| ticker.update(cx, |_, cx| cx.notify()));
            draw(cx);
            assert_eq!(read(cx), (1, px(30.)), "终端出字：照抄，页面还在原处");
        }

        cx.update(|_, cx| {
            host.update(cx, |host, cx| {
                host.rows = 3;
                host.label = "b".into();
                cx.notify();
            })
        });
        draw(cx);
        assert_eq!(read(cx), (2, px(3. * 20. + 10.)), "宿主变了：重画，页面当帧就排到三行下面");

        cx.update(|_, cx| ticker.update(cx, |_, cx| cx.notify()));
        draw(cx);
        assert_eq!(read(cx), (2, px(70.)), "又照抄：高度还是上次量的");
        let frames = cx.update(|_, cx| host.read(cx).frames.borrow().clone());
        assert!(frames.iter().all(|&(y, height)| y == height + px(10.)), "每一帧页面都紧贴着这一帧的顶栏，没有先错一帧：{frames:?}");
    }

    /// 缓存的那一块画到了别的视图的状态：那个视图每帧 notify 都看一眼，状态真变了才通知宿主，那一块才重画。
    #[gpui::test]
    fn a_watched_view_redraws_the_part_only_when_its_state_changes(cx: &mut gpui::TestAppContext) {
        let (host, cx) = host(cx);
        let watched = cx.update(|_, cx| cx.new(|_| Watched { frames: 0, state: false }));
        cx.update(|_, cx| {
            host.update(cx, |host, cx| {
                host._watch = Some(notify_when_changed(&watched, |watched| watched.state, cx));
            })
        });
        draw(cx);
        let renders = |cx: &mut VisualTestContext| cx.update(|_, cx| host.read(cx).part_renders);
        let first = renders(cx);

        for _ in 0..3 {
            cx.update(|_, cx| {
                watched.update(cx, |watched, cx| {
                    watched.frames += 1;
                    cx.notify();
                })
            });
            draw(cx);
        }
        assert_eq!(renders(cx), first, "只是出了几帧：不重画");

        cx.update(|_, cx| {
            watched.update(cx, |watched, cx| {
                watched.state = true;
                cx.notify();
            })
        });
        draw(cx);
        assert_eq!(renders(cx), first + 1, "状态变了：重画");

        cx.update(|_, cx| watched.update(cx, |_, cx| cx.notify()));
        draw(cx);
        assert_eq!(renders(cx), first + 1, "没再变：不重画");
    }
}

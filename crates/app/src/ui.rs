//! 纸页设计的基础控件（按钮、输入框、复选框、分段控件、图标、模态框、菜单）。
//! 交互行为（输入法、焦点、选择）用 gpui-base，外观按旧界面的 shadcn 样式自己画。

use gpui::{
    AnyElement, App, AppContext, Bounds, BoxShadow, ClickEvent, Div, Element, ElementId, Entity, FontWeight, GlobalElementId, Hsla,
    InspectorElementId, InteractiveElement, IntoElement, LayoutId, ListAlignment, ListState, ParentElement, Pixels, Role, SharedString, Stateful,
    StatefulInteractiveElement, Style, Styled, TransformationMatrix, Window, div, point, prelude::FluentBuilder, px,
};
use gpui_base::input::{Input, InputState};

use crate::assets::Icon;
use crate::theme::{self, ui};

pub fn icon(icon: Icon) -> Glyph {
    icon_sized(icon, 16.)
}

pub fn icon_sized(icon: Icon, size: f32) -> Glyph {
    glyph(icon.path(), size)
}

/// 任意单色 SVG（系统标志的单色路径）照线条图标的规矩画。
pub fn glyph(path: SharedString, size: f32) -> Glyph {
    Glyph { path, size: px(size), color: None }
}

/// 线条图标。不指定颜色时用所在位置继承下来的文字颜色（同 CSS 的 currentColor）：
/// gpui 自带的 svg 元素只认自身的 text_color，不继承。
pub struct Glyph {
    path: SharedString,
    size: Pixels,
    color: Option<Hsla>,
}

impl Glyph {
    pub fn text_color(mut self, color: impl Into<Hsla>) -> Self {
        self.color = Some(color.into());
        self
    }
}

impl IntoElement for Glyph {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for Glyph {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = self.size.into();
        style.size.height = self.size.into();
        style.flex_shrink = 0.;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut Window, _: &mut App) {}

    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, bounds: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        let color = self.color.unwrap_or_else(|| window.text_style().color);
        let _ = window.paint_svg(bounds, self.path.clone(), None, TransformationMatrix::unit(), color, cx);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    Primary,
    Outline,
    Ghost,
    Destructive,
    /// 红字、没有底色，悬停时浅红底：行里的「移除」这类次要的删除按钮（实心红的 Destructive 留给确认框）。
    DestructiveGhost,
}

/// 按钮外壳：h-9、圆角 8px、14px 中等字重。调用方加图标 / 文字和 on_click。
pub fn button(id: impl Into<ElementId>, variant: Variant) -> Stateful<Div> {
    let base = div()
        .id(id)
        .role(Role::Button)
        .h(px(36.))
        .px(px(14.))
        .flex()
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .rounded(px(8.))
        .text_size(px(14.))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer();
    match variant {
        Variant::Primary => base
            .bg(theme::color(ui::PRIMARY))
            .text_color(theme::color(ui::PRIMARY_FOREGROUND))
            .hover(|s| s.bg(theme::alpha(ui::PRIMARY, 0.9))),
        Variant::Destructive => base
            .bg(theme::color(ui::DESTRUCTIVE))
            .text_color(theme::color(0xffffff))
            .hover(|s| s.bg(theme::alpha(ui::DESTRUCTIVE, 0.9))),
        Variant::Outline => base
            .border_1()
            .border_color(theme::color(ui::CONTROL_BORDER))
            .bg(theme::color(ui::CONTROL))
            .text_color(theme::color(ui::FOREGROUND))
            .shadow_xs()
            .hover(|s| s.bg(theme::color(ui::ACCENT)).text_color(theme::color(ui::ACCENT_FOREGROUND))),
        Variant::Ghost => base
            .text_color(theme::color(ui::FOREGROUND))
            .hover(|s| s.bg(theme::color(ui::ACCENT)).text_color(theme::color(ui::ACCENT_FOREGROUND))),
        // 字用文字那一号的红（深浅两种外观在卡片上都 ≥ 4.5:1，有测试），按钮那一号的红做字太淡
        Variant::DestructiveGhost => base.text_color(theme::color(ui::DESTRUCTIVE_FOREGROUND)).hover(|s| s.bg(theme::alpha(ui::DESTRUCTIVE, 0.1))),
    }
}

/// 键盘（Tab）选中的按钮、复选框外面一圈焦点框，鼠标点的不画（同系统对话框）。元素要 `track_focus`。
/// 用外扩阴影画：不占布局，按钮不会因为选中变大。
pub fn focus_ring<E: InteractiveElement>(element: E) -> E {
    element.focus_visible(|s| s.shadow(ring_shadow()))
}

/// 同一圈焦点框，`on` 时就画，不管上一次输入是不是键盘：提示框里回车 / 空格会按下的那个按钮，鼠标点开的框也要看得出来。
pub fn ring<E: Styled>(element: E, on: bool) -> E {
    if on { element.shadow(ring_shadow()) } else { element }
}

fn ring_shadow() -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: theme::alpha(ui::RING, 0.6),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(3.),
        inset: false,
    }]
}

/// 带图标和文字的按钮。
pub fn labeled_button(id: impl Into<ElementId>, variant: Variant, glyph: Option<Icon>, label: impl Into<SharedString>) -> Stateful<Div> {
    let label = label.into();
    button(id, variant)
        .aria_label(label.clone())
        .when_some(glyph, |b, glyph| b.child(icon(glyph)))
        .child(label)
}

/// 只有图标的方形按钮（34px），悬停显示 `title`。
pub fn icon_button(id: impl Into<ElementId>, variant: Variant, glyph: Icon, title: impl Into<SharedString>) -> Stateful<Div> {
    let title = title.into();
    button(id, variant).w(px(34.)).h(px(34.)).px_0().aria_label(title.clone()).tooltip(move |window, cx| tooltip(title.clone(), window, cx)).child(icon(glyph))
}

/// 小号图标按钮（行内操作，26px）。
pub fn mini_button(id: impl Into<ElementId>, glyph: Icon, title: impl Into<SharedString>, color: ui::Token) -> Stateful<Div> {
    let title = title.into();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(title.clone())
        .size(px(26.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(7.))
        .text_color(theme::color(color))
        .cursor_pointer()
        .hover(|s| s.bg(theme::color(ui::MUTED)))
        .tooltip(move |window, cx| tooltip(title.clone(), window, cx))
        .child(icon_sized(glyph, 14.))
}

/// 表格用的可变行高列表（gpui 的 `list`）的状态：行跟着内容长高，名字长了折行，不截断。
#[derive(Clone)]
pub struct Rows(ListState);

impl Default for Rows {
    fn default() -> Self {
        Self(ListState::new(0, ListAlignment::Top, px(200.)))
    }
}

impl Rows {
    /// 告诉列表现在有几行：多了少了只动末尾，滚动位置不变（每 3 秒刷新的表不跳回顶部）。
    /// 看得见的行每帧都重新画、重新量，内容变了不用另外通知。
    pub fn sync(&self, count: usize) {
        let old = self.0.item_count();
        if count > old {
            self.0.splice(old..old, count - old);
        } else if count < old {
            self.0.splice(count..old, 0);
        }
    }

    /// 换了一整张表（换目录、换标签、搜索）：回到顶部，重新量。
    pub fn reset(&self) {
        self.0.reset(0);
    }

    pub fn state(&self) -> ListState {
        self.0.clone()
    }
}

pub fn tooltip(text: SharedString, _window: &mut Window, cx: &mut App) -> gpui::AnyView {
    cx.new(|_| Tooltip(text)).into()
}

struct Tooltip(SharedString);

impl gpui::Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        // 长的（完整命令行、路径）折成几行写全，不铺成横穿屏幕的一长条
        div()
            .max_w(px(480.))
            .px_2()
            .py_1()
            .rounded(px(6.))
            .bg(theme::color(ui::TOOLTIP))
            .text_color(theme::color(ui::TOOLTIP_FOREGROUND))
            .text_size(px(12.))
            .child(self.0.clone())
    }
}

/// 单行输入框外观：h-9、1px 边框、圆角 8px，聚焦时主色描边。
pub fn text_field(state: &Entity<InputState>, focused: bool) -> Div {
    div()
        .h(px(36.))
        .px(px(12.))
        .flex()
        .items_center()
        .rounded(px(8.))
        .border_1()
        .border_color(theme::color(if focused { ui::RING } else { ui::BORDER }))
        .bg(theme::color(ui::CARD))
        .text_size(px(14.))
        .child(div().flex_1().min_w_0().child(Input::new(state)))
}

/// 带占位字的输入框。占位字是建的时候定的，所以传的是「取当前语言文字」的函数：语言换了（设置变了）再取一次换上。
pub fn input(placeholder: fn() -> &'static str, window: &mut Window, cx: &mut App) -> Entity<InputState> {
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder()));
    localize(&input, placeholder, window, cx);
    input
}

/// 让已有输入框的占位字跟着语言变（见 `input`）。
pub fn localize(input: &Entity<InputState>, placeholder: fn() -> &'static str, window: &Window, cx: &mut App) {
    let shown = std::cell::Cell::new(placeholder());
    input.update(cx, |_, cx| {
        cx.observe_global_in::<crate::settings::Settings>(window, move |state, window, cx| {
            let text = placeholder();
            if shown.replace(text) != text {
                state.set_placeholder(text, window, cx);
            }
        })
        .detach();
    });
}

pub fn field_label(text: impl Into<SharedString>) -> Div {
    div().text_size(px(14.)).font_weight(FontWeight::MEDIUM).child(text.into())
}

pub fn checkbox(id: impl Into<ElementId>, checked: bool) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::CheckBox)
        .size(px(16.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .border_1()
        .cursor_pointer()
        .map(|b| {
            if checked {
                b.bg(theme::color(ui::PRIMARY))
                    .border_color(theme::color(ui::PRIMARY))
                    .text_color(theme::color(ui::PRIMARY_FOREGROUND))
                    .child(icon_sized(Icon::Check, 12.))
            } else {
                b.bg(theme::color(ui::CARD)).border_color(theme::color(ui::CHECK_BORDER))
            }
        })
}

/// 分段控件（旧界面的 TabsList 样式）：浅灰槽里放几个选项，选中项是白卡片。
pub fn segmented<T: Copy + PartialEq + 'static>(
    id: impl Into<SharedString>,
    options: &[(T, Option<Icon>, SharedString)],
    selected: T,
    on_select: impl Fn(T, &mut Window, &mut App) + Clone + 'static,
) -> Stateful<Div> {
    let id: SharedString = id.into();
    div()
        .id(id.clone())
        .role(Role::TabList)
        .h(px(34.))
        .p(px(3.))
        .flex()
        .gap(px(2.))
        .rounded(px(10.))
        .bg(theme::color(ui::SECONDARY))
        .children(options.iter().enumerate().map(|(index, (value, glyph, label))| {
            let value = *value;
            let active = value == selected;
            let on_select = on_select.clone();
            div()
                .id((id.clone(), index))
                .role(Role::Tab)
                .aria_label(label.clone())
                .aria_selected(active)
                .h(px(28.))
                .px(px(12.))
                .flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .rounded(px(7.))
                .text_size(px(14.))
                .cursor_pointer()
                .map(|t| {
                    if active {
                        t.bg(theme::color(ui::RAISED)).font_weight(FontWeight::MEDIUM).shadow_xs()
                    } else {
                        t.text_color(theme::color(ui::MUTED_FOREGROUND)).hover(|s| s.text_color(theme::color(ui::FOREGROUND)))
                    }
                })
                .when_some(*glyph, |t, glyph| t.child(icon_sized(glyph, 14.)))
                .child(label.clone())
                .on_click(move |_: &ClickEvent, window, cx| {
                    if !active {
                        on_select(value, window, cx)
                    }
                })
        }))
}

/// 模态框：半透明遮罩 + 居中白卡片。点遮罩不关（避免误触丢失表单）。
pub fn modal(id: impl Into<ElementId>, width: f32, content: impl IntoElement) -> Stateful<Div> {
    div()
        .id(id)
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(theme::alpha(0x000000, 0.25))
        .occlude()
        .child(
            div()
                .id("dialog")
                .role(Role::Dialog)
                .w(px(width))
                .max_w_full()
                .rounded(px(16.))
                .bg(theme::color(ui::CARD))
                .border_1()
                .border_color(theme::color(ui::BORDER))
                .shadow_xl()
                .overflow_hidden()
                .child(content),
        )
}

/// 模态框底部的按钮条（旧界面 DialogFooter：浅灰底、上边框、右对齐）。
pub fn modal_footer() -> Div {
    div()
        .px_5()
        .py_3()
        .flex()
        .justify_end()
        .gap_2()
        .border_t_1()
        .border_color(theme::color(ui::BORDER))
        .bg(theme::color(ui::MUTED))
        // gpui 的 overflow_hidden 只按矩形裁，底色要自己跟着卡片的圆角
        .rounded_b(px(15.))
}

pub type MenuAction = Box<dyn Fn(&mut Window, &mut App)>;

pub struct MenuItem {
    pub label: SharedString,
    pub glyph: Option<Icon>,
    /// 靠右写的快捷键（同系统菜单），读实际绑定的，没有就不写。
    pub shortcut: Option<SharedString>,
    pub destructive: bool,
    pub disabled: bool,
    pub action: MenuAction,
}

impl MenuItem {
    pub fn new(label: impl Into<SharedString>, action: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        Self { label: label.into(), glyph: None, shortcut: None, destructive: false, disabled: false, action: Box::new(action) }
    }

    pub fn shortcut(mut self, keys: Option<String>) -> Self {
        self.shortcut = keys.map(SharedString::from);
        self
    }

    pub fn icon(mut self, glyph: Icon) -> Self {
        self.glyph = Some(glyph);
        self
    }

    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
}

pub enum MenuEntry {
    Item(MenuItem),
    Separator,
}

/// 弹出菜单的面板（定位由调用方用 anchored + deferred 决定）。`dismiss` 在点了某项后调用。
pub fn menu_panel(entries: Vec<MenuEntry>, dismiss: impl Fn(&mut Window, &mut App) + Clone + 'static) -> AnyElement {
    div()
        .id("menu")
        .role(Role::Menu)
        .min_w(px(160.))
        .p_1()
        .rounded(px(10.))
        .bg(theme::color(ui::CARD))
        .border_1()
        .border_color(theme::color(ui::BORDER))
        .shadow_lg()
        .text_size(px(13.))
        .children(entries.into_iter().enumerate().map(|(index, entry)| match entry {
            MenuEntry::Separator => div().my_1().h(px(1.)).bg(theme::color(ui::BORDER)).into_any_element(),
            MenuEntry::Item(item) => {
                let dismiss = dismiss.clone();
                let color: Hsla = if item.disabled {
                    theme::alpha(ui::FOREGROUND, 0.4)
                } else if item.destructive {
                    theme::color(ui::DESTRUCTIVE)
                } else {
                    theme::color(ui::FOREGROUND)
                };
                let MenuItem { label, glyph, shortcut, disabled, action, .. } = item;
                let shortcut_color = if disabled { color } else { theme::color(ui::MUTED_FOREGROUND) };
                div()
                    .id(("menu-item", index))
                    .role(Role::MenuItem)
                    .aria_label(label.clone())
                    .px_2()
                    .py(px(6.))
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded(px(6.))
                    .text_color(color)
                    .when(!disabled, |row| {
                        row.cursor_pointer().hover(|s| s.bg(theme::color(ui::ACCENT))).on_click(move |_, window, cx| {
                            dismiss(window, cx);
                            action(window, cx);
                        })
                    })
                    .when_some(glyph, |row, glyph| row.child(icon_sized(glyph, 14.)))
                    .child(label)
                    .when_some(shortcut, |row, keys| {
                        row.child(div().ml_auto().pl_6().flex_shrink_0().text_color(shortcut_color).child(keys))
                    })
                    .into_any_element()
            }
        }))
        .into_any_element()
}

/// 测试用：把 `build` 包好的探针当窗口的根画出来，返回探针所在位置在 prepaint、paint 时继承到的文字颜色。
/// 两个时刻都要看：文字排版时取色，不传颜色的图标（[`Glyph`]）paint 时才取，而 `deferred` 的内容 paint 时不带挂载处的文字样式。
#[cfg(test)]
pub(crate) fn inherited_text_color(cx: &mut gpui::TestAppContext, build: impl Fn(AnyElement) -> AnyElement + 'static) -> [Option<Hsla>; 2] {
    use std::cell::Cell;
    use std::rc::Rc;

    struct Probe<F> {
        build: F,
        seen: Rc<Cell<[Option<Hsla>; 2]>>,
    }
    impl<F: Fn(AnyElement) -> AnyElement + 'static> gpui::Render for Probe<F> {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let (prepaint, paint) = (self.seen.clone(), self.seen.clone());
            let probe = gpui::canvas(
                move |_, window, _| prepaint.set([Some(window.text_style().color), prepaint.get()[1]]),
                move |_, _, window, _| paint.set([paint.get()[0], Some(window.text_style().color)]),
            )
            .size(px(10.));
            (self.build)(probe.into_any_element())
        }
    }
    let seen = Rc::new(Cell::new([None; 2]));
    cx.add_window_view(|_, _| Probe { build, seen: seen.clone() });
    cx.run_until_parked();
    seen.get()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::ListOffset;

    /// 每 3 秒刷新一次的表：行数变了只动末尾，停在中间看的地方不跳回顶部。
    #[test]
    fn syncing_row_count_keeps_the_scroll_position() {
        let rows = Rows::default();
        let state = rows.state();
        rows.sync(100);
        assert_eq!(state.item_count(), 100);
        state.scroll_to(ListOffset { item_ix: 40, offset_in_item: px(5.) });
        rows.sync(120);
        assert_eq!(state.item_count(), 120);
        assert_eq!(state.logical_scroll_top(), ListOffset { item_ix: 40, offset_in_item: px(5.) }, "多了几行");
        rows.sync(90);
        assert_eq!(state.item_count(), 90);
        assert_eq!(state.logical_scroll_top(), ListOffset { item_ix: 40, offset_in_item: px(5.) }, "少了几行");
        rows.sync(90);
        assert_eq!(state.logical_scroll_top().item_ix, 40, "没变");
        rows.reset();
        assert_eq!((state.item_count(), state.logical_scroll_top().item_ix), (0, 0), "换了一整张表：回到顶部");
    }
}

//! vendor/gpui-pre 的补丁（见 vendor/README.md）：缓存视图没被通知时，GPUI 照抄它上一帧的东西、不重新画，
//! 照抄的那一帧里它的无障碍节点、焦点、无障碍动作也照样在。原版不重放这些，无障碍树又每帧整棵重建，
//! 照抄的那一帧缓存视图里的按钮就从树上没了（侧栏、顶栏都是缓存视图，`shortcuts.py`、听写工具、VoiceOver 都读这棵树）。
//! 测试平台不会自己打开无障碍，用补丁加的 `activate_a11y_for_tests` 打开。

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use accesskit::{ActionRequest, NodeId, TreeId, TreeUpdate};
use gpui::{
    AccessibleAction, AnyView, AppContext as _, Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement, Render, Role,
    StatefulInteractiveElement, StyleRefinement, Styled, VisualTestContext, Window, deferred, div, px,
};

/// 缓存起来的那一块：带「按下」动作的按钮、只有 on_click 的按钮（系统「按下」时 GPUI 在它的节点中间模拟一次鼠标点击，
/// SSHL 的按钮大多是这样）、能聚焦的输入框、聚焦在容器上而选中项算焦点的列表（gpui-base 的下拉框），
/// 和一个延后绘制、带「按下」动作的弹层（顶栏的下拉面板就是延后绘制的）。
struct Panel {
    renders: usize,
    input: FocusHandle,
    list: FocusHandle,
    pressed: Rc<Cell<usize>>,
}

impl Render for Panel {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let press = |amount: usize| {
            let pressed = self.pressed.clone();
            move |_: Option<&accesskit::ActionData>, _: &mut Window, _: &mut gpui::App| pressed.set(pressed.get() + amount)
        };
        let clicked = self.pressed.clone();
        div()
            .size_full()
            .child(div().id("button").role(Role::Button).aria_label("Panel button").w(px(40.)).h(px(20.)).on_a11y_action(AccessibleAction::Click, press(1)))
            .child(
                div()
                    .id("clickable")
                    .role(Role::Button)
                    .aria_label("Panel clickable")
                    .w(px(40.))
                    .h(px(20.))
                    .on_click(move |_, _, _| clicked.set(clicked.get() + 100)),
            )
            .child(div().id("input").role(Role::TextInput).aria_label("Panel input").track_focus(&self.input).w(px(40.)).h(px(20.)))
            .child(
                div()
                    .id("list")
                    .role(Role::List)
                    .aria_label("Panel list")
                    .track_focus(&self.list)
                    .w(px(40.))
                    .child(div().id("item").role(Role::ListItem).aria_label("Panel item").aria_active_descendant().h(px(20.))),
            )
            .child(deferred(
                div().id("popup").role(Role::Menu).aria_label("Panel popup").w(px(40.)).h(px(20.)).on_a11y_action(AccessibleAction::Click, press(10)),
            ))
    }
}

/// 外面的一层：带一个无障碍节点，里面放一个缓存视图。
struct Frame {
    label: &'static str,
    child: AnyView,
    renders: usize,
}

impl Render for Frame {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let mut style = StyleRefinement::default();
        style.size.width = Some(px(200.).into());
        style.size.height = Some(px(200.).into());
        div().id(self.label).role(Role::Group).aria_label(self.label).size_full().child(self.child.clone().cached(style))
    }
}

fn panel(cx: &mut Context<Frame>, pressed: &Rc<Cell<usize>>) -> Entity<Panel> {
    let pressed = pressed.clone();
    cx.new(|cx| Panel { renders: 0, input: cx.focus_handle(), list: cx.focus_handle(), pressed })
}

fn draw(cx: &mut VisualTestContext) -> TreeUpdate {
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, _| window.a11y_tree_for_tests()).expect("无障碍开着，每帧都有一棵树")
}

/// 从根往下走得到的节点的名字（排好序）：没挂到树上的不算。
fn reachable(tree: &TreeUpdate) -> Vec<String> {
    let nodes: HashMap<NodeId, &accesskit::Node> = tree.nodes.iter().map(|(id, node)| (*id, node)).collect();
    let mut labels = Vec::new();
    let mut stack = vec![tree.tree.as_ref().expect("整棵树").root];
    while let Some(id) = stack.pop() {
        let node = nodes[&id];
        labels.extend(node.label().map(str::to_string));
        stack.extend(node.children());
    }
    labels.sort();
    labels
}

fn node(tree: &TreeUpdate, label: &str) -> NodeId {
    tree.nodes.iter().find(|(_, node)| node.label() == Some(label)).unwrap_or_else(|| panic!("没有「{label}」")).0
}

/// 画一帧，再对它上面名字是 `label` 的节点发一个无障碍动作。
fn act(cx: &mut VisualTestContext, action: AccessibleAction, label: &str) {
    let target_node = node(&draw(cx), label);
    request(cx, action, target_node);
}

fn request(cx: &mut VisualTestContext, action: AccessibleAction, target_node: NodeId) {
    cx.update(|window, cx| window.a11y_action_for_tests(ActionRequest { action, target_tree: TreeId::ROOT, target_node, data: None }, cx));
}

/// 窗口的根视图每帧都画，里面的 Panel 缓存着：只有第一帧画它，之后每帧照抄。照抄的帧里它的节点照样挂在树上，
/// 无障碍「按下」照样调到它（和弹层）的监听、没有监听的照样点到它，「聚焦」照样聚焦到它的输入框，
/// 焦点在输入框里时树上的焦点也是它，聚焦在列表上时是列表的选中项。
#[gpui::test]
fn a_reused_cached_view_keeps_its_nodes_focus_and_actions(cx: &mut gpui::TestAppContext) {
    let pressed = Rc::new(Cell::new(0));
    let (host, cx) = cx.add_window_view(|_, cx| {
        let child = panel(cx, &pressed).into();
        Frame { label: "Host", child, renders: 0 }
    });
    let panel: Entity<Panel> = cx.update(|_, cx| host.read(cx).child.clone().downcast().unwrap());
    let renders = |cx: &mut VisualTestContext| cx.update(|_, cx| (host.read(cx).renders, panel.read(cx).renders));
    cx.update(|window, _| window.activate_a11y_for_tests());
    let all = ["Host", "Panel button", "Panel clickable", "Panel input", "Panel item", "Panel list", "Panel popup"];
    assert_eq!(reachable(&draw(cx)), all);
    let (host_renders, panel_renders) = renders(cx);

    for frame in 1..=3 {
        let tree = draw(cx);
        assert_eq!(renders(cx), (host_renders + frame, panel_renders), "Panel 没重画，照抄上一帧");
        assert_eq!(reachable(&tree), all, "照抄的第 {frame} 帧");
    }

    // 「按下」：监听是画的时候登记的，照抄的帧一帧帧从上一帧挪过来
    act(cx, AccessibleAction::Click, "Panel button");
    assert_eq!(pressed.get(), 1);
    draw(cx);
    act(cx, AccessibleAction::Click, "Panel button");
    assert_eq!(pressed.get(), 2, "又照抄了两帧，还调得到");
    act(cx, AccessibleAction::Click, "Panel popup");
    assert_eq!(pressed.get(), 12, "延后绘制的弹层的监听");
    // 没有「按下」监听的：GPUI 在节点的位置上模拟一次鼠标点击，位置是照抄时补回来的
    let clickable = node(&draw(cx), "Panel clickable");
    assert_eq!(renders(cx).1, panel_renders, "上面这些和这一帧都是照抄的");
    request(cx, AccessibleAction::Click, clickable);
    assert_eq!(pressed.get(), 112, "on_click");

    // 「聚焦」靠的是节点 → 焦点句柄的对应（照抄时重新登记）；焦点一变整窗重画，之后又是照抄
    let input = cx.update(|_, cx| panel.read(cx).input.clone());
    act(cx, AccessibleAction::Focus, "Panel input");
    assert!(cx.update(|window, _| input.is_focused(window)), "聚焦到了输入框");
    draw(cx);
    let (_, panel_renders) = renders(cx);
    let tree = draw(cx);
    assert_eq!(renders(cx).1, panel_renders, "这一帧也是照抄的");
    assert_eq!(tree.focus, node(&tree, "Panel input"), "树上的焦点还在输入框上，不是整个窗口");

    let list = cx.update(|_, cx| panel.read(cx).list.clone());
    cx.update(|window, cx| window.focus(&list, cx));
    draw(cx);
    let (_, panel_renders) = renders(cx);
    let tree = draw(cx);
    assert_eq!(renders(cx).1, panel_renders);
    assert_eq!(tree.focus, node(&tree, "Panel item"), "焦点在列表上时报告选中项");
}

/// 缓存视图里套缓存视图：外层照抄时，里层的节点在外层记下的东西里，一起回来。GPUI 重画一个缓存视图时
/// 整棵子树都重画（画它时 `refreshing` 开着），所以通知里层时外层（它的祖先）跟着重画；之后外层再照抄也一个不少。
#[gpui::test]
fn nested_cached_views_come_back_together(cx: &mut gpui::TestAppContext) {
    let pressed = Rc::new(Cell::new(0));
    let (host, cx) = cx.add_window_view(|_, cx| {
        let inner = panel(cx, &pressed).into();
        let outer = cx.new(|_| Frame { label: "Outer", child: inner, renders: 0 });
        Frame { label: "Host", child: outer.into(), renders: 0 }
    });
    let outer: Entity<Frame> = cx.update(|_, cx| host.read(cx).child.clone().downcast().unwrap());
    let panel: Entity<Panel> = cx.update(|_, cx| outer.read(cx).child.clone().downcast().unwrap());
    let renders = |cx: &mut VisualTestContext| cx.update(|_, cx| (outer.read(cx).renders, panel.read(cx).renders));
    cx.update(|window, _| window.activate_a11y_for_tests());
    let all = ["Host", "Outer", "Panel button", "Panel clickable", "Panel input", "Panel item", "Panel list", "Panel popup"];
    assert_eq!(reachable(&draw(cx)), all);
    let first = renders(cx);

    assert_eq!(reachable(&draw(cx)), all, "外层照抄");
    assert_eq!(renders(cx), first);

    cx.update(|_, cx| panel.update(cx, |_, cx| cx.notify()));
    assert_eq!(reachable(&draw(cx)), all, "里层变了：两层都重画");
    assert_eq!(renders(cx), (first.0 + 1, first.1 + 1));

    assert_eq!(reachable(&draw(cx)), all, "外层又照抄");
    assert_eq!(renders(cx), (first.0 + 1, first.1 + 1));
    act(cx, AccessibleAction::Click, "Panel button");
    assert_eq!(pressed.get(), 1);
}

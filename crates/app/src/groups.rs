//! 连接分组与排序（旧 lib/connection-groups.ts、lib/session-tabs.ts 的原生版）。

use sshl_core::config_store::StoredConnection;

pub fn normalize(group: &str) -> &str {
    group.trim()
}

pub struct Group<'a> {
    pub name: String,
    pub connections: Vec<&'a StoredConnection>,
}

pub fn ungrouped<'a>(connections: &[&'a StoredConnection]) -> Vec<&'a StoredConnection> {
    connections.iter().copied().filter(|c| normalize(&c.group).is_empty()).collect()
}

/// 有名字的分组：先按显式顺序，没列进顺序的按首次出现排在后面。空分组也保留（刚建的分组要能拖进去）。
pub fn group_connections<'a>(connections: &[&'a StoredConnection], order: &[String]) -> Vec<Group<'a>> {
    let mut names: Vec<String> = Vec::new();
    for name in order.iter().map(|n| normalize(n)) {
        if !name.is_empty() && !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    for conn in connections {
        let name = normalize(&conn.group);
        if !name.is_empty() && !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
        .into_iter()
        .map(|name| Group {
            connections: connections.iter().copied().filter(|c| normalize(&c.group) == name).collect(),
            name,
        })
        .collect()
}

/// 把连接移到 `target` 分组（空串 = 移出分组），放在 `before` 之前（None = 末尾）。返回新的整体顺序。
pub fn move_connection(
    connections: &[StoredConnection],
    order: &[String],
    id: &str,
    target: &str,
    before: Option<&str>,
) -> Vec<StoredConnection> {
    let Some(source) = connections.iter().find(|c| c.id == id) else {
        return connections.to_vec();
    };
    let target = normalize(target).to_string();
    let mut moved = source.clone();
    moved.group = target.clone();
    let remaining: Vec<&StoredConnection> = connections.iter().filter(|c| c.id != id).collect();

    let mut default: Vec<StoredConnection> = remaining.iter().filter(|c| normalize(&c.group).is_empty()).map(|c| (*c).clone()).collect();
    let mut groups = group_connections(&remaining, order)
        .into_iter()
        .map(|g| (g.name, g.connections.into_iter().cloned().collect::<Vec<_>>()))
        .collect::<Vec<_>>();
    // 目标分组当前为空且不在顺序里时也要有桶，否则被拖动的连接会整条消失
    if !target.is_empty() && !groups.iter().any(|(name, _)| *name == target) {
        groups.push((target.clone(), Vec::new()));
    }
    let bucket = if target.is_empty() {
        &mut default
    } else {
        &mut groups.iter_mut().find(|(name, _)| *name == target).expect("bucket exists").1
    };
    let at = before.and_then(|before| bucket.iter().position(|c| c.id == before));
    match at {
        Some(at) => bucket.insert(at, moved),
        None => bucket.push(moved),
    }
    let mut ordered = default;
    for (_, items) in groups {
        ordered.extend(items);
    }
    ordered
}

/// 已有的分组名，顺序同侧栏（空分组也算）。
pub fn group_names(connections: &[StoredConnection], order: &[String]) -> Vec<String> {
    let refs: Vec<&StoredConnection> = connections.iter().collect();
    group_connections(&refs, order).into_iter().map(|g| g.name).collect()
}

/// 新建 / 编辑连接里分组下拉的内容。
#[derive(Debug, PartialEq, Eq)]
pub struct GroupChoices {
    /// 可选的已有分组。
    pub existing: Vec<String>,
    /// 敲的名字还没有这个分组：列表末尾给一行「新建分组」。
    pub create: Option<String>,
}

/// `filtering` = 用户正在敲字：只留名字里包含它的（不分大小写）；否则（刚点开、刚选完）全部列出。
pub fn group_choices(all: &[String], typed: &str, filtering: bool) -> GroupChoices {
    let typed = normalize(typed);
    let needle = typed.to_lowercase();
    let existing = all.iter().filter(|g| !filtering || g.to_lowercase().contains(&needle)).cloned().collect();
    let known = all.iter().any(|g| g.to_lowercase() == needle);
    GroupChoices { existing, create: (!typed.is_empty() && !known).then(|| typed.to_string()) }
}

/// 表单里填的分组名：只是大小写不同的归到已有的那个，不另建一个近似重复的分组。
pub fn resolve_group(all: &[String], typed: &str) -> String {
    let typed = normalize(typed);
    all.iter().find(|g| g.to_lowercase() == typed.to_lowercase()).cloned().unwrap_or_else(|| typed.to_string())
}

pub fn reorder_groups(groups: &[String], dragged: &str, target: &str, after: bool) -> Vec<String> {
    let (Some(from), Some(to)) = (groups.iter().position(|g| g == dragged), groups.iter().position(|g| g == target)) else {
        return groups.to_vec();
    };
    if from == to {
        return groups.to_vec();
    }
    let mut out = groups.to_vec();
    let item = out.remove(from);
    let to = if to > from { to - 1 } else { to };
    out.insert(to + usize::from(after), item);
    out
}

/// 搜索：名称、主机、用户名、分组任一包含（不分大小写）。
pub fn matches(conn: &StoredConnection, query: &str) -> bool {
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return true;
    }
    [&conn.name, &conn.host, &conn.username, &conn.group].iter().any(|v| v.to_lowercase().contains(&needle))
}

/// 标签悬停时提示的主机地址（标签上只显示名字）：名字本身就是主机地址时不再重复提示。
pub fn distinct_host<'a>(name: &str, host: &'a str) -> &'a str {
    if host.is_empty() || name.trim().eq_ignore_ascii_case(host.trim()) { "" } else { host }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    Before,
    After,
}

/// 关掉当前标签后该切到哪个：`remaining` 是去掉它之后的标签，`closed_at` 是它原来的位置。
/// 同浏览器：右边的补上来，关的是最后一个就退到左边。
pub fn tab_after_close<T: Clone>(remaining: &[T], closed_at: usize) -> Option<T> {
    remaining.get(closed_at).or_else(|| remaining.last()).cloned()
}

/// 把拖动的标签放到目标标签的前或后；拖到自己身上或 id 不存在时原样返回。
pub fn move_tab<T: PartialEq + Clone>(ids: &[T], dragged: &T, target: &T, side: Side) -> Vec<T> {
    if dragged == target || !ids.contains(dragged) || !ids.contains(target) {
        return ids.to_vec();
    }
    let mut rest: Vec<T> = ids.iter().filter(|id| *id != dragged).cloned().collect();
    let at = rest.iter().position(|id| id == target).unwrap() + usize::from(side == Side::After);
    rest.insert(at, dragged.clone());
    rest
}

/// ⌘⇧] / ⌘⇧[（⌃Tab / ⌃⇧Tab）：从 `current` 往右 / 左数 `step` 个标签，两头绕回。
pub fn cycle_tab<T: PartialEq + Clone>(ids: &[T], current: Option<&T>, step: isize) -> Option<T> {
    if ids.is_empty() {
        return None;
    }
    let at = current.and_then(|c| ids.iter().position(|id| id == c)).map_or(0, |i| i as isize + step);
    ids.get(at.rem_euclid(ids.len() as isize) as usize).cloned()
}

/// ⌘1 … ⌘9：第 `n` 个标签（从 1 数，标签栏从左到右）；没有那么多标签（或 n 是 0）是 None。
pub fn nth_tab<T: Clone>(ids: &[T], n: usize) -> Option<T> {
    n.checked_sub(1).and_then(|at| ids.get(at)).cloned()
}

/// 标签自定义名字最多几个字（按字符数，中英文都算一个）：再长标签栏也放不下，多出来的截掉。
pub const TAB_TITLE_MAX: usize = 40;

/// 标签上显示的名字：改过名的用自定义名，否则用默认名字（连接名 / 「本机」）。
pub fn tab_title<'a>(custom: Option<&'a str>, default: &'a str) -> &'a str {
    custom.unwrap_or(default)
}

/// 重命名确认时的输入 → 自定义名：去掉首尾空白，超过 [`TAB_TITLE_MAX`] 个字的截掉；
/// 空的、或和默认名字一样的 = 不要自定义名（None），标签回到默认名字。
pub fn tab_custom_title(input: &str, default: &str) -> Option<String> {
    let capped: String = input.trim().chars().take(TAB_TITLE_MAX).collect();
    let title = capped.trim_end();
    (!title.is_empty() && title != default).then(|| title.to_string())
}

/// 新标签的序号：1、2、3…，取最小的没用过的。本机标签在本机标签之间数（「本机」「本机 2」），
/// 远程标签在同一个连接的标签之间数（「web」「web 2」）。
pub fn tab_number(existing: &[usize]) -> usize {
    (1..).find(|n| !existing.contains(n)).unwrap()
}

/// 远程标签的默认名字：同一个连接的第一个标签就是连接名，再开的是「web 2」「web 3」…（名字是用户起的，不翻译）。
pub fn numbered_tab_name(name: &str, number: usize) -> String {
    if number <= 1 { name.to_string() } else { format!("{name} {number}") }
}

/// 新标签插在第几个：`after` 那个标签的右边（再连一次开着的服务器，新标签放在它已有的标签后面）；没给、或者它已经关了，放最后。
pub fn insert_at<T: PartialEq>(ids: &[T], after: Option<&T>) -> usize {
    after.and_then(|after| ids.iter().position(|id| id == after)).map_or(ids.len(), |at| at + 1)
}

/// 关掉 `closing` 这几个标签后一个标签都不剩的连接（按出现的先后）：它们在编辑器里开着的文件跟着关掉，要先问要不要保存。
/// `tabs` 是开着的标签：（标签 id, 连接 id）。
pub fn connections_left_without_tabs<T: PartialEq + Clone>(tabs: &[(T, T)], closing: &[T]) -> Vec<T> {
    let mut gone: Vec<T> = Vec::new();
    for (_, connection) in tabs {
        let stays = tabs.iter().any(|(id, other)| other == connection && !closing.contains(id));
        if !stays && !gone.contains(connection) {
            gone.push(connection.clone());
        }
    }
    gone
}

/// 本机标签的名字：「本机」「本机 2」「本机 3」…。会话里只存序号，名字在显示时取（换语言后跟着变）。
pub fn local_tab_name(number: usize) -> String {
    if number <= 1 { tr!("本机").to_string() } else { tr!("本机 {}", number) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycling_tabs_wraps_around_both_ends() {
        let ids = ["a", "b", "c"];
        assert_eq!(cycle_tab(&ids, Some(&"c"), 1), Some("a"));
        assert_eq!(cycle_tab(&ids, Some(&"a"), -1), Some("c"));
        assert_eq!(cycle_tab(&ids, Some(&"a"), 1), Some("b"));
        assert_eq!(cycle_tab(&ids, None, 1), Some("a"), "没有当前标签时从第一个开始");
        assert_eq!(cycle_tab::<&str>(&[], None, 1), None);
    }

    #[test]
    fn cmd_number_picks_the_nth_tab_from_the_left() {
        let ids = ["a", "b", "c"];
        assert_eq!(nth_tab(&ids, 1), Some("a"));
        assert_eq!(nth_tab(&ids, 3), Some("c"));
        assert_eq!(nth_tab(&ids, 4), None, "没有第 4 个标签：什么都不做");
        assert_eq!(nth_tab(&ids, 0), None);
        assert_eq!(nth_tab::<&str>(&[], 1), None);
    }

    #[test]
    fn a_custom_tab_title_wins_over_the_default() {
        assert_eq!(tab_title(Some("生产库"), "web-01"), "生产库");
        assert_eq!(tab_title(None, "web-01"), "web-01");
        assert_eq!(tab_title(None, "本机 2"), "本机 2");
    }

    #[test]
    fn renaming_trims_the_input_and_blank_restores_the_default() {
        assert_eq!(tab_custom_title("  生产库 ", "web-01").as_deref(), Some("生产库"));
        assert_eq!(tab_custom_title("a  b", "web-01").as_deref(), Some("a  b"), "中间的空格留着");
        assert_eq!(tab_custom_title("", "web-01"), None);
        assert_eq!(tab_custom_title(" \t  ", "web-01"), None, "全是空白 = 恢复默认名字");
        assert_eq!(tab_custom_title(" web-01 ", "web-01"), None, "改回默认名字也就是没有自定义名");
    }

    #[test]
    fn overlong_tab_titles_are_cut_at_the_limit() {
        let long = "长".repeat(TAB_TITLE_MAX + 5);
        assert_eq!(tab_custom_title(&long, "web").unwrap().chars().count(), TAB_TITLE_MAX);
        let exact = "x".repeat(TAB_TITLE_MAX);
        assert_eq!(tab_custom_title(&exact, "web").as_deref(), Some(exact.as_str()));
        // 截断处正好是空格：截完不留尾巴上的空白
        let spaced = format!("{} tail", "y".repeat(TAB_TITLE_MAX - 1));
        assert_eq!(tab_custom_title(&spaced, "web").unwrap(), "y".repeat(TAB_TITLE_MAX - 1));
    }

    #[test]
    fn new_tabs_take_the_smallest_free_number() {
        assert_eq!(tab_number(&[]), 1);
        assert_eq!(tab_number(&[1]), 2);
        assert_eq!(tab_number(&[1, 3]), 2);
        assert_eq!(tab_number(&[2]), 1);
        assert_eq!(local_tab_name(1), "本机");
        assert_eq!(local_tab_name(2), "本机 2");
        assert_eq!(numbered_tab_name("web", 1), "web", "第一个标签就是连接名");
        assert_eq!(numbered_tab_name("web", 2), "web 2");
        assert_eq!(numbered_tab_name("生产库", 3), "生产库 3");
    }

    /// 再连一次开着的服务器：新标签放在它最后一个标签的右边（不是整排的最后）；它的标签在连上之前都关了（或者还没开过），放最后。
    #[test]
    fn a_new_tab_of_an_open_server_goes_right_after_its_tabs() {
        let ids = ["a", "b", "c"];
        assert_eq!(insert_at(&ids, Some(&"a")), 1);
        assert_eq!(insert_at(&ids, Some(&"c")), 3);
        assert_eq!(insert_at(&ids, Some(&"gone")), 3);
        assert_eq!(insert_at(&ids, None), 3);
        assert_eq!(insert_at::<&str>(&[], Some(&"a")), 0);
    }

    /// 关几个标签（「关闭其他标签」、侧栏断开一个开着几个标签的连接）：同一个连接还剩别的标签的，编辑器里的文件留着（不问）；
    /// 一个都不剩的，文件跟着关掉，要先问要不要保存。
    #[test]
    fn only_connections_losing_their_last_tab_count_as_closed() {
        let tabs = [("t1", "web"), ("t2", "web"), ("t3", "db"), ("t4", "local:4")];
        assert_eq!(connections_left_without_tabs(&tabs, &["t1"]), Vec::<&str>::new(), "web 还剩 t2");
        assert_eq!(connections_left_without_tabs(&tabs, &["t1", "t2"]), ["web"]);
        assert_eq!(connections_left_without_tabs(&tabs, &["t2", "t3", "t4"]), ["db", "local:4"]);
        assert_eq!(connections_left_without_tabs(&tabs, &["t1", "t2", "t3", "t4"]), ["web", "db", "local:4"], "按出现的先后，不重复");
        assert_eq!(connections_left_without_tabs(&tabs, &[]), Vec::<&str>::new());
    }

    fn conn(id: &str, group: &str) -> StoredConnection {
        StoredConnection {
            id: id.into(),
            name: id.into(),
            host: format!("{id}.example"),
            port: 22,
            username: "root".into(),
            private_key: None,
            has_password: false,
            has_passphrase: false,
            group: group.into(),
            auth: Default::default(),
            os: String::new(),
        }
    }

    fn ids(list: &[StoredConnection]) -> Vec<&str> {
        list.iter().map(|c| c.id.as_str()).collect()
    }

    #[test]
    fn group_dropdown_lists_existing_groups_and_offers_to_create_new_ones() {
        let all = [conn("a", "prod"), conn("b", ""), conn("c", "dev")];
        // 顺序同侧栏；只在顺序里、还没有连接的空分组也能选
        let names = group_names(&all, &["staging".into(), "dev".into()]);
        assert_eq!(names, ["staging", "dev", "prod"]);

        // 刚点开：全部列出，哪怕框里已经有值
        assert_eq!(group_choices(&names, "prod", false), GroupChoices { existing: names.clone(), create: None });
        assert_eq!(group_choices(&names, "", true), GroupChoices { existing: names.clone(), create: None });
        // 敲字：按包含过滤、不分大小写；没有同名的就给「新建」
        assert_eq!(group_choices(&names, " PRO ", true), GroupChoices { existing: vec!["prod".into()], create: Some("PRO".into()) });
        assert_eq!(group_choices(&names, "测试", true), GroupChoices { existing: vec![], create: Some("测试".into()) });
        // 已有同名（只差大小写也算）：不给新建
        assert_eq!(group_choices(&names, "Prod", true), GroupChoices { existing: vec!["prod".into()], create: None });
        // 一个分组都没有时，敲了名字照样提示会新建
        assert_eq!(group_choices(&[], "db", true), GroupChoices { existing: vec![], create: Some("db".into()) });
    }

    #[test]
    fn typed_group_snaps_to_an_existing_one_that_differs_only_by_case() {
        let names = ["prod".to_string(), "Dev".to_string()];
        assert_eq!(resolve_group(&names, " PROD "), "prod");
        assert_eq!(resolve_group(&names, "dev"), "Dev");
        assert_eq!(resolve_group(&names, " 新分组 "), "新分组");
        assert_eq!(resolve_group(&names, "  "), "");
    }

    #[test]
    fn orders_named_groups_and_leaves_ungrouped_at_top_level() {
        let all = [conn("a", "prod"), conn("b", ""), conn("c", "dev")];
        let refs: Vec<_> = all.iter().collect();
        let groups = group_connections(&refs, &["dev".into(), "prod".into()]);
        assert_eq!(groups.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), ["dev", "prod"]);
        assert_eq!(ungrouped(&refs).iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn moves_between_groups_preserving_target_position() {
        let all = [conn("a", ""), conn("b", "prod"), conn("c", "prod")];
        let result = move_connection(&all, &["prod".into()], "a", "prod", Some("c"));
        assert_eq!(ids(&result), ["b", "a", "c"]);
        assert_eq!(result[1].group, "prod");
    }

    #[test]
    fn reorders_groups_without_dropping_names() {
        let g = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(reorder_groups(&g(&["a", "b", "c"]), "a", "c", false), g(&["b", "a", "c"]));
        assert_eq!(reorder_groups(&g(&["a", "b", "c"]), "c", "a", true), g(&["a", "c", "b"]));
    }

    #[test]
    fn search_matches_fields_and_group() {
        let item = conn("server", "production");
        assert!(matches(&item, "PROD"));
        assert!(!matches(&item, "missing"));
    }

    #[test]
    fn moves_into_an_empty_group_without_dropping_it() {
        let all = [conn("a", ""), conn("b", "")];
        let result = move_connection(&all, &["fresh".into()], "a", "fresh", None);
        let mut got = ids(&result);
        got.sort();
        assert_eq!(got, ["a", "b"]);
        assert_eq!(result.iter().find(|c| c.id == "a").unwrap().group, "fresh");
    }

    #[test]
    fn moves_into_a_group_missing_from_the_order() {
        let result = move_connection(&[conn("a", "")], &[], "a", "fresh", None);
        assert_eq!(ids(&result), ["a"]);
        assert_eq!(result[0].group, "fresh");
    }

    #[test]
    fn host_is_omitted_when_the_connection_is_named_after_it() {
        assert_eq!(distinct_host("fro1.qfdk.me", "fro1.qfdk.me"), "");
        assert_eq!(distinct_host(" FRO2.qfdk.me ", "fro2.qfdk.me"), "");
        assert_eq!(distinct_host("web-01", "10.0.1.11"), "10.0.1.11");
        // 标签改了名：悬停照样提示主机地址
        assert_eq!(distinct_host("生产库", "10.0.1.11"), "10.0.1.11");
        assert_eq!(distinct_host("web-01", ""), "");
    }

    #[test]
    fn moves_a_dragged_tab_before_or_after_the_target() {
        let ids = ["a", "b", "c", "d"];
        assert_eq!(move_tab(&ids, &"d", &"b", Side::Before), ["a", "d", "b", "c"]);
        assert_eq!(move_tab(&ids, &"a", &"c", Side::After), ["b", "c", "a", "d"]);
        assert_eq!(move_tab(&ids, &"a", &"d", Side::After), ["b", "c", "d", "a"]);
        assert_eq!(move_tab(&ids, &"b", &"b", Side::Before), ids);
        assert_eq!(move_tab(&ids, &"x", &"b", Side::Before), ids);
    }

    #[test]
    fn closing_the_active_tab_moves_to_its_right_then_left_neighbour() {
        // 关掉 [a b c] 里的 b：右边的 c 补上来
        assert_eq!(tab_after_close(&["a", "c"], 1), Some("c"));
        // 关掉最后一个 c：退到左边的 b
        assert_eq!(tab_after_close(&["a", "b"], 2), Some("b"));
        // 关掉第一个 a
        assert_eq!(tab_after_close(&["b", "c"], 0), Some("b"));
        // 最后一个标签也关了：没有可切的
        assert_eq!(tab_after_close::<&str>(&[], 0), None);
    }
}

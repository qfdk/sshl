//! 标签栏：开着哪些标签、顺序、当前是哪个、关掉一个后该去哪。只管这些规则，不碰界面、连接和文件：
//! 切换、断开时跟着要做的事在 `workspace.rs` 和 `workspace/connect.rs`。

use crate::groups::{self, Side};

/// 标签栏要知道的几样。界面上的标签是 `Session`；测试里用一个简单的结构，不用开窗口。
pub(crate) trait Tab {
    /// 标签 id。
    fn id(&self) -> &str;
    /// 保存的连接 id；本机终端同标签 id，所以每个本机标签各算一个「连接」。
    fn connection_id(&self) -> &str;
    fn local(&self) -> bool;
    /// 名字后面的序号（「web 2」「本机 2」）。
    fn number(&self) -> usize;
}

struct Entry<T> {
    tab: T,
    /// 上次切到它的先后（越大越近），0 = 还没切到过。
    used: u64,
}

pub(crate) struct Tabs<T> {
    /// 按标签栏的顺序（拖动会重排）。
    entries: Vec<Entry<T>>,
    active: Option<String>,
    /// 下一个标签的编号（标签 id 用，不显示；关了的不再用）。
    next_id: u64,
    /// 切过几次标签，给 `Entry::used` 记先后。
    last_use: u64,
}

/// 关掉的标签（[`Tabs::close`]）。
pub(crate) struct Closed<T> {
    pub tab: T,
    /// 关的是当前标签。
    pub was_active: bool,
    /// 关的是当前标签、还剩别的标签时，该切到的那个。
    pub next: Option<String>,
}

impl<T: Tab> Tabs<T> {
    pub fn new() -> Self {
        Self { entries: Vec::new(), active: None, next_id: 1, last_use: 0 }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|entry| &entry.tab)
    }

    pub fn get(&self, id: &str) -> Option<&T> {
        self.iter().find(|tab| tab.id() == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut T> {
        self.entries.iter_mut().map(|entry| &mut entry.tab).find(|tab| tab.id() == id)
    }

    fn ids(&self) -> Vec<String> {
        self.iter().map(|tab| tab.id().to_string()).collect()
    }

    // ---------- 当前标签 ----------

    pub fn active_id(&self) -> Option<&str> {
        self.active.as_deref()
    }

    pub fn active(&self) -> Option<&T> {
        self.active_id().and_then(|id| self.get(id))
    }

    pub fn is_active(&self, id: &str) -> bool {
        self.active_id() == Some(id)
    }

    pub fn set_active(&mut self, id: &str) {
        self.active = Some(id.to_string());
        self.last_use += 1;
        if let Some(entry) = self.entries.iter_mut().find(|entry| entry.tab.id() == id) {
            entry.used = self.last_use;
        }
    }

    pub fn clear_active(&mut self) {
        self.active = None;
    }

    // ---------- 同一个连接的标签 ----------

    /// 这个连接开着的标签，按标签栏的顺序。
    pub fn of<'a>(&'a self, connection_id: &'a str) -> impl Iterator<Item = &'a T> + 'a {
        self.iter().filter(move |tab| tab.connection_id() == connection_id)
    }

    /// 这个连接还开着标签。
    pub fn has(&self, connection_id: &str) -> bool {
        self.of(connection_id).next().is_some()
    }

    /// 这个连接的标签，最近看过的在前：会话没了的文件接到哪个标签上按这个先后找。
    pub fn recent(&self, connection_id: &str) -> Vec<&T> {
        let mut entries: Vec<&Entry<T>> = self.entries.iter().filter(|entry| entry.tab.connection_id() == connection_id).collect();
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.used));
        entries.into_iter().map(|entry| &entry.tab).collect()
    }

    /// 关掉 `closing` 这几个之后一个标签都不剩的连接。
    pub fn connections_closed_by(&self, closing: &[String]) -> Vec<String> {
        let tabs: Vec<(String, String)> = self.iter().map(|tab| (tab.id().to_string(), tab.connection_id().to_string())).collect();
        groups::connections_left_without_tabs(&tabs, closing)
    }

    // ---------- 开、关、排序 ----------

    /// 新标签的 id：`local:<n>` / `ssh:<n>`。
    pub fn next_id(&mut self, kind: &str) -> String {
        let id = format!("{kind}:{}", self.next_id);
        self.next_id += 1;
        id
    }

    /// 新开的本机标签是第几个：在本机标签之间数。
    pub fn next_local_number(&self) -> usize {
        groups::tab_number(&self.iter().filter(|tab| tab.local()).map(Tab::number).collect::<Vec<_>>())
    }

    /// 给这个连接新开的标签是第几个：在它自己的标签之间数。
    pub fn next_number(&self, connection_id: &str) -> usize {
        groups::tab_number(&self.of(connection_id).map(Tab::number).collect::<Vec<_>>())
    }

    /// 放进标签栏：同一个连接已经开着的话紧跟在它的标签后面，否则（本机标签一律这样）放最后。
    pub fn insert(&mut self, tab: T) {
        let ids: Vec<&str> = self.iter().map(Tab::id).collect();
        let after = self.of(tab.connection_id()).last().map(Tab::id);
        let at = groups::insert_at(&ids, after.as_ref());
        self.entries.insert(at, Entry { tab, used: 0 });
    }

    /// 关掉一个。关的是当前标签时先不改「当前」：由调用方切到 `next`，或者一个都不剩时 `clear_active`。
    pub fn close(&mut self, id: &str) -> Option<Closed<T>> {
        let index = self.iter().position(|tab| tab.id() == id)?;
        let was_active = self.is_active(id);
        let tab = self.entries.remove(index).tab;
        let next = if was_active { groups::tab_after_close(&self.ids(), index) } else { None };
        Some(Closed { tab, was_active, next })
    }

    /// 除了 `keep` 以外的标签。
    pub fn others(&self, keep: &str) -> Vec<String> {
        self.ids().into_iter().filter(|id| id != keep).collect()
    }

    /// 从当前标签往右 / 左数 `step` 个（两头绕回）。
    pub fn cycle(&self, step: isize) -> Option<String> {
        groups::cycle_tab(&self.ids(), self.active.as_ref(), step)
    }

    /// 第 `n` 个（从 1 数）。
    pub fn nth(&self, n: usize) -> Option<String> {
        groups::nth_tab(&self.ids(), n)
    }

    /// 把 `dragged` 拖到 `target` 的左 / 右边。
    pub fn move_to(&mut self, dragged: &str, target: &str, side: Side) {
        let order = groups::move_tab(&self.ids(), &dragged.to_string(), &target.to_string(), side);
        self.entries.sort_by_key(|entry| order.iter().position(|id| id == entry.tab.id()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        id: String,
        connection: String,
        local: bool,
        number: usize,
    }

    impl Tab for Fake {
        fn id(&self) -> &str {
            &self.id
        }
        fn connection_id(&self) -> &str {
            &self.connection
        }
        fn local(&self) -> bool {
            self.local
        }
        fn number(&self) -> usize {
            self.number
        }
    }

    /// 同工作区的开法：编号、放进标签栏、切过去。返回标签 id。
    fn open(tabs: &mut Tabs<Fake>, connection: Option<&str>) -> String {
        let id = tabs.next_id(if connection.is_some() { "ssh" } else { "local" });
        let number = connection.map_or_else(|| tabs.next_local_number(), |connection| tabs.next_number(connection));
        tabs.insert(Fake { id: id.clone(), connection: connection.unwrap_or(&id).to_string(), local: connection.is_none(), number });
        tabs.set_active(&id);
        id
    }

    fn numbers(tabs: &Tabs<Fake>) -> Vec<(&str, usize)> {
        tabs.iter().map(|tab| (if tab.local { "local" } else { tab.connection.as_str() }, tab.number)).collect()
    }

    /// 再连一次开着的服务器：新标签紧跟着它原来的，编号各数各的；关掉的编号空出来，标签 id 不重复用。
    #[test]
    fn a_second_tab_of_a_connection_sits_next_to_the_first() {
        let mut tabs = Tabs::new();
        for connection in [Some("web"), None, Some("db"), Some("web"), None] {
            open(&mut tabs, connection);
        }
        assert_eq!(numbers(&tabs), [("web", 1), ("web", 2), ("local", 1), ("db", 1), ("local", 2)]);
        tabs.close("ssh:1");
        let reopened = open(&mut tabs, Some("web"));
        assert_eq!(reopened, "ssh:6");
        assert_eq!(numbers(&tabs), [("web", 2), ("web", 1), ("local", 1), ("db", 1), ("local", 2)]);
    }

    /// 关当前标签：切到右边补上来的，没有就左边；关别的标签时当前的不动。
    #[test]
    fn closing_the_active_tab_says_where_to_go() {
        let mut tabs = Tabs::new();
        for connection in ["a", "b", "c"] {
            open(&mut tabs, Some(connection));
        }
        tabs.set_active("ssh:2");
        let other = tabs.close("ssh:1").unwrap();
        assert!(!other.was_active);
        assert_eq!((other.next, tabs.active_id()), (None, Some("ssh:2")));
        assert_eq!(tabs.close("ssh:2").unwrap().next.as_deref(), Some("ssh:3"), "右边的补上来");
        tabs.set_active("ssh:3");
        let last = tabs.close("ssh:3").unwrap();
        assert!(last.was_active && last.next.is_none(), "一个都不剩");
        assert!(tabs.close("ssh:3").is_none(), "已经关了的");
    }

    /// 文件接到同一个连接最近看过的那个标签上。
    #[test]
    fn recent_lists_the_last_viewed_tab_of_a_connection_first() {
        let mut tabs = Tabs::new();
        for connection in ["web", "web", "db", "web"] {
            open(&mut tabs, Some(connection));
        }
        tabs.set_active("ssh:1");
        tabs.set_active("ssh:3");
        let recent: Vec<&str> = tabs.recent("web").into_iter().map(Tab::id).collect();
        assert_eq!(recent, ["ssh:1", "ssh:4", "ssh:2"]);
    }

    /// 只有最后一个标签也关掉的连接，编辑器里的文件才跟着关（要先问保存）。
    #[test]
    fn only_connections_without_tabs_left_count_as_closed() {
        let mut tabs = Tabs::new();
        for connection in ["web", "web", "db"] {
            open(&mut tabs, Some(connection));
        }
        assert_eq!(tabs.connections_closed_by(&tabs.others("ssh:1")), ["db"]);
        assert_eq!(tabs.connections_closed_by(&["ssh:1".into(), "ssh:2".into()]), ["web"]);
    }

    /// 拖动重排之后，⌘⇧] 和 ⌘ 数字按新的顺序走，当前标签不变。
    #[test]
    fn switching_follows_the_dragged_order() {
        let mut tabs = Tabs::new();
        for connection in ["a", "b", "c"] {
            open(&mut tabs, Some(connection));
        }
        tabs.move_to("ssh:3", "ssh:1", Side::Before);
        assert!(tabs.is_active("ssh:3"));
        assert_eq!(tabs.nth(1).as_deref(), Some("ssh:3"));
        assert_eq!(tabs.cycle(1).as_deref(), Some("ssh:1"));
        assert_eq!(tabs.cycle(-1).as_deref(), Some("ssh:2"), "两头绕回");
    }
}

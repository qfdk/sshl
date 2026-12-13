//! 本机扫过的分区，每个目录一条：名字、上级、直接放在里面的文件一共多大（整个数据卷几十万个目录，几十 MB）。
//! 界面要的树（[`DiskTree`]，一次 4 层）从这里现取：往深处点不用再扫。
//!
//! 重扫（[`DiskIndex::refresh`]）只重新列改过的目录，哪些改过问 macOS 的改动记录（`fsevents`）。改动记录漏掉的是
//! 一直开着在写的文件（关掉之前不进记录），补了两道：上次扫到的大文件再看一眼大小；整个卷实际涨的比索引里涨的多出 1 GB 以上，
//! 说明有没看到的增长，整个重扫。
//! 还有一处只重列算不准：给早就在的文件新加一个名字（硬链接，pnpm 装包就是从它的仓库硬链接过来），原来那个名字所在的目录
//! 没有改动记录，那里还按普通文件算着，新名字又按硬链接算一遍。这样可能多算的累计超过 64 MB 也整个重扫。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use crate::disk_scan::{self, Created, Found, Lister, ScanProgress, Task, Walk};
use crate::disk_usage::{normalize, DiskTree};
use crate::error::{AppError, AppResult};

/// 没有（子目录、兄弟、上级）。
const NONE: u32 = u32::MAX;
/// 节点标记：这个目录没了（重扫时删掉、换掉的），留在数组里不再用。
const DEAD: u8 = 1;
/// 节点标记：读不了。
const UNREADABLE: u8 = 2;
/// 多大的文件算大文件：重扫时没有改动记录也再看一眼大小（虚拟机磁盘、Docker 的磁盘文件一直开着在写）。
const BIG_FILE: u64 = 64 << 20;
/// 卷的用量比索引多涨这么多，就是有没进改动记录的增长，整个重扫。
const UNSEEN_GROWTH: u64 = 1 << 30;
/// 离上次扫描的改动记录超过这么多条就整个重扫：回放本身也慢（实测一百万条 3.3 秒），改动多了重列也省不了多少。
#[cfg(target_os = "macos")]
const MAX_REPLAY: u64 = 1_000_000;
/// 回放改动记录最多等多久（一百万条实测 3.3 秒）。
#[cfg(target_os = "macos")]
const SYNC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// 硬链接可能多算的累计到这么多就整个重扫（见模块说明）。
const DOUBLED_LIMIT: u64 = 64 << 20;

/// 一个目录。整个卷几十万个，所以挤得紧：名字放在共用的一块里，子目录用链表串着。
#[derive(Debug, Clone)]
struct Node {
    /// 直接放在里面的文件（链接数为 1 的）一共多少字节。
    files: u64,
    parent: u32,
    first_child: u32,
    next_sibling: u32,
    /// 名字在 `names` 里从哪开始。
    name: u32,
    /// inode 的低 32 位：重列时同名的目录还是不是原来那个（删了又建一个同名的就不是）。
    ino: u32,
    /// 目录自己占的块（512 字节一块）。
    blocks: u32,
    /// 状态改变时间（`disk_scan::fold_time`）：重列上级时它变了（权限、属主改了），这个目录也重列，看还读不读得了。
    ctime: u32,
    name_len: u16,
    flags: u8,
}

impl Node {
    fn new(parent: u32, name: (u32, u16), ino: u64, bytes: u64, ctime: u32) -> Node {
        Node {
            files: 0,
            parent,
            first_child: NONE,
            next_sibling: NONE,
            name: name.0,
            ino: ino as u32,
            blocks: (bytes / 512) as u32,
            ctime,
            name_len: name.1,
            flags: 0,
        }
    }
}

/// 合进来之后还要做的。
#[derive(Default)]
struct Absorbed {
    /// 新出现的硬链接文件 → 字节（重扫时用：它别的名字可能按普通文件算过，见模块说明）。
    fresh_links: HashMap<(u64, u64), u64>,
    /// 名字和 inode 都没变、状态变了的原有子目录（chmod、chown 只给上级记一条改动）：要重列。
    touched: Vec<u32>,
}

/// 链接数大于 1 的文件：同一个文件只算一次，算在路径排第一的那个目录名下（两次扫描都一样）。
#[derive(Default)]
struct Linked {
    bytes: u64,
    /// 它一共有几个名字（最近一次看到的）。
    nlink: u64,
    /// 放着它的目录，一个名字一项。
    dirs: Vec<u32>,
}

/// 一个大文件（链接数为 1）。
struct BigFile {
    node: u32,
    name: (u32, u16),
    bytes: u64,
}

/// 重扫要的改动记录从哪接着看（`fsevents`）。
#[cfg(target_os = "macos")]
#[derive(Debug, Clone)]
struct History {
    /// 这个卷的改动记录的编号：变了（记录清掉重来过）就接不上了。
    volume: String,
    /// 这一条之后的改动还没看过。
    since: u64,
    /// 索引的根在卷上的路径（改动记录里的写法）。
    rel_root: Vec<u8>,
    /// 根就是整个卷：能拿卷的用量核对。
    whole_volume: bool,
    /// 上一次完整扫描完时卷用了多少、索引里一共多少：之后两边各涨多少要对得上（见 [`unseen_growth`]）。
    used_then: u64,
    total_then: u64,
    /// 重扫时新出现、有名字不在列过的目录里的硬链接文件 → 字节：那个名字可能按普通文件算过，多算了（见模块说明）。
    /// 它的名字都看齐了（那个目录也重列了）就划掉。
    suspects: HashMap<(u64, u64), u64>,
}

/// 重扫没成。
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Refresh {
    /// 只重列改过的不行（没有改动记录、接不上、卷的用量对不上……），要整个重扫。
    Full,
    Cancelled,
}

pub(crate) struct DiskIndex {
    root: String,
    device: u64,
    big_file: u64,
    /// 硬链接可能多算的累计到多少就整个重扫（测试里调小）。
    doubled_limit: u64,
    list: Lister,
    /// 0 号是根。
    nodes: Vec<Node>,
    names: Vec<u8>,
    /// 每个目录连同下面的一共多少字节（[`Self::compute_totals`] 算）。
    totals: Vec<u64>,
    /// 链接数大于 1 的文件：(设备, inode) → 它的大小和放着它的目录。
    links: HashMap<(u64, u64), Linked>,
    big: Vec<BigFile>,
    #[cfg(target_os = "macos")]
    history: Option<History>,
}

impl DiskIndex {
    /// 完整扫一遍 `root`（阻塞，放在后台线程里调）。中途叫停返回 `Cancelled`。
    pub(crate) fn scan(root: &str, progress: &ScanProgress) -> AppResult<DiskIndex> {
        Self::build(root, progress, disk_scan::list, BIG_FILE)
    }

    fn build(root: &str, progress: &ScanProgress, list: Lister, big_file: u64) -> AppResult<DiskIndex> {
        let root = normalize(root);
        let meta = std::fs::symlink_metadata(&root)?;
        // 改动记录从扫描开始前算起：扫描途中改的，下次重扫时重新列
        #[cfg(target_os = "macos")]
        let history = History::start(&root, meta.dev());
        let mut index = DiskIndex {
            device: meta.dev(),
            big_file,
            doubled_limit: DOUBLED_LIMIT,
            list,
            nodes: vec![Node::new(NONE, (0, 0), meta.ino(), meta.blocks() * 512, disk_scan::fold_time(meta.ctime(), meta.ctime_nsec()))],
            names: Vec::new(),
            totals: Vec::new(),
            links: HashMap::new(),
            big: Vec::new(),
            #[cfg(target_os = "macos")]
            history: None,
            root,
        };
        let task = Task { path: PathBuf::from(&index.root), node: 0, known: None };
        let found = disk_scan::walk(vec![task], 1, &index.how(progress));
        if progress.stopped() {
            return Err(AppError::Cancelled);
        }
        if found.iter().any(|f| f.gone.contains(&0)) {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound).into());
        }
        index.absorb(found, &[], &HashSet::new());
        index.compute_totals();
        #[cfg(target_os = "macos")]
        {
            // 卷的用量在扫完时量：扫描途中下载的、写进还没扫到的目录里的，两边都算进去了
            let used = history.as_ref().filter(|history| history.whole_volume).map(|_| crate::fsevents::volume_used(&index.root));
            index.history = match (history, used) {
                (Some(_), Some(None)) | (None, _) => None,
                (Some(history), used) => Some(History { used_then: used.flatten().unwrap_or(0), total_then: index.totals[0], ..history }),
            };
        }
        Ok(index)
    }

    fn how<'a>(&self, progress: &'a ScanProgress) -> Walk<'a> {
        Walk { device: self.device, big_file: self.big_file, progress, list: self.list }
    }

    /// 只重新列改过的目录（见模块说明）。改动太多、记录接不上、卷的用量对不上时返回 `Full`：调用的人整个重扫。
    #[cfg(target_os = "macos")]
    pub(crate) fn refresh(&mut self, progress: &ScanProgress) -> Result<(), Refresh> {
        use crate::fsevents;
        let Some(history) = self.history.clone() else { return Err(Refresh::Full) };
        if fsevents::volume_id(self.device).as_deref() != Some(history.volume.as_str())
            || fsevents::current_id().saturating_sub(history.since) > MAX_REPLAY
        {
            return Err(Refresh::Full);
        }
        let used = match history.whole_volume {
            true => Some(fsevents::volume_used(&self.root).ok_or(Refresh::Full)?),
            false => None,
        };
        let changes = fsevents::changes_since(self.device, history.since, SYNC_TIMEOUT).map_err(|_| Refresh::Full)?;
        if changes.everything {
            return Err(Refresh::Full);
        }
        // 系统只说「这下面都要重看」的整个重走；别的只重列那一层（新出现的子目录照样整个走）。
        // 记录里的目录索引里还没有（新建的）：重列它最近的、索引里有的上级，新目录就是在那儿冒出来的
        let mut rewalk = BTreeSet::new();
        let mut relist = BTreeSet::new();
        for path in &changes.subtrees {
            match self.locate(&history.rel_root, path) {
                Some((node, true)) => rewalk.insert(node),
                Some((node, false)) => relist.insert(node),
                None => false,
            };
        }
        // 读不了的每次都再试（在系统设置里允许访问「文稿」这类文件夹不会留下改动记录）
        rewalk.extend((1..self.nodes.len() as u32).filter(|&node| self.alive(node) && self.nodes[node as usize].flags & UNREADABLE != 0));
        if rewalk.contains(&0) {
            return Err(Refresh::Full);
        }
        // 在另一个要整个重走的下面的，跟着那个走就是
        let nested: Vec<u32> = rewalk.iter().copied().filter(|&node| self.inside(self.nodes[node as usize].parent, &rewalk)).collect();
        for node in nested {
            rewalk.remove(&node);
        }
        for path in &changes.dirs {
            if let Some((node, _)) = self.locate(&history.rel_root, path) {
                relist.insert(node);
            }
        }
        relist.retain(|&node| !self.inside(node, &rewalk));
        let mut tasks: Vec<Task> = rewalk
            .iter()
            .map(|&node| Task { path: self.path_buf(node), node, known: None })
            .chain(relist.iter().map(|&node| Task { path: self.path_buf(node), node, known: Some(self.known_children(node)) }))
            .collect();
        let mut rewalk: Vec<u32> = rewalk.into_iter().collect();
        let mut this_round: HashSet<u32> = rewalk.iter().chain(&relist).copied().collect();
        let mut affected = this_round.clone();
        let mut suspects = history.suspects;
        // 一轮轮列：重列出来状态变了的子目录下一轮再列
        loop {
            // 要列的目录自己的状态改变时间（列它的上级时才会更新）：在列之前记，列的途中又改了权限的，下次照样对不上
            for task in &tasks {
                if let Ok(meta) = std::fs::symlink_metadata(&task.path) {
                    self.nodes[task.node as usize].ctime = disk_scan::fold_time(meta.ctime(), meta.ctime_nsec());
                }
            }
            let found = disk_scan::walk(tasks, self.nodes.len() as u32, &self.how(progress));
            if progress.stopped() {
                // 前几轮已经合进来了：总数跟上，往深处点照样能用（改动记录没往前挪，下次重扫再列一遍；
                // 那时这几轮新记的硬链接已经不算新的了，所以可能多算的先记下）
                if affected.len() > this_round.len() {
                    self.compute_totals();
                    if let Some(history) = self.history.as_mut() {
                        history.suspects = suspects;
                    }
                }
                return Err(Refresh::Cancelled);
            }
            if found.iter().any(|f| f.gone.contains(&0)) {
                return Err(Refresh::Full);
            }
            let absorbed = self.absorb(found, &rewalk, &this_round);
            suspects.extend(absorbed.fresh_links);
            rewalk.clear();
            let touched: Vec<u32> = absorbed.touched.into_iter().filter(|&node| self.alive(node) && affected.insert(node)).collect();
            if touched.is_empty() {
                break;
            }
            this_round = touched.iter().copied().collect();
            tasks = touched.into_iter().map(|node| Task { path: self.path_buf(node), node, known: Some(self.known_children(node)) }).collect();
        }
        self.restat_big(&affected);
        self.compute_totals();
        suspects.retain(|key, _| self.links.get(key).is_some_and(|link| (link.dirs.len() as u64) < link.nlink));
        let doubled: u64 = suspects.values().sum();
        let unseen = used.map(|used| unseen_growth(history.used_then, history.total_then, used, self.totals[0].saturating_sub(doubled)));
        if doubled > self.doubled_limit || unseen.is_some_and(|unseen| unseen > UNSEEN_GROWTH) {
            self.history = None;
            return Err(Refresh::Full);
        }
        if let Some(history) = self.history.as_mut() {
            history.since = changes.until;
            history.suspects = suspects;
        }
        Ok(())
    }

    #[cfg(not(target_os = "macos"))]
    pub(crate) fn refresh(&mut self, _progress: &ScanProgress) -> Result<(), Refresh> {
        Err(Refresh::Full)
    }

    /// 把扫描线程记下的合进来。`rewalk`：整个重走的目录，原来下面的全部作废；`affected`：重列、重走的目录，
    /// 它们原来记下的硬链接文件、大文件先放掉，按这次列到的重记。
    fn absorb(&mut self, found: Vec<Found>, rewalk: &[u32], affected: &HashSet<u32>) -> Absorbed {
        let mut dead = HashSet::new();
        let mut touched = Vec::new();
        for &node in rewalk {
            let children: Vec<u32> = self.children(node).collect();
            for child in children {
                self.kill(child, &mut dead);
            }
        }
        // 新目录按节点号接上：上级总比下级先排到号
        let mut created: Vec<(&Found, &Created)> = found.iter().flat_map(|f| f.created.iter().map(move |c| (f, c))).collect();
        created.sort_unstable_by_key(|(_, c)| c.node);
        if let Some((_, last)) = created.last() {
            let len = (last.node as usize + 1).max(self.nodes.len());
            self.nodes.resize(len, Node { flags: DEAD, ..Node::new(NONE, (0, 0), 0, 0, 0) });
        }
        for (f, c) in created {
            let name = self.keep_name(f.name(c.name));
            let mut node = Node::new(c.parent, name, c.ino, c.bytes, c.ctime);
            if self.alive(c.parent) {
                node.next_sibling = self.nodes[c.parent as usize].first_child;
                self.nodes[c.parent as usize].first_child = c.node;
            } else {
                node.flags = DEAD;
                dead.insert(c.node);
            }
            self.nodes[c.node as usize] = node;
        }
        // 不见了的、要列时已经没了的连同下面（包括刚接上的）作废；变得读不了的，下面原来记着的不算了（同 du：读不了就走不下去）
        for f in &found {
            for &node in f.vanished.iter().chain(&f.gone).filter(|&&node| node != 0) {
                self.kill(node, &mut dead);
            }
            for &node in &f.unreadable {
                let children: Vec<u32> = self.children(node).collect();
                for child in children {
                    self.kill(child, &mut dead);
                }
            }
        }
        for f in &found {
            for &(node, files) in &f.listed {
                if self.alive(node) {
                    let node = &mut self.nodes[node as usize];
                    node.files = files;
                    node.flags &= !UNREADABLE;
                }
            }
            for &node in &f.unreadable {
                if self.alive(node) {
                    let node = &mut self.nodes[node as usize];
                    node.files = 0;
                    node.flags |= UNREADABLE;
                }
            }
            for &(node, bytes, ctime) in &f.kept {
                if self.alive(node) {
                    let node_at = &mut self.nodes[node as usize];
                    node_at.blocks = (bytes / 512) as u32;
                    if node_at.ctime != ctime {
                        node_at.ctime = ctime;
                        if !affected.contains(&node) {
                            touched.push(node);
                        }
                    }
                }
            }
        }
        let released = |owner: &u32| affected.contains(owner) || dead.contains(owner);
        for link in self.links.values_mut() {
            link.dirs.retain(|dir| !released(dir));
        }
        self.big.retain(|file| !released(&file.node));
        let mut fresh = HashMap::new();
        for f in &found {
            for link in &f.links {
                if !self.alive(link.owner) {
                    continue;
                }
                let entry = self.links.entry((link.dev, link.ino)).or_insert_with(|| {
                    fresh.insert((link.dev, link.ino), link.bytes);
                    Linked::default()
                });
                (entry.bytes, entry.nlink) = (link.bytes, link.nlink);
                entry.dirs.push(link.owner);
            }
            for file in &f.big {
                if self.alive(file.node) {
                    let name = self.keep_name(f.name(file.name));
                    self.big.push(BigFile { node: file.node, name, bytes: file.bytes });
                }
            }
        }
        self.links.retain(|_, link| !link.dirs.is_empty());
        self.prune(&dead);
        Absorbed { fresh_links: fresh, touched }
    }

    /// `node` 连同下面的都作废。
    fn kill(&mut self, node: u32, dead: &mut HashSet<u32>) {
        let mut stack = vec![node];
        while let Some(at) = stack.pop() {
            if !self.alive(at) {
                continue;
            }
            stack.extend(self.children(at));
            self.nodes[at as usize].flags |= DEAD;
            dead.insert(at);
        }
    }

    /// 作废的从上级的子目录链表里摘掉。
    fn prune(&mut self, dead: &HashSet<u32>) {
        let parents: HashSet<u32> = dead.iter().map(|&node| self.nodes[node as usize].parent).filter(|&parent| self.alive(parent)).collect();
        for parent in parents {
            let kept: Vec<u32> = self.children(parent).collect();
            self.nodes[parent as usize].first_child = kept.first().copied().unwrap_or(NONE);
            for (at, &child) in kept.iter().enumerate() {
                self.nodes[child as usize].next_sibling = kept.get(at + 1).copied().unwrap_or(NONE);
            }
        }
    }

    /// 上次扫到的大文件（所在目录这次没重列的）再看一眼大小：一直开着在写的文件不进改动记录。
    /// 有了别的名字的（硬链接）这里不再按普通文件算，改记成硬链接的一个名字。
    fn restat_big(&mut self, affected: &HashSet<u32>) {
        let mut linked = Vec::new();
        let mut big = std::mem::take(&mut self.big);
        big.retain_mut(|file| {
            if affected.contains(&file.node) || !self.alive(file.node) {
                return true;
            }
            let path = self.path_buf(file.node).join(OsStr::from_bytes(self.name_at(file.name)));
            let now = match std::fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() && meta.nlink() == 1 => meta.blocks() * 512,
                Ok(meta) => {
                    if meta.is_file() {
                        linked.push((file.node, meta));
                    }
                    0
                }
                Err(_) => 0,
            };
            let node = &mut self.nodes[file.node as usize];
            node.files = node.files.saturating_sub(file.bytes) + now;
            file.bytes = now;
            now > 0
        });
        self.big = big;
        for (node, meta) in linked {
            let entry = self.links.entry((meta.dev(), meta.ino())).or_default();
            (entry.bytes, entry.nlink) = (meta.blocks() * 512, meta.nlink());
            entry.dirs.push(node);
        }
    }

    /// 每个目录连同下面的一共多大：先序排一遍，倒着把每个加到上级上。
    fn compute_totals(&mut self) {
        let mut extra = vec![0u64; self.nodes.len()];
        for link in self.links.values() {
            let owner = link.dirs.iter().copied().min_by(|&a, &b| self.names_up(a).cmp(&self.names_up(b)));
            if let Some(slot) = owner.and_then(|owner| extra.get_mut(owner as usize)) {
                *slot += link.bytes;
            }
        }
        let mut order = Vec::with_capacity(self.nodes.len());
        let mut stack = vec![0u32];
        while let Some(node) = stack.pop() {
            order.push(node);
            stack.extend(self.children(node));
        }
        self.totals = vec![0; self.nodes.len()];
        for &node in order.iter().rev() {
            let at = node as usize;
            let total = self.totals[at] + u64::from(self.nodes[at].blocks) * 512 + self.nodes[at].files + extra[at];
            self.totals[at] = total;
            if node != 0 {
                self.totals[self.nodes[at].parent as usize] += total;
            }
        }
    }

    /// `path`（根或根下面的目录）往下 `depth` 层的树，第 `depth` 层的记成边上的（同 `du -d`）。不在索引里是 None。
    pub(crate) fn tree(&self, path: &str, depth: usize) -> Option<DiskTree> {
        let path = normalize(path);
        let top = self.find(&path)?;
        let mut sizes = HashMap::new();
        let mut children = HashMap::new();
        let mut frontier = HashSet::new();
        let mut unreadable = Vec::new();
        let mut stack = vec![(top, path.clone(), 0usize)];
        while let Some((node, at, level)) = stack.pop() {
            sizes.insert(at.clone(), self.totals[node as usize]);
            if self.nodes[node as usize].flags & UNREADABLE != 0 {
                unreadable.push(at.clone());
            }
            if level >= depth && node != top {
                // 更深的不列，里面读不了的照样算上（同 du）
                self.unreadable_below(node, &mut unreadable);
                frontier.insert(at);
                continue;
            }
            let kids: Vec<String> = self
                .children(node)
                .map(|child| {
                    let child_path = join(&at, self.name(child));
                    stack.push((child, child_path.clone(), level + 1));
                    child_path
                })
                .collect();
            if !kids.is_empty() {
                children.insert(at, kids);
            }
        }
        Some(DiskTree::assemble(path, sizes, children, frontier, unreadable))
    }

    fn unreadable_below(&self, node: u32, out: &mut Vec<String>) {
        let mut stack: Vec<u32> = self.children(node).collect();
        while let Some(at) = stack.pop() {
            if self.nodes[at as usize].flags & UNREADABLE != 0 {
                out.push(self.path_of(at));
            }
            stack.extend(self.children(at));
        }
    }

    pub(crate) fn root(&self) -> &str {
        &self.root
    }

    fn alive(&self, node: u32) -> bool {
        self.nodes.get(node as usize).is_some_and(|node| node.flags & DEAD == 0)
    }

    fn children(&self, node: u32) -> impl Iterator<Item = u32> + '_ {
        let mut at = self.nodes[node as usize].first_child;
        std::iter::from_fn(move || {
            while at != NONE {
                let current = at;
                at = self.nodes[current as usize].next_sibling;
                if self.nodes[current as usize].flags & DEAD == 0 {
                    return Some(current);
                }
            }
            None
        })
    }

    fn keep_name(&mut self, name: &[u8]) -> (u32, u16) {
        let at = self.names.len() as u32;
        self.names.extend_from_slice(name);
        (at, name.len() as u16)
    }

    fn name_at(&self, (at, len): (u32, u16)) -> &[u8] {
        &self.names[at as usize..at as usize + len as usize]
    }

    fn name(&self, node: u32) -> &[u8] {
        let node = &self.nodes[node as usize];
        self.name_at((node.name, node.name_len))
    }

    fn child_named(&self, node: u32, name: &[u8]) -> Option<u32> {
        self.children(node).find(|&child| self.name(child) == name)
    }

    /// 从 `node` 一路往上到根的名字（不含根）。
    fn names_up(&self, node: u32) -> Vec<&[u8]> {
        let mut names = Vec::new();
        let mut at = node;
        while at != 0 {
            names.push(self.name(at));
            at = self.nodes[at as usize].parent;
        }
        names.reverse();
        names
    }

    fn path_buf(&self, node: u32) -> PathBuf {
        let mut path = PathBuf::from(&self.root);
        for name in self.names_up(node) {
            path.push(OsStr::from_bytes(name));
        }
        path
    }

    fn path_of(&self, node: u32) -> String {
        self.names_up(node).into_iter().fold(self.root.clone(), |path, name| join(&path, name))
    }

    /// 界面上的路径（根或根下面的）对应的节点。
    fn find(&self, path: &str) -> Option<u32> {
        let rest = if path == self.root {
            ""
        } else if self.root == "/" {
            path.strip_prefix('/')?
        } else {
            path.strip_prefix(self.root.as_str())?.strip_prefix('/')?
        };
        rest.split('/').filter(|part| !part.is_empty()).try_fold(0, |node, part| self.child_named(node, part.as_bytes()))
    }

    /// 改动记录里的一个目录（卷上的路径）：(节点, 是不是正好它)；索引里还没有的给最近的、有的上级；不在根下面是 None。
    #[cfg(target_os = "macos")]
    fn locate(&self, rel_root: &[u8], path: &[u8]) -> Option<(u32, bool)> {
        let rest = if rel_root.is_empty() {
            path
        } else if path == rel_root {
            &[][..]
        } else {
            path.strip_prefix(rel_root)?.strip_prefix(b"/")?
        };
        let mut node = 0;
        for part in rest.split(|&byte| byte == b'/').filter(|part| !part.is_empty()) {
            match self.child_named(node, part) {
                Some(child) => node = child,
                None => return Some((node, false)),
            }
        }
        Some((node, true))
    }

    /// `node` 是 `set` 里的某个，或在某个的下面。
    #[cfg(target_os = "macos")]
    fn inside(&self, node: u32, set: &BTreeSet<u32>) -> bool {
        let mut at = node;
        loop {
            if set.contains(&at) {
                return true;
            }
            if at == 0 {
                return false;
            }
            at = self.nodes[at as usize].parent;
        }
    }

    /// 重列 `node` 时用：它现有的子目录，名字 → (节点, inode 的低 32 位)。
    #[cfg(target_os = "macos")]
    fn known_children(&self, node: u32) -> HashMap<OsString, (u32, u32)> {
        self.children(node).map(|child| (OsStr::from_bytes(self.name(child)).to_os_string(), (child, self.nodes[child as usize].ino))).collect()
    }
}

#[cfg(target_os = "macos")]
impl History {
    /// 完整扫描开始前记下从哪一条改动记录接着看。临时目录不在这个卷上（等不了探测目录）、卷上没有改动记录时是 None：
    /// 以后的重扫都整个扫。
    fn start(root: &str, device: u64) -> Option<History> {
        use crate::fsevents;
        if std::fs::metadata(std::env::temp_dir()).ok()?.dev() != device {
            return None;
        }
        let volume = fsevents::volume_id(device)?;
        let rel_root = fsevents::device_relative(root)?;
        let since = fsevents::current_id();
        Some(History { volume, since, whole_volume: rel_root.is_empty(), rel_root, used_then: 0, total_then: 0, suspects: HashMap::new() })
    }
}

/// 卷的用量比索引多涨了多少：没进改动记录的增长（一直开着在写的文件）。卷缩了、索引涨得更多（APFS 的克隆不占新空间）都算 0。
/// 本地快照留着删掉的文件时，删了东西卷不缩、索引缩了，也会算进来：只是多一次整个重扫。
fn unseen_growth(used_then: u64, total_then: u64, used_now: u64, total_now: u64) -> u64 {
    let volume = i128::from(used_now) - i128::from(used_then);
    let index = i128::from(total_now) - i128::from(total_then);
    u64::try_from((volume - index).max(0)).unwrap_or(u64::MAX)
}

/// 是一个分区的根。macOS 上按系统报的挂载点认：系统卷和数据卷 stat 出来是同一个设备号（APFS 的卷组），比不出来。
#[cfg(target_os = "macos")]
fn is_mount_point(path: &str) -> bool {
    crate::fsevents::mount_point(path).as_deref() == Some(path)
}

#[cfg(not(target_os = "macos"))]
fn is_mount_point(path: &str) -> bool {
    let Some(parent) = std::path::Path::new(path).parent() else { return true };
    match (std::fs::symlink_metadata(path), std::fs::symlink_metadata(parent)) {
        (Ok(this), Ok(above)) => this.dev() != above.dev(),
        _ => false,
    }
}

fn join(path: &str, name: &[u8]) -> String {
    let name = String::from_utf8_lossy(name);
    if path == "/" {
        format!("/{name}")
    } else {
        format!("{path}/{name}")
    }
}

/// 本机扫过的分区的索引。只留最近扫的那一个：整个数据卷的要几十 MB。
#[derive(Default, Clone)]
pub struct LocalDisks(Arc<Mutex<Option<DiskIndex>>>);

impl LocalDisks {
    /// 扫 `root`，给出往下 `depth` 层的树（阻塞，放在后台线程里调）。
    /// 正是索引的根（重新扫描）：只重列改过的，不行再整个扫；在索引的根下面（往深处点）：直接从索引里取；别的整个扫。
    pub(crate) fn scan(&self, root: &str, depth: usize, progress: &ScanProgress) -> AppResult<DiskTree> {
        let root = normalize(root);
        let mut held = self.0.lock().unwrap_or_else(|e| e.into_inner());
        // 等锁的工夫（上一次扫描还没完）叫停了
        if progress.stopped() {
            return Err(AppError::Cancelled);
        }
        if let Some(index) = held.as_mut() {
            if index.root() == root {
                match index.refresh(progress) {
                    Ok(()) => return index.tree(&root, depth).ok_or(AppError::Cancelled),
                    Err(Refresh::Cancelled) => return Err(AppError::Cancelled),
                    Err(Refresh::Full) => {}
                }
            } else if let Some(tree) = index.tree(&root, depth) {
                return Ok(tree);
            } else if !is_mount_point(&root) {
                // 别的分区里往深处点（扫过那个分区之后又扫了这个）：只扫这个目录，手上的索引留着
                let index = DiskIndex::scan(&root, progress)?;
                return index.tree(&root, depth).ok_or(AppError::Cancelled);
            }
        }
        // 先放掉旧的再扫：两份同时在内存里就是上百 MB
        *held = None;
        let index = DiskIndex::scan(&root, progress)?;
        let tree = index.tree(&root, depth).ok_or(AppError::Cancelled)?;
        *held = Some(index);
        Ok(tree)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk_usage::parse_du;
    use std::sync::atomic::Ordering;

    fn temp_dir(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("sshl-{tag}-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&root).unwrap();
        root.canonicalize().unwrap()
    }

    fn write(path: &std::path::Path, len: usize) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, vec![7u8; len]).unwrap();
    }

    /// 等前面的改动都进了改动记录（探测目录到了）：之后建的索引不会把它们当成新的改动（记录比改动晚几十毫秒）。
    #[cfg(target_os = "macos")]
    fn settle(root: &std::path::Path) {
        let device = std::fs::metadata(root).unwrap().dev();
        crate::fsevents::changes_since(device, crate::fsevents::current_id(), std::time::Duration::from_secs(10)).unwrap();
    }

    fn scan_tree(path: &str, depth: usize) -> AppResult<DiskTree> {
        Ok(DiskIndex::scan(path, &ScanProgress::default())?.tree(path, depth).unwrap())
    }

    /// 两棵树逐个目录比：大小、谁在边上、这一层的文件、子目录（顺序也要一样）。
    fn assert_same(got: &DiskTree, want: &DiskTree, top: &str) -> usize {
        let mut stack = vec![top.to_string()];
        let mut seen = 0;
        while let Some(dir) = stack.pop() {
            seen += 1;
            assert_eq!(got.size(&dir), want.size(&dir), "{dir}");
            assert_eq!(got.needs_scan(&dir), want.needs_scan(&dir), "{dir}");
            assert_eq!(got.files_size(&dir), want.files_size(&dir), "{dir}");
            let (mine, theirs) = (got.entries(&dir), want.entries(&dir));
            assert_eq!(mine, theirs, "{dir} 下面的目录");
            stack.extend(theirs.into_iter().map(|entry| entry.path));
        }
        assert_eq!(got.unreadable, want.unreadable, "读不了的个数");
        seen
    }

    fn du(path: &str, depth: usize) -> DiskTree {
        let du = std::process::Command::new("du").args(["-xk", "-d", &depth.to_string(), "--", path]).output().unwrap();
        parse_du(&String::from_utf8_lossy(&du.stdout), path, 0, depth)
    }

    /// 和 `du -xk -d 4` 逐个目录比：大小、谁在边上、这一层的文件都一样。树里有比 4 层深的、硬链接、指向大文件的符号链接、空目录。
    /// 往深处点（第 4 层往下）直接从索引里取，也和 du 对那个目录扫出来的一样。
    #[test]
    fn matches_du_exactly() {
        let _volume = crate::disk_scan::volume_lock::writing();
        let root = temp_dir("scan");
        write(&root.join("top.bin"), 70_000);
        write(&root.join("a/one.bin"), 5_000);
        write(&root.join("a/b/c/d/e/f/deep.bin"), 300_000);
        write(&root.join("a/b/c/d/side.bin"), 9_000);
        write(&root.join("big/blob.bin"), 1_000_000);
        // 同一个目录里的硬链接：只算一次（放在不同目录的话，算在谁名下取决于谁先走到，du 自己也不定）
        std::fs::hard_link(root.join("big/blob.bin"), root.join("big/same-blob.bin")).unwrap();
        std::os::unix::fs::symlink(root.join("big/blob.bin"), root.join("a/b/link-to-blob")).unwrap();
        std::fs::create_dir_all(root.join("empty")).unwrap();
        for i in 0..200 {
            write(&root.join(format!("many/{i:03}/f.txt")), 100 + i);
        }
        let path = root.to_string_lossy().into_owned();
        let progress = ScanProgress::default();
        let index = DiskIndex::scan(&path, &progress).unwrap();
        let seen = assert_same(&index.tree(&path, 4).unwrap(), &du(&path, 4), &path);
        assert!(seen > 200, "整棵树都比过了：{seen}");
        assert!(progress.files.load(Ordering::Relaxed) >= 205, "进度数到了文件");
        let deep = format!("{path}/a/b/c/d");
        assert_same(&index.tree(&deep, 4).unwrap(), &du(&deep, 4), &deep);
        assert!(index.tree(&format!("{path}/nope"), 4).is_none());
        assert!(index.tree("/elsewhere", 4).is_none());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn unreadable_folders_are_counted_and_the_rest_still_scanned() {
        let _volume = crate::disk_scan::volume_lock::writing();
        let root = temp_dir("scan-locked");
        write(&root.join("open/f.bin"), 10_000);
        std::fs::create_dir_all(root.join("locked/inner")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o000)).unwrap();
        let tree = scan_tree(&root.to_string_lossy(), 4).unwrap();
        std::fs::set_permissions(root.join("locked"), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(tree.unreadable, 1);
        let names: Vec<String> = tree.entries(&root.to_string_lossy()).into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["open", "locked"]);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 本机补扫边上的目录：它下面读不了的目录以补扫的为准（允许访问之后读得了就不算了），别处的照旧。
    #[test]
    fn a_deeper_rescan_recounts_unreadable_folders_under_it() {
        let _volume = crate::disk_scan::volume_lock::writing();
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir("scan-rescan");
        write(&root.join("a/b/f.bin"), 1_000);
        write(&root.join("a/b/locked/g.bin"), 10);
        write(&root.join("other/locked/g.bin"), 10);
        let mode = |dir: &str, mode: u32| std::fs::set_permissions(root.join(dir), std::fs::Permissions::from_mode(mode)).unwrap();
        mode("a/b/locked", 0o000);
        mode("other/locked", 0o000);
        let path = root.to_string_lossy().into_owned();
        let mut tree = scan_tree(&path, 1).unwrap();
        assert_eq!(tree.unreadable, 2);
        assert!(tree.needs_scan(&format!("{path}/a")));
        mode("a/b/locked", 0o755);
        tree.merge(scan_tree(&format!("{path}/a"), 1).unwrap());
        mode("other/locked", 0o755);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(tree.unreadable, 1, "a 下面的读得了；other/locked 还是读不了");
    }

    /// 锁着的空目录也算读不了（同 du：打不开就不知道里面有没有东西）。
    #[test]
    fn a_locked_empty_folder_is_unreadable_like_du() {
        use std::os::unix::fs::PermissionsExt;
        let _volume = crate::disk_scan::volume_lock::writing();
        let root = temp_dir("scan-empty");
        std::fs::create_dir_all(root.join("a/empty")).unwrap();
        write(&root.join("a/full/f.bin"), 10);
        let mode = |dir: &str, mode: u32| std::fs::set_permissions(root.join(dir), std::fs::Permissions::from_mode(mode)).unwrap();
        mode("a/empty", 0o000);
        mode("a/full", 0o000);
        let path = root.to_string_lossy().into_owned();
        let tree = scan_tree(&path, 4).unwrap();
        let du = std::process::Command::new("du").args(["-xk", &path]).output().unwrap();
        mode("a/empty", 0o755);
        mode("a/full", 0o755);
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(tree.unreadable, 2);
        assert_eq!(String::from_utf8_lossy(&du.stderr).lines().count(), 2, "du 也报两个");
    }

    /// 叫停：扫描线程收手（不会有线程卡在等任务上），返回 Cancelled；开始前就叫停的一个目录都不走。
    #[test]
    fn a_stopped_scan_ends_and_reports_cancelled() {
        let _volume = crate::disk_scan::volume_lock::writing();
        let root = temp_dir("scan-stop");
        for i in 0..300 {
            write(&root.join(format!("d{i:03}/e/f.bin")), 10);
        }
        let path = root.to_string_lossy().into_owned();
        let progress = Arc::new(ScanProgress::default());
        progress.stop();
        assert!(matches!(DiskIndex::scan(&path, &progress), Err(AppError::Cancelled)));
        assert_eq!(progress.files.load(Ordering::Relaxed), 0, "一个文件都没数");

        // 扫到一半叫停：另一个线程在扫描进行中按停止，扫描照样结束（没有线程一直等着）
        let progress = Arc::new(ScanProgress::default());
        let stopper = {
            let progress = progress.clone();
            std::thread::spawn(move || {
                while progress.files.load(Ordering::Relaxed) == 0 {
                    std::thread::yield_now();
                }
                progress.stop();
            })
        };
        let result = DiskIndex::scan(&path, &progress);
        stopper.join().unwrap();
        assert!(matches!(result, Err(AppError::Cancelled)));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 只有卷比索引多涨的才算没看到的增长。
    #[test]
    fn unseen_growth_is_what_the_volume_gained_beyond_the_index() {
        let gb = 1u64 << 30;
        assert_eq!(unseen_growth(100 * gb, 90 * gb, 103 * gb, 91 * gb), 2 * gb, "卷涨 3、索引涨 1：开着写的文件长了 2");
        assert_eq!(unseen_growth(100 * gb, 90 * gb, 101 * gb, 93 * gb), 0, "索引涨得多（克隆）");
        assert_eq!(unseen_growth(100 * gb, 90 * gb, 95 * gb, 85 * gb), 0, "删了 5，两边一样");
        assert_eq!(unseen_growth(100 * gb, 90 * gb, 100 * gb, 85 * gb), 5 * gb, "快照留着删掉的：卷没缩，多一次整个重扫");
    }

    /// 改了一堆东西之后重扫：只重列改过的目录，结果和整个重扫一模一样。改法有：加文件、删目录、新建一串目录、改名、
    /// 删了又建一个同名的、新文件和它的硬链接、给大文件加个硬链接、开着没关一直在写的大文件（改动记录里没有它，靠再看一眼大文件）。
    #[cfg(target_os = "macos")]
    #[test]
    fn a_refresh_relists_only_what_changed_and_matches_a_full_scan() {
        let _volume = crate::disk_scan::volume_lock::watching();
        use std::io::Write;
        let root = temp_dir("refresh");
        for i in 0..300 {
            write(&root.join(format!("quiet/{i:03}/f.bin")), 1_000 + i);
        }
        write(&root.join("grow/a.bin"), 5_000);
        write(&root.join("doomed/x/y.bin"), 50_000);
        write(&root.join("renamed/r.bin"), 7_000);
        write(&root.join("replaced/old.bin"), 9_000);
        write(&root.join("held/log.bin"), 2 << 20);
        write(&root.join("big/movie.bin"), 3 << 20);
        settle(&root);
        let path = root.to_string_lossy().into_owned();
        let mut index = DiskIndex::build(&path, &ScanProgress::default(), disk_scan::list, 1 << 20).unwrap();
        assert!(index.history.is_some(), "临时目录在数据卷上，有改动记录");

        write(&root.join("grow/b.bin"), 6_000);
        std::fs::remove_dir_all(root.join("doomed")).unwrap();
        write(&root.join("fresh/p/q/r.bin"), 11_000);
        std::fs::rename(root.join("renamed"), root.join("renamed-now")).unwrap();
        std::fs::rename(root.join("replaced"), root.join("replaced-old")).unwrap();
        write(&root.join("replaced/new.bin"), 3_000);
        write(&root.join("grow/c.bin"), 40_000);
        std::fs::hard_link(root.join("grow/c.bin"), root.join("fresh/p/c-link.bin")).unwrap();
        std::fs::hard_link(root.join("big/movie.bin"), root.join("grow/movie-link.bin")).unwrap();
        let mut held = std::fs::OpenOptions::new().append(true).open(root.join("held/log.bin")).unwrap();
        held.write_all(&vec![1u8; 3 << 20]).unwrap();
        held.sync_all().unwrap();

        let progress = ScanProgress::default();
        index.refresh(&progress).unwrap();
        let relisted = progress.files.load(Ordering::Relaxed);
        let fresh = DiskIndex::build(&path, &ScanProgress::default(), disk_scan::list, 1 << 20).unwrap();
        for depth in [1, 4] {
            assert_same(&index.tree(&path, depth).unwrap(), &fresh.tree(&path, depth).unwrap(), &path);
        }
        assert!(relisted < 50, "只重列了改过的目录，没走那 300 个安静的：{relisted} 个文件");

        // 关掉那个文件也是一条改动（之后它在不在开着都一样）；再往后什么都没改：一个目录都不用列
        drop(held);
        index.refresh(&ScanProgress::default()).unwrap();
        let progress = ScanProgress::default();
        index.refresh(&progress).unwrap();
        assert_eq!(progress.files.load(Ordering::Relaxed), 0);
        assert_same(&index.tree(&path, 4).unwrap(), &fresh.tree(&path, 4).unwrap(), &path);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 扫描之后目录的权限变了：chmod 只给上级记一条改动，上级重列时看到它状态变了，再重列它。
    /// 读不了了：下面原来记着的不算了；又读得了：下面重新走一遍。两次都和完整扫描一样。
    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_whose_permissions_change_is_relisted() {
        use std::os::unix::fs::PermissionsExt;
        let _volume = crate::disk_scan::volume_lock::watching();
        let root = temp_dir("refresh-chmod");
        write(&root.join("a/locked/inner/f.bin"), 30_000);
        write(&root.join("a/open.bin"), 1_000);
        settle(&root);
        let path = root.to_string_lossy().into_owned();
        let mut index = DiskIndex::build(&path, &ScanProgress::default(), disk_scan::list, 1 << 20).unwrap();
        let mode = |mode: u32| std::fs::set_permissions(root.join("a/locked"), std::fs::Permissions::from_mode(mode)).unwrap();
        mode(0o000);
        index.refresh(&ScanProgress::default()).unwrap();
        let locked = DiskIndex::build(&path, &ScanProgress::default(), disk_scan::list, 1 << 20).unwrap();
        mode(0o755);
        assert_eq!(locked.tree(&path, 4).unwrap().unreadable, 1);
        assert_same(&index.tree(&path, 4).unwrap(), &locked.tree(&path, 4).unwrap(), &path);
        index.refresh(&ScanProgress::default()).unwrap();
        let open = DiskIndex::build(&path, &ScanProgress::default(), disk_scan::list, 1 << 20).unwrap();
        assert_same(&index.tree(&path, 4).unwrap(), &open.tree(&path, 4).unwrap(), &path);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 读不了的目录每次重扫都再试：在系统设置里允许访问「文稿」这类文件夹不留改动记录（这里直接把索引里的一个目录标成读不了）。
    #[cfg(target_os = "macos")]
    #[test]
    fn unreadable_folders_are_tried_again_on_every_refresh() {
        let _volume = crate::disk_scan::volume_lock::watching();
        let root = temp_dir("refresh-retry");
        write(&root.join("docs/deep/f.bin"), 50_000);
        settle(&root);
        let path = root.to_string_lossy().into_owned();
        let mut index = DiskIndex::build(&path, &ScanProgress::default(), disk_scan::list, 1 << 20).unwrap();
        let want = index.tree(&path, 4).unwrap();
        let docs = index.child_named(0, b"docs").unwrap();
        let mut dead = HashSet::new();
        for child in index.children(docs).collect::<Vec<_>>() {
            index.kill(child, &mut dead);
        }
        index.prune(&dead);
        index.nodes[docs as usize].flags |= UNREADABLE;
        index.nodes[docs as usize].files = 0;
        index.compute_totals();
        assert_eq!(index.tree(&path, 4).unwrap().unreadable, 1);
        index.refresh(&ScanProgress::default()).unwrap();
        assert_same(&index.tree(&path, 4).unwrap(), &want, &path);
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 给早就在的文件加一个名字（硬链接）：原来那个名字所在的目录没有改动记录，还按普通文件算着，新名字又算一遍。
    /// 多算的超过上限就整个重扫；没超过的按文件记着，原来那个目录也重列了（名字都看齐了）就划掉。
    #[cfg(target_os = "macos")]
    #[test]
    fn a_new_name_for_an_old_file_is_tracked_until_all_its_names_are_seen() {
        let _volume = crate::disk_scan::volume_lock::watching();
        let root = temp_dir("refresh-link");
        write(&root.join("store/a.bin"), 40_000);
        write(&root.join("store/b.bin"), 80_000);
        std::fs::create_dir_all(root.join("project")).unwrap();
        settle(&root);
        let path = root.to_string_lossy().into_owned();
        let mut index = DiskIndex::build(&path, &ScanProgress::default(), disk_scan::list, 1 << 20).unwrap();
        index.doubled_limit = 100_000;
        let suspects = |index: &DiskIndex| index.history.as_ref().unwrap().suspects.values().sum::<u64>();

        std::fs::hard_link(root.join("store/a.bin"), root.join("project/a.bin")).unwrap();
        index.refresh(&ScanProgress::default()).unwrap();
        assert!(suspects(&index) >= 40_000, "没超过上限：记着");

        // store 也重列了：a 的两个名字都看到了，不再多算
        write(&root.join("store/c.bin"), 10);
        index.refresh(&ScanProgress::default()).unwrap();
        assert_eq!(suspects(&index), 0);
        let fresh = DiskIndex::build(&path, &ScanProgress::default(), disk_scan::list, 1 << 20).unwrap();
        assert_same(&index.tree(&path, 4).unwrap(), &fresh.tree(&path, 4).unwrap(), &path);

        // b 再多算 80 KB：超了
        std::fs::hard_link(root.join("store/b.bin"), root.join("project/b.bin")).unwrap();
        index.doubled_limit = 60_000;
        assert_eq!(index.refresh(&ScanProgress::default()), Err(Refresh::Full));
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// 重扫到一半叫停（第二轮：重列上级时发现它权限变了的子目录）：第一轮新记的硬链接照样记着可能多算，
    /// 下次重扫时它已经不算新出现的了。
    #[cfg(target_os = "macos")]
    #[test]
    fn a_refresh_stopped_midway_still_tracks_new_names_for_old_files() {
        use std::os::unix::fs::PermissionsExt;
        /// 列到 stop-here 时按停止（第二轮才列它）。
        fn stopping(dir: &std::path::Path, progress: &ScanProgress) -> std::io::Result<Vec<disk_scan::Item>> {
            if dir.ends_with("stop-here") {
                progress.stop();
            }
            disk_scan::list(dir, progress)
        }
        let _volume = crate::disk_scan::volume_lock::watching();
        let root = temp_dir("refresh-stop");
        write(&root.join("store/a.bin"), 40_000);
        write(&root.join("project/stop-here/f.bin"), 10);
        settle(&root);
        let path = root.to_string_lossy().into_owned();
        let mut index = DiskIndex::build(&path, &ScanProgress::default(), disk_scan::list, 1 << 20).unwrap();
        std::fs::hard_link(root.join("store/a.bin"), root.join("project/a.bin")).unwrap();
        std::fs::set_permissions(root.join("project/stop-here"), std::fs::Permissions::from_mode(0o700)).unwrap();
        index.list = stopping;
        assert_eq!(index.refresh(&ScanProgress::default()), Err(Refresh::Cancelled));
        index.list = disk_scan::list;
        index.refresh(&ScanProgress::default()).unwrap();
        let suspects: u64 = index.history.as_ref().unwrap().suspects.values().sum();
        std::fs::remove_dir_all(&root).unwrap();
        assert!(suspects >= 40_000, "{suspects}");
    }

    /// 重新扫描同一个目录、只重列不行（这里拿掉改动记录）：整个扫，换上新的索引，之后的重新扫描又只重列改过的。
    #[cfg(target_os = "macos")]
    #[test]
    fn a_full_rescan_of_the_same_root_replaces_the_index() {
        let _volume = crate::disk_scan::volume_lock::watching();
        let root = temp_dir("local-disks-full");
        for i in 0..20 {
            write(&root.join(format!("d{i:02}/f.bin")), 500);
        }
        settle(&root);
        let path = root.to_string_lossy().into_owned();
        let disks = LocalDisks::default();
        disks.scan(&path, 4, &ScanProgress::default()).unwrap();
        disks.0.lock().unwrap().as_mut().unwrap().history = None;
        let full = ScanProgress::default();
        disks.scan(&path, 4, &full).unwrap();
        let again = ScanProgress::default();
        disks.scan(&path, 4, &again).unwrap();
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(full.files.load(Ordering::Relaxed), 20, "接不上：整个扫");
        assert_eq!(again.files.load(Ordering::Relaxed), 0, "换上了新的索引：没改过就一个目录都不列");
    }

    /// 重新扫描同一个分区：只重列改过的；往深处点：直接从索引里取，不扫；别处的目录：只扫它，不换掉索引。
    #[cfg(target_os = "macos")]
    #[test]
    fn local_disks_refresh_the_same_root_and_answer_deeper_folders_from_the_index() {
        let _volume = crate::disk_scan::volume_lock::watching();
        let root = temp_dir("local-disks");
        for i in 0..100 {
            write(&root.join(format!("d{i:03}/e/f/g/h.bin")), 500);
        }
        let other = temp_dir("local-disks-other");
        write(&other.join("o.bin"), 100);
        settle(&root);
        let (path, other_path) = (root.to_string_lossy().into_owned(), other.to_string_lossy().into_owned());
        let disks = LocalDisks::default();
        let first = ScanProgress::default();
        disks.scan(&path, 4, &first).unwrap();
        assert_eq!(first.files.load(Ordering::Relaxed), 100);

        write(&root.join("d000/new.bin"), 700);
        let again = ScanProgress::default();
        let tree = disks.scan(&path, 4, &again).unwrap();
        assert_eq!(again.files.load(Ordering::Relaxed), 1, "只重列了 d000（直接放在里面的只有新加的那个文件）");
        assert_eq!(tree.size(&format!("{path}/d000")), scan_tree(&path, 4).unwrap().size(&format!("{path}/d000")));

        let deeper = ScanProgress::default();
        let deep = format!("{path}/d001/e/f/g");
        assert!(disks.scan(&deep, 4, &deeper).unwrap().size(&deep).is_some());
        assert_eq!(deeper.files.load(Ordering::Relaxed), 0, "往深处点不扫");

        // 不在索引里、又不是分区的根（扫过别的分区之后回来往深处点）：只扫它，手上的索引留着
        let elsewhere = ScanProgress::default();
        disks.scan(&other_path, 4, &elsewhere).unwrap();
        assert_eq!(elsewhere.files.load(Ordering::Relaxed), 1);
        let back = ScanProgress::default();
        disks.scan(&path, 4, &back).unwrap();
        assert_eq!(back.files.load(Ordering::Relaxed), 0, "索引还是原来的：回来只重列改过的（没有）");
        assert!(is_mount_point("/") && is_mount_point("/System/Volumes/Data") && !is_mount_point(&path));
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&other).unwrap();
    }

    /// 这个进程到现在用了多少 CPU 秒：（用户态, 内核态）。
    fn cpu_seconds() -> (f64, f64) {
        // SAFETY: rusage 是纯数据结构，getrusage 只往里写
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
        let seconds = |t: libc::timeval| t.tv_sec as f64 + f64::from(t.tv_usec) / 1e6;
        (seconds(usage.ru_utime), seconds(usage.ru_stime))
    }

    /// 实测速度：两种列法交替各扫两遍（第一遍可能吃冷缓存），每遍报墙钟时间和用户态 / 内核态各用了多少 CPU 秒，
    /// 索引占多少内存；最后不改东西连着重扫四次（只回放改动记录、重列这期间改过的目录），每次再取一棵 4 层的树。
    /// `SSHL_SCAN_BENCH=$HOME/Library cargo test --release -p sshl-core bench_parallel_scan -- --ignored --nocapture`
    #[test]
    #[ignore = "要 SSHL_SCAN_BENCH 指向一个大目录"]
    fn bench_parallel_scan() {
        let Ok(path) = std::env::var("SSHL_SCAN_BENCH") else { return };
        let mut last = None;
        for round in 1..=2 {
            for (name, lister) in [("read_dir + lstat", disk_scan::list_each as Lister), ("getattrlistbulk", disk_scan::list as Lister)] {
                let (started, (user, system)) = (std::time::Instant::now(), cpu_seconds());
                let progress = ScanProgress::default();
                let index = DiskIndex::build(&path, &progress, lister, BIG_FILE).unwrap();
                let (wall, (user_after, system_after)) = (started.elapsed().as_secs_f64(), cpu_seconds());
                println!(
                    "round {round} {name}: {wall:.2}s (user {:.2}s, sys {:.2}s), {} files, {} MB, {} folders, index {} MB",
                    user_after - user,
                    system_after - system,
                    progress.files.load(Ordering::Relaxed),
                    index.totals[0] / 1_000_000,
                    index.nodes.len(),
                    index.memory() / 1_000_000,
                );
                last = Some(index);
            }
        }
        let mut index = last.unwrap();
        for _ in 0..4 {
            let (started, progress) = (std::time::Instant::now(), ScanProgress::default());
            let result = index.refresh(&progress);
            let tree_started = std::time::Instant::now();
            let tree = index.tree(&path, 4).unwrap();
            println!(
                "refresh: {:?} in {:.2}s, {} files relisted, {} links, {} big files; tree of 4 levels {:.3}s ({} folders)",
                result,
                started.elapsed().as_secs_f64(),
                progress.files.load(Ordering::Relaxed),
                index.links.len(),
                index.big.len(),
                tree_started.elapsed().as_secs_f64(),
                tree.entries(&path).len()
            );
        }
    }

    impl DiskIndex {
        /// 大约占多少内存（测速时报）。
        fn memory(&self) -> usize {
            self.nodes.capacity() * std::mem::size_of::<Node>()
                + self.names.capacity()
                + self.totals.capacity() * 8
                + self.links.capacity() * (std::mem::size_of::<((u64, u64), Linked)>() + 1)
                + self.links.values().map(|link| link.dirs.capacity() * 4).sum::<usize>()
                + self.big.capacity() * std::mem::size_of::<BigFile>()
        }
    }
}

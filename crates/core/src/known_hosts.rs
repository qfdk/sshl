//! 主机身份核对。信任记在 SSHL 自己的 `~/.sshl/known_hosts`；`~/.ssh/known_hosts` 只读不写，
//! 在那里已认过的主机（用 ssh 连过的）直接信任。没有记录、或密钥和记录不一样（可能被中间人冒充）时
//! 由调用方问用户，用户确认了才写进 SSHL 自己的文件。两份记录里 `@revoked` 了的密钥一律不连、不问。
//!
//! 记录的格式同 OpenSSH（sshd(8) 的 SSH_KNOWN_HOSTS FILE FORMAT）：`[标记] 主机栏 密钥类型 base64 [注释]`，
//! 主机栏的写法见 [`names_host`]。SSHL 自己只往里追加写死名字的普通行。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use futures::future::BoxFuture;
use russh_keys::PublicKeyBase64;
use russh_keys::key::PublicKey;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Known,
    /// 没有这台主机的记录（第一次连）。
    Unknown,
    /// 这台主机有记录，但记的不是这把密钥（同类型的另一把，或只记了别的类型）。
    Changed,
    /// 这把密钥在这份记录里标了 `@revoked`：不问、不记，直接不连。
    Revoked(PathBuf),
}

/// 服务器出示的主机密钥被吊销了（[`Verdict::Revoked`]），连接失败时报给用户。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevokedHostKey {
    pub host: String,
    pub port: u16,
    /// 如 `ssh-ed25519`。
    pub key_type: String,
    /// `SHA256:…`，同 `ssh-keygen -lf`。
    pub fingerprint: String,
    /// 标了吊销的那份记录。
    pub file: PathBuf,
}

impl std::fmt::Display for RevokedHostKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let host = if self.port == 22 { self.host.clone() } else { format!("{}:{}", self.host, self.port) };
        // 家目录下的写成 `~/…`：短，用户一眼认得是哪份
        let file = match dirs::home_dir().and_then(|home| self.file.strip_prefix(home).ok().map(|rest| rest.display().to_string())) {
            Some(rest) => format!("~/{rest}"),
            None => self.file.display().to_string(),
        };
        f.write_str(&crate::tr!("{} 的主机密钥已被吊销（{} 里标了 @revoked），不能连接。{} 密钥指纹 {}", host, file, self.key_type, self.fingerprint))
    }
}

/// 要用户确认的主机身份。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostKeyQuestion {
    pub host: String,
    pub port: u16,
    /// 如 `ssh-ed25519`。
    pub key_type: String,
    /// `SHA256:…`，同 `ssh-keygen -lf`。
    pub fingerprint: String,
    pub changed: bool,
}

/// 问用户是否信任；true = 信任并连接。
pub type HostKeyPrompt = Arc<dyn Fn(HostKeyQuestion) -> BoxFuture<'static, bool> + Send + Sync>;

/// 一次握手的核对方式。
#[derive(Clone)]
pub struct HostKeyCheck {
    /// SSHL 自己的信任记录，确认后写这里。
    pub ours: PathBuf,
    /// OpenSSH 的记录，只读。
    pub openssh: Option<PathBuf>,
    /// 没记录 / 变了时问谁；None（后台预热，用户不在场）直接拒绝，等用户点连接时再问。
    pub prompt: Option<HostKeyPrompt>,
}

impl HostKeyCheck {
    pub fn user(prompt: Option<HostKeyPrompt>) -> Self {
        let home = dirs::home_dir().unwrap_or_default();
        Self { ours: home.join(".sshl").join("known_hosts"), openssh: Some(home.join(".ssh").join("known_hosts")), prompt }
    }
}

#[cfg(test)]
impl HostKeyCheck {
    /// 集成测试用：信任任何主机，记录写到临时目录，不碰开发机的 ~/.sshl、~/.ssh。
    pub fn trust_any_for_tests() -> Self {
        Self {
            ours: std::env::temp_dir().join(format!("sshl-it-known-hosts-{}", std::process::id())),
            openssh: None,
            prompt: Some(Arc::new(|_| Box::pin(async { true }))),
        }
    }
}

/// 记录的主机栏（逗号分开的几个模式）管不管这台主机，同 OpenSSH 的 match_hostname：
/// - `*` 配任意几个字符（零个也行），`?` 正好配一个；
/// - `!` 开头的是排除：配上了，这一行就不管这台主机，哪怕别的模式配上了；只有排除的模式不算配上；
/// - 非 22 端口的主机按 `[主机]:端口` 整串去配，所以 `*.example.com` 管不到 `[a.example.com]:2222`，要写 `[*.example.com]:2222`；
/// - `|1|盐|HMAC-SHA1(盐, 主机)` 是 HashKnownHosts 哈希过的名字。
///
/// `field` 是 [`host_field`] 给的（已转小写）；模式不分大小写比（同 OpenSSH，以前的版本按原样的大小写记过）。
fn names_host(patterns: &str, field: &str) -> bool {
    let mut matched = false;
    for pattern in patterns.split(',') {
        let (negated, pattern) = match pattern.strip_prefix('!') {
            Some(pattern) => (true, pattern),
            None => (false, pattern),
        };
        if names_one(pattern, field) {
            if negated {
                return false;
            }
            matched = true;
        }
    }
    matched
}

/// 一个模式（不带 `!`）配不配这台主机。
fn names_one(pattern: &str, field: &str) -> bool {
    use base64::Engine;
    use hmac::{Hmac, Mac};
    match pattern.strip_prefix("|1|").and_then(|hashed| hashed.split_once('|')) {
        Some((salt, hash)) => {
            let b64 = base64::engine::general_purpose::STANDARD;
            let (Ok(salt), Ok(hash)) = (b64.decode(salt), b64.decode(hash)) else { return false };
            Hmac::<sha1::Sha1>::new_from_slice(&salt).is_ok_and(|mac| mac.chain_update(field).verify_slice(&hash).is_ok())
        }
        None => wildcard(pattern.as_bytes(), field.as_bytes()),
    }
}

/// `*` / `?` 通配，按字节、ASCII 字母不分大小写（同 OpenSSH 的 match_pattern；没有 `[…]` 字符组，方括号就是方括号）。
/// 不递归：记住上一个 `*` 的位置，后面配不上时让它多吃一个字符再试，最坏也只是 模式长 × 主机长。
fn wildcard(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == b'?' || c.eq_ignore_ascii_case(&text[t]) => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((star_p, star_t)) => {
                    p = star_p + 1;
                    t = star_t + 1;
                    star = Some((star_p, t));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// 记录里管这台主机的一行。
struct Record {
    /// `@revoked` 行：这把密钥吊销了，出示它的一律不连。这种行不算这台主机的记录（见 [`check_file`]）。
    revoked: bool,
    /// 密钥类型（[`recorded_kind`] 规整过）。
    kind: String,
    /// base64 的密钥。
    key: String,
}

/// 记录里的这把密钥（base64）是不是 `key`。按指纹比（RSA 的同一把密钥，签名算法不同也是同一把）；读不懂的类型只能按原文比。
fn same_key(recorded: &str, key: &PublicKey) -> bool {
    match russh_keys::parse_public_key_base64(recorded) {
        Ok(recorded) => recorded.fingerprint() == key.fingerprint(),
        Err(_) => recorded.trim_end_matches('=') == key.public_key_base64().trim_end_matches('='),
    }
}

/// 密钥类型（known_hosts 的第二栏，同 OpenSSH）：RSA 的是 `ssh-rsa`。russh 的 name() 给的是这次握手协商的签名算法
/// （rsa-sha2-256 / rsa-sha2-512），同一把 RSA 密钥每次可能不一样，记成那个的话 [`records_algorithm`] 认不出。
fn key_type(key: &PublicKey) -> &'static str {
    match key {
        PublicKey::RSA { .. } => "ssh-rsa",
        _ => key.name(),
    }
}

/// 记录里的密钥类型：以前的版本把 RSA 记成了签名算法 `rsa-sha2-*`，按 `ssh-rsa` 认。
fn recorded_kind(kind: &str) -> String {
    if kind.starts_with("rsa-sha2-") { "ssh-rsa".into() } else { kind.into() }
}

/// 一份记录里管这台主机的各行（主机栏按 [`names_host`] 配，通配的也算）。同 OpenSSH 拿普通密钥核对时：`#` 开头的是注释；
/// 标记只认 `@revoked`，别的标记整行不算——`@cert-authority` 记的是签主机证书的 CA 公钥，不是哪台主机的密钥，SSHL 不认主机证书，
/// 所以它既不让出示的密钥算认识（把 CA 的公钥当主机密钥出示也不算），也不算这台主机有记录：CA 管着的主机（常是 `*.corp.example`
/// 一整片）出示普通密钥时照第一次连接问，不当成「变了」，不然这一片每台第一次连都弹中间人警告。不认识的标记 OpenSSH 也整行跳过；
/// 一行两个标记时第二个落在主机栏里，`@` 开头的配不上任何主机。
fn records(host: &str, port: u16, path: &Path) -> Vec<Record> {
    let Ok(content) = fs::read_to_string(path) else { return Vec::new() };
    let field = host_field(host, port);
    content
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let first = parts.next()?;
            let revoked = first == "@revoked";
            if !revoked && first.starts_with(['#', '@']) {
                return None;
            }
            let hosts = if revoked { parts.next()? } else { first };
            let (kind, key) = (parts.next()?, parts.next()?);
            names_host(hosts, &field).then(|| Record { revoked, kind: recorded_kind(kind), key: key.to_string() })
        })
        .collect()
}

/// 一份记录里这台主机的情况。自己逐行读，不用 russh-keys 的 `check_known_hosts_path`：它只在同类型的密钥不一样时才算「变了」，
/// 记录里是 ed25519、对方只给 RSA 就成了「没记录」——中间人换一种密钥类型，警告就降成普通的第一次连接；
/// 这台主机有一行它读不懂的密钥类型时，整份文件还都当成没记录；它也不认通配和 `@revoked`。
/// 这里：这把配上了这台主机的 `@revoked` 行 = 吊销（哪怕普通行里也有它，同 OpenSSH）；普通行里有这把 = 认识；
/// 这台主机有普通行但没有这把（不管什么类型）= 变了。`@revoked` 行不算这台主机的记录（`@revoked *` 不能让所有主机都成「变了」）。
fn check_file(host: &str, port: u16, key: &PublicKey, path: &Path) -> Verdict {
    let records = records(host, port, path);
    if records.iter().any(|record| record.revoked && same_key(&record.key, key)) {
        return Verdict::Revoked(path.to_path_buf());
    }
    let plain: Vec<&Record> = records.iter().filter(|record| !record.revoked).collect();
    if plain.iter().any(|record| same_key(&record.key, key)) {
        Verdict::Known
    } else if plain.is_empty() {
        Verdict::Unknown
    } else {
        Verdict::Changed
    }
}

/// 两份记录里这台主机记过哪些类型的密钥（`ssh-ed25519`、`ssh-rsa`…，通配的行也算）。握手时把这些类型排在前面（[`records_algorithm`]），
/// 同 OpenSSH：不然记录里只有 ecdsa 的老主机，握手默认先要 ed25519，拿到一把没记过的，被当成「变了」。
/// 吊销的不算：往前排只会先要到那把被吊销的。
pub fn recorded_types(host: &str, port: u16, ours: &Path, openssh: Option<&Path>) -> Vec<String> {
    let mut types: Vec<String> = [Some(ours), openssh]
        .into_iter()
        .flatten()
        .flat_map(|path| records(host, port, path))
        .filter(|record| !record.revoked)
        .map(|record| record.kind)
        .collect();
    types.sort();
    types.dedup();
    types
}

/// 握手用的主机密钥算法 `algorithm` 对应的密钥类型在不在记录里（`rsa-sha2-256` / `rsa-sha2-512` 用的都是 `ssh-rsa` 的密钥）。
pub fn records_algorithm(recorded: &[String], algorithm: &str) -> bool {
    let kind = if algorithm.starts_with("rsa-sha2-") { "ssh-rsa" } else { algorithm };
    recorded.iter().any(|recorded| recorded == kind)
}

/// 哪份记录里吊销了这把密钥就不连，另一份里认过也不行；不然任一份记录里有这把密钥就信任
/// （OpenSSH 那边换过新密钥、SSHL 这边还是旧的，也以用户在 ssh 里的确认为准）；
/// 都没有、而某份记录里这台主机记的是别的密钥，就是变了。
pub fn verdict(host: &str, port: u16, key: &PublicKey, ours: &Path, openssh: Option<&Path>) -> Verdict {
    let verdicts: Vec<Verdict> = [Some(ours), openssh].into_iter().flatten().map(|path| check_file(host, port, key, path)).collect();
    if let Some(revoked) = verdicts.iter().find(|v| matches!(v, Verdict::Revoked(_))) {
        revoked.clone()
    } else if verdicts.contains(&Verdict::Known) {
        Verdict::Known
    } else if verdicts.contains(&Verdict::Changed) {
        Verdict::Changed
    } else {
        Verdict::Unknown
    }
}

pub fn question(host: &str, port: u16, key: &PublicKey, changed: bool) -> HostKeyQuestion {
    HostKeyQuestion {
        host: host.to_string(),
        port,
        key_type: key_type(key).to_string(),
        fingerprint: format!("SHA256:{}", key.fingerprint()),
        changed,
    }
}

/// 吊销的报错：`file` 是 [`Verdict::Revoked`] 里标了吊销的那份记录。
pub fn revoked(host: &str, port: u16, key: &PublicKey, file: PathBuf) -> RevokedHostKey {
    let HostKeyQuestion { host, port, key_type, fingerprint, .. } = question(host, port, key, false);
    RevokedHostKey { host, port, key_type, fingerprint, file }
}

fn entry(field: &str, key: &PublicKey) -> String {
    format!("{field} {} {}\n", key_type(key), key.public_key_base64())
}

/// 记录里这台主机的写法。主机名转成小写（同 OpenSSH：ssh 先把主机名转小写再查、再记，哈希的也是小写的），
/// 不然连接里写成 `Server.Example.com` 的对不上 ssh 记下的 `server.example.com`，密钥变了也只当第一次连接。
fn host_field(host: &str, port: u16) -> String {
    let host = host.to_ascii_lowercase();
    if port == 22 { host } else { format!("[{host}]:{port}") }
}

/// 用户确认后记下这把密钥：先删掉 SSHL 记录里这台主机同类型的旧密钥，再追加。只写 `ours`。
pub fn trust(host: &str, port: u16, key: &PublicKey, ours: &Path) -> std::io::Result<()> {
    if let Some(dir) = ours.parent() {
        fs::create_dir_all(dir)?;
    }
    let field = host_field(host, port);
    let existing = fs::read_to_string(ours).unwrap_or_default();
    let kept: Vec<&str> = existing
        .lines()
        .filter(|line| {
            let mut parts = line.split_whitespace();
            let (Some(hosts), Some(kind)) = (parts.next(), parts.next()) else { return true };
            !(hosts.split(',').any(|h| h.eq_ignore_ascii_case(&field)) && recorded_kind(kind) == key_type(key))
        })
        .collect();
    let mut content = kept.join("\n");
    if !content.is_empty() {
        content.push('\n');
    }
    content.push_str(&entry(&field, key));
    // 先写临时文件再改名：写到一半崩了也不丢已有的记录
    let tmp = ours.with_extension(format!("tmp-{}", std::process::id()));
    fs::write(&tmp, content)?;
    fs::rename(&tmp, ours)
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh_keys::key::KeyPair;

    fn key() -> PublicKey {
        KeyPair::generate_ed25519().unwrap().clone_public_key().unwrap()
    }

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("sshl-known-hosts-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn line(host: &str, key: &PublicKey) -> String {
        entry(host, key)
    }

    #[test]
    fn first_connection_is_unknown_and_trusting_remembers_it() {
        let dir = Dir::new();
        let ours = dir.0.join("sshl").join("known_hosts");
        let k = key();
        assert_eq!(verdict("example.com", 22, &k, &ours, None), Verdict::Unknown);
        trust("example.com", 22, &k, &ours).unwrap();
        assert_eq!(verdict("example.com", 22, &k, &ours, None), Verdict::Known);
        // 端口不同是另一台主机
        assert_eq!(verdict("example.com", 2222, &k, &ours, None), Verdict::Unknown);
        trust("example.com", 2222, &k, &ours).unwrap();
        assert_eq!(verdict("example.com", 2222, &k, &ours, None), Verdict::Known);
    }

    #[test]
    fn different_key_is_changed_and_trusting_replaces_only_that_entry() {
        let dir = Dir::new();
        let ours = dir.0.join("known_hosts");
        let (old, new, other) = (key(), key(), key());
        trust("a.example", 22, &old, &ours).unwrap();
        trust("b.example", 22, &other, &ours).unwrap();
        assert_eq!(verdict("a.example", 22, &new, &ours, None), Verdict::Changed);
        trust("a.example", 22, &new, &ours).unwrap();
        assert_eq!(verdict("a.example", 22, &new, &ours, None), Verdict::Known);
        assert_eq!(verdict("a.example", 22, &old, &ours, None), Verdict::Changed, "旧密钥不再被信任");
        assert_eq!(verdict("b.example", 22, &other, &ours, None), Verdict::Known, "别的主机不受影响");
        assert_eq!(fs::read_to_string(&ours).unwrap().lines().count(), 2);
    }

    #[test]
    fn openssh_known_hosts_is_trusted_but_never_written() {
        let dir = Dir::new();
        let (ours, openssh) = (dir.0.join("ours"), dir.0.join("openssh"));
        let (k, stale) = (key(), key());
        let original = format!("# comment\n{}", line("[srv.example]:2200", &k));
        fs::write(&openssh, &original).unwrap();
        assert_eq!(verdict("srv.example", 2200, &k, &ours, Some(&openssh)), Verdict::Known);
        // OpenSSH 里是另一把：变了
        assert_eq!(verdict("srv.example", 2200, &key(), &ours, Some(&openssh)), Verdict::Changed);
        // SSHL 里记的是旧的，但用户在 ssh 里已认了新的：信任
        trust("srv.example", 2200, &stale, &ours).unwrap();
        assert_eq!(verdict("srv.example", 2200, &k, &ours, Some(&openssh)), Verdict::Known);
        trust("srv.example", 2200, &key(), &ours).unwrap();
        assert_eq!(fs::read_to_string(&openssh).unwrap(), original, "~/.ssh/known_hosts 原样不动");
    }

    #[test]
    fn hashed_openssh_entries_are_understood() {
        let dir = Dir::new();
        let openssh = dir.0.join("openssh");
        let k = key();
        // HashKnownHosts：|1|salt|HMAC-SHA1(salt, host)
        use hmac::{Hmac, Mac};
        let salt = [7u8; 20];
        let hash = Hmac::<sha1::Sha1>::new_from_slice(&salt).unwrap().chain_update("hashed.example").finalize().into_bytes();
        let b64 = |b: &[u8]| data_encoding::BASE64.encode(b);
        fs::write(&openssh, line(&format!("|1|{}|{}", b64(&salt), b64(&hash)), &k)).unwrap();
        assert_eq!(verdict("hashed.example", 22, &k, &dir.0.join("ours"), Some(&openssh)), Verdict::Known);
    }

    /// 中间人只拿得出另一种类型的密钥（记录里是 ed25519，它给 RSA）：这台主机早就认过，不能当成第一次连接。
    #[test]
    fn another_key_type_for_a_known_host_is_a_change_not_a_first_connection() {
        let dir = Dir::new();
        let (ours, openssh) = (dir.0.join("ours"), dir.0.join("openssh"));
        let rsa = KeyPair::generate_rsa(2048, russh_keys::key::SignatureHash::SHA2_256).unwrap().clone_public_key().unwrap();
        trust("a.example", 22, &key(), &ours).unwrap();
        assert_eq!(verdict("a.example", 22, &rsa, &ours, None), Verdict::Changed);
        // 记录在 OpenSSH 那份里也一样
        fs::write(&openssh, line("b.example", &key())).unwrap();
        assert_eq!(verdict("b.example", 22, &rsa, &ours, Some(&openssh)), Verdict::Changed);
        assert_eq!(verdict("c.example", 22, &rsa, &ours, Some(&openssh)), Verdict::Unknown, "没记录的主机还是第一次连接");
        // 确认之后两种类型的都认
        trust("a.example", 22, &rsa, &ours).unwrap();
        assert_eq!(verdict("a.example", 22, &rsa, &ours, None), Verdict::Known);
    }

    /// 同一台主机可以记几把密钥（OpenSSH 允许）：读不懂的一行、同类型的另一把都不妨碍认出记录里有的那把。
    #[test]
    fn other_lines_for_the_same_host_do_not_hide_a_recorded_key() {
        let dir = Dir::new();
        let openssh = dir.0.join("openssh");
        let (first, second) = (key(), key());
        fs::write(
            &openssh,
            format!("h.example sk-unknown-type@example.com AAAAnotakey\n@revoked h.example ssh-ed25519 AAAA\n{}{}", line("h.example", &first), line("h.example,10.0.0.9", &second)),
        )
        .unwrap();
        let ours = dir.0.join("ours");
        assert_eq!(verdict("h.example", 22, &first, &ours, Some(&openssh)), Verdict::Known);
        assert_eq!(verdict("h.example", 22, &second, &ours, Some(&openssh)), Verdict::Known);
        assert_eq!(verdict("10.0.0.9", 22, &second, &ours, Some(&openssh)), Verdict::Known);
        assert_eq!(verdict("h.example", 22, &key(), &ours, Some(&openssh)), Verdict::Changed);
        // 只有一行读不懂的记录：这台主机认过，但认的不是这把
        fs::write(&openssh, "odd.example sk-unknown-type@example.com AAAAnotakey\n").unwrap();
        assert_eq!(verdict("odd.example", 22, &first, &ours, Some(&openssh)), Verdict::Changed);
    }

    /// 主机名不分大小写（同 OpenSSH：先转小写再查，HashKnownHosts 哈希的也是小写的名字）。连接里写的是 `Server.Example.com`、
    /// ~/.ssh/known_hosts 里 ssh 记的是 `server.example.com`：同一台主机，密钥对得上是认识，对不上是变了——
    /// 不能当成第一次连接（那样中间人换了密钥只弹一个普通的「第一次连接」）。
    #[test]
    fn host_names_match_regardless_of_case() {
        use hmac::{Hmac, Mac};
        let dir = Dir::new();
        let (ours, openssh) = (dir.0.join("ours"), dir.0.join("openssh"));
        let (k, other) = (key(), key());
        let salt = [9u8; 20];
        let hash = Hmac::<sha1::Sha1>::new_from_slice(&salt).unwrap().chain_update("[hashed.example]:2222").finalize().into_bytes();
        let hashed = format!("|1|{}|{}", data_encoding::BASE64.encode(&salt), data_encoding::BASE64.encode(&hash));
        fs::write(&openssh, format!("{}{}", line("server.example.com", &k), line(&hashed, &k))).unwrap();
        assert_eq!(verdict("Server.Example.COM", 22, &k, &ours, Some(&openssh)), Verdict::Known);
        assert_eq!(verdict("Server.Example.COM", 22, &other, &ours, Some(&openssh)), Verdict::Changed);
        assert_eq!(verdict("Hashed.Example", 2222, &k, &ours, Some(&openssh)), Verdict::Known);
        assert_eq!(recorded_types("SERVER.example.com", 22, &ours, Some(&openssh)), ["ssh-ed25519"]);
        // SSHL 自己的记录也一样，再确认一次只留一行（以前按原样的大小写记下的也换掉）
        fs::write(&ours, line("Mixed.Example", &k)).unwrap();
        assert_eq!(verdict("mixed.example", 22, &k, &ours, None), Verdict::Known);
        trust("MIXED.example", 22, &other, &ours).unwrap();
        assert_eq!(fs::read_to_string(&ours).unwrap().lines().count(), 1);
        assert_eq!(verdict("Mixed.Example", 22, &other, &ours, None), Verdict::Known);
    }

    #[test]
    fn recorded_key_types_come_from_both_files() {
        let dir = Dir::new();
        let (ours, openssh) = (dir.0.join("ours"), dir.0.join("openssh"));
        assert!(recorded_types("old.example", 22, &ours, Some(&openssh)).is_empty());
        trust("old.example", 22, &key(), &ours).unwrap();
        fs::write(&openssh, "old.example ssh-rsa AAAAB3Nza\nold.example ecdsa-sha2-nistp256 AAAAE2Vj\nother.example ecdsa-sha2-nistp521 AAAA\n").unwrap();
        let recorded = recorded_types("old.example", 22, &ours, Some(&openssh));
        assert_eq!(recorded, ["ecdsa-sha2-nistp256", "ssh-ed25519", "ssh-rsa"]);
        assert!(records_algorithm(&recorded, "rsa-sha2-512") && records_algorithm(&recorded, "ssh-ed25519"));
        assert!(!records_algorithm(&recorded, "ecdsa-sha2-nistp521"));
    }

    /// RSA 主机密钥记成密钥类型 `ssh-rsa`（同 OpenSSH）。russh 的 name() 给的是这次握手协商的签名算法（rsa-sha2-512）：
    /// 记成那个的话下次握手 RSA 排不到前面，服务器先给 ed25519，就被当成「密钥变了」。以前记下的 rsa-sha2-* 行照 ssh-rsa 认。
    #[test]
    fn rsa_host_keys_are_recorded_as_ssh_rsa() {
        use russh_keys::key::{parse_public_key, SignatureHash};
        let dir = Dir::new();
        let ours = dir.0.join("known_hosts");
        let rsa = KeyPair::generate_rsa(2048, SignatureHash::SHA2_512).unwrap().clone_public_key().unwrap();
        assert_eq!(rsa.name(), "rsa-sha2-512", "前提");
        trust("rsa.example", 22, &rsa, &ours).unwrap();
        let recorded = recorded_types("rsa.example", 22, &ours, None);
        assert_eq!(recorded, ["ssh-rsa"]);
        assert!(records_algorithm(&recorded, "rsa-sha2-512") && records_algorithm(&recorded, "rsa-sha2-256"));
        assert_eq!(question("rsa.example", 22, &rsa, false).key_type, "ssh-rsa");
        // 下次协商成 rsa-sha2-256：还是同一把；再确认一次也只留一行
        let same = parse_public_key(&rsa.public_key_bytes(), Some(SignatureHash::SHA2_256)).unwrap();
        assert_eq!(verdict("rsa.example", 22, &same, &ours, None), Verdict::Known);
        trust("rsa.example", 22, &same, &ours).unwrap();
        assert_eq!(fs::read_to_string(&ours).unwrap().lines().count(), 1);
        // 以前记下的 `rsa-sha2-512 AAAA…`：照 ssh-rsa 认，再确认时换成 ssh-rsa 的那行
        fs::write(&ours, format!("old.example rsa-sha2-512 {}\n", rsa.public_key_base64())).unwrap();
        assert!(records_algorithm(&recorded_types("old.example", 22, &ours, None), "rsa-sha2-512"));
        trust("old.example", 22, &rsa, &ours).unwrap();
        assert_eq!(fs::read_to_string(&ours).unwrap(), format!("old.example ssh-rsa {}\n", rsa.public_key_base64()));
    }

    /// HashKnownHosts 的写法：`|1|盐|HMAC-SHA1(盐, 名字)`。
    fn hashed(name: &str, salt: u8) -> String {
        use hmac::{Hmac, Mac};
        let salt = [salt; 20];
        let hash = Hmac::<sha1::Sha1>::new_from_slice(&salt).unwrap().chain_update(name).finalize().into_bytes();
        format!("|1|{}|{}", data_encoding::BASE64.encode(&salt), data_encoding::BASE64.encode(&hash))
    }

    /// 主机栏的写法同 OpenSSH（sshd(8) 的 SSH_KNOWN_HOSTS FILE FORMAT，match.c 的 match_hostname）。
    /// 右边是 [`host_field`] 给的：22 端口是名字本身，别的端口是 `[名字]:端口`。
    #[test]
    fn host_patterns_match_like_openssh() {
        let cases: &[(&str, &str, bool)] = &[
            // 写死的名字，不分大小写
            ("example.com", "example.com", true),
            ("Example.COM", "example.com", true),
            ("example.com", "www.example.com", false),
            // 逗号分开的几个，配上一个就算
            ("a.example,b.example,10.0.0.9", "b.example", true),
            ("a.example,b.example", "c.example", false),
            ("a.example,", "a.example", true),
            // * 配任意几个字符（零个也行），? 正好配一个
            ("*.example.com", "a.example.com", true),
            ("*.Example.com", "a.b.example.com", true),
            ("*.example.com", "example.com", false),
            ("*.example.com", "a.example.com.evil.net", false),
            ("10.0.0.*", "10.0.0.17", true),
            ("host?", "host1", true),
            ("host?", "host", false),
            ("host?", "host12", false),
            ("a*b*c", "a-x-b-y-c", true),
            ("a*b*c", "a-x-b-y", false),
            ("a*", "a", true),
            ("*", "anything.example", true),
            ("**", "x", true),
            // ! 排除：配上了，这一行就不管这台主机，不管写在前面后面、别的模式配没配上；光有排除的不算配上
            ("*.example.com,!bad.example.com", "bad.example.com", false),
            ("!bad.example.com,*.example.com", "bad.example.com", false),
            ("*.example.com,!bad.example.com", "good.example.com", true),
            ("!bad.example.com", "good.example.com", false),
            ("*,!*.internal", "db.internal", false),
            ("*,!*.internal", "db.example", true),
            // 非 22 端口按 `[主机]:端口` 整串去配，方括号里也能写通配
            ("[a.example]:2222", "[a.example]:2222", true),
            ("[A.Example]:2222", "[a.example]:2222", true),
            ("[a.example]:2222", "[a.example]:2200", false),
            ("[a.example]:2222", "a.example", false),
            ("a.example", "[a.example]:2222", false),
            ("[a.example]:22", "a.example", false),
            ("*.example", "[a.example]:2222", false),
            ("[*.example]:2222", "[a.example]:2222", true),
            ("[*.example]:2222", "[a.example]:2200", false),
            ("[a.example]:*", "[a.example]:2200", true),
            ("[a.example]:*", "a.example", false),
            ("[10.0.0.?]:22?2", "[10.0.0.7]:2202", true),
            ("[*]:2222,![*.lab]:2222", "[db.lab]:2222", false),
            ("*", "[a.example]:2222", true),
        ];
        for (patterns, field, want) in cases {
            assert_eq!(names_host(patterns, field), *want, "{patterns} ↔ {field}");
        }
        // 哈希过的名字（端口也在哈希里），可以和别的模式写在一起
        assert!(names_host(&hashed("hashed.example", 7), "hashed.example"));
        assert!(!names_host(&hashed("hashed.example", 7), "other.example"));
        assert!(names_host(&hashed("[hashed.example]:2222", 7), "[hashed.example]:2222"));
        assert!(!names_host(&hashed("[hashed.example]:2222", 7), "hashed.example"));
        assert!(names_host(&format!("a.example,{}", hashed("b.example", 1)), "b.example"));
        assert!(!names_host("|1|not base64|x", "x"));
    }

    /// `@revoked`：出示的密钥配上了这台主机的吊销行就不连。两份记录里哪份写的都算，另一份里认过这把也不行（同 OpenSSH：吊销优先）。
    /// 吊销行不算这台主机的记录：别的密钥照常判断（`@revoked *` 不会让所有主机都成「变了」）。
    #[test]
    fn revoked_keys_are_refused_from_either_file() {
        let dir = Dir::new();
        let (ours, openssh, none) = (dir.0.join("ours"), dir.0.join("openssh"), dir.0.join("none"));
        let (bad, good) = (key(), key());
        fs::write(&openssh, format!("@revoked {}", line("*", &bad))).unwrap();
        let revoked = Verdict::Revoked(openssh.clone());
        assert_eq!(verdict("a.example", 22, &bad, &ours, Some(&openssh)), revoked);
        assert_eq!(verdict("b.example", 2222, &bad, &ours, Some(&openssh)), revoked, "`*` 也管非 22 端口");
        trust("a.example", 22, &bad, &ours).unwrap();
        assert_eq!(verdict("a.example", 22, &bad, &ours, Some(&openssh)), revoked, "SSHL 自己记着这把也不行");
        assert_eq!(verdict("a.example", 22, &good, &ours, Some(&openssh)), Verdict::Changed);
        assert_eq!(verdict("c.example", 22, &good, &ours, Some(&openssh)), Verdict::Unknown, "吊销行不算这台主机的记录");
        assert!(recorded_types("c.example", 22, &ours, Some(&openssh)).is_empty(), "吊销的密钥类型握手时不往前排");

        // 只管配上的主机（通配、排除、端口照普通行的规矩）
        fs::write(&openssh, format!("\t@revoked\t{}", line("*.lab,!safe.lab,[*.lab]:*", &bad))).unwrap();
        assert_eq!(verdict("x.lab", 22, &bad, &none, Some(&openssh)), revoked);
        assert_eq!(verdict("x.lab", 2200, &bad, &none, Some(&openssh)), revoked);
        assert_eq!(verdict("safe.lab", 22, &bad, &none, Some(&openssh)), Verdict::Unknown);
        assert_eq!(verdict("a.example", 22, &bad, &ours, Some(&openssh)), Verdict::Known);

        // 不认识的标记、一行两个标记：整行不算（同 OpenSSH），既不吊销也不是记录
        fs::write(&openssh, format!("@bogus {}@revoked @revoked {}", line("z.example", &bad), line("z.example", &bad))).unwrap();
        assert_eq!(verdict("z.example", 22, &bad, &none, Some(&openssh)), Verdict::Unknown);

        // SSHL 自己那份里（用户手写的）吊销行也算；确认别的密钥时原样留着
        let mine = dir.0.join("mine");
        fs::write(&mine, format!("@revoked {}", line("a.example", &bad))).unwrap();
        assert_eq!(verdict("a.example", 22, &bad, &mine, None), Verdict::Revoked(mine.clone()));
        assert_eq!(verdict("a.example", 22, &good, &mine, None), Verdict::Unknown);
        trust("a.example", 22, &good, &mine).unwrap();
        assert_eq!(verdict("a.example", 22, &good, &mine, None), Verdict::Known);
        assert_eq!(verdict("a.example", 22, &bad, &mine, None), Verdict::Revoked(mine.clone()));
        assert_eq!(fs::read_to_string(&mine).unwrap(), format!("@revoked {}{}", line("a.example", &bad), line("a.example", &good)));
    }

    /// 吊销的报错说清是哪台主机、哪把密钥、哪份记录。
    #[test]
    fn revoked_error_names_the_host_key_and_file() {
        let k = key();
        let error = revoked("srv.example", 2222, &k, PathBuf::from("/tmp/kh"));
        assert_eq!(error.fingerprint, format!("SHA256:{}", k.fingerprint()));
        let message = error.to_string();
        assert!(message.contains("srv.example:2222") && message.contains("/tmp/kh") && message.contains(&error.fingerprint), "{message}");
        let home = dirs::home_dir().unwrap();
        assert!(revoked("h", 22, &k, home.join(".ssh/known_hosts")).to_string().contains("~/.ssh/known_hosts"));
    }

    /// `@cert-authority` 行记的是签主机证书的 CA 公钥，不是哪台主机的密钥。SSHL 不认主机证书；同 OpenSSH 拿普通密钥核对时这种行不算：
    /// 把 CA 的公钥当主机密钥出示不算认识；这一片的主机出示别的密钥也只是第一次连接、不是「变了」
    /// （用 CA 管主机的单位里一整片主机都这样记，算「变了」的话每台第一次连都弹中间人警告）。
    #[test]
    fn cert_authority_lines_are_not_host_keys() {
        let dir = Dir::new();
        let (ours, openssh) = (dir.0.join("ours"), dir.0.join("openssh"));
        let (ca, host) = (key(), key());
        fs::write(&openssh, format!("@cert-authority {}", line("*.corp.example", &ca))).unwrap();
        assert_eq!(verdict("db.corp.example", 22, &ca, &ours, Some(&openssh)), Verdict::Unknown);
        assert_eq!(verdict("db.corp.example", 22, &host, &ours, Some(&openssh)), Verdict::Unknown);
        assert!(recorded_types("db.corp.example", 22, &ours, Some(&openssh)).is_empty());
        // 同一台主机另有普通的一行时照那一行
        fs::write(&openssh, format!("@cert-authority {}{}", line("*.corp.example", &ca), line("db.corp.example", &host))).unwrap();
        assert_eq!(verdict("db.corp.example", 22, &host, &ours, Some(&openssh)), Verdict::Known);
        assert_eq!(verdict("db.corp.example", 22, &ca, &ours, Some(&openssh)), Verdict::Changed);
    }

    /// ~/.ssh/known_hosts 里用通配记的主机（`*.example.com`、`[*.lab]:2222`）：密钥对得上是认识的；对不上（哪种类型都算）是变了——
    /// 以前只认写死的名字，这样记的主机每次都当第一次连接问，中间人换一把密钥也只弹一个普通的「第一次连接」。握手时也先要记过的类型。
    #[test]
    fn wildcard_records_count_for_the_host() {
        let dir = Dir::new();
        let (ours, openssh) = (dir.0.join("ours"), dir.0.join("openssh"));
        let (k, other) = (key(), key());
        fs::write(&openssh, format!("{}[*.lab]:2222 ecdsa-sha2-nistp256 AAAAE2Vj\n", line("*.example.com,!lab.example.com", &k))).unwrap();
        assert_eq!(verdict("www.example.com", 22, &k, &ours, Some(&openssh)), Verdict::Known);
        assert_eq!(verdict("WWW.Example.com", 22, &other, &ours, Some(&openssh)), Verdict::Changed);
        assert_eq!(verdict("lab.example.com", 22, &other, &ours, Some(&openssh)), Verdict::Unknown, "排除掉的主机");
        assert_eq!(verdict("www.example.com", 2222, &other, &ours, Some(&openssh)), Verdict::Unknown, "别的端口不归这一行管");
        assert_eq!(verdict("db.lab", 2222, &k, &ours, Some(&openssh)), Verdict::Changed, "记的是 ecdsa，给的是 ed25519");
        assert_eq!(recorded_types("www.example.com", 22, &ours, Some(&openssh)), ["ssh-ed25519"]);
        assert_eq!(recorded_types("db.lab", 2222, &ours, Some(&openssh)), ["ecdsa-sha2-nistp256"]);
        assert!(recorded_types("db.lab", 22, &ours, Some(&openssh)).is_empty());
        // 确认之后 SSHL 自己记一行写死的名字，~/.ssh/known_hosts 不动
        let original = fs::read_to_string(&openssh).unwrap();
        trust("www.example.com", 22, &other, &ours).unwrap();
        assert_eq!(verdict("www.example.com", 22, &other, &ours, Some(&openssh)), Verdict::Known);
        assert_eq!(fs::read_to_string(&ours).unwrap(), line("www.example.com", &other));
        assert_eq!(fs::read_to_string(&openssh).unwrap(), original);
    }

    #[test]
    fn question_shows_type_and_sha256_fingerprint() {
        let k = key();
        let q = question("h", 22, &k, true);
        assert_eq!(q.key_type, "ssh-ed25519");
        assert!(q.fingerprint.starts_with("SHA256:") && q.fingerprint.len() == 7 + 43, "{}", q.fingerprint);
        assert!(q.changed);
    }
}

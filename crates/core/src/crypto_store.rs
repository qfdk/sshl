// AES-256-GCM 凭据加密。密钥在独立的 ~/.sshl/master.key（32B, 0600）；密文存进
// SQLite 的 secrets 表（见 db.rs），key 形如 "id:kind"，value = base64(nonce(12) || ciphertext)。
//
// 密钥与密文分离：master.key 独立保管，库文件即便被拷走/同步，没有密钥也解不出密码。

use std::path::Path;
use std::sync::{Mutex, PoisonError};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use rand::RngCore;

use crate::db;
use crate::error::{AppError, AppResult};

/// 新建主密钥文件：建出来就是 0600（先按默认权限写、写完再改的话，中间有一下别的用户读得到）。
/// 只建新的（create_new），已有的一律不碰：同时有两个在建时，后到的拿到 AlreadyExists。没写完（磁盘满）就删掉，不留半截。
fn write_key(path: &Path, key: &[u8; 32]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    // 落盘了再拿去加密：断电后库里的密文还在、密钥却没了的话，密码就再也解不开
    file.write_all(key).and_then(|()| file.sync_all()).inspect_err(|_| {
        let _ = std::fs::remove_file(path);
    })
}

/// 读 `dir` 下的 master.key。只有文件不存在时才建新的；别的读错（没权限、打开的文件太多、磁盘出错）、长度不对一律报错，
/// 不重建：换了一把新密钥，库里保存的密码就全都解不开了。
fn load_or_create_key(dir: &Path) -> AppResult<[u8; 32]> {
    let path = dir.join("master.key");
    let bytes = match std::fs::read(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            db::private_dir(dir)?;
            let mut key = [0u8; 32];
            rand::thread_rng().fill_bytes(&mut key);
            match write_key(&path, &key) {
                Ok(()) => return Ok(key),
                // 别的进程抢先建好了：用它的
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => std::fs::read(&path)?,
                Err(e) => return Err(e.into()),
            }
        }
        read => read?,
    };
    <[u8; 32]>::try_from(bytes.as_slice()).map_err(|_| {
        AppError::Other(crate::tr!(
            "主密钥文件 {} 已损坏（{} 字节，应为 32 字节），保存的密码解不开。把它移走后会生成新的密钥，密码要重新保存。",
            path.display(),
            bytes.len()
        ))
    })
}

/// 进程里的主密钥：第一次用时读出来（没有就建），之后一直用内存里这份，不再每次加解密都去读文件。
/// 锁也让同一进程里的几个线程不会同时去建。
static KEY: Mutex<Option<[u8; 32]>> = Mutex::new(None);

fn master_key() -> AppResult<[u8; 32]> {
    let mut cached = KEY.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(key) = *cached {
        return Ok(key);
    }
    let key = load_or_create_key(&db::dir()?)?;
    *cached = Some(key);
    Ok(key)
}

fn cipher() -> AppResult<Aes256Gcm> {
    Ok(Aes256Gcm::new((&master_key()?).into()))
}

fn encrypt(plain: &str) -> AppResult<String> {
    let cipher = cipher()?;
    let mut nonce = [0u8; 12];
    rand::thread_rng().fill_bytes(&mut nonce);
    let ct = cipher
        .encrypt(Nonce::from_slice(&nonce), plain.as_bytes())
        .map_err(|e| AppError::Config(format!("encrypt: {e}")))?;
    let mut buf = Vec::with_capacity(12 + ct.len());
    buf.extend_from_slice(&nonce);
    buf.extend_from_slice(&ct);
    Ok(base64::engine::general_purpose::STANDARD.encode(&buf))
}

fn decrypt(encoded: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded).ok()?;
    if bytes.len() < 12 {
        return None;
    }
    let cipher = cipher().ok()?;
    let pt = cipher
        .decrypt(Nonce::from_slice(&bytes[..12]), &bytes[12..])
        .ok()?;
    String::from_utf8(pt).ok()
}

pub fn set(id: &str, kind: &str, value: &str) -> AppResult<()> {
    let encoded = encrypt(value)?;
    let key = format!("{id}:{kind}");
    db::with_db(|conn| {
        conn.execute(
            "INSERT OR REPLACE INTO secrets (key,value) VALUES (?1,?2)",
            rusqlite::params![key, encoded],
        )?;
        Ok(())
    })
}

pub fn get(id: &str, kind: &str) -> Option<String> {
    let key = format!("{id}:{kind}");
    let encoded = db::with_db(|conn| {
        conn.query_row(
            "SELECT value FROM secrets WHERE key=?1",
            rusqlite::params![key],
            |r| r.get::<_, String>(0),
        )
    })
    .ok()?;
    decrypt(&encoded)
}

/// 是否存在某条凭据（不解密），用于列出"有密码的连接"。
pub fn has(id: &str, kind: &str) -> bool {
    let key = format!("{id}:{kind}");
    db::with_db(|conn| {
        conn.query_row(
            "SELECT 1 FROM secrets WHERE key=?1",
            rusqlite::params![key],
            |_| Ok(()),
        )
    })
    .is_ok()
}

pub fn delete(id: &str, kind: &str) {
    let key = format!("{id}:{kind}");
    let _ = db::with_db(|conn| {
        conn.execute("DELETE FROM secrets WHERE key=?1", rusqlite::params![key])?;
        Ok(())
    });
}

/// 列出某连接下保存的所有账号标签（key 形如 "{id}:acct:{label}"）。
pub fn list_accounts(id: &str) -> Vec<String> {
    let prefix = format!("{id}:acct:");
    let like = format!("{prefix}%");
    db::with_db(|conn| {
        let mut stmt = conn.prepare("SELECT key FROM secrets WHERE key LIKE ?1 ORDER BY key")?;
        let rows = stmt.query_map(rusqlite::params![like], |r| r.get::<_, String>(0))?;
        let mut v: Vec<String> = rows
            .filter_map(|k| k.ok())
            .filter_map(|k| k.strip_prefix(&prefix).map(str::to_string))
            .collect();
        v.sort();
        Ok(v)
    })
    .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::{load_or_create_key, write_key};
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
use std::sync::{Mutex, PoisonError};

    fn temp_dir() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("sshl-master-key-{}", uuid::Uuid::new_v4()))
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_master_key_file_is_only_readable_by_its_owner() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let fresh = dir.join("master.key");
        write_key(&fresh, &[7; 32]).unwrap();
        assert_eq!((mode(&fresh), std::fs::read(&fresh).unwrap()), (0o600, vec![7; 32]));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 没有密钥才建（目录 0700、文件 0600），之后一直用同一把。
    #[test]
    fn a_missing_key_is_created_once_and_then_reused() {
        let dir = temp_dir();
        let key = load_or_create_key(&dir).unwrap();
        let path = dir.join("master.key");
        assert_eq!((mode(&dir), mode(&path), std::fs::read(&path).unwrap()), (0o700, 0o600, key.to_vec()));
        assert_eq!(load_or_create_key(&dir).unwrap(), key);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 文件在、只是这一次读不出来（没权限；打开的文件太多、磁盘出错也一样）：报错，不能换一把新的盖掉它——
    /// 换了之后库里保存的密码就再也解不开了。
    #[test]
    fn a_key_that_cannot_be_read_is_never_replaced() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("master.key");
        std::fs::write(&path, [7; 32]).unwrap();
        // 只能写、不能读
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o200)).unwrap();
        if std::fs::read(&path).is_ok() {
            // root 不受权限位限制，造不出读不了的文件
            std::fs::remove_dir_all(&dir).unwrap();
            return;
        }
        assert!(load_or_create_key(&dir).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), vec![7; 32], "密钥被换掉了");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 长度不对的文件（坏了，或者别的进程刚建出来、还没写完）：报错，原样留着。
    #[test]
    fn a_damaged_key_is_reported_and_left_alone() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("master.key");
        std::fs::write(&path, b"short").unwrap();
        assert!(load_or_create_key(&dir).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"short");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// 只建新文件，不覆盖已有的：两个线程（或进程）同时建时，后到的不会把先建好的那把盖掉。
    #[test]
    fn writing_a_key_never_overwrites_an_existing_file() {
        let dir = temp_dir();
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("master.key");
        write_key(&path, &[1; 32]).unwrap();
        let err = write_key(&path, &[2; 32]).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&path).unwrap(), vec![1; 32]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

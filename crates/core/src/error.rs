use serde::{Serialize, Serializer};

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("ssh error: {0}")]
    Ssh(String),
    #[error("sftp error: {0}")]
    Sftp(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("session not found: {0}")]
    SessionNotFound(String),
    #[error("config error: {0}")]
    Config(String),
    /// 用户在主机身份确认框里拒绝了。
    #[error("host key not accepted")]
    HostKeyDeclined,
    /// 服务器出示的主机密钥在 known_hosts 里标了 `@revoked`：没问用户、没记，直接不连。
    #[error("{0}")]
    HostKeyRevoked(crate::known_hosts::RevokedHostKey),
    /// 用户点了停止（`sftp::cancellable`）。
    #[error("{}", crate::tr!("已停止"))]
    Cancelled,
    #[error("{0}")]
    Other(String),
}

impl AppError {
    /// 改名的目标已经有东西了：不覆盖它（`path` 是目标的完整路径，报错里只说名字）。
    pub fn name_taken(path: &str) -> Self {
        AppError::Other(crate::tr!("「{}」已被占用，请换一个名字。", file_name(path)))
    }

    /// 单个文件传输要传的不是普通文件（命名管道、设备、套接字）：不去打开它（`path` 是完整路径，报错里只说名字）。
    pub fn not_regular_file(path: &str) -> Self {
        AppError::Other(crate::tr!("「{}」不是普通文件（命名管道、设备之类），不能传输。", file_name(path)))
    }
}

/// 路径的最后一段。
fn file_name(path: &str) -> &str {
    path.rsplit('/').find(|part| !part.is_empty()).unwrap_or(path)
}

impl Serialize for AppError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl From<anyhow::Error> for AppError {
    fn from(e: anyhow::Error) -> Self {
        AppError::Other(e.to_string())
    }
}

impl From<russh::Error> for AppError {
    fn from(e: russh::Error) -> Self {
        AppError::Ssh(e.to_string())
    }
}

pub type AppResult<T> = Result<T, AppError>;

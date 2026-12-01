//! 后端文字的英文译文（原文 → 译文）。原文一个字都不能差：界面那边的测试会扫源码核对每条 `tr!` 都有译文。

pub const TABLE: super::Table = &[
    ("已停止", "Stopped"),
    ("程序", "A program"),
    ("、", ", "),
    ("和", " or "),
    ("SSH Agent 里的 {} 把密钥", "{0} {0?key|keys} from the SSH Agent"),
    (
        "免密登录没有可用的密钥：SSH Agent 里没有密钥，也没找到可用的私钥文件。",
        "No key to log in with: the SSH Agent has no keys and no usable private key file was found.",
    ),
    ("免密登录没有成功：服务器没有接受{}。", "Key login failed: the server did not accept {}."),
    (
        "{} 设了密码，免密用不了：可以先 ssh-add 加进 SSH Agent，或改用「私钥」方式并填写私钥密码。",
        " {} is protected by a passphrase and can't be used automatically: add it to the SSH Agent with ssh-add, or choose a key file and enter its passphrase.",
    ),
    (
        "{} 的主机密钥已被吊销（{} 里标了 @revoked），不能连接。{} 密钥指纹 {}",
        "The host key of {0} has been revoked (it is marked @revoked in {1}), so SSHL won't connect. {2} key fingerprint {3}",
    ),
    ("服务器给出了不合法的文件名：{}", "The server sent an invalid file name: {}"),
    ("「{}」已被占用，请换一个名字。", "“{}” is already taken. Please choose a different name."),
    (
        "「{}」不是普通文件（命名管道、设备之类），不能传输。",
        "“{}” is not a regular file (it is a named pipe, a device or similar), so it can't be transferred.",
    ),
    (
        "主密钥文件 {} 已损坏（{} 字节，应为 32 字节），保存的密码解不开。把它移走后会生成新的密钥，密码要重新保存。",
        "The master key file {} is damaged ({} bytes instead of 32), so saved passwords can't be decrypted. Move it away and a new key will be created; passwords will need to be saved again.",
    ),
    ("命令不能为空", "The command can't be empty"),
    ("账号名不能为空", "The account name can't be empty"),
    ("需要 {} 的密码", "The password for {} is required"),
    ("需要密码", "A password is required"),
    ("切换到 {} 超时 {}", "Timed out switching to {} {}"),
    (
        "{0} 的登录 shell 是 {1}，不能执行命令，只有 root 才能用 su 绕过它。以 root 登录 SSH，或者在登录 shell 里直接用 sudo -u {0} -s 切过去，文件管理就能跟上。",
        "{0}'s login shell is {1}, which can't run commands, and only root can get past it with su. Log in over SSH as root, or switch with sudo -u {0} -s straight from your login shell, and the file manager can follow.",
    ),
    (
        "服务器上找不到 sftp-server，无法以该用户身份管理文件",
        "sftp-server was not found on the server, so files can't be managed as that user",
    ),
    ("当前连接未保存，没有已保存的密码", "This connection isn't saved, so it has no saved password"),
    ("当前连接未保存，无密码可填充", "This connection isn't saved, so there is no password to fill in"),
    ("未找到对应的已保存密码", "The saved password was not found"),
    ("创建暂存目录失败: {}", "Couldn't create the staging directory: {}"),
    ("无效的上传路径: {}", "Invalid upload path: {}"),
    ("无效的下载路径: {}", "Invalid download path: {}"),
    ("SFTP 通道已关闭", "The SFTP channel was closed"),
    ("SFTP 通道出错: {}", "SFTP channel error: {}"),
    ("SFTP 通道 {} 秒没有收到任何数据", "No data received on the SFTP channel for {} seconds"),
    (
        "进程 {} 已经不是要结束的那个了（它已退出，或者进程号被别的程序用了），没有结束它。",
        "Process {} is no longer the one you chose to end (it exited, or another program now has its PID), so it was left alone.",
    ),
];

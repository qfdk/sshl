# 老服务器：CentOS 7 的 OpenSSH 7.4p1。它的 sftp-server 不通告上限（limits 扩展是 8.5 才有的），一次 READ 最多给 64KB，
# 下载走「没通告」的那条路：同时传 64 个、32KB 一块（crates/core/src/sftp.rs 的 download_concurrency / read_step）。
# 只有 alice（密码 alicepw），没有 sudo 和别的用户：real_sftp 里要它们的、要压句柄上限的那些测试在这儿跑不了。用法：
#   docker build -t sshl-it-centos7 -f tests/fixtures-centos7.Dockerfile tests/ && docker run -d --rm -p 127.0.0.1:2223:22 sshl-it-centos7
#   SSHL_SFTP_IT=127.0.0.1:2223 cargo test -p sshl-core --lib real_sftp::directory_round_trip -- --ignored
FROM centos:7
RUN sed -i -e 's|^mirrorlist=|#mirrorlist=|g' \
      -e 's|^#baseurl=http://mirror.centos.org/altarch/$releasever|baseurl=http://vault.centos.org/altarch/7.9.2009|g' \
      -e 's|^#baseurl=http://mirror.centos.org/centos/$releasever|baseurl=http://vault.centos.org/7.9.2009|g' /etc/yum.repos.d/CentOS-*.repo \
 && yum install -y openssh-server && yum clean all \
 && ssh-keygen -A \
 && useradd -m -s /bin/bash alice && echo 'alice:alicepw' | chpasswd \
 && sed -i 's/^#\?PasswordAuthentication.*/PasswordAuthentication yes/' /etc/ssh/sshd_config \
 && sed -i 's/^session\s*required\s*pam_loginuid.so/session optional pam_loginuid.so/' /etc/pam.d/sshd \
 && rm -f /run/nologin /var/run/nologin
EXPOSE 22
CMD ["/usr/sbin/sshd","-D","-e"]

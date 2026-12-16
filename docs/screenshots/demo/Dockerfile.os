# 别的几台演示服务器：只有 sshd 和 deploy 用户，换不同的系统，⌘K 里的系统标志才不全是 Ubuntu。
# 用法（在本目录，authorized_keys 同 Dockerfile）：
#   docker build -f Dockerfile.os --build-arg BASE=debian:12 -t sshl-demo-os:debian .
#   docker build -f Dockerfile.os --build-arg BASE=alpine:3.21 -t sshl-demo-os:alpine .
#   docker build -f Dockerfile.os --build-arg BASE=rockylinux/rockylinux:9 -t sshl-demo-os:rocky .
#   docker run -d --rm --name sshl-demo-db-01 --hostname db-01 -p 127.0.0.1:2203:22 sshl-demo-os:debian
#   （cache-01 用 alpine、staging-01 用 rocky、staging-db 用 debian；web-01 / web-02 用 Dockerfile 那个 Ubuntu 的）
ARG BASE=debian:12
FROM ${BASE}
RUN set -e; \
    if command -v apt-get >/dev/null; then \
      apt-get update && DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends openssh-server && rm -rf /var/lib/apt/lists/*; \
      useradd -m -s /bin/bash deploy; \
    elif command -v apk >/dev/null; then \
      apk add --no-cache openssh-server bash; \
      adduser -D -s /bin/bash deploy; sed -i 's/^deploy:!/deploy:*/' /etc/shadow; \
    else \
      dnf install -y openssh-server && dnf clean all; \
      useradd -m -s /bin/bash deploy; \
    fi; \
    mkdir -p /run/sshd /home/deploy/.ssh; ssh-keygen -A; touch /home/deploy/.hushlogin
COPY authorized_keys /home/deploy/.ssh/authorized_keys
RUN chown -R deploy:deploy /home/deploy && chmod 700 /home/deploy/.ssh && chmod 600 /home/deploy/.ssh/authorized_keys
EXPOSE 22
CMD ["/usr/sbin/sshd", "-D", "-e"]

#!/bin/bash
# 磁盘页截图用：服务器上常见的几样「磁盘满了」的来源——攒下来的旧发布、轮转的日志、数据库备份。
# 只是写满零占地方，截完图删掉容器就没了。以 root 跑：docker exec sshl-demo-web-01 disk.sh
set -e
f(){ mkdir -p "$(dirname "$1")"; head -c "$2"M /dev/zero > "$1"; }
A=/var/www/acme
for r in 202609181640:118 202610071102:124 202610211425:131 202611091030:137; do f "$A/releases/${r%:*}/app.tar.gz" "${r#*:}"; done
f $A/logs/access.log.1 420; f $A/logs/access.log.2.gz 95; f $A/logs/access.log.3.gz 88; f $A/logs/error.log 12
for d in 13:310 14:318 15:325; do f "/var/backups/acme/db-2026-12-${d%:*}.sql.gz" "${d#*:}"; done
f /var/log/nginx/access.log 64; f /var/log/nginx/error.log 9
chown -R deploy:deploy $A

#!/bin/bash
# 演示站点 /var/www/acme：文件、日期、git 历史、访问日志
set -e
A=/var/www/acme; mkdir -p $A/{config,logs,public,releases,scripts}; cd $A
git init -q -b main; git config user.name deploy; git config user.email deploy@acme.example
c(){ GIT_AUTHOR_DATE="$1" GIT_COMMITTER_DATE="$1" git commit -q --allow-empty-message -m "$2"; }
printf '# acme\n\nMarketing site and API gateway for acme.example.\n' > README.md; git add README.md; c "2026-09-02T09:14:00" "Initial commit"
printf '#!/bin/sh\nset -e\nrelease=$(date +%%Y%%m%%d%%H%%M)\nrsync -a build/ releases/$release/\nln -sfn releases/$release public/current\nsudo systemctl reload nginx\necho "deployed $release"\n' > deploy.sh; chmod 775 deploy.sh; git add deploy.sh; c "2026-09-18T16:40:00" "Add deploy script"
# 编辑器截图打开的就是这个文件，写得像一份真的站点配置
cat > config/nginx.conf <<'CONF'
# acme.example: marketing site and API gateway
upstream api {
    server 127.0.0.1:8080;
    keepalive 32;
}

server {
    listen 80;
    server_name acme.example www.acme.example;
    return 301 https://acme.example$request_uri;
}

server {
    listen 443 ssl;
    http2 on;
    server_name acme.example;

    ssl_certificate     /etc/letsencrypt/live/acme.example/fullchain.pem;
    ssl_certificate_key /etc/letsencrypt/live/acme.example/privkey.pem;

    root /var/www/acme/public/current;
    index index.html;

    access_log /var/www/acme/logs/access.log;
    error_log  /var/www/acme/logs/error.log warn;

    location / {
        try_files $uri $uri/ /index.html;
    }

    location /api/ {
        proxy_pass http://api;
        proxy_set_header Host $host;
        proxy_set_header X-Real-IP $remote_addr;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_read_timeout 30s;
    }

    location = /healthz {
        access_log off;
        return 200 "ok\n";
    }

    location ~* \.(css|js|svg|woff2)$ {
        expires 30d;
        add_header Cache-Control "public, immutable";
    }
}
CONF
git add config; c "2026-10-07T11:02:00" "Add health check for the API gateway"
sed -i 's|^    index index.html;$|&\n\n    gzip on;\n    gzip_types text/css application/javascript application/json image/svg+xml;|' config/nginx.conf
git add config; c "2026-10-21T14:25:00" "nginx: enable gzip"
echo 1.4.2 > VERSION; git add VERSION; c "2026-11-09T10:30:00" "Release 1.4.2"; git tag v1.4.2
printf 'logs/\nreleases/\n' > .gitignore; git add .gitignore; c "2026-11-09T10:31:00" "Ignore logs and release archives"
echo '<h1>acme</h1>' > public/index.html; echo 'echo backup' > scripts/backup.sh; mkdir -p releases/202611091030
cat > logs/access.log <<'LOG'
198.51.100.7 - - [15/Dec/2026:08:41:09 +0000] "GET /api/v1/status HTTP/2.0" 200 87
203.0.113.24 - - [15/Dec/2026:08:41:12 +0000] "GET /assets/app.css HTTP/2.0" 304 0
192.0.2.146 - - [15/Dec/2026:08:41:15 +0000] "POST /api/v1/login HTTP/2.0" 401 43
198.51.100.7 - - [15/Dec/2026:08:41:21 +0000] "GET /pricing HTTP/2.0" 200 8830
LOG
chmod 775 config logs public releases scripts; chmod 664 README.md VERSION .gitignore
touch -d "2026-09-02 09:14" README.md public; touch -d "2026-09-18 16:40" deploy.sh; touch -d "2026-10-21 14:25" config
touch -d "2026-10-07 11:02" scripts; touch -d "2026-11-09 10:30" releases VERSION .gitignore; touch -d "2026-12-15 08:41" logs; touch -d "2026-10-21 14:25" config/nginx.conf; touch -d "2026-11-09 10:31" .git
chown -R deploy:deploy /var/www/acme; touch -d "2026-11-09 10:33" $A

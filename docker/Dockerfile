# AShell Web Server 运行时镜像（极简 COPY 式）
#
# 前置：先运行 scripts/build-server-image.sh 交叉编译二进制并组装本目录，
#       RDP=on 时单独构建原生 musl Helper。默认本地镜像禁用 RDP。
#
# 交叉编译（本机执行，产物为 musl 静态链接，alpine 直接可跑）：
#   cd src-tauri && cross build --release --bin ashell-server \
#       --no-default-features --target aarch64-unknown-linux-musl

ARG RDP=off
FROM alpine:3.22@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f AS base

# 静态二进制无额外 so 依赖；
# - ca-certificates：S3 备份 / AI 模型列表等 HTTPS 出站
# - bash + terminfo：容器内"新建本地终端"可用（busybox ash 之外的真实 shell，
#   以及 xterm-256color 等 TERM 条目，供容器内 TUI 程序正常渲染）
# - libstdc++/libgcc：bun 编译的 AI sidecar（app-ai，musl 动态链接）所需
# /data 预创建并归属 ashell：首次挂载命名卷时继承该属主，非 root 可写
RUN apk add --no-cache ca-certificates bash ncurses-terminfo-base libstdc++ libgcc \
    && adduser -D -u 1000 ashell \
    && mkdir -p /data/.ashell \
    && chown -R ashell:ashell /data

# auto 模式首选 shell（存在性校验失败时后端会沿候选链回退）
ENV SHELL=/bin/bash

COPY ashell-server /app/ashell-server
# AI sidecar（bun 单文件可执行，引擎全内嵌）；sidecar_factory 按可执行文件同目录查找
COPY app-ai /app/app-ai
RUN chmod +x /app/app-ai
# Agent 命令行 / MCP 服务端（与 ashell-server 同一次 musl 静态编译）：
# 容器内可直接 `ashell-cli hosts` / `ashell-cli mcp`
COPY ashell-cli /usr/local/bin/ashell-cli
RUN chmod +x /usr/local/bin/ashell-cli
COPY dist /app/dist

FROM base AS rdp-off
ENV ASHELL_RDP_ENABLED=0

FROM base AS rdp-on
COPY rdp/ /app/
RUN mkdir -p /var/tmp/ashell-rdp && chown ashell:ashell /var/tmp/ashell-rdp \
    && chmod 700 /var/tmp/ashell-rdp \
    && cd /app/dist/rdp-wasm && sha256sum -c SHA256SUMS \
    && test -s rdp_web.js && test -s rdp_web_bg.wasm \
    && test -x /app/ashell-server && test -x /app/ashell-rdp
ENV TMPDIR=/var/tmp/ashell-rdp
USER ashell
RUN cd /app && env -i ./ashell-rdp </dev/null

FROM rdp-${RDP}

# HOME 指向挂载点父目录：app_dir() = $HOME/.ashell = /data/.ashell，
# compose 把宿主 ~/.ashell 挂到 /data/.ashell，容器内外共用同一数据目录。
# 容器无钥匙串/DBus：加密密钥即挂载目录下的 secret.key（首次自动生成，务必备份）。
# 兼容 config::keyring_entry 当前读取的 ASHHELL 拼写。
ENV HOME=/data \
    ASHELL_FORCE_KEY_FILE=1 \
    ASHHELL_FORCE_KEY_FILE=1 \
    RUST_LOG=info

WORKDIR /app
VOLUME ["/data"]
EXPOSE 8090
USER ashell
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD wget -qO- http://127.0.0.1:8090/health || exit 1
ENTRYPOINT ["/app/ashell-server"]
CMD ["--bind", "0.0.0.0:8090", "--dist", "/app/dist"]

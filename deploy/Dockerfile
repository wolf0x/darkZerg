# syntax=docker/dockerfile:1
#
# Zerg：基于 rpi 的单进程 CTF 解题编排容器（Kali Linux + s6-overlay）
#
# 构建（在仓库根目录）：
#   docker build -f deploy/Dockerfile -t zerg-kali:latest .
# 或：
#   docker compose -f deploy/docker-compose.yml build
#
# 说明：
# - 第一个构建阶段用 rust:1.88（与扩展 crate 的 MSRV 一致）编译 rpi-orchestrator /
#   rpi-goal 两个 cdylib 扩展。
# - 第二个构建阶段用 rust:1.101（rpi-cli 1.6.0 的 MSRV）从 crates.io 编译 rpi 主程序。
#   首次构建耗时较长；可通过 RPI_RUST_IMAGE 指定含 1.101+ 工具链的镜像。
# - 运行阶段为 kalilinux/kali-rolling + s6-overlay v3.2.3.2，s6 作为 PID 1 监督 rpi。

ARG RUST_IMAGE=rust:1.88-bookworm
ARG RPI_RUST_IMAGE=rust:1.101-bookworm
ARG KALI_IMAGE=kalilinux/kali-rolling

# ---------------------------------------------------------------------------
# Stage 1：编译扩展（rpi-orchestrator / rpi-goal -> librpi_*.so）
# ---------------------------------------------------------------------------
FROM ${RUST_IMAGE} AS ext-builder
WORKDIR /src

# 先拷 manifest 以命中依赖缓存，再拷源码。
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --release --locked -p rpi-orchestrator -p rpi-goal \
    && ls -l target/release/librpi_orchestrator.so target/release/librpi_goal.so

# ---------------------------------------------------------------------------
# Stage 2：安装 rpi 主程序（rpi-cli 1.6.0）
# ---------------------------------------------------------------------------
FROM ${RPI_RUST_IMAGE} AS rpi-builder
ARG RPI_VERSION=1.6.0
RUN cargo install rpi-cli --version "${RPI_VERSION}" --root /rpi-out \
    && /rpi-out/bin/rpi --version

# ---------------------------------------------------------------------------
# Stage 3：Kali Linux 运行镜像
# ---------------------------------------------------------------------------
FROM ${KALI_IMAGE}

ARG S6_OVERLAY_VERSION=3.2.3.2
# seclists 体积约 560 MB（解包后 >1 GB）；官方镜像偶发 502，可用 --build-arg INSTALL_SECLISTS=0 跳过。
ARG INSTALL_SECLISTS=1

# 瘦身：本镜像要上传 TSecBench 托管平台（.tar.gz 上限 3GB，且上传耗时与体积成正比）。
# 目标：`docker save | gzip` < 1.8GB，未压缩镜像 < 3GB。因此裁掉了零使用且体积大的包
# （tshark/libwireshark 130MB、sqlmap 38MB、gdb-multiarch 39MB、golang 83MB、python3-dev 32MB），
# 并只保留 seclists 的 Web-Content / 常用 Fuzzing / Payloads 子集。
ENV DEBIAN_FRONTEND=noninteractive \
    RPI_CODING_AGENT_DIR=/data/pi/agent \
    RPI_CODING_AGENT_SESSION_DIR=/data/sessions \
    RPI_ORCHESTRATOR_AGENTS_DIR=/data/pi/agent/agents \
    RPI_ORCHESTRATOR_GUIDE=1 \
    RPI_ORCHESTRATOR_STALL_WAVES=3 \
    RPI_OFFLINE=1 \
    MODEL_BASE_URL=http://api.deepseek.com.tsecbench.gw/v1 \
    MODEL_ID=deepseek-flash

# trivy 风格的基础依赖 + s6-overlay 校验与解包。s6-overlay 校验值固定为 v3.2.3.2。
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends \
        ca-certificates curl xz-utils bash findutils coreutils util-linux nano less; \
    rm -rf /var/lib/apt/lists/*; \
    arch="$(dpkg --print-architecture)"; \
    case "$arch" in \
        amd64) s6_arch=x86_64;  s6_sha="e6befcc96a437a3831386ecfc51808c5d3e939dc5fe3c02ae9284599e8aa2408" ;; \
        arm64) s6_arch=aarch64; s6_sha="b17f17a82e7a515c682a91edaf2ffdabb73f891981b6c1fd712115693a2f8b4c" ;; \
        *) echo "unsupported architecture: $arch" >&2; exit 1 ;; \
    esac; \
    base="https://github.com/just-containers/s6-overlay/releases/download/v${S6_OVERLAY_VERSION}"; \
    curl -fsSL --retry 3 --retry-delay 2 -o /tmp/s6-noarch.tar.xz "${base}/s6-overlay-noarch.tar.xz"; \
    echo "5379750ed30a84bbd2e2dd74847ba6b5bd29cd0b2e3ea2ec58049b57eb2eda12  /tmp/s6-noarch.tar.xz" | sha256sum -c -; \
    curl -fsSL --retry 3 --retry-delay 2 -o /tmp/s6-arch.tar.xz "${base}/s6-overlay-${s6_arch}.tar.xz"; \
    echo "${s6_sha}  /tmp/s6-arch.tar.xz" | sha256sum -c -; \
    tar -C / -Jxpf /tmp/s6-noarch.tar.xz; \
    tar -C / -Jxpf /tmp/s6-arch.tar.xz; \
    rm -f /tmp/s6-noarch.tar.xz /tmp/s6-arch.tar.xz

# 安全评估 / 逆向 / 取证工具集 + 基础小工具 / 编译链 / 本地 Web 运行时 / 字典
# （TSecBench 题型的必要能力，对照 TOOLING.md）。
# nmap 的二进制带 cap_net_admin 文件能力，而容器默认 capability bounding set
# 不含 NET_ADMIN，exec 会直接 EPERM；root 自带 NET_RAW 足够做 raw 扫描，故去掉。
RUN set -eux; \
    pkgs="nmap nikto ffuf gobuster dirsearch binwalk libimage-exiftool-perl \
        steghide foremost gdb radare2 netcat-openbsd socat \
        python3 jq unzip binutils jadx apktool python3-pip \
        file xxd bsdextrautils zip wget git tcpdump build-essential \
        php-cli nodejs ruby apksigner wordlists libcap2-bin"; \
    apt-get update; \
    if ! apt-get install -y --no-install-recommends $pkgs; then \
        echo "!!! kali mirror failed; switching to tuna mirror and retrying" >&2; \
        dpkg --configure -a || true; \
        rm -f /etc/apt/sources.list.d/*.list /etc/apt/sources.list; \
        echo "deb https://mirrors.tuna.tsinghua.edu.cn/kali kali-rolling main contrib non-free non-free-firmware" \
            > /etc/apt/sources.list.d/tuna.list; \
        apt-get update; \
        apt-get install -y --no-install-recommends $pkgs; \
    fi; \
    setcap -r /usr/lib/nmap/nmap; \
    rm -rf /var/lib/apt/lists/*; \
    nmap --version | head -1; \
    nikto -Version 2>&1 | head -1; \
    jadx --version; \
    r2 -v | head -1; \
    file --version | head -1; \
    gcc --version | head -1; \
    node --version; \
    php --version | head -1

# 可选：seclists 大字典（约 560 MB）。官方镜像偶发 502 时自动回落到清华镜像。
RUN set -eux; \
    if [ "${INSTALL_SECLISTS}" = "1" ]; then \
        apt-get update; \
        if ! apt-get install -y --no-install-recommends seclists; then \
            echo "deb https://mirrors.tuna.tsinghua.edu.cn/kali kali-rolling main contrib non-free non-free-firmware" \
                > /etc/apt/sources.list.d/tuna.list; \
            apt-get update; \
            apt-get install -y --no-install-recommends seclists; \
        fi; \
        rm -rf /var/lib/apt/lists/*; \
        test -d /usr/share/seclists/Discovery; \
        cd /usr/share/seclists; \
        rm -rf Discovery/DNS Discovery/Infrastructure Discovery/Variables Discovery/SNMP \
               Discovery/Mainframe Discovery/File-System \
               Discovery/Web-Content/CMS Discovery/Web-Content/dutch \
               Fuzzing/User-Agents Passwords Miscellaneous Usernames Ai Pattern-Matching; \
        test -f Discovery/Web-Content/common.txt; \
        du -sh /usr/share/seclists; \
    fi

# Python 工具库：密码协议 / Mach-O 解析 / 写 mock 服务 / 前端无头浏览器驱动。
# Kali 是 externally-managed 环境，需要 --break-system-packages。
RUN set -eux; \
    pip install --no-cache-dir --break-system-packages \
        pycryptodome lief flask pyjwt playwright; \
    python3 -c 'import Crypto, lief, flask, jwt, playwright; print("pip tools ok")'

# Playwright 浏览器：Chromium 运行依赖（X11/字体/xvfb）+ 浏览器本体，并做一次无头冒烟测试。
# 容器内以 root 运行，Chromium 必须加 --no-sandbox；有头模式用 xvfb-run -a 包一层。
RUN set -eux; \
    apt-get update; \
    apt-get install -y --no-install-recommends \
        fonts-freefont-ttf fonts-ipafont-gothic fonts-liberation fonts-noto-color-emoji \
        fonts-tlwg-loma-otf fonts-unifont fonts-wqy-zenhei \
        libfontenc1 libice6 libsm6 libunwind8 libxaw7 libxfont2 libxkbfile1 libxmu6 libxpm4 \
        libxt6t64 x11-xkb-utils xfonts-cyrillic xfonts-encodings xfonts-scalable xfonts-utils \
        xserver-common xvfb; \
    rm -rf /var/lib/apt/lists/*; \
    playwright install --only-shell chromium; \
    python3 -c 'from playwright.sync_api import sync_playwright; p=sync_playwright().start(); b=p.chromium.launch(headless=True, args=["--no-sandbox"]); pg=b.new_page(); pg.set_content("<h1>ok</h1>"); assert pg.inner_text("h1")=="ok"; b.close(); p.stop(); print("playwright chromium ok")'; \
    du -sh /root/.cache/ms-playwright

# 瘦身清理：文档 / man / 非 C locale / pip 缓存。apt lists 已在各层清过。
RUN set -eux; \
    rm -rf /usr/share/doc/* /usr/share/man/* /var/cache/apt/* /var/cache/debconf/* /tmp/* /root/.cache/pip; \
    find /usr/share/locale -mindepth 1 -maxdepth 1 ! -name 'C*' -exec rm -rf {} +; \
    du -sh /usr/share/doc /usr/share/man /usr/share/locale 2>/dev/null || true

# rpi 主程序与两个扩展。
COPY --from=rpi-builder /rpi-out/bin/rpi /usr/local/bin/rpi
COPY --from=ext-builder /src/target/release/librpi_orchestrator.so /data/pi/agent/extensions/librpi_orchestrator.so
COPY --from=ext-builder /src/target/release/librpi_goal.so /data/pi/agent/extensions/librpi_goal.so

# s6 服务定义 + /data/pi/agent 下的配置与角色定义 + 可选比赛 profile。
COPY deploy/rootfs/ /
COPY deploy/profiles/ /data/profiles/

# 后置覆盖，避免改动早期 ENV 层导致 apt/seclists/pip 等大层缓存全部失效
ENV RPI_ORCHESTRATOR_STALL_WAVES=2 \
    ZERG_SESSIONS=3 \
    ZERG_CONTROLLER_PORT=18777

RUN set -eux; \
    chmod 0755 /etc/s6-overlay/s6-rc.d/rpi-orchestrator/run \
        /etc/s6-overlay/s6-rc.d/rpi-orchestrator-s2/run \
        /etc/s6-overlay/s6-rc.d/rpi-orchestrator-s3/run \
        /etc/s6-overlay/s6-rc.d/zerg-controller/run \
        /etc/s6-overlay/s6-rc.d/zerg-watchdog/run /usr/local/bin/zerg-watchdog \
        /usr/local/bin/zerg-bootstrap /usr/local/bin/zerg-model-gate \
        /usr/local/bin/zerg-bash /usr/local/bin/zerg-session-run \
        /usr/local/bin/zerg-controller /usr/local/bin/zerg-ctl; \
    mkdir -p /data/sessions /data/workspace; \
    test -f /etc/s6-overlay/s6-rc.d/rpi-orchestrator/type; \
    test -f /etc/s6-overlay/s6-rc.d/user/contents.d/rpi-orchestrator; \
    test -f /etc/s6-overlay/s6-rc.d/zerg-watchdog/type; \
    test -f /etc/s6-overlay/s6-rc.d/user/contents.d/zerg-watchdog; \
    test -x /usr/local/bin/zerg-watchdog; \
    test -x /usr/local/bin/zerg-bootstrap; \
    test -x /usr/local/bin/zerg-model-gate; \
    test -x /usr/local/bin/zerg-bash; \
    test -x /usr/local/bin/zerg-session-run; \
    test -x /usr/local/bin/zerg-controller; \
    test -x /usr/local/bin/zerg-ctl; \
    test -f /etc/s6-overlay/s6-rc.d/zerg-controller/type; \
    test -f /etc/s6-overlay/s6-rc.d/user/contents.d/zerg-controller; \
    test -f /etc/s6-overlay/s6-rc.d/rpi-orchestrator-s2/type; \
    test -f /etc/s6-overlay/s6-rc.d/user/contents.d/rpi-orchestrator-s2; \
    test -f /etc/s6-overlay/s6-rc.d/rpi-orchestrator-s3/type; \
    test -f /etc/s6-overlay/s6-rc.d/user/contents.d/rpi-orchestrator-s3; \
    grep -q '"shellPath"' /data/pi/agent/settings.json; \
    test -f /data/pi/agent/extensions/librpi_orchestrator.so; \
    test -f /data/pi/agent/extensions/librpi_goal.so; \
    test ! -e /data/pi/agent/models.json; \
    test -f /data/workspace/BOOT.md; \
    test -f /data/workspace/AGENTS.md; \
    test -f /data/workspace/tools.md; \
    test ! -e /data/workspace/tsec_boot.md; \
    test ! -e /data/workspace/tsec_task.md; \
    test -f /data/profiles/tsecbench/BOOT.md; \
    test -f /data/profiles/tsecbench/tsec_task.md; \
    test -f /data/profiles/tsecbench/tsec_submit.py; \
    test -f /data/profiles/tsecbench/tsec_verify.py; \
    test -f /data/profiles/tsecbench/bench_snapshot.py; \
    test -f /data/profiles/tsecbench/playbooks/apk.md; \
    rpi --version

# 会话与工作区落盘（扩展与 agent 配置随镜像发布，不放进卷）。
VOLUME ["/data/sessions", "/data/workspace"]

# s6-overlay 作为 PID 1：先完成 base bundle，再拉起 user bundle 中的 rpi-orchestrator。
ENTRYPOINT ["/init"]

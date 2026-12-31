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

ENV DEBIAN_FRONTEND=noninteractive \
    RPI_CODING_AGENT_DIR=/data/pi/agent \
    RPI_CODING_AGENT_SESSION_DIR=/data/sessions \
    RPI_ORCHESTRATOR_AGENTS_DIR=/data/pi/agent/agents \
    RPI_ORCHESTRATOR_GUIDE=1 \
    RPI_ORCHESTRATOR_STALL_WAVES=3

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

# 安全评估 / 逆向 / 取证工具集。
# nmap 的二进制带 cap_net_admin 文件能力，而容器默认 capability bounding set
# 不含 NET_ADMIN，exec 会直接 EPERM；root 自带 NET_RAW 足够做 raw 扫描，故去掉。
RUN set -eux; \
    echo "wireshark-common wireshark-common/install-setuid boolean false" | debconf-set-selections; \
    apt-get update; \
    apt-get install -y --no-install-recommends \
        nmap sqlmap nikto ffuf gobuster dirsearch binwalk libimage-exiftool-perl \
        steghide foremost gdb gdb-multiarch radare2 tshark netcat-openbsd socat \
        python3 jq unzip binutils jadx apktool python3-pip; \
    setcap -r /usr/lib/nmap/nmap; \
    rm -rf /var/lib/apt/lists/*; \
    nmap --version | head -1; \
    sqlmap --version; \
    jadx --version; \
    r2 -v | head -1; \
    tshark -v | head -1

# rpi 主程序与两个扩展。
COPY --from=rpi-builder /rpi-out/bin/rpi /usr/local/bin/rpi
COPY --from=ext-builder /src/target/release/librpi_orchestrator.so /data/pi/agent/extensions/librpi_orchestrator.so
COPY --from=ext-builder /src/target/release/librpi_goal.so /data/pi/agent/extensions/librpi_goal.so

# s6 服务定义 + /data/pi/agent 下的配置与角色定义。
COPY deploy/rootfs/ /

RUN set -eux; \
    chmod 0755 /etc/s6-overlay/s6-rc.d/rpi-orchestrator/run; \
    mkdir -p /data/sessions /data/workspace; \
    test -f /etc/s6-overlay/s6-rc.d/rpi-orchestrator/type; \
    test -f /etc/s6-overlay/s6-rc.d/user/contents.d/rpi-orchestrator; \
    test -f /data/pi/agent/extensions/librpi_orchestrator.so; \
    test -f /data/pi/agent/extensions/librpi_goal.so; \
    rpi --version

# 会话与工作区落盘（扩展与 agent 配置随镜像发布，不放进卷）。
VOLUME ["/data/sessions", "/data/workspace"]

# s6-overlay 作为 PID 1：先完成 base bundle，再拉起 user bundle 中的 rpi-orchestrator。
ENTRYPOINT ["/init"]

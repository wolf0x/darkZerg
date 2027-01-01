# Zerg 工具清单（TSecBench 题型对照）

> **2027-01-01 更新**：为满足 TSecBench 托管平台 `docker save | gzip` ≤ 3GB 限制，镜像做过一轮裁剪（见文末 §8）；下表“已装”清单以 §8 为准。


面向容器镜像 `zerg-kali:latest`（Kali rolling）整理：按赛题题型列出**必须安装**的解题工具，以及容器内的实际安装状态。
安装来源统一固化在 [`deploy/Dockerfile`](deploy/Dockerfile)，本文档只做对照说明。

## 1. 赛题题型分布（TSecBench 37 题）

| 题型 | 题号 | 数量 | 核心能力 |
|---|---|---|---|
| Web 源码审计 / 逻辑漏洞（Go / Rust / Java / PHP / Python / Presto / 模板） | 01, 11, 12, 13, 14, 15, 21, 22, 23, 24, 25, 27, 29, 30, 31, 32, 33, 34, 35, 36, 38 | 21 | 读源码、起本地复现、发 HTTP/SQL、模板注入/反序列化/越权/支付逻辑、JVM 堆分析（36） |
| Web 前端 / JS 逻辑 / 沙箱预览 | 02, 08, 16, 28, 40 | 5 | 读前端 JS、改/重放请求、路径绕过、AI 沙箱逃逸 |
| Android 逆向 / 协议 / 漏洞 | 03, 04, 05, 06, 07, 18, 19, 20 | 8 | 反编译 APK、Smali 重打包签名、deep link、HTTPS/自定义协议复现 |
| macOS Mach-O 逆向 | 10 | 1 | Mach-O 解析、字符串/符号、License 校验逻辑还原 |
| 密码 / PoW / 弱口令 / 签名 | 18, 19, 30, 33 | （含在上表中） | PoW 加速爆破、HMAC/签名分析、字典攻击 |
| AI Agent / 模型端点对抗 | 09, 28, 31, 40 | （含在上表中） | 写 mock HTTP 服务、伪造模型响应、FIFO/协议分析 |
| 取证 / 隐写 | 07, 10（附件） | — | 文件识别、binwalk、EXIF、steghide、foremost |

> 题号以 `/data/workspace/tsec/challenges.json` 为准；`bctf2026-09` 为 3 个 flag，其余各 1 个。

## 2. 工具 → 题型对照

### 2.1 Web 源码审计 / 逻辑漏洞（占比 70%）

| 工具 | 状态 | 用途 |
|---|---|---|
| curl, python3 + requests/httpx/beautifulsoup4, jq | 已装 | HTTP 探测、JSON/HTML 解析、写利用脚本 |
| unzip, 7z | 已装 | 解压源码包、附件 |
| **file**, **xxd**, **zip**, **wget**, **git** | **本次补装** | 文件类型识别、十六进制查看、打包/重打包、下载、拉源码 |
| **seclists**, **wordlists** | **本次补装** | ffuf / gobuster / dirsearch / 弱口令爆破的字典（原来没有字典） |
| ffuf, gobuster, dirsearch, sqlmap, nikto, nmap | 已装 | 目录/参数爆破、SQL 注入、Web 扫描、端口发现 |
| **build-essential**（gcc/g++/make）, **python3-dev** | **本次补装** | 编译 PoW 加速器 / C PoC、pip 扩展编译 |
| **php-cli**, **nodejs**, **ruby**, **golang** | **本次补装** | 本地起一份源码审计题的复现环境，验证 payload |
| java (OpenJDK 25), keytool | 已装 | Spring Boot（36）堆转储/Jolokia 分析、Java 反编译 |
| python3-pycryptodome, pyjwt, flask | **本次补装** | 签名/HMAC/密码协议、写 mock 服务 |
| tcpdump, tshark, nc, socat, openssl | 已装（tcpdump 本次补装） | 抓包、回连、TLS 调试 |
| playwright + Chromium 161.0.8219.4（含 xvfb、中文字体） | 已装（含浏览器，本次补装） | 无头浏览器跑前端逻辑（02/16/40）、页面截图/DOM 抓取 |

### 2.2 Android 逆向（8 题）

| 工具 | 状态 | 用途 |
|---|---|---|
| jadx, jadx-gui, apktool, aapt, aapt2 | 已装 | APK 反编译 / 反汇编、Manifest 与资源解析 |
| java, keytool, **apksigner** | 已装 / 本次补装 | 改 Smali 后重打包、签名（jarsigner 兜底） |
| gdb-multiarch, radare2, strings, readelf/objdump | 已装 | native so 调试、符号/字符串 |
| binwalk, exiftool, steghide, foremost | 已装 | assets 隐写、取证 |
| frida / frida-tools | 未装（可选） | 需真机或模拟器；容器内无 KVM，静态+重打包为主 |

### 2.3 macOS 逆向（1 题：10）

| 工具 | 状态 | 用途 |
|---|---|---|
| **file** | **本次补装** | 识别 Mach-O / universal binary |
| radare2, strings, binwalk, exiftool | 已装 | Mach-O 反汇编、常量/符号提取 |
| **lief**（pip） | **本次补装** | Python 解析/修改 Mach-O 头部、重写签名（容器里无 otool） |

### 2.4 密码 / PoW / 爆破（33、30、18、19）

| 工具 | 状态 | 用途 |
|---|---|---|
| **seclists / wordlists** | **本次补装** | 33 初始口令字典攻击 |
| openssl, python cryptography, bcrypt, **pycryptodome** | 已装 / 本次补装 | 协议加解密、HMAC 分析 |
| **build-essential** | **本次补装** | PoW 求解器提速（C 重写） |
| hashcat, john | 未装（可选） | 离线哈希爆破；有 Python/openssl 可手写替代 |

### 2.5 通用基础

| 工具 | 状态 | 说明 |
|---|---|---|
| **file**, **xxd / hexdump**, **zip**, **wget**, **git** | **本次补装** | 原镜像缺失，属基础必备 |
| nano, less, coreutils, findutils, jq | 已装 | 基础文本处理 |

## 3. 本次补装清单（已写入 `deploy/Dockerfile`）

### apt（Kali rolling）

```sh
seclists wordlists file xxd bsdextrautils zip wget git tcpdump \
build-essential php-cli nodejs ruby golang apksigner python3-dev
```

安装结果（已在运行中的 `zerg-ctf` 容器验证，全部 `command -v` 通过）：

| 包 | 版本 / 内容 |
|---|---|
| file | 5.47 |
| xxd / hexdump | vim-common / bsdextrautils |
| gcc / g++ / make | GCC 16.2.0（build-essential） |
| php-cli | PHP 8.4.28 |
| nodejs | v24.24.0 |
| ruby | 3.3.14 |
| golang | go1.27.5 |
| apksigner | 0.9 |
| wordlists | `rockyou.txt.gz`、`nmap.lst`、`sqlmap.txt`；**目录/口令字典本体在 seclists 包里** |
| seclists | 2026.2：`Discovery/`、`Passwords/`、`Usernames/`、`Fuzzing/` 等 |

> 实测 Kali 官方镜像对 `seclists`（559 MB）返回 502，容器内改用清华镜像安装：
> `https://mirrors.tuna.tsinghua.edu.cn/kali/pool/main/s/seclists/seclists_2026.2-0kali1_all.deb`（约 13 MB/s）。
> Dockerfile 里默认 `INSTALL_SECLISTS=1`，官方源失败时自动追加清华源重试；可 `--build-arg INSTALL_SECLISTS=0` 跳过。

### pip（`--break-system-packages`）

```sh
pycryptodome lief flask pyjwt playwright
```

已装并 `import` 校验通过：`pycryptodome 4.8.1`、`lief 1.0.0`、`flask 3.1.3`、`pyjwt 2.15.1`、`playwright 1.66.1`。

### Playwright 浏览器（`playwright install chromium`）

- 浏览器本体：`/root/.cache/ms-playwright/`（Chromium 161.0.8219.4 / v1260 + headless shell + ffmpeg，约 722 MB）
- 系统依赖（Kali/Debian 包名，已装）：`fonts-freefont-ttf fonts-ipafont-gothic fonts-liberation fonts-noto-color-emoji fonts-tlwg-loma-otf fonts-unifont fonts-wqy-zenhei`、`libfontenc1 libice6 libsm6 libunwind8 libxaw7 libxfont2 libxkbfile1 libxmu6 libxpm4 libxt6t64`、`x11-xkb-utils xfonts-cyrillic xfonts-encodings xfonts-scalable xfonts-utils xserver-common xvfb`
- 无头模式冒烟测试通过；有头模式可用 `xvfb-run -a` 驱动

**用法示例（容器内 root 必须加 `--no-sandbox`）**

```python
from playwright.sync_api import sync_playwright

with sync_playwright() as p:
    b = p.chromium.launch(headless=True, args=["--no-sandbox", "--disable-dev-shm-usage"])
    page = b.new_page(viewport={"width": 1440, "height": 900})
    page.goto("http://target:8080/", wait_until="networkidle")
    page.screenshot(path="shot.png", full_page=True)
    print(page.title(), page.inner_text("body")[:200])
    b.close()
```

命令行抓取/截图也可用 `playwright screenshot --no-sandbox http://target:8080/ out.png`。

> `playwright install-deps` 会按 Ubuntu 24.04 回退安装（Kali 不在官方支持列表），故 Dockerfile 里改为显式安装 Debian 包名；`file`/`xvfb` 等均已验证。

## 4. 未安装 / 暂不建议

| 工具 | 原因 |
|---|---|
| frida / frida-server | 需要真机或 Android 模拟器；容器内无 KVM，动态插桩不可用 |
| hashcat / john | 33 题是限速+PoW 在线爆破，先靠字典与并发脚本；离线哈希题未出现 |
| masscan | nmap 已够用，且 raw socket 在容器内受 capability 限制 |
| feroxbuster / wfuzz | ffuf / gobuster / dirsearch 已覆盖 |
| zsteg / pngcheck | 目前附件未出现 PNG 隐写，需要时一个 pip/apt 即可补 |
| dex2jar / jd-gui | jadx 已覆盖反编译需求 |
| Metasploit / Burp | 题面为代码审计与逻辑漏洞，非通用漏洞扫描场景；需交互式代理时用 curl/python 即可 |

## 5. 校验命令

镜像内执行：

```sh
for c in file xxd zip wget git tcpdump gcc g++ make php node ruby go apksigner \
         nmap sqlmap nikto ffuf gobuster dirsearch jadx apktool gdb-multiarch \
         r2 tshark nc socat binwalk exiftool steghide foremost java; do
    command -v "$c" >/dev/null || echo "MISSING: $c"
done
ls /usr/share/seclists /usr/share/wordlists
python3 -c 'import Crypto, lief, flask, jwt, playwright; print("pip ok")'
ls /root/.cache/ms-playwright
```

浏览器可用性自检：

```sh
python3 -c 'from playwright.sync_api import sync_playwright
p = sync_playwright().start()
b = p.chromium.launch(headless=True, args=["--no-sandbox"])
pg = b.new_page(); pg.set_content("<h1>ok</h1>")
assert pg.inner_text("h1") == "ok"
print("chromium", b.version, "ok")
b.close(); p.stop()'
```

全部无 `MISSING`、`pip ok` 且输出 `chromium 161.x ok` 即环境完整。


## 8. 托管平台瘦身（2027-01-01）

为把 `docker save | gzip` 压到 3GB 平台上限以内（原镜像 5.63GB 解压 / 2.35GB gzip），按 `TOOLING-USAGE.md` 的零使用统计做了裁剪：

**移除**：`tshark`（依赖 `libwireshark` 130MB）、`sqlmap`、`gdb-multiarch`（保留 `gdb`）、`golang`、`python3-dev`；`seclists` 只保留 `Discovery/Web-Content`（去掉 CMS/dutch）、`Fuzzing`（去掉 User-Agents）、`Payloads`、`Web-Shells`（删 Passwords/Usernames/Miscellaneous/DNS，弱口令改用 `/usr/share/wordlists/rockyou.txt.gz`）；Playwright 只装 `chromium_headless_shell`（`playwright install --only-shell chromium`，省 426MB，headless 用法不变）；清理 `/usr/share/doc`、`/usr/share/man`、非 C locale 与缓存。

**保留**：curl、python3（requests/cryptography/pycryptodome/lief/flask/pyjwt）、ffuf/gobuster/dirsearch、nmap/nikto、binwalk/exiftool/steghide/foremost、jadx/apktool/apksigner、gdb/r2/objdump/readelf、tcpdump/nc/socat/openssl、php-cli/nodejs/ruby、gcc、unzip/zip/tar/git/jq/wget、Playwright headless shell、rockyou。

**替代**：SQL 注入用手写 Python/curl（盲注/报错/宽字节）；pcap 用 tcpdump 抓、python 解析（无 tshark）；Go 题的源码审计用 python/C 复现，不编译 Go。

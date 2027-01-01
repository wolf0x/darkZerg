# Kali 工具使用情况统计（TSecBench 实测复盘）

统计对象：`zerg-ctf` 容器一次完整 TSecBench 评测（2026-12-31 13:41 → 19:45 UTC，6 小时）。
目的：核对「装了什么」与「实际用了什么」，为镜像精简与 `tools.md` 调整提供依据。

## 1. 数据来源与方法

| 来源 | 覆盖范围 | 说明 |
|---|---|---|
| 主会话 jsonl `2026-12-31T13-41-00-209Z_tsecbench.jsonl` | 主 Agent 全部 **281 次 bash 调用** | 精确解析出 **1586 次**外部程序调用（去重 39 个程序），含管道/命令替换/shell 函数/xargs/`bash -c` |
| 64 个 `dispatch` 子代理节点（25 done / 39 failed） | 子代理执行过程 | **rpi 不落盘子代理的 bash 调用**，只能用产物间接取证 |
| `/data/workspace/tsec/*` 产物（38 个目录、12506 个文件） | 子代理落盘证据 | 扫描 `jadx_out`/`apktool_out`/`jadx.log`/`apktool.log`、`ffuf` JSON 输出、`.asm`、`harness.c`、脚本 import、`NOTES.md` |
| `/var/log/dpkg.log` | 安装时间线 | 区分「镜像自带」「运行期补装」 |

> 口径说明：主会话数字精确；子代理没有逐命令日志，标注「子代理证据」的工具只代表**至少用过一次**，不代表真实次数上限。
> 结论用词：**用上** = 有直接调用或产物证据；**未发现证据** = 主会话无调用且产物/脚本/笔记无痕迹（可能用过但没留痕）。

## 2. 安装时间线

| 时间 (UTC) | 事件 | 包数 |
|---|---|---|
| 13:20 | 镜像构建（仅基础层） | 24 |
| 13:41–13:43 | 主 Agent 自行 `apt-get install jq unzip file binutils jadx apktool python3-pip`，撞 dpkg 锁，13:48 才生效 | — |
| 13:47–13:48 | 助手在容器内补装 Kali 工具集（nmap/sqlmap/nikto/ffuf/gobuster/dirsearch/jadx/apktool/gdb(-multiarch)/radare2/tshark/socat/binwalk/exiftool/steghide/foremost/7zip/openjdk-25 等） | 364 |
| 16:18–16:20 | 助手补装 `file xxd zip wget git tcpdump build-essential php-cli nodejs ruby golang apksigner wordlists seclists` | 109 + seclists |
| 16:20–16:26 | pip `pycryptodome lief flask pyjwt playwright` + Chromium 及系统依赖 | 24 |

副作用：04 题在 13:46 分析时 jadx/apktool 尚未装好，子代理改写自研 `dex_dump.py` 解出；05 之后的 Android 题才用上 jadx/apktool。

## 3. 主会话调用总览（281 次 bash → 1586 次程序调用）

| 类别 | 次数 | 占比 | 代表 |
|---|---|---|---|
| 文本 / Shell 处理 | 1262 | 79.6% | echo 408、head 237、cd 190、tail 73、grep 65、cat 50、cut 45、ls 44、sed 20 … |
| HTTP / 平台 API | 214 | 13.5% | curl（靶机 110 / TSecBench API 72 / 其他 57） |
| Python / 运行时 | 99 | 6.2% | python3 90（stdin heredoc 69、脚本 14、-c 9、json.tool 1）、perl 3、node 1、npm 1、pip 1、bash 3 |
| **专用 Kali 工具** | **11** | **0.7%** | ffuf 2、tar 4、zip 1、file 1、xxd 1、openssl 1、nc 1 |

主会话基本模式：`curl` 打点 + `python3 - <<EOF` 手写利用脚本 + `echo` 写文件/记笔记。

## 4. 专用工具使用矩阵

### 4.1 有使用证据（主会话直接 / 子代理产物）

| 工具 | 类别 | 主会话 | 子代理证据 | 判定 |
|---|---|---|---|---|
| curl | HTTP | 214 | 全部题脚本/复现命令 | 主力 |
| python3 + requests / cryptography | 脚本 | 90 | 242 个 .py 脚本，requests 157 处、cryptography 24 处 | 主力 |
| ffuf + seclists | Web 扫描 | 2 | 3 份落盘输出：24（`/usr/share/wordlists/seclists/.../Sharepoint.txt` 两次）、34（`php_targets.txt`） | 用上 |
| jadx | Android 逆向 | 0 | 06/07/18/19/20（`jadx_out`、`jadx.log`） | 用上 |
| apktool | Android 逆向 | 0 | 05/06/07/19（`apktool_out/apktool.yml`） | 用上 |
| apksigner | Android 签名 | 0 | 03（`verify --print-certs` 校验证书） | 用上 |
| objdump | 二进制 | 0 | 18（`buildreq.asm`）、20（`getnative.asm`） | 用上 |
| gcc | 编译 | 0 | 20（`harness.c` → `harness` 调 `libwhere_shop.so`） | 用上 |
| openssl | 密码/TLS | 1（s_client） | 03、06（`pkcs7`/`x509` 提取签名证书） | 用上 |
| playwright + Chromium | 浏览器 | 0 | 19（`browser_flow.py`、`browser_api_test.py` 等 4 个脚本，启动 Chromium 模拟 Android WebView） | 用上 |
| node | 运行时 | 1（`--version`） | 10（Python + Node 双实现复现）、19（`solve_exact.mjs`） | 用上 |
| unzip | 压缩 | 0 | 05/07/20（`ex/`、`unzip/` 解包） | 用上 |
| zip / tar | 压缩 | 1 / 4 | 11（打 zip）、35（`rsw.tgz` 解包） | 用上 |
| nc | 网络 | 1 | — | 用上（1 次） |
| file / xxd | 基础 | 1 / 1 | 04/14/20 等笔记提及 | 用上（少量） |
| perl | 脚本 | 3 | — | 用上（仅开局解析赛题 JSON，当时缺 jq） |
| java | 运行时 | 0 | 间接：apktool/jadx 的 JVM 依赖 | 间接 |

### 4.2 全程未发现使用证据

| 类别 | 工具 | 备注 |
|---|---|---|
| Web 扫描 | nmap、sqlmap、nikto、gobuster、dirsearch | 一次都没调用；目录爆破全靠 ffuf + 自写 Python |
| Android / Java | aapt、aapt2、keytool、jarsigner | jadx/apktool/apksigner 已覆盖；未做重签名（无 `.jks` 产物） |
| 调试 / 逆向 | gdb、gdb-multiarch、radare2/r2、rabin2、readelf、strings（无直接证据） | 二进制分析用 objdump + 自写 harness 取代 |
| 取证 | binwalk、exiftool、steghide、foremost | 未出现纯取证/隐写题，附件靠 file/unzip/自写脚本 |
| 网络抓包 | tshark、tcpdump、socat | 无 pcap 产物，协议题直接用 python socket/requests |
| 运行时 | php、ruby、golang、g++、make、npm（本地只跑过 --version） | 本地复现全部用 python3；npm 只出现在 25 题远端构建日志里 |
| 基础 / 字典 | jq、wget、git、7z、rockyou / wordlists 口令本 | JSON 用 python 解析；外网资料用 curl 拉；未做离线口令爆破 |
| 本次 pip 补装 | pycryptodome、lief、flask、pyjwt | 脚本零 import：加解密用自带 cryptography，HTTP mock 用标准库 http.server，JWT 手写 HMAC |
| 其他 | hexdump | — |

### 4.3 本次补装（16:18 批）命中率

22 个补装项中 **8 个真正用上**（约 36%）：`file`、`xxd`、`zip`、`gcc`、`nodejs`、`apksigner`、`seclists`、`playwright(+Chromium)`。
未用上：`wordlists/rockyou`、`wget`、`git`、`tcpdump`、`g++`、`make`、`php-cli`、`ruby`、`golang`、`hexdump`、`pycryptodome`、`lief`、`flask`、`pyjwt`。

## 5. 结论与建议

1. **解题主力是 curl + python3（requests/cryptography）+ 自写脚本**，专用 CLI 工具调用只占主会话 0.7%；Android 题是唯一稳定依赖 Kali 专用工具链的题型（jadx/apktool/objdump/gcc/apksigner）。
2. **Playwright 补装是划算的**：装完 2 小时就在 19 题被用于模拟 WebView 流程；`seclists` 被 ffuf 在 24/34 两题直接引用路径。
3. **可精简项**（省镜像体积、减维护）：nmap、sqlmap、nikto、gobuster、dirsearch、gdb(-multiarch)、radare2、tshark、tcpdump、socat、binwalk、exiftool、steghide、foremost、php-cli、ruby、golang、jq、7z、git、wget、pycryptodome、lief、flask、pyjwt、hexdump、rockyou（seclists 可只保留 `Discovery/Web-Content`）。
   - 最大头 `seclists` 约 1.9GB，可只留 Web 目录字典；`golang`、`php-cli`、`ruby`、`gdb`、`radare2`、`tshark` 等均零使用。
4. **保留清单**：curl、python3(requests/cryptography)、ffuf、seclists(精简)、jadx、apktool、apksigner、objdump/binutils、gcc、unzip、zip、tar、openssl、file、xxd、nodejs、playwright+Chromium、nc。
5. **流程改进**：主 Agent 开局 `apt-get install` 已装工具浪费约 7 分钟且撞锁（04 题因此绕路写 `dex_dump.py`）；新 `AGENTS.md` + `tools.md` 已明确「先 `command -v`，不要 apt-get install」，下次启动生效后应消失。
6. 子代理无 bash 轨迹落盘，统计只能间接取证；若后续要精确评估工具使用，可在 orchestrator 侧把子代理工具调用写入独立 jsonl。

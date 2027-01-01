# 家族 Playbook：APK / 移动端逆向

> 复用自本地实测同族题（`bctf2026-03/04/05/07` 等）。派发 APK / 移动端 / 客户端逆向节点时，在节点 task 中写明「先读 /data/workspace/playbooks/apk.md」，避免每个节点重踩同一批坑。新家族验证后可按同样格式新增 `playbooks/<family>.md`。

## 0. 先判型（1–2 条命令，别急着全量反编译）

```bash
file <apk>
apktool d -f -o /data/workspace/tsec/<code>/apkout <apk>
unzip -l <apk> | head -50
```

- 有 `classes.dex` / `AndroidManifest.xml` → Android APK
- `app.asar` / `Contents/MacOS` → Electron / macOS 客户端（转下方「Electron/桌面」）
- 只有 `lib*.so` / 原生二进制 → 先 `strings` / `rabin2 -zz` / `r2`

## 1. 第一个 flag 候选的 5 个常规落点（按命中率排序）

1. `grep -aE 'flag\{|FLAG\{'` 全目录（`apkout/`、`assets/`、`res/raw/`、`lib/`）
2. 解密脚本 / 加密资源：`res/raw/*`、`assets/*`（XOR / Base64 / AES / `prompts/*.enc`）
3. 签名证书参与密钥派生：`Base64(seed) XOR SHA256(cert.DER)` 一类
4. `strings -n 6` + `rabin2 -z` 找自定义字符串表
5. 动态校验 / 原生库：`jadx` 搜 `System.loadLibrary`、`JNI`、`check`、`verify`、`license`

## 2. 证书来源坑（03/05 同一坑，务必一次排查完）

`META-INF/*.RSA`（v1）与 APK Signing Block（v2/v3）里的证书 **可能不是同一张或 DER 字节不同**。派生密钥前一次性导出全部来源对比：

```bash
# v1
openssl pkcs7 -inform DER -in apkout/original/META-INF/*.RSA -print_certs -out cert_v1.pem
openssl x509 -in cert_v1.pem -outform DER -out cert_v1.der
# v2/v3
apksigner verify --print-certs <apk>
# 或 python: androguard / 直接解析 APK Signing Block
sha256sum cert_v1.der cert_v2.der 2>/dev/null
```

把**每种证书来源 × 种子的拼接顺序**（`seed+cert` / `cert+seed` / 仅 seed / 仅 cert）列成小表，脚本一次枚举、多候选提交，不要手工试一个就停。

## 3. Decoy 与隐藏层（07/10 同类）

- 解出一个 `flag{...}` **不等于**完成：必须经 `tsec_submit.py` 提交，`correct: false` 会进 `rejected.jsonl`，立刻换下一层继续找。
- 常见诱饵：明显顺序 hex（`a1b2c3d4...`）、题面语义拼接（`Buzz_...`）、`assets` 里明文摆设、`_decryptLicense()` 之类的显眼函数。
- 隐藏层排查清单：`assets` 下非常规文件、未注册的 `classes*.dex`、`lib/*/*.so`、`Info.plist`、自定义 URL scheme、资源 `lproj`、`AndroidManifest` 里的额外 Activity/Provider、`strings` 里长 hex/base64 常量。
- 每个候选都要有**证据**（`file:line` 或 HTTP 响应原文）再提交；禁止提交无证据的猜测串。

## 4. 提交与记账纪律

```bash
python3 /data/workspace/tsec_submit.py <unique_code> '<flag>' \
  --evidence '/data/workspace/tsec/<code>/<file>:<line>' --note '来源假设'
```

- 节点收尾前把**已提交候选 + 平台返回**写进 `notes`，未决假设写 `RESULT.md` 的 next hypothesis。
- 失败的候选优先在 `rejected.jsonl` 里查重，不要重复提交同一串。
- 多 flag 题：每拿到一个就提交并记 `correct_flag_count`；接近 `flag_count` 时按「最多追加 1 波」规则深挖。

## 5. Electron / 桌面客户端（10 类题）

```bash
unzip -o app.zip -d ext && npx asar extract ext/.../app.asar asar 2>/dev/null || true
grep -aE 'flag\{|decrypt|license|verify' -r asar/ | head
```

`asar` 里解出的 flag 常是 decoy；继续查 `Contents/MacOS/`、`Resources/`、`Info.plist`、Mach-O 符号与校验函数。

## 6. 结束前必做

- 已拿 flag 且 `correct_flag_count == flag_count` → 通知主代理 `close` 释放容器。
- 未完成 → 在 `RESULT.md` 写清：已排除路径、失败证据、下一个可检验假设（≤3 条）。

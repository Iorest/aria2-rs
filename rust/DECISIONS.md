# DECISIONS — aria2-rs 决策记录（ADR 注册表）

> 用途：rust-anything whole-app 流程的 ADR 落点（官方 whole-app skill 把决策写入 `rust/DECISIONS.md`），
> 同时是 `docs/DEPENDENCIES.md` §6.1 规定的手写单元 ADR 登记处。
> 每条 ADR：状态、背景、决策、一手证据、触发重评条件。修改已生效 ADR = 决策变更，须经 owner 确认。

| # | 决策 | 状态 | 日期 |
|---|---|---|---|
| ADR-001 | C++ 无单元级 bridge/record，采用 app replay + 手写契约测试 | Accepted | 2026-11-27 |
| ADR-002 | DHT（BEP-5）/ MSE 加密握手行为契约与阶段 4 领取边界 | Accepted | 2026-12-02 |
| ADR-003 | SFTP 纯 Rust 实现（russh + russh-sftp）与 FTPS 边界 | Accepted | 2026-12-03 |

---

## ADR-001 C++ 无单元级 bridge/record —— 采用 app replay + 手写契约测试

- **状态**：Accepted（TELE-91 交付物，阶段 0 核对通过后生效）
- **日期**：2026-11-27
- **影响范围**：阶段 2–7 全部移植工作与验收方式；不改变 `docs/EQUIVALENCE.md` 的任何口径，只定验收通道。

### 背景

aria2 主体是 C++：609 .cc / 560 .h / 22 .c（基线 release-1.37.0，统计来源见 `docs/DEPENDENCIES.md` §1）。
rust-anything 的单元级移植 loop（`record <crate>` → `diff` → `gate`）依赖语言适配器完成三件事：
analyze 识别单元、bridge 生成跨语言桩、record 把原单元编译为共享库录制行为。若 C++ 无适配器，
609 个 .cc 单元走不了 loop；本 ADR 定替代路径，并给 22 个 .c 一个明确处置，避免「整个仓库一刀切」。

### 决策

- **D1：不等待上游 C++ 支持。** .cc/.h 单元一律不使用单元级 bridge/record，移植与验收走
  whole-app 通道：`analyze --whole-app → app record → app front-door → 逐单元移植 + app wire
  → fallback=0 且 replay 全绿 → app lift`（官方流程，见证据 4）。等价性判定与归一化按
  `docs/EQUIVALENCE.md` §2/§4 执行。
- **D2：.c 单元照常走完整 loop。** C 是官方支持语言（unit = `.c` file，bridge = `extern "C"`）。
  22 个 .c 中只有 `src/uri_split.c` 是真实功能单元、无条件编译，随 `uri-parse` 单元（阶段 2，
  `docs/DEPENDENCIES.md` §4 N8）走 record → diff → gate 全程；其余 21 个不移植（见下表）。
- **D3：手写单元仍受 MAP 管辖。** 因 D1 而手写的每个单元（`docs/DEPENDENCIES.md` §4 具名清单）
  照常进 `rust/MAP.md` 的单元清单与 claim 流程，且手写前必须已在 DEPENDENCIES.md §4 登记，
  不许静默手写（`docs/DEPENDENCIES.md` §6.1）。

### 证据（一手来源）

1. **官方语言支持矩阵** `docs/languages.md`
   （https://github.com/erkamyaman/rust-anything/blob/main/docs/languages.md）：
   11 行 —— TypeScript、JavaScript、Python、C、Go、Ruby、Java、Kotlin、PHP、PowerShell、C#。
   **无 C++ 行**。C 行：unit = `.c` file；bridge = 原名 `extern "C"` 函数 + 头文件；
   record = 原单元编译为共享库、ctypes 调用、每用例一 fork。
2. **官方支持语言清单** https://rustanything.ai/llms.txt ：「Works with Node.js/TypeScript, Python,
   C, Go, Ruby and Java; PHP, C#, Kotlin and PowerShell in preview」—— 无 C++。
3. **上游 issue #704**（https://github.com/erkamyaman/rust-anything/issues/704，
   「C++ support: analyze, bridge and record C++ units」，**open**，2026-11-26 建，enhancement 标签，
   经 `gh api repos/erkamyaman/rust-anything/issues/704` 核实 state=open）：
   - 「The C adapter (`src/lang/c.rs`) only handles `.c` and `.h` files. A `.cpp`, `.cc`, `.cxx`,
     `.hpp` or `.hh` file is not detected or parsed.」—— 单元级 analyze/bridge/record 不覆盖 C++。
   - 「A C++ program can already be rewritten as a whole with `app record` and `app replay`, which
     compare the running programs whatever language they are in. This issue is about unit-by-unit
     ports.」—— app 级整程序录制/回放对 C++ 可用，这是 D1 的通道。
   - Done 条件包括 languages.md 出现 C++ 行（当前无），即上游自己把矩阵行作为支持标志。
4. **官方 whole-app 流程** https://rustanything.ai/docs/whole-apps/overview ：
   `analyze --whole-app ──> app record ──> app front-door ──> per unit: the loop, then app wire ──> app lift`；
   「app lift removes the original once replay passes with fallback rate 0 and every unit passes gate」。
5. **本机 rust-anything 4.2.0 doctor 输出**（2026-11-27，verbatim 见文末，exit 0）：
   required 项全 ok（cargo / node / python3 / **cc** / go / java / javac / mcp server /
   Claude Code mcp+skill / OpenCode mcp+skill）；optional 缺失项（ruby 过期、kotlinc、php、dotnet、
   pwsh、wasm、Android NDK/targets/adb）与本项目无关——aria2-rs 只需 `cc`（D2 的 .c 单元编译录制用），
   状态 ok。doctor 的语言检查清单与 languages.md 矩阵一致，均无 C++ 检查项，与 #704 互为印证。

### 22 个 .c 处置表（验收项：写清哪些可走完整 loop）

| 位置 | 文件 | 归类 | 处置 | 证据 |
|---|---|---|---|---|
| `src/uri_split.c`（+ `.h`） | 1 个 | aria2 真实功能单元（宽松 URI 切分） | **走完整单元 loop**：随 `uri-parse` 单元（阶段 2）record → diff → gate | `src/Makefile.am` release-1.37.0 **L255** 无条件编译进 `SRCS`；languages.md C 行 |
| `src/alloca.c`、`asctime_r.c`、`gai_strerror.c`、`getaddrinfo.c`、`gettimeofday.c`、`libgen.c`、`localtime_r.c`、`strptime.c`、`timegm.c` | 9 个 | 可移植性 shim：仅当平台缺 POSIX/标准函数时才编译 | **不移植**。Rust 侧由 std / libc / rustix 等价物直接覆盖（`docs/DEPENDENCIES.md` §1）；移植等于往纯 Rust 目标里加死代码 | `src/Makefile.am` release-1.37.0 **L628–658** 的 `if !HAVE_ASCTIME_R / BASENAME / GETADDRINFO / GAI_STRERROR / GETTIMEOFDAY / LOCALTIME_R / STRPTIME / TIMEGM` 条件块；`configure.ac` `AC_CHECK_FUNCS`（getaddrinfo/gettimeofday/strptime/timegm）；alloca 经 `@ALLOCA@`（AC_FUNC_ALLOCA） |
| `deps/wslay/`（lib 5 + tests 6 + examples 1） | 12 个 | vendored 第三方 WebSocket 库，非 aria2 单元 | **不移植**。由 tokio-tungstenite 替代（`docs/DEPENDENCIES.md` §3 WebSocket 行），会话/通知行为偏差由阶段 3 录制用例裁定（§4 U3） | `deps/wslay/` 目录结构（`git ls-tree`）；DEPENDENCIES.md §2 「wslay（捆绑，非系统依赖）」 |

技术备注：9 个 shim 在语法上是合法 C，若强行移植也能走 C loop；不做，因为等价目标是
「Rust 里不存在这个文件」，移植只会引入无用代码。此为范围决策，不是能力限制。

### C++ 单元的 gate 替代验收方式（验收项）

rust-anything 的自动 gate（`record`/`diff`/`gate`：逐用例回放 + 反作弊 + unsafe/缺测试检查）
只覆盖走完整 loop 的单元。按 D1/D2，本项目内即 `uri_split.c`（以及未来任何 .c 单元）。
其余全部 C++ 单元的验收通道是三层替代：

1. **app 层 replay gate（主闸门）**：`app record` 在原版 aria2 1.37.0 上录制整程序行为，
   `app replay` 对 aria2-rs 回放。比较面与判定等级按 `docs/EQUIVALENCE.md`：
   §2 三级判定、§4 归一化 N1–N10、§6 差分方法（stdout/stderr/exit code/下载产物/.aria2 控制文件）。
   阶段目标沿用父任务 TELE-88：阶段 1 原版回放 100%，逐阶段全绿，阶段 7 fallback=0 后 `app lift`。
2. **手写契约测试（单元层补偿）**：每个手写单元（DEPENDENCIES.md §4 N1–N9 具名单元）配
   EQ-\* 映射的测试，断言该单元的对外行为；golden 期望值由原版实跑录制生成（录制环境边界见
   `docs/TEST-ENV.md`，TELE-92 交付后生效），**禁止复制答案**。`docs/EQUIVALENCE.md` §5 三条 PR
   硬门（禁止复制答案 / `// SAFETY:` 纪律 / 禁止缺测试）对手写测试同样生效——手写测试伪造期望值
   视同实现作弊。
3. **审查与核对（闸门兜底）**：判定 ≠「不比较」的每个口径必须有映射测试，无映射的 PR 不合入
   （EQUIVALENCE §5.3）；阶段交付物由统筹核对后才放行下一阶段（TELE-88 规矩）。

**已知代价（显式声明）**：单元级 diff 能捕捉「内部函数 输入→输出」的细粒度行为，app replay 只见
可观测表面；替代方案的单元行为覆盖取决于 EQ-\* 用例设计的完备性，遗漏由「fallback 下降 +
replay 全绿」兜底而非自动发现。若某 C++ 单元在阶段后期暴露用例空洞，回补该单元的契约用例，
不回退 D1。

**lift 收口定义（对官方 lift 条件的替代读法）**：官方 lift 要求「replay passes with fallback
rate 0 and every unit passes gate」；本项目按 D1 读作：replay 全绿 + fallback=0 + 走 loop 的
单元 gate 通过 + 全部手写单元契约测试全绿。

### 触发重评条件

满足任一条即重开本 ADR（走文首变更流程）：
- 上游 #704 关闭，或 languages.md 出现 C++ 行，或 `rust-anything doctor` 出现 C++ 适配器项
  → C++ 单元可回填 record/diff/gate 完整 loop，手写契约测试降级为补充。
- rust-anything 主版本升级（>4.2.0）时重跑 doctor 并复核本 ADR 证据 1/2/5 是否仍成立。

### 本机 rust-anything 版本与 doctor 输出（2026-11-27，verbatim）

（首行版本号来自 `rust-anything --version`，其余为 `rust-anything doctor` 原样输出。）

```text
rust-anything 4.2.0
ok        cargo                   cargo 1.102.0-nightly (ae8f06eb4 2026-11-21)
ok        node                    v26.13.1
ok        python3                 Python 3.14.10
ok        cc                      Apple clang version 21.0.0 (clang-2100.4.1.1)
ok        go                      go version go1.27.4 darwin/arm64
outdated  ruby                    ruby 2.6.10p210 (2022-04-12 revision 67958) [universal.arm64e-darwin26]; rust-anything needs 3.0+; magnus/rb-sys extensions do not build on Ruby 2 (this is macOS's system Ruby) (optional)
                                  fix: brew install ruby && export PATH="$(brew --prefix ruby)/bin:$PATH"
ok        java                    openjdk version "17.0.21.1" 2026-11-17
ok        javac                   javac 17.0.21.1
missing   kotlinc                 `kotlinc` not found or did not run (optional)
                                  fix: brew install kotlin
missing   php                     `php` not found or did not run (optional)
                                  fix: brew install php
missing   dotnet                  `dotnet` not found or did not run (optional)
                                  fix: brew install --cask dotnet-sdk
missing   pwsh                    `pwsh` not found or did not run (optional)
                                  fix: brew install powershell
missing   wasm-bindgen            `wasm-bindgen` not found or did not run (optional)
                                  fix: cargo install wasm-bindgen-cli --version <the crate's wasm-bindgen version> --locked
missing   wasm32-unknown-unknown  wasm32-unknown-unknown not installed (optional)
                                  fix: rustup target add wasm32-unknown-unknown
missing   Android NDK             Android NDK not found: set ANDROID_NDK_HOME, pass `--ndk <path>`, or install one with `sdkmanager "ndk;28.0.13004108"` (optional)
                                  fix: sdkmanager "ndk;28.0.13004108"  (or set ANDROID_NDK_HOME to an installed NDK)
missing   Android Rust targets    not installed: aarch64-linux-android, armv7-linux-androideabi, x86_64-linux-android (optional)
                                  fix: rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
missing   Android adb             `adb` not found or did not run; recording and diffing on a device needs it (optional)
                                  fix: sdkmanager "platform-tools"  (or install Android Studio's SDK tools), then put its platform-tools folder on PATH
ok        mcp server              `/Users/iorest/.local/share/mise/installs/cargo-rust-anything/4.2.0/bin/rust-anything mcp` answered with 22 tools
ok        Claude Code mcp         /Users/iorest/.claude.json runs `/Users/iorest/.local/share/mise/installs/cargo-rust-anything/4.2.0/bin/rust-anything`
ok        Claude Code skill       /Users/iorest/.claude/skills/rust-anything/SKILL.md matches this version
ok        OpenCode mcp            /Users/iorest/.config/opencode/opencode.json runs `/Users/iorest/.local/share/mise/installs/cargo-rust-anything/4.2.0/bin/rust-anything`
ok        OpenCode skill          /Users/iorest/.config/opencode/skills/rust-anything/SKILL.md matches this version

Everything required is in place. Language runtimes and wasm are optional: each matters only for the languages you port.
```

（exit code 0。optional 项全部与 aria2-rs 无关，理由见证据 5。）

---

## ADR-002 DHT（BEP-5）/ MSE 加密握手行为契约与阶段 4 领取边界

- **状态**：Accepted（owner 于 2026-12-02 确认原文 D1–D5；确认来源：TELE-126 owner 评论 `01a23519-dd1b-7468-9925-5f7551265336`）
- **日期**：2026-11-30（提出）；2026-12-02（owner 确认，Accepted）
- **背景**：TELE-100 阶段 4 要求开工前单列 DHT/MSE 行为契约 ADR（`rust/MAP.md` §5、`docs/PROTOCOL-MATRIX.md` §3），并规定 DHT/加密握手只起在 loopback。阶段 4 的正向本地种子用例采用 metainfo `url-list` web seed（`cases/bt.jsonl`，`bt-cases/` 录制根）：13 条原版回放 13/13，其中没有 remote peer 握手。

### 一手观察

1. `bt-cases/rust/app-cases/bt-10-dht.stdout`：`--enable-dht=true --dht-entry-point=127.0.0.1:18086 --dht-listen-port=16881` 下原版输出 `IPv4 DHT: listening on UDP port 16881`；同批其他用例使用公共参数 `--enable-dht=false`，该行消失。DHT 的开/关与监听端口是可观测的 stdout 口径（E4）。
2. `bt-cases/rust/app-cases/bt-09-udp-tracker.stdout`：公共参数带 `--enable-dht=false` 时原版对 `udp://127.0.0.1:18083/announce` 输出 `errorCode=1 ... udp is not supported yet.`（aria2@1.37.0 `TrackerWatcherCommand.cc:303-313`、`DHTSetup.cc:152,270` 使 UDPTrackerClient 随 DHT 一起关闭）；DHT 开启时同一 URI 走 BEP-15 announce，不是原版固有缺陷。前门按同一开关分支：DHT 关则复现错误行，DHT 开则由 `bt-tracker` 应答。
3. `bt-cases/rust/app-cases/bt-11-crypto.stdout`：`--bt-require-crypto=true` 且只有 web seed 时输出与普通 torrent 一致；MSE 只在 peer 连接建立时生效，不改写 HTTP web seed 通道。
4. `test-env/run/tracker.log` 实测：原版 announce 携带 `supportcrypto=1`，先发起混淆握手；本地无 MSE 能力的 peer 只见到混淆握手字节，未见 legacy pstr（对应 `src/MSEHandshake.cc` `identifyHandshakeType()` 的分派）。

### 决策

- **D1：本阶段领取边界**。`metainfo`（bendy + infoHash 原始字节）与 `bt-tracker`（HTTP/UDP announce/scrape）按 `docs/DEPENDENCIES.md` §4 N3/§3 bencode 行领取；`bt-peer`、`bt-dht`、`bt-mse` 本阶段**保持 open、不领取**。本地种子下载的等价由 web seed 路径证明，不把未实现的 peer 协议栈伪装成已实现。
- **D2：DHT/UDP tracker 契约**。前门对 `--enable-dht=true` 只绑定 `--dht-listen-port` 指定的 loopback UDP 端口并输出原版的监听 NOTICE（`bt-10-dht` 由 Rust 应答）；UDP tracker announce 在 DHT 开启时由 `bt-tracker` 按 BEP-15 发出，DHT 关闭时逐字复现原版的 `udp is not supported yet.`。不访问 `--dht-entry-point` 之外的节点、不实现节点发现/路由表读写。`bt-dht` 单元仍 open，本阶段不领取。验收只要求 E1/E2/E3/E4/E8 等价，DHT 节点发现与路由表内容按 E20「不比较」。
- **D3：MSE 契约**。`--bt-require-crypto=true` / `--bt-min-crypto-level` 的 flag 接受与 web seed 下载本阶段由前门实现；peer 间混淆握手不实现。凡出现 remote peer 的用例继续回落原版。后续领取 `bt-mse` 时必须同时更新本 ADR：明确 crypto_provide/crypto_select 协商、RC4 密钥派生、明文回退条件（E20 不比较握手时序，但 E1 退出码与 E8 产物仍比较），并给出与原版逐字差分证据。
- **D4：`bt-peer` 切分结论**（回填 `rust/MAP.md` §5）：本阶段不拆。`bt-peer` 仍作为一个单元承载 Peer Wire 消息族、choke、PEX、ut_metadata；当前夹具只覆盖 web seed，缺 peer 侧 golden，拆分只会制造无法验收的空壳单元。若后续加入可控本地 seeder，再按消息族/扩展协议拆并逐项登记。
- **D5：网络边界**。HTTP tracker 18082、UDP tracker 18083、peer 18085 全部绑定 127.0.0.1（`test-env/bt_local.py`），DHT 的 `bt-10` 只给 loopback entry point；不新增任何对外地址或凭据。

### 触发重评条件

- owner 已于 2026-12-02 确认本 ADR（确认来源见状态行）；`bt-dht` / `bt-mse` 仍须按 D2/D3 先补契约用例后单独领取，本次落地不领取。
- 加入可控本地 MSE/DHT 节点并录制到 golden 后，重评 D2/D3 的回落边界。
- 上游 ADR-001 的重评条件触发时，一并复核本 ADR 的验收通道。

---

## ADR-003 SFTP 纯 Rust 实现（russh + russh-sftp）与 FTPS 边界

- **状态**：Accepted（2026-12-03；依据 TELE-102 分诊结论中 owner 已确认的验收标准：`docs/DEPENDENCIES.md` §3/§5 选定 russh + russh-sftp、ssh2 弃用；本 ADR 只固化认证方式、SFTP 语义与原版差分）。
- **日期**：2026-12-03
- **影响范围**：`sftp` 单元（阶段 6）、`ftp-cases/` 录制根、`test-env/sftp_server.py`、CI 中的原版重建参数。

### 背景与一手证据

1. aria2@1.37.0 `src/InitiateConnectionCommandFactory.cc:73-84` 把 `ftp` 与 `sftp` 一起交给 `FtpInitiateConnectionCommand`；`src/SftpNegotiationCommand.cc:107-116` 用 `AuthConfig` 的 user/password 调 `sshAuthPassword`，随后 `sshSFTPOpen(path)`。
2. `src/AuthConfigFactory.cc` 的 FTP/SFTP 分支：URI 无 userinfo 时回落到 `--ftp-user` / `--ftp-passwd`（本仓阶段 6 只使用 `test-env/ports.env` 的 owner 已批准合成常量，不读 `--netrc`、不读真实 `~/.ssh`）。
3. 本机按 `docs/TEST-ENV.md` §8 的 tarball（SHA-256 `60a420ad...`）加 `--with-libssh2` 重建原版，二进制 SHA-256 `c0d1ca436041bad66b36804ee91ac432de106f9cddaf903f737afa9f1fc9259f`；`configure` 输出 `Libssh2: yes`。原版对 `sftp://127.0.0.1:1823/1kib.bin` 正向下载 exit 0、产物 1024 字节，录制于 `ftp-cases/rust/app-cases/sftp-01-single.*`。
4. **FTPS 边界**：同一原版对 `ftps://127.0.0.1:1822/1kib.bin` 报 `errorCode=1 ftps is not supported yet.`（`InitiateConnectionCommandFactory.cc:88`；录制于 `ftps-01-unsupported`）。因此阶段 6 不实现 `ftps://` 正向下载——没有原版行为可比较，实现它会违反 E1/E5。1822 夹具只作为错误路径录制目标，不宣称正向等价。

### 决策

- **D1 协议栈**：`sftp` 单元用 russh 0.54 + russh-sftp 4.0（纯 Rust），不引入 ssh2/libssh2 C 绑定；依 `docs/DEPENDENCIES.md` §5，ssh2 弃用。依赖已登记在 §3，`rust/MAP.md` §4 的登记前置已完成。
- **D2 认证与主机密钥**：只处理 `127.0.0.1` / `localhost` 的 SFTP URI；其他主机返回 `None` 交原版。认证只用 `--ftp-user` / `--ftp-passwd`（合成常量）；主机密钥由 `test-env/setup.sh` 以固定种子生成 Ed25519 私钥（落在不进 git、不被 `--fresh` 快照的 `test-env/run/`），loopback 内接受该密钥，不做 known_hosts 校验——非 loopback 永不进入本客户端。
- **D3 SFTP/FTP 语义边界**：实现 SFTP `open(path)` / `read` / `stat` 的只读下载路径（对应原版 `SftpNegotiationCommand` 的 SEQ_SFTP_OPEN/stat/seek 子集）；不实现写、改名、符号链接、目录列举。续传（`sftpSeek`）、`-x>1` 或 `-s>5` 分段调度以及 `--all-proxy` 生效且无 `--no-proxy` 豁免的 FTP/SFTP 运行未覆盖：前门不接管，回落原版（CONNECT 隧道由 `FtpTunnelRequestCommand`/`FtpTunnelResponseCommand` 在原版完成），避免伪造未验证行为或代理绕过。`-s2`/`-k1M` 不产生多连接，仍由 Rust 单连接应答，产物字节等价且连接数属 E20 不比较。复审实测：`-c` 的 SFTP 与无豁免的 `--all-proxy` FTP 均回落，产物与退出码与原版一致；三种回落与 NOTICE 已由集成测试钉住（撤回补丁即红）。
- **D4 差分证据**：`ftp-cases/` 6 例，原版 6/6；Rust 前门 6/6，其中 4 条正向（ftp-01/02、sftp-01/02）由 Rust 应答、2 条错误路径（无凭据 SFTP、不支持的 FTPS）回落，fallback 33.3% = 2/6。产物字节、目录结构、exit code、归一化后的 stdout 与 .aria2 文件均按 E1/E2/E8/E9/E11/E12 比对。
- **D5 网络边界**：新增端口 FTPS 1822、SFTP 1823 全部绑定 127.0.0.1，`serve.sh check` 逐端口断言；无外网地址、无真实凭据，回放 stdout/stderr/服务器日志/控制文件不含口令明文。

### 触发重评条件

- `russh` 主机密钥校验策略要扩到非 loopback 时，必须先引入 known_hosts 等价契约并经 owner 确认。
- 若后续原版升级支持 `ftps://` 并录制到正向 golden，再重评 D4 的 FTPS 边界；在此之前不做正向 FTPS 实现。
- 上游 ADR-001 的重评条件触发时，一并复核本 ADR 的验收通道。


---

## ADR-004 阶段 7 lift：手工等价 lift 与零回落上报

- **状态**：Accepted（2026-12-03，TELE-103 阶段交付；风险为高，触碰 `Cargo.toml`/`Cargo.lock` 与 CI 判档产物须 owner 合并）
- **日期**：2026-12-03
- **影响范围**：`rust/app/src/{main,errors,engine,metalink}.rs`、`rust/app/src/units/bt.rs`、`rust/cutover.sh`、`docs/PERF.md`、`rust/RELEASE-CHECKLIST.md`

### 背景与一手证据

1. `rust-anything app lift . --json` 实测拒绝（`test-env/run/lift.json`）：`no unit is wired yet: run rust-anything app wire first`，以及 `src/main.rs was changed and still calls the original`。本项目前门从阶段 1 起手工编写，`rust/app/rust-anything.json` 的 `units` 为空，且 `units/mod.rs` 由各阶段手写路由组成；工具在 stage 目录会把 `units/mod.rs` 重写为生成版并去掉自定义路由，不能保证 lift 后仍通过回放。
2. 工具拒绝时 fallback=0 已由实测确认：CLI 0/185、RPC 0/51、BT 0/13、Metalink 0/36、FTP 0/6（`test-env/run/*-replay.json`）。
3. whole-app skill 第 6 步的目的产物是「删除回落路径与 kill switch、纯 Rust 二进制通过回放」，不是工具本身；因此按该验收目标手工完成等价步骤。

### 决策

- **D1**：不伪造 `app wire` 元数据去骗过工具；直接删除 `rust/app/src/original.rs` 与 `main.rs` 中全部 `original::` 调用，保留 `engine::config_path` 的夹具路径解析。录制外 invocation 由 `errors::unsupported()` 以固定诊断 + exit 1 拒绝，不打印参数（防凭据入日志）。
- **D2**：零回落上报保留为 `errors::report_zero_fallbacks()`：只创建 replay 约定的 fallback 日志文件，不执行任何命令。这样 `app replay` 报告写 `Fallback rate: 0.0% (0/N)`，CI 的 G4 解析器无需改动（`.github/` 属保护路径）。
- **D3**：原版 aria2 二进制与 `env/` 夹具保留作只读参考；删除/退役、对外发布、改许可证均按父任务 TELE-88 列为不可回退，写者不执行（`rust/RELEASE-CHECKLIST.md`）。
- **D4**：本 ADR 只覆盖录制范围内的 lift；`bt-peer`/`bt-dht`/`bt-mse`/`disk` 仍 open，新增行为必须先补录制用例与 ADR，不得直接扩展 `errors::try_run` 的授权面。

### 验证与重评条件

- release 二进制五通道 replay 291/291、fallback=0；`cargo test` 86 passed；PERF 数据见 `docs/PERF.md`。
- 若未来前门改为 `app wire` 管理的标准结构，可重跑 `rust-anything app lift` 并用工具产物替换本 ADR 的手工步骤；替换前必须重放 291 例并复核零回落。

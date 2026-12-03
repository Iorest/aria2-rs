# MAP — aria2-rs 移植地图（计划与 claim）

> rust-anything whole-app 流程的会话间载体：目标、ADR 索引、全部单元及状态、claim 规则、未决问题。
> 本文件只做指针，不复制其他文件内容。实测状态由 `rust-anything map --write` 生成到 `rust/PORT_MAP.md`，每个 checkpoint 与本文件对账；PORT_MAP 是实测，MAP 是计划与 claim。
> 状态：初稿（TELE-95，2026-11-27）。引擎/底座单元的最终切分以阶段 1 `rust-anything analyze --whole-app` 的 plan 为准，plan 落地后回填 §3.2。

## 1. 目标

在 rust-anything 录制覆盖的行为范围内，用纯 Rust 实现与 aria2 等价的下载器；原版 aria2 1.37.0 只作只读参考。总目标与阶段闸门见父任务 TELE-88；等价性判定按 `docs/EQUIVALENCE.md`，验收通道按 `rust/DECISIONS.md` ADR-001。

## 2. ADR 索引

| # | 决策 | 状态 |
|---|---|---|
| ADR-001 | C++ 无单元级 bridge/record，采用 app replay + 手写契约测试 | Accepted |
| ADR-002 | DHT（BEP-5）/ MSE 加密握手行为契约与阶段 4 领取边界 | Accepted（2026-12-02，见 rust/DECISIONS.md） |
| ADR-003 | SFTP 纯 Rust 实现（russh + russh-sftp）与 FTPS 边界 | Accepted（2026-12-03，见 rust/DECISIONS.md） |
| ADR-004 | 阶段 7 lift：工具拒绝手工前门，改为等价手工 lift 与零回落上报 | Accepted（2026-12-03，见 rust/DECISIONS.md） |

详见 `rust/DECISIONS.md`；新 ADR 追加到该文件并回填本索引。

## 3. 单元清单与状态

状态取值：`open` ｜ `claimed by <会话> <日期>` ｜ `done`（必须附 gate/replay 结果）。会话 = 承载移植工作的 Multica 任务号。

### 3.1 具名手写单元（`docs/DEPENDENCIES.md` §4 N1–N9，来源与参考源码见该表，此处不重复）

| 单元 | 能力 | fit | 阶段 | 状态 |
|---|---|---|---|---|
| `uri-parse` | 宽松 URI 解析（唯一走完整单元 loop 的单元，含 `src/uri_split.c`） | none | 2 | done（claimed by TELE-98 2026-11-28：`diff` 237/237、`gate` pass、front-door replay 185/185、fallback 100%→50.8%） |
| `control-file` | .aria2 控制文件二进制格式（契约级，EQUIVALENCE E12） | none | 2 | done（claimed by TELE-98 2026-11-28：非 BT 字段逐字节与 cus-08 golden 一致；BT 扩展留阶段 4） |
| `rpc-methods` | RPC 方法层（约 30 个方法语义） | none | 3 | done（claimed by TELE-99 2026-11-28：JSON-RPC 通道 28 例 app replay 全绿，front-door 零 fallback；EQ-E13/E14/E15/E16/E17/E18 契约测试全绿。常量桩：`changeOption/getOption/changeUri/getServers/getPeers/changeGlobalOption/shutdown` 等，BT/Metalink 方法语义留阶段 4/5） |
| `rpc-xml` | XML-RPC 服务端（aria2 方言） | none | 3 | done（claimed by TELE-99 2026-11-28：10 个 XML-RPC 录制用例全绿，含 `&amp;`/`&lt;`/hex 实体；quick-xml 解析 + aria2 方言序列化） |
| `bt-peer` | BT 全栈：Peer Wire 消息、choke、PEX、ut_metadata | none | 4 | open |
| `bt-dht` | DHT（BEP-5） | none | 4 | open |
| `bt-tracker` | HTTP/UDP tracker（BEP-15）announce/scrape | none | 4 | done（claimed by TELE-100 2026-11-30：`test-env/bt_local.py` loopback 差分 + 契约测试全绿；HTTP announce/scrape 由前门应答，UDP 按 pinned 原版的 `udp is not supported yet.` 口径处理） |
| `bt-mse` | MSE 加密握手（rc4 + num-bigint） | none | 4 | open |
| `metalink` | Metalink 3/4 语义（quick-xml + 摘要组合件） | none | 5 | done（claimed by TELE-101 2026-12-01：解析 9/9 契约测试 + clippy 通过；前门 `metalink-cases/` 36/36、fallback 2.8%，CUID N13 归一与错位元素跳过） |

### 3.2 引擎与共享底座单元（切分待阶段 1 plan 定稿后回填；划分依据 `docs/ARCHITECTURE.md` §1/§2.6）

| 单元（暂名） | 能力 | 阶段 | 状态 |
|---|---|---|---|
| `engine` | 下载引擎核心：DownloadEngine / RequestGroup / SegmentMan / PieceStorage / 调度 | 2 | done（claimed by TELE-98 2026-11-28：单/多源 HTTP 下载、Range 分段、`-x/-k`、续传、校验、控制文件；app replay 185/185） |
| `option` | 选项系统（OptionParser / OptionHandlerFactory） | 2 | done（claimed by TELE-98 2026-11-28：前门必要选项子集，未识别选项回落原版） |
| `disk` | 磁盘写入与文件分配（falloc/trunc/prealloc） | 2 | open（阶段 2 只实现下载写入与控制文件） |
| `net-base` | socket 选项 / DNS / TLS / 摘要（tokio + socket2 + rustls + RustCrypto） | 2 | done（claimed by TELE-98 2026-11-28：rustls 单后端 + --ca-certificate 真实校验；sha-1 校验；app replay 185/185） |
| `ftp` | FTP 客户端（数据面手写，suppaftp 仅作协议参考；fit=partial） | 6 | done（claimed by TELE-102 2026-12-03：`rust/app/src/units/ftp.rs` USER/PASV/REST/RETR 数据通道 + 契约测试；CLI 正向 man-04/13/14 由 Rust 应答；`ftp-cases/` 正向 2/2） |
| `sftp` | SFTP（russh + russh-sftp；fit=partial） | 6 | done（claimed by TELE-102 2026-12-03：ADR-003；`rust/app/src/units/sftp.rs` 契约测试；`ftp-cases/` sftp 正向 2/2 由 Rust 应答，全根 fallback 33.3%=2/6） |

### 3.3 跨单元步骤（非单元，由阶段里程碑承载）

`app record` / `app front-door` / 逐阶段 `app wire` / `app lift` 对应 TELE-97..103（父任务 TELE-88 阶段表）；fallback rate 只降不升，状态随阶段里程碑核对更新，不在本表逐行登记。

**阶段 1 基线（2026-11-27，TELE-97 实测）**：`rust/app-cases/` 185 例（23 手工 + 162 traps）；`app replay` 原版 185/185、front-door 185/185，**fallback rate = 100.0%（185/185）**。阶段 2 起 G4 断言 ≤ 100%，每次 wire 后记录新基线。原版 SHA-256 `5fa3b455a29d4f8d9251617dd93037933f83f2b5e7747439ef14587f9aceab9f`。

**阶段 2 首个 wire（2026-11-28，TELE-98 / `uri-parse`）**：front-door 自己拒绝 `uri_split()` 判为不支持的 URI（E1/E5），`app replay` 185/185，**fallback rate = 50.8%（94/185）**；较阶段 1 基线下降 49.2 个百分点。仅下降，不回退。

**阶段 2 下载核心 wire（2026-11-28，TELE-98）**：前门自己完成 HTTP/HTTPS 单源与多源下载、Range 分段、`-x/-k` 多连接、续传、sha-1 校验、截断中断控制文件；TLS 收敛到 rustls 单后端并走 `--ca-certificate` 真实校验。`app replay` 185/185，**fallback rate = 42.7%（79/185）**。相对首个 wire 再降 8.1 个百分点，相对阶段 1 降 57.3 个百分点。

**阶段 3 RPC wire（2026-11-28，TELE-99）**：新增独立录制根 `rpc-cases/`（28 例：JSON-RPC POST/GET/JSONP/批量/错误码/token + XML-RPC 方言含 `&amp;`/`&lt;`/hex 实体），原版回放 28/28，Rust 前门回放 28/28、fallback=0.0%（0/28）。跨通道合并 fallback = 79/(185+28) = **37.1%**，低于阶段 2 基线 42.7%；CLI 通道仍为 185/185、42.7%（79/185）。WebSocket 通知未纳入本批录制（工具 `--http` 无法表达多帧连接），E17 载荷口径与原版源码存在冲突，待契约裁定后另案处理。
**阶段 4 BT wire（2026-11-30，TELE-100）**：新增独立录制根 `bt-cases/`（13 条：本地 torrent、magnet、`-j2`、`-T` 混跑、select-file、index-out、seed 条件、tracker 替换、DHT、加密、非法 metainfo、`-S`），原版回放 13/13，Rust 前门回放 13/13、fallback=15.4%（2/13，magnet 元数据发现与非法 metainfo 错误路径仍交原版）。跨通道合并 fallback = (79+0+2)/(185+30+13) = **35.5%**，低于阶段 3 基线 37.1%；BT 正向用例 11/13 由 Rust 前门实际应答。DHT 监听 NOTICE 由绑定 loopback UDP 端口复现，未实现节点发现（`bt-dht` 仍 open，ADR-002）。

**阶段 5 Metalink wire（2026-12-01 首录，2026-12-02 N13 与错位元素补录）**：新增独立录制根 `metalink-cases/`（36 例：手册 Metalink Download 全部 + `-V` 修复 + Throttle，自制 XML 覆盖 Metalink 3/4、多源、sha-1/sha-256/md5、metaurl、相对路径与非法 XML；多轮审查/验收补录目录穿越本地/远端、首个 entry 校验失败、自动改名、既不许覆盖也不许改名（单条与多 entry）、成功在前失败在后、服务器提前断开 EOF、跨主机截断后 Range 换源、混排失败取最后一个 errorCode、同主机不换源、全源截断 errorCode=8、全 404 errorCode=3、401 errorCode=24、缺 size、404 换源通知、CL 与 size 不符时的 Range 重试、CUID 三形状（单 URI CL≠size 重试、第二 resource 404、多 entry 404）与错位元素三形状（v4 resources 内 URL、v3 直挂 URL、v4 verification 内 hash；按原版 SAX 跳过状态忽略，无资源项按 errorCode=1 + 0 字节产物 + 39 字节控制文件处理））。原版回放 36/36，Rust 前门回放 36/36，**fallback rate = 2.8%（1/36）**；唯一回落用例 `ml-13-throttle`（`--max-download-limit` 属 EQUIVALENCE E20/E21 时序/性能面，本阶段不实现）。低于阶段 4 BT 根 15.4% 与阶段 3 合并 37.1% 基线；CI G4 已收紧到 5.0% 以捕获新增回落；CLI 185/185（42.7%）、RPC 51/51（0%）不回退。CUID 按 EQUIVALENCE N13 归一（桥接明镜 19:04Z 口径阻塞；owner 经统筹 09:05Z 定案）。

**阶段 6 FTP/SFTP wire（2026-12-03，TELE-102）**：新增独立录制根 `ftp-cases/`（6 例：FTP 正向 2、SFTP 正向 2、无凭据 SFTP 与不支持的 FTPS 各 1 条错误路径），原版以 `--with-libssh2` 重建（SHA-256 `c0d1ca436041bad66b36804ee91ac432de106f9cddaf903f737afa9f1fc9259f`）。原版回放 6/6，Rust 前门回放 6/6，正向 4/4 由 Rust 应答，**fallback = 33.3%（2/6）**；CLI 根 FTP 正向 3 例（man-04/13/14）改由 Rust 应答，CLI fallback 从 42.7%（79/185）降至 41.1%（76/185），有意的 golden 漂移记在 `rust/app-cases/replay-report.md`（E2/E8）。两条回落均为错误路径（无凭据 SFTP 的 SSH 认证失败、aria2 1.37.0 不支持的 `ftps://`），见 ADR-003。

**阶段 7 Lift（2026-12-03，TELE-103）**：五通道合并录制 185+51+13+36+6=291 例，Rust 前门 291/291、fallback=0（CLI 76→0、BT 2→0、Metalink 1→0、FTP 2→0、RPC 保持 0）。新增 `rust/app/src/errors.rs` 统一收口 aria2 顶层错误口径（未知 URI/选项、`-i` 缺文件、`-Z -P` 空展开、HTTP 404、FTP 530、SFTP 认证失败、FTPS 不支持）；magnet 超时与 bencode 错误在 `units/bt.rs` 内应答；Metalink 带宽上限由 `metalink.rs` 限速。按 ADR-004 手工 lift：删除 `original.rs` 与所有 `original::` 调用，release 二进制 291/291、fallback=0；录制外 invocation 由 `errors::unsupported()` 显式拒绝。`bt-peer`/`bt-dht`/`bt-mse`/`disk` 仍 open，不宣称录制外等价。

## 4. Claim 规则

1. **先领后动**：会话开工前在本文件把目标单元状态改为 `claimed by <会话> <日期>`；一次只领一个单元，完成后标 `done` 再领下一个。
2. **已领即归属**：`claimed` 单元归该会话，其他会话（含并行子会话）另选单元，不得同时移植。
3. **完成要带证据**：标 `done` 必须附结果——走 loop 的单元（当前仅 `uri-parse`）附 `diff` N/N 与 `gate` 通过；C++ 手写单元按 ADR-001 附 app replay 全绿 + EQ-\* 契约测试全绿 + fallback rate 下降。
4. **登记前置**：手写单元必须已登记在 `docs/DEPENDENCIES.md` §4（ADR-001 D3），未登记不许领、不许手写。
5. **阶段闸门**：单元所属阶段未被统筹放行前不可领取（TELE-88 规矩）。
6. **冲突裁决**：同单元被重复 claim 时，以 MAP 中先写入的为准；写入顺序以 Multica 任务时间线为准，后写者撤销其 claim。

## 5. 未决问题

- 引擎/底座单元的最终切分与命名（§3.2 暂名行）——阶段 1 `analyze --whole-app` plan 定稿后回填，同时校准 §3.1 是否拆分。
- `bt-peer` 不拆（ADR-002 D4）：当前夹具只有 web seed，没有 peer 侧 golden；拆出的空壳单元无法验收，待可控本地 seeder 与 MSE 记录到位再重评。
- DHT/MSE 行为契约（ADR-002 D2/D3）：DHT 用例由前门绑定 loopback UDP 端口应答监听 NOTICE，MSE 只接受 flag；`bt-dht` / `bt-mse` 保持 open，owner 确认 ADR 后才可领取。

## 6. 范围外（不移植、不引入）

- 不移植：5 个 `EventPoll` 后端（tokio 取代）、9 个可移植性 shim `.c`、`deps/wslay/`（tokio-tungstenite 取代）、gettext 本地化（U1，等 TELE-89 契约定英文基线）——`rust/DECISIONS.md` ADR-001 .c 处置表、`docs/DEPENDENCIES.md` §2。
- 不引入：ssh2（C 绑定）、brotli、HTTP Digest 认证、SOCKS 代理、tcmalloc/jemalloc、libuv、cppunit、`libc` 1.0-alpha——`docs/DEPENDENCIES.md` §5。

# PROTOCOL-MATRIX — 协议支持矩阵

> TELE-95 交付物 · 原版基线 aria2 `release-1.37.0`。按协议分列：每个子能力给出原版证据落点、Rust 侧落点（单元 / crate）、目标阶段与移植状态。
> 源码路径证据与单元内文件清单的**权威出处**是 `docs/ARCHITECTURE.md` §2；crate 选型与 fit 的权威出处是 `docs/DEPENDENCIES.md` §3/§4——本文件只做矩阵导航，不复制细节。
> 状态：初稿（TELE-95，2026-11-27）。状态取值与 `rust/MAP.md` 一致：`open` / `claimed` / `done`；当前全部 `open`（阶段 0 未结束，阶段 1 未放行）。

## 1. HTTP/HTTPS

| 子能力 | 原版证据 | Rust 落点 | fit | 阶段 | 状态 |
|---|---|---|---|---|---|
| 单源下载 / Range 续传 / 多源分段 | ARCHITECTURE §2.1（客户端链） | `engine` + `net-base` | — | 2 | done（TELE-98） |
| 宽松 URI 解析 | `src/uri.cc`、`src/uri_split.c` | 单元 `uri-parse`（DEPENDENCIES §4 N8） | none | 2 | done（TELE-98，diff 237/237 + gate） |
| 代理（GET / CONNECT 隧道） | ARCHITECTURE §2.1（代理链） | `net-base` | — | 2 | open |
| Basic 认证 + netrc | ARCHITECTURE §2.1（认证行） | `net-base` | — | 2 | open |
| Cookie（Netscape / Firefox sqlite 导入） | ARCHITECTURE §2.1 | `net-base`；sqlite 走 rusqlite（可选 feature） | ok | 2 | open |
| gzip 内容解码 | ARCHITECTURE §2.1（内容解码行） | flate2 | ok | 2 | open |
| HTTPS/TLS | ARCHITECTURE §2.6（TLS ×4 后端收敛） | rustls 单后端 | ok | 2 | done（TELE-98，真实 CA 校验） |
| 控制文件（断点续传） | `src/DefaultBtProgressInfoFile.cc` | 单元 `control-file`（N6，契约级 EQ-E12） | none | 2 起 | done（TELE-98：非 BT 字段；BT 扩展留阶段 4） |

不做：brotli 解码、HTTP Digest 认证、SOCKS 代理——原版不支持（DEPENDENCIES §5）。

## 2. RPC（JSON-RPC / XML-RPC / WebSocket）

| 子能力 | 原版证据 | Rust 落点 | fit | 阶段 | 状态 |
|---|---|---|---|---|---|
| 内嵌 HTTP 服务端 | ARCHITECTURE §2.2（服务端行） | `engine` + tokio/axum（front door 先行，TELE-97） | — | 2–3 | done（TELE-99：tokio/axum loopback server） |
| JSON-RPC 通道 | `src/JsonParser.cc` | serde_json（DEPENDENCIES §3） | ok | 3 | done（TELE-99：25 例录制通道全绿） |
| RPC 方法层（addUri / tellStatus 等约 30 个） | `src/RpcMethodImpl.cc` | 单元 `rpc-methods`（N9） | none | 3 | done（TELE-99：EQ-E13/E16/E17/E18 + app replay） |
| XML-RPC 通道（aria2 方言） | ARCHITECTURE §2.2（XML-RPC 行） | 单元 `rpc-xml`（N5，quick-xml 之上） | none | 3 | done（TELE-99：7 个 XML-RPC 录制用例全绿） |
| WebSocket 通知 | `deps/wslay/` + ARCHITECTURE §2.2 | tokio-tungstenite；行为对齐 U3 待 replay 裁定 | partial | 3 | open（TELE-99：E17 载荷与原版源码冲突，待契约裁定） |

对外契约（端点 `/jsonrpc`、`/rpc`、错误码配对、GID 表示）见 `docs/EQUIVALENCE.md` E13–E18。

## 3. BitTorrent

| 子能力 | 原版证据 | Rust 落点 | fit | 阶段 | 状态 |
|---|---|---|---|---|---|
| metainfo / bencode 解析 | ARCHITECTURE §2.3（元数据行） | bendy（serde_bencode 备选）+ `metainfo` 单元 | ok | 4 | done（TELE-100：infoHash/文件表/URL 列表契约测试；13 条 BT replay 13/13，其中 11 条由前门应答、magnet 与非法 metainfo 回落原版） |
| Peer Wire 协议（消息族 + choke 策略） | ARCHITECTURE §2.3（Peer Wire 行） | 单元 `bt-peer`（N1） | none | 4 | open（ADR-002 D4：当前夹具只有 web seed，不拆、不领取） |
| 扩展协议（ut_metadata / PEX） | ARCHITECTURE §2.3（扩展行） | `bt-peer` | none | 4 | open（同上） |
| MSE 加密握手（RC4 + DH） | `src/MSEHandshake.cc` | 单元 `bt-mse`（N4） | none | 4 | open（ADR-002 D3：仅接受 flag，不作弊宣称实现） |
| HTTP/UDP tracker | ARCHITECTURE §2.3（Tracker 行） | `bt-tracker`（N3）；HTTP 通道并入 | none | 4 | done（TELE-100：BEP-15 connect/announce/scrape 契约测试 + loopback 应答；DHT 关时按原版 `not supported` 口径） |
| DHT（BEP-5） | ARCHITECTURE §2.3（DHT 行，111 文件） | 单元 `bt-dht`（N2） | none | 4 | open（ADR-002 D2：只绑定 loopback UDP 端口复现 NOTICE，不做节点发现） |
| 控制文件 BT 扩展 | `src/DefaultBtProgressInfoFile.cc` | `control-file`（N6） | none | 2 起 | done（TELE-100：E12/N7 字段按 index 排序集合比对；bt-05 golden 逐字节匹配） |

DHT / 加密握手的行为契约在阶段 4 开工前单列 ADR（MAP §5）。

## 4. Metalink

| 子能力 | 原版证据 | Rust 落点 | fit | 阶段 | 状态 |
|---|---|---|---|---|---|
| Metalink 3 / 4 (RFC 5854) SAX 解析 | `src/MetalinkParserStateMachine.cc` 等 26 文件 | 单元 `metalink`（N7，quick-xml 之上） | none | 5 | done（TELE-101：9/9 契约测试 + app replay 36/36，含目录穿越拒绝、CUID N13 三形状与错位元素跳过状态） |
| 多源映射 → RequestGroup | `src/Metalink2RequestGroup.cc` | `metalink` + `engine` | — | 5 | done（TELE-101：同主机不换源、跨机 Range 续传、CL×size 重试、401/404/4xx、混排失败与错位元素无资源项全绿） |
| 校验值（sha1/sha256/md5） | MessageDigest 门面 | sha1 / sha2 / md-5（RustCrypto） | ok | 5 | done（TELE-101：3 种摘要契约测试 + 成功/失败 replay 用例） |

底层 XML 复用 quick-xml（取代 expat/libxml2 双后端，DEPENDENCIES §3）。

## 5. FTP/SFTP

| 子能力 | 原版证据 | Rust 落点 | fit | 阶段 | 状态 |
|---|---|---|---|---|---|
| FTP 协商（USER/PASV/EPSV/REST）+ 数据通道 | ARCHITECTURE §2.5（FTP 行） | 单元 `ftp`；suppaftp 仅作协议参考，不进运行时 | partial | 6 | done（TELE-102：手写单元 + CLI 正向 3/3 与 `ftp-cases/` 正向 2/2 由 Rust 应答；`--all-proxy` 生效、`-x>1` 或 `-s>5` 时回落原版；`-s2`/`-k1M` 单连接仍由 Rust 应答，产物等价） |
| FTP 经 HTTP 代理 | `FtpTunnelRequestCommand`/`FtpTunnelResponseCommand` | 原版实现 CONNECT 隧道；前门不接管 | — | 6 | open（TELE-102 复审：`--all-proxy` 且无 `--no-proxy` 豁免时回到原版，避免代理绕过；隧道本身未移植） |
| SFTP | `src/SSHSession.cc`（libssh2） | 单元 `sftp`：russh + russh-sftp（ssh2 弃用，DEPENDENCIES §5） | partial | 6 | done（TELE-102：ADR-003；`ftp-cases/` sftp 正向 2/2 由 Rust 应答；无凭据错误路径回落原版） |
| 凭据处理 | netrc / `--ftp-*` 选项 | `net-base`；凭据不落日志为阶段 6 验收项（TELE-102） | — | 6 | done（TELE-102：合成常量、不传 `--netrc`、空 HOME；G0 scrub grep 覆盖的新录制根无凭据明文；FTPS 错误路径见 ADR-003） |

## 6. 共享底座（五协议共用）

| 子能力 | 原版证据 | Rust 落点 | fit | 阶段 | 状态 |
|---|---|---|---|---|---|
| 事件循环 / 并发模型 | ARCHITECTURE §3（映射表） | tokio（单 worker 起步） | ok | 2 | open |
| socket 选项 / DNS | `src/SocketCore.cc`、`src/NameResolver.cc` | tokio::net + socket2；hickory-resolver 可选（partial） | ok | 2 | open |
| TLS | ARCHITECTURE §2.6 | rustls + rustls-pemfile | ok | 2 | done（TELE-98，真实 CA 校验） |
| 摘要 / CRC / adler32 | ARCHITECTURE §2.6 | RustCrypto + crc32fast；adler32 crate 未核实（U2） | ok/unknown | 2 | open |
| 选项系统 | `src/OptionParser.cc`、`src/OptionHandlerFactory.cc` | `option` | — | 2 | open |
| 日志与统计读出 | ARCHITECTURE §2.6 | `engine`；格式契约 EQ-E3/E4/E19 | — | 2 | open |

口径与判定等级（完全一致 / 归一化后一致 / 不比较）的权威出处是 `docs/EQUIVALENCE.md` §3；本矩阵的「状态」只反映移植进度，不改变等价性判定。

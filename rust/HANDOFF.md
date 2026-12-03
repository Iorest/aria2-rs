# HANDOFF — 会话交接

> TELE-95 初稿；TELE-97 阶段 1 收口时更新。每个 checkpoint 后更新本文件给下一个新会话：现状、进行中/已坏、下一步。只做指针，不复制内容。

## 现状（截至 2026-11-28）
- **位置**：阶段 0–2 已收口；阶段 3（RPC 双通道）已交付，等待统筹核对放行阶段 4（父任务 TELE-88）。
- **仓库**：https://github.com/Iorest/aria2-rs （GPL-2.0）。`main` 已有 EQUIVALENCE、185 条 CLI 用例与前门；阶段 3 PR 新增 `rust/app/src/rpc.rs`、`cases/rpc.jsonl`、`rpc-cases/` 与 CI 双通道回放。
- **fallback rate**：CLI 通道 42.7%（79/185）；RPC 通道 0.0%（0/28）；合并 37.1%（79/213），只降不升。
- **权威文档**（读代码前先读）：
  - `docs/EQUIVALENCE.md` — 等价性契约与归一化规则
  - `docs/TEST-ENV.md` v0.2 / `docs/RECORD-CASES.md` v0.4 — 测试环境、用例清单、G0–G4 闸门与实测修订
  - `docs/ARCHITECTURE.md` / `docs/DEPENDENCIES.md` — 单元划分、源码证据、crate fit
  - `rust/DECISIONS.md` — ADR 注册表（ADR-001）
  - `rust/MAP.md` — 单元清单、claim 规则、fallback 基线
  - `docs/PROTOCOL-MATRIX.md` / `rust/GLOSSARY.md` / 本文件
- **fallback rate**：100.0%（185/185，Rust 前门全部回落原版）；阶段 2 起只降不升。

## 阅读顺序（新会话必读）

1. `rust/MAP.md` — 先领单元再动工（claim 规则 §4）
2. `rust/DECISIONS.md` — ADR-001：验收通道（app replay + 手写契约测试）
3. `docs/EQUIVALENCE.md` — 判定等级、归一化、反作弊硬门
4. `docs/ARCHITECTURE.md` §2 + `docs/DEPENDENCIES.md` §4 — 单元与参考源码
5. 载入 skill：`rust-anything`（whole-app 流程）

## 下一步（阶段 4，TELE-100；待统筹放行后开工）
1. 阶段 3 已落地 JSON-RPC / XML-RPC 双通道（28 例录制全绿）；下一步先核对本阶段交付物，再放行阶段 4（BitTorrent，TELE-100）。
2. 遗留：WebSocket 通知未实现。`docs/EQUIVALENCE.md` E17 写「载荷为 tellStatus 形状 struct」，但 aria2@1.37.0 `src/WebSocketSessionMan.cc:71-83` 实际只发 `{"jsonrpc":"2.0","method":...,"params":[{"gid":"<16hex>"}]}`；按契约 §7 须由 owner 确认回填后再补测试，不静默改口径。
3. CI 注意：原版构建已启用 expat（`--without-libexpat` 移除），否则 `/rpc` 端点在 1.37.0 中不存在（configure.ac:623-633）。
4. 明镜 11:03 审查的 5 条阻塞已在 11:xx 修复：XML 实体解码、addUri 异步 active、多源与 options.dir、终态 bitfield、错误态 E14/E15 字段；每条均有修复前后活服务器差分记录（见 PR 评论）。
5. `rpc-methods` 中的 `changeOption/getOption/changeUri/getServers/getPeers/changeGlobalOption/shutdown` 仍是常量桩，`tellStopped` 只返回 complete 集；这些不是本次阻塞项，阶段 4/5 处理。

## 进行中 / 已坏

（暂无。recording 期遇到的 Caddy bottle 下载停滞、pyftpdlib CLI 线程化 bug、时间戳/速率通配问题均已在本阶段修复并写入 `docs/TEST-ENV.md` v0.2 / `docs/RECORD-CASES.md` v0.4。）

## 已知差异 / 未验证（TELE-101 补记）

- front door 的默认 `--dir=downloads`（`engine.rs`）与原版默认 `.` 不同；录制公共参数总是显式传 `--dir=downloads`，故回放不覆盖该差异，不作契约变更。
- Metalink 的 `--max-download-limit` / `--max-overall-download-limit` 仍回落原版（E20/E21 时序面）；metaurl 只以 `-S` 覆盖解析，本地无 peer 时真实 BT 下载会挂起。
- 本机 BT 前门回放显示 100% fallback，与仓库提交报告 15.4% 不一致；A/B 移除 Metalink 早返回后仍为 100%，属本地环境既有现象，非阶段 5 引入。
- `fetch_bytes` 对每个 resource 整块读入内存、无上限；当前夹具最大 1 MiB，大文件吞吐未在等价性 gate 内验证。
- `prepare_entry` 先把所有 entry 的字节取回内存再统一落盘，峰值内存为全部条目之和；当前夹具 ≤1 MiB，多条目大文件场景未验证。
- Metalink resource 返回 1xx/3xx/5xx 时前门回落原版（3xx 由原版跟随 `Location`，避免把空 body 当内容）；`test-env/httpserver.py` 提供 `/redirect/<file>` 端点便于后续补录 302 用例。本地录制机的 18080 被另一工作区的服务器占用，本轮未把 302 用例写进 `metalink-cases/`；CI G4 阈值 5.0%（当前 1/29=3.4%）可捕获新增回落，`rust/app` 单测 `redirect_status_is_not_promoted_to_content` 钉住状态码分类。
- 非 404 的 4xx 按 aria2 规律映射到 errorCode=22 + `The response status is not successful. status=N`（`HttpSkipResponseCommand.cc:240`），`http_status_maps_to_aria2_error_code` 单测钉住；0 字节 EOF 控制文件不写 in-flight 条目（39 字节）。本轮又因本机 18080 被另一工作区服务器占用，403/0 字节两条未写入 `metalink-cases/`；`test-env/httpserver.py` 已提供 `/status/<code>` 端点供后续补录，G4 5.0% 与单测覆盖当前修复。
- 0 字节 EOF 控制文件的 `pieceLength` 按 `Metalink2RequestGroup.cc:256` 的 `PREF_PIECE_LENGTH` 默认 1 MiB，与 entry 声明的 `<size>` 无关；本机原版对 size=256..2097152 的探针均为 1 MiB，`eof_control_file_uses_default_piece_length_and_no_inflight_at_zero` 单测钉住 39 字节、1 MiB pieceLength、0 in-flight。
- 401 按 aria2 专属码 24 + `HttpSkipResponseCommand.cc:215 Authorization failed.` 输出，`ml-30-status-401` 已录制（本机 18080 被另一工作区服务器占用，但其 `/status` 端点兼容，故该例可直接录制）。Content-Length 与 Metalink `<size>` 不符时按原版做 `Range: 0-(size-1)` 同 URI 重试，200 或短 206 均以 errorCode=8 收尾；六格矩阵（size/CL/实发）已 A/B 逐字对拍，但 `/zero/<n>` 端点在占用 18080 的旧实例上不存在，相关用例待端口释放后补录。

## 阶段 6 更新（TELE-102，2026-12-03）
- 位置：阶段 0–5 已收口；阶段 6（FTP/SFTP）在任务分支完成，等待明镜/验收。
- 新增：`rust/app/src/units/ftp.rs`、`rust/app/src/units/sftp.rs`、`ftp-cases/` 6 例、`cases/ftp.jsonl`、`test-env/{ftpsd,sftp_server,replay-ftp}.py|sh`；russh/russh-sftp 依赖与 ADR-003。
- 基线：CLI 根 FTP 正向 3 例改由 Rust 应答；`ftp-cases/` 原版 6/6、前门 6/6、正向 4/4 由 Rust 应答、fallback 33.3%（2/6，两条错误路径）。
- 已知差异：原版 1.37.0 不支持 `ftps://`（`ftps-01-unsupported` 为唯一 FTPS golden）；SFTP 只实现只读下载，续传/分块与 HTTP 代理隧道未覆盖，相关用例回落原版；非 loopback SFTP URI 一律回落。阶段 2/3/4/5 转来的 lift 项仍留阶段 7。
- 明镜复审后的回落边界（2026-12-03）：`-c` 的 SFTP、`-x>1` 或 `-s>5` 的分段请求、`--all-proxy` 生效且无 `--no-proxy` 豁免的 FTP/SFTP 一律回落；`original::run` 在该情形不再注入录制用的 `--no-proxy`，避免把用户选定的代理静默豁免。FTP/SFTP 的「本地文件已完成」路径补原版 `Download has already completed` NOTICE，GID 与结果表一致（N1）。第二轮复审补 2 条集成测试：三种回落守卫用 loopback listener 断言「不触网即返回 None」，NOTICE 用 `success_report` 断言长 GID 与结果表短 GID 同源；逐条撤回补丁均变红。

## 阶段 7 更新（TELE-103，2026-12-03）
- 位置：阶段 0–6 已收口；阶段 7 在任务分支完成，等待明镜/验收。权威核对表：`rust/RELEASE-CHECKLIST.md`。
- 结果：五通道 291/291、fallback=0（CLI 0/185、RPC 0/51、BT 0/13、Metalink 0/36、FTP/SFTP 0/6）；release 二进制 `rust/app/target/release/aria2c` 对同一批用例重放 291/291、fallback=0。
- 新增/删除：`rust/app/src/errors.rs`（顶层错误口径：未知 URI/选项、`-i` 缺文件、`-Z -P` 空展开、404/530/SFTP 认证失败/FTPS 不支持），`units/bt.rs` 收口 magnet 超时与 bencode 错误，`metalink.rs` 收口 `--max-download-limit`；删除 `rust/app/src/original.rs` 与 `main.rs` 的全部 `original::` 调用。ADR-004 记录为何手工 lift。
- 边界：录制外 invocation 由 `errors::unsupported()` 固定诊断 + exit 1 拒绝；`bt-peer`/`bt-dht`/`bt-mse`/`disk` 仍 open。原版 aria2 与 `env/` 保留作回放参考，退役/发布/改许可证未执行（不可回退，须 owner）。
- 下一会话：先读 `rust/MAP.md` §3.3 的阶段 7 行、`rust/DECISIONS.md` ADR-004、`docs/PERF.md` 与本文件；若要扩录制范围，先补用例与 ADR，再改 `errors::try_run`。
- 验收打回修复（2026-12-03 下午）：B2 控制文件读侧损坏已修——`engine.rs` 用 `.aria2` bitfield 计算完成字节并据此 seek 续传，`cargo test` 92 passed，21 MiB 中断续传产物 sha 与夹具一致；B1（BT 12/13）是验收用了裸 release 二进制缺少 `--enable-dht=false` 的夹具问题，包装脚本/CI 下 13/13，原版同裸调用亦 0/1。下一会话回放 BT 时务必用 `test-env/replay-bt.sh`。
- 明镜二轮复审续修（2026-12-03 晚）：`engine.rs` 的 `.aria2` bitfield 解析改为缺失区间列表，`resume_control` 逐区间补请求并写回偏移，覆盖 `-x4` 中断后非连续完成片；93 测试通过，五通道 291/291、fallback=0。FTP `-c` 的 bitfield 读侧仍未实现，已记入 checklist 边界。

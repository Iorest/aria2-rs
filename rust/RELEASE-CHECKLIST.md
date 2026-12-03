# RELEASE-CHECKLIST — 阶段 7 交付核对

> TELE-103。每行都有可复查证据；标「未做」的是不可回退或仅人工步骤，按父任务 TELE-88 规矩留给 owner，不由写者代劳。

## 已完成（写者可验）

- [x] **全通道 replay 全绿、fallback=0**：CLI 185/185、RPC 51/51、BT 13/13、Metalink 36/36、FTP/SFTP 6/6；合计 291/291，五份 `replay-report.md` 均写 `Fallback rate: 0.0% (0/N)`。证据：各 `*-cases/rust/app-cases/replay-report.md` 与 `test-env/run/*-lift.json`。
- [x] **纯 Rust 二进制**：`cargo build --release --manifest-path rust/app/Cargo.toml` 产出 `rust/app/target/release/aria2c`；对 release 二进制五通道重放同样 291/291、fallback=0（证据：`test-env/run/*-release.json`）。`rust/app/src/original.rs` 与 `main.rs` 的 `original::` 调用已删除；未移植 invocation 由 `errors::unsupported()` 显式报错，不静默成功。
- [x] **lift 检查**：`rust-anything app lift . --json` 拒绝本项目手工前门（阻塞：`no unit is wired yet` 与 `main.rs still calls the original`，见 `test-env/run/lift.json`）；按 whole-app 第 6 步等价执行：移除回落路径、保留零回落上报、测试/replay/产物核对，见 `rust/DECISIONS.md` ADR-004。
- [x] **契约测试**：`cargo test --manifest-path rust/app/Cargo.toml` 86 passed；`cargo test` 于 `rust/metalink`、`rust/uri-parse/port` 通过；G0 边界检查（`replay.yml`）未放宽。
- [x] **PERF 对照**：`docs/PERF.md`，本机 4 组场景逐次数据落在 `test-env/run/perf.json`。
- [x] **切换脚本**：`rust/cutover.sh` 默认二进制路径改为实际产物名 `aria2c`；脚本本身不删除任何文件，退役步骤要求逐字确认。
- [x] **凭据边界**：新错误路径不打印参数（`errors::unsupported()`），合成口令只来自 `test-env/ports.env`；未新增外网地址或真实凭据。

## 未做（不可回退 / 仅人工，须 owner 拍板）

- [ ] **退役或删除原版 aria2**：父任务 TELE-88 明确为不可回退；`rust/cutover.sh` 第 5 步只提示，脚本不执行。本仓 `env/` 仍是本地回放夹具，保留作参考。
- [ ] **对外发布 / 切换生产流量**：不在写者权限内；由 `rust/cutover.sh` 第 2–4 步人工完成。
- [ ] **许可证变更**：GPL-2.0 保持不变；无改牌计划。

## 已知边界

- `bt-peer` / `bt-dht` / `bt-mse` 与 `disk` 仍未领取（`rust/MAP.md`）；录制覆盖之外的 peer 下载、DHT 节点发现、MSE 握手不在等价范围。
- 录制外的 invocation 由 `errors::unsupported()` 以 exit 1 拒绝；如需扩范围，先补录制用例与 ADR，再改代码。
- `cargo clippy -- -D warnings` 尚有 18 条**先于本任务存在**的告警（rpc.rs、metainfo.rs、tracker.rs、ftp.rs 等）；本次新增代码引入的告警已清零，未据此改无关文件。CI 未把 clippy 设为硬门。
- E6（`--stderr=true`）与 E19（`--log`）不在录制集内，lift 后由 `errors::unsupported()` 以 exit 1 拒绝；这属于等价范围的收缩，需 owner 按 `docs/EQUIVALENCE.md` §7 确认后才可扩展，不能让契约表继续默示等价。
- E7 的 `--version` 与 `-h/--help` 已在 `errors::try_run` 实现（exit 0），`rust/cutover.sh` 预检可用；MT 带宽上限的延时计算由 `rate_delay` 单测钉住。
- 复审 B2 续修：`ControlInfo` 从 `.aria2` bitfield 解析所有缺失片区间（可非连续），逐区间 Range 请求并按偏移写回；合成 `0xA0`（片 0/2 已存、片 1 有洞）续传产物 sha 与夹具一致，单测 `control_bitfield_holes_are_listed_as_missing_ranges` 钉住。
- BT 回放必须使用 `test-env/replay-bt.sh`（或等价地补齐录制 run line 的 `--enable-dht=false`）：`bt-09-udp-tracker` 的 golden 是 DHT 关闭时的 `udp is not supported yet.`；直接以裸二进制 `--build` 会漏掉该公共参数，原版同样 0/1，属夹具用法问题而非行为差异。CI 已使用包装脚本。
- FTP `-c` 续传仍以文件长度推断进度，未做 bitfield 读侧修复（录制集无对应 golden）；该路径记入边界，不宣称预分配文件的 FTP 续传等价。

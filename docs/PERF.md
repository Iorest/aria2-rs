# PERF — lift 后的性能对照

> TELE-103 交付物之一。只记录实测，不把归一化后的 replay 速度当作性能证明。

## 方法

- 日期：2026-12-03；主机：macOS 27.2 / arm64；Rust `1.102.0-nightly`。
- 原版：`env/aria2-1.37.0/bin/aria2c` → 本机 Homebrew aria2 1.37.0（启用 HTTPS/SFTP/XML-RPC、OpenSSL 4.0.0c）。**注意**：这不是 CI 用 pinned tarball 重建的同一份二进制（CI 的 configure 参数见 `replay.yml`），数字只作本机对照。
- Rust：`rust/app/target/release/aria2c`（`cargo build --release --manifest-path rust/app/Cargo.toml`，7.2 MiB）。
- 服务器：`test-env/serve.sh start`，全部 loopback（HTTP 18080）；`HOME=test-env/home`。
- 公共参数：两侧同为 `--no-conf --allow-overwrite=true --auto-file-renaming=false --no-proxy=127.0.0.1,localhost --max-tries=1 --retry-wait=0 --dir=<每次新建的临时目录>`。
- 每组连续跑 N 次，取 wall-clock 中位数；每次退出码为 0 且产物字节数等于夹具大小。原始逐次数据保留在 `test-env/run/perf.json`（不入库）。

## 结果

| 场景 | N | 原版中位数 | Rust 中位数 | 比值 |
|---|---:|---:|---:|---:|
| 1 KiB 单源 | 7 | 0.0108 s | 0.0022 s | 4.91× |
| 1 MiB 单源 | 7 | 0.0137 s | 0.0027 s | 5.07× |
| 21 MiB 单源 | 3 | 0.1011 s | 0.0108 s | 9.36× |
| 1 MiB `-x4 -k1M` | 7 | 0.0132 s | 0.0029 s | 4.55× |

差距主要来自原版进程启动与选项解析；下载本身在同一 loopback 服务器上完成，产物一致由 291 条录制用例的 replay 证明，不由本表证明。

## 限制与风险

- Rust 路径把响应整块读入内存（`engine::fetch_bytes` 无上限），大文件峰值内存随体积增长；当前夹具最大 21 MiB，未测更大文件，也未测上传/做种/RPC 长连接吞吐。
- replay 的 `avg speed` 列被 N3 归一化为 `n/a`，因此性能**不属于**等价性契约；本表只说明 lift 后没有明显退化。
- Homebrew 与 CI pinned 原版构建不同；换机器或换构建参数后须重测，不要把本表当跨机器结论。

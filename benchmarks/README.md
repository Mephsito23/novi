# Novi 与 FreeHand 离线对比

在仓库根目录执行 `python3 benchmarks/run.py`。脚本使用 PATH 中的 `novi`、`freehand` 和 `rg`，需要 Python 3.9+ 和 macOS 或 Linux。要测本地 release 构建，可先执行 `cargo build --release`，再执行 `PATH="$PWD/target/release:$PATH" python3 benchmarks/run.py`。

默认每项每个 CLI 预热 2 次，再交替采样 20 次。报告保存在 `benchmarks/results/report.md`，逐次耗时、峰值内存和工具往返时间保存在同目录的 `samples.json`。默认覆盖上次结果，可用 `--out` 指定其他目录。例如，快速检查两个场景可用 `python3 benchmarks/run.py --case single --case bash-10 --runs 2 --warmup 0 --out /tmp/novi-smoke`。

脚本只在 `127.0.0.1` 上模拟流式 Chat Completions，子进程使用临时主目录、工作区和模拟密钥。文件操作统一用 Bash，Novi 只在需要工具的场景启用 `--yes`。脚本实际执行固定命令，请使用可信的 CLI 和 PATH。每轮检查退出码、请求次数、预期回复和工具结果，编辑场景另查最终文件，续聊与压缩场景检查请求中是否带有历史或摘要。校验失败或单进程超过 45 秒会中止，不会用部分样本覆盖报告。

主表包含进程启动和退出。连续 Bash 另列从发送指令到接收下一次请求头的时间，用来分辨启动开销和会话内开销。固定回复无法衡量模型决策、摘要质量或真实 API 成本。

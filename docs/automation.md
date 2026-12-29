# Novi 自动化调用指南

工作台在目标工程目录启动一个 `novi -p` 子进程。把任务交给 Novi，工作台负责持有执行权、保存事件、核对 Git 变更和独立验收。每个工作树同一时间只分配一个写入任务。Novi 的锁针对会话，同一目录可以有多个不同会话。

## 首次接入

先用 `novi capabilities --json` 确认 `event_schemas` 包含 `2`。`novi doctor --json`、`novi status --json`、`novi skills --json` 可在本机检查配置。`novi models --json` 返回模型名数组，可能访问服务端。`novi check` 会请求模型，可能产生费用。

把 `NOVI_HOME` 设为工程外、当前用户独占的绝对目录。它直接存放 `config.json`、`sessions/`、个人技能和命令，默认位置为 `~/.novi`。配置好该目录或提供模型服务所需的环境变量。这个选项不会隔离系统凭据库、环境变量或 Bash 的操作系统权限。

例如把下列策略保存在工作台管理的 `coding.json`。示例允许读取工程，只在 `Sources` 中改码，并保护其中的 `Generated` 子目录。

```json
{
  "tools": {
    "read": "allow", "search": "allow", "glob": "allow",
    "symbols": "allow", "ast_search": "allow",
    "mkdir": "allow", "write": "allow", "edit": "allow", "move": "allow",
    "bash": "deny", "delete": "deny"
  },
  "files": {
    "writable": ["Sources", "Sources/**"],
    "readonly": ["Sources/Generated", "Sources/Generated/**"]
  }
}
```

```sh
export NOVI_HOME="$HOME/.novi-worker"
novi -p - --json --policy "$NOVI_HOME/coding.json" \
  --request-id build-8291 --record-events --heartbeat 5 \
  --idle-timeout 900 --max-runtime 7200 --max-turns 200 --max-cost-usd 10 < PRD.md
```

`-p -` 等待 stdin 结束后开始任务。按需传 `--model MODEL` 和 `--effort LEVEL`。并行读取 stdout 和 stderr，避免管道写满阻塞进程。只有 stdout 提供 JSONL。不要将两条流合并。参数解析失败可能仅有 stderr 和非零退出码。

### 授权范围

- 本地 `-p --policy FILE` 和 `acp --policy FILE` 只允许显式列为 `allow` 的工具，启动时读取一次。未知工具或配置错误会停止启动。每次恢复都要重新传入策略。不能与 `--yes`、`--ask` 或 SSH 工作区混用。普通 `-p` 默认拒绝工具。`--yes` 会授予全部工具和无沙箱 Bash。
- `files` 约束原生写操作。省略时，已授权的写工具可操作原生工具允许的整个工程。`writable` 是项目相对 glob 列表，`*` 不跨目录，`**` 可跨目录。`readonly` 优先，目录本身和后代可分别指定。读、搜索、图片等工具按工具名授权，仍可读取工程内符合原生规则的内容。策略不会清除已保存的历史，切换信任范围时新建会话。
- `mkdir` 创建一级目录。`move` 的源和目标都要可写，不覆盖目标。修改、移动、删除文件前使用 `read`，本次进程写入的版本也有效。macOS 和 Linux 上可移动小目录，检查每个后代路径和文件版本，最多 1024 项、合计 16 MB。移动目录后重新读取文件。`delete` 只删除文件或空目录。删除不进入回收站。
- 策略模式下默认关闭个人技能、项目技能、命令模板、Hooks 和全局 MCP。可在策略根下用 `"extensions":{"skills":true,"project_skills":true,"hooks":true,"mcp":true}` 分别启用。项目技能仍受 `config.json` 开关约束。项目指令由原有信任设置和 `--trust-project` 决定。ACP 客户端传入的 MCP 仍需 `acp --yes`。
- 如确需执行固定检查，可在可信工程使用单独策略 `{"tools":{"bash":"allow"},"bash_commands":["swift test"]}`。按整条命令精确匹配，省略 `bash_commands` 会允许任意命令。Bash 与 `files` 不能同时启用。命令可加载工程脚本，Hooks 也可执行本机程序。策略不能代替系统沙箱。工作台可在独立受控环境完成构建。

## 消费事件

每行包含 `schema`、`timestamp`、`run_id`、`request_id`、`session_id` 和从 1 开始的 `seq`。会话建立前 `session_id` 可以为 `null`。`--request-id` 最多 256 字节，供调用方关联记录，同一个值重复启动仍会执行任务。避免把敏感信息放进 ID。

| 事件 | 工作台如何使用 |
|---|---|
| `session` | 保存 `session_id`、`run_id`、`model` 和 `resumed`。`session_path` 是本机目录 |
| `model_call`、`text`、`reasoning`、`usage` | 展示本轮活动和增量回复，推理摘要取决于配置 |
| `retry`、`transport_fallback`、`compaction_start`、`compaction`、`compaction_failed` | 记录网络重试、传输切换和上下文压缩 |
| `tool_start` | 通过 `call_id` 关联工具请求和结果。此时还没有完成授权 |
| `tool_output` | 本地 Bash 的合并输出预览。按完整行脱敏，`clear` 清空预览，`replace_last` 替换末行，再追加 `delta`。无换行内容可能只在结束时可见 |
| `tool_end` | 使用 `status`、`executed`、`exit_code`、`timed_out`、`duration_ms`、`error_code`、`change` 和 `result`。结束文本可能截断 |
| `heartbeat` | 查看 `state`、`elapsed_ms`、`idle_ms`、`current_tool`、`turns`、`tool_calls` 和 `last_activity_at`。心跳不延长空闲期限，也不能证明代码有变化 |
| `control_ack` | 按 `command_id` 追踪指令的接收和生效状态 |
| `event_log_truncated` | 日志已达到容量限制，后续普通事件只发往 stdout |
| `result` | 结合进程退出码判断调用是否结束。最终答案在 `summary`，停止原因在 `stop_reason` |

每次 `model_call` 开始一段新的回复。默认追加 `text.delta`，若收到 `text.replace: true`，用该事件的 `delta` 覆盖当前段。服务端只流式发送了前缀时，Novi 会补发剩余文本。生成工具参数的有效增量会刷新空闲时间，未完成的参数不会作为文本发送。启动和收尾钩子的状态分别为 `starting_hooks` 和 `finishing_hooks`。

`tool_end.status` 取值为 `succeeded`、`failed`、`invalid`、`denied`、`cancelled`、`timeout` 或 `unknown`。运行中取消且无法确认副作用时使用 `unknown`。`result.tool_summary.requested` 包含整个已解析的工具批次，`skipped` 统计中途停止后未进入处理流程的调用，`executed` 统计进入执行阶段的调用。`native_file_changes` 统计成功的原生变更操作次数，无法覆盖 Bash 产生的修改。同一文件的反复编辑会重复计数。`result.status` 为 `done` 或 `replied` 且退出码为 0 表示这次对话正常结束。仍要检查实际代码、构建和测试。记账使用 `run_usage`，会话累计值在 `session_usage`，费用未知保留 `null`。

## 双向控制

启动 `novi -p - --json --control --policy "$NOVI_HOME/coding.json"`，保持 stdin 打开，每次写入一行 JSON 并刷新。第一行提供任务。若已在命令行指定任务，跳过第一行。每行最多 256 KiB，等待追加的指令最多 32 条。

```jsonl
{"type":"task","text":"按 PRD.md 实现计数功能"}
{"type":"status"}
{"type":"append","command_id":"a1","text":"优先处理计数，暂缓统计页面"}
{"type":"pause","command_id":"p1"}
{"type":"resume"}
{"type":"cancel"}
```

任务建立后使用 `control_ack` 回执。建议每条指令提供不同的 `command_id`，长度为 1 至 256 字节，省略时由 Novi 生成。无效 ID 返回 `rejected/INVALID_COMMAND_ID`，与尚未生效的指令重复则返回 `rejected/DUPLICATE_COMMAND_ID`。ID 不是持久幂等键。`accepted` 表示已排队，`applied` 表示已生效，`rejected` 表示当前状态不允许执行，`expired` 表示执行前已被取代或本次运行已结束。`status` 的回执包含 `snapshot`。收尾期的暂停和追加会被拒绝，`reason` 为 `RUN_FINISHING`。

追加指令的 `applied` 表示内容已写入会话，即使随后取消或预算耗尽，恢复时仍可能包含该消息。它不保证下次模型请求已发出，断线后请核对会话再决定是否重发。追加消息共享运行预算。`pause` 等待模型或工具操作边界，收到 `paused` 后才算暂停。`resume` 继续本次执行，`--resume ID` 则用于新进程恢复已保存的会话。暂停期间断开 stdin 会取消，其他情况下 EOF 结束控制输入。`cancel`、SIGINT 和 Unix 非交互 SIGTERM 中断当前操作，清理本地 Bash 进程组，正常中断退出码为 130。已产生的变更保留。

`--heartbeat`、`--idle-timeout`、`--max-runtime` 都以秒为单位，仅用于 `-p --json`，默认关闭。暂停期间只继续计算总时长。`--max-turns` 覆盖 `NOVI_MAX_TURNS`。压缩摘要和缓存续期也消耗请求额度；只剩一次时跳过续期，留给正式回复。成功续期计入 `model_calls` 和费用。`--max-cost-usd` 单独限制本次运行，配置中的 `max_cost_usd` 限制整个会话。每笔费用取到最接近的纳美元，正费用最低按一个纳美元计算。请求前检查两项预算，最后一次请求仍可能超出剩余额度。历史费用未知时仍可统计和限制本次运行费用，若启用会话累计上限则继续拒绝请求。

## 断线、失败和恢复

```sh
novi sessions status "$SESSION_ID" --json
novi sessions events "$SESSION_ID" --run-id "$RUN_ID" --after 42 --json
novi sessions check "$SESSION_ID" --json --max-cost-usd 10
novi -p - --json --resume "$SESSION_ID" --policy "$NOVI_HOME/coding.json" < followup.md
```

`sessions --json`、`sessions show ID --json` 和 `sessions status ID --json` 都返回 `session_id` 和 `session_path`。列表和详情保留会话元数据中的 `id`。查询失败时检查非零退出码和 JSON 的 `error_code`。回放流中的 `type: "error"` 表示本次读取失败，不能当作任务的最终结果。

`status` 无需抢占会话，`busy` 表示锁被占用，`running` 表示持锁且在运行，`stale` 表示遗留的运行记录。时间字段取自最近一次快照，长时间静默时建议启用心跳。`--record-events` 在会话目录保存本次 JSONL，按 `run_id` 和 `seq` 去重。`--after` 为排他游标，只读完整行，不会重跑工具。回放从序号 1 开始校验，除 `event_log_truncated` 标记与带截断标志的 `result` 之间外，缺号、重复和倒序均报 `EVENT_LOG_CORRUPTED`。日志可含源代码和命令输出，按敏感数据管理。

每个回放文件默认最多 100 MiB，可通过 `--event-log-max-mb 100` 设置。Unix 上启动时还会根据可用磁盘空间下调上限。达到上限后 `result.event_log_truncated` 为 `true`，回放可能跳过部分序号，过大的终态只保留状态、用量和执行统计等字段。实时 stdout 仍保留完整事件。`--event-retention-days 7` 在本会话下次启用该选项开始记录时，删除最后修改时间已满 7 天的旧事件日志。省略时不自动删除，两项参数均需 `--record-events`。

工作台应持续读取 stdout，输出队列已满或连续 5 秒无写入进展会停止任务。工具完成后先保存结果再通知外部，输出异常时可先检查本地记录再决定是否恢复。

`check` 在本机只读校验会话、工具恢复记录、历史、工作目录、连接绑定和费用条件。可传入准备在本次运行使用的 `--max-cost-usd`。检查失败返回非零和包含 `reason` 的 JSON。预检不调用模型，也不预留会话。恢复时使用同一个 `NOVI_HOME`、工作目录与保存的连接。跨设备通过工作台交接代码和上下文。

失败时读取 `result.error_code`、`phase`、`retryable` 和 `error`。以下是常见处理方式。

| 错误码 | 建议处理 |
|---|---|
| `SESSION_BUSY` | 等待原进程结束，核对执行权 |
| `SESSION_NOT_FOUND`、`SESSION_AMBIGUOUS`、`WORKSPACE_MISMATCH` | 检查完整 ID、配置根目录和 cwd |
| `CONNECTION_CONFIRMATION`、`CONNECTION_UNAVAILABLE`、`AUTH_REQUIRED` | 恢复原连接或由用户在终端确认 |
| `TOOL_DENIED`、`INVALID_POLICY`、`INVALID_CONTROL` | 检查策略文件或调用协议 |
| `RATE_LIMITED`、`PROVIDER_UNAVAILABLE`、`NETWORK_ERROR` | 结合 `retryable`、已产生的修改和工作台执行记录决定是否等待重试 |
| `MAX_RUNTIME`、`IDLE_TIMEOUT`、`MAX_TURNS`、`BUDGET_EXCEEDED`、`COST_UNKNOWN` | 核对现场、已用额度和停止原因 |
| `SESSION_CORRUPTED`、`RECOVERY_FAILED`、`STORAGE_ERROR` | 检查会话文件、磁盘空间和文件权限，保留原始记录 |
| `EVENT_LOG_NOT_FOUND`、`EVENT_LOG_CORRUPTED` | 检查是否启用了事件记录、日志是否过期以及记录完整性 |
| `INTERRUPTED`、`OUTPUT_BLOCKED`、`OUTPUT_DISCONNECTED`、工具 `SIDE_EFFECT_UNKNOWN`、缺少最终事件 | 保留工作树，核对进程、Git 和外部操作后再决定如何恢复 |

`retryable` 只作提示。断线后先补取已有结果，避免重复派发。强制杀进程、系统断电或输出管道损坏时可能收不到 `result`。工作台仍需保留外部看门狗和任务租约。

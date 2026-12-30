# Novi 自动化调用指南

工作台在目标工程目录启动一个 `novi -p` 子进程。把任务交给 Novi，工作台负责持有执行权、保存事件、核对 Git 变更和独立验收。每个工作树同一时间只分配一个写入任务。Novi 的锁针对会话，同一目录可以有多个不同会话。

## 外部监督接口（Supervisor CLI，schema 1）

工作台可用 `novi capabilities --json` 检查 `features.goal_supervisor`。在目标的原工作目录、同一个 `NOVI_HOME` 运行以下命令。需要运行 Goal 的进程也使用支持此接口的版本。命令无需模型凭据，不启动或恢复 Goal，也不直接编辑 `state.json`。

```sh
novi goal supervisor status "$ID" --json
novi goal supervisor review "$ID" --request-id audit-01 --json
printf '%s' '优先完成客户查询，保留原验收要求。' | \
  novi goal supervisor steer "$ID" --request-id ticket-42 --stdin --json
novi goal supervisor status "$ID" --request-id ticket-42 --json
```

- `status` 返回 `schema`、`id`、目标 `status`、`goal`、带 ID 的 `pending` 和 `done`、`sessions`、`max_iterations`、`cost_usd`、最近四轮的 `recent` 及所有回执 `requests`。更早的证据可从 `goal status ID --json` 获取。指定 `--request-id` 时只返回基本标识、目标状态与单条 `request`。未知 ID 报错。
- `review` 请求独立审查；`steer` 接受一条建议（位置参数或 `--stdin`，UTF-8，最多 8192 字节）。调用方生成每个目标内唯一的 `--request-id`（1–96 个 ASCII 字母、数字、点、下划线或连字符）。同 ID、同类型及相同规范化内容的重试返回同一请求的最新回执；冲突报错。每个目标最多保存 1024 条请求。不要在消息或 ID 中传递凭据；本地收件箱和审查记录按敏感数据管理。
- 成功退出码 0，`--json` 时 stdout 为单行 JSON；失败非零，诊断在 stderr。投递成功只表示已收件，**不表示已执行纠偏**。目标状态与请求状态分开。首次回执示例：`{"schema":1,"id":"AbCd123456","status":"running","request":{"request_id":"ticket-42","kind":"steer","status":"queued"}}`。
- 轮询 `request.status`：`queued` 等待处理，`evaluating` 正在评估，`decided` 已保存判断，并附 `session`、`decision`、`summary` 和 `ready`。`continue` 沿用方向，`guide` 给出后续指导，`schedule` 先执行所选待办 ID，`blocked` 需要人工介入。后续会话持续携带最近一次 `guide` 或 `schedule` 的摘要。完成情况仍需检查实际工作与验收证据。
- 运行进程在会话和检查结束后的安全边界按入队顺序启动独立只读 Supervisor，每次计入正常预算。暂停、阻塞、预算耗尽或中断时请求保留，正常恢复条件不变。中断前未形成决策的请求恢复后可重新评估。终审期间收到请求时先处理再重新终审；已完成目标拒绝新请求。外部反馈是建议，不是授权，不能批准完成、跳过暂缓项、修改原始目标或放宽工具策略。不要把本地 CLI 直接暴露给不可信调用方。

## 多会话目标（本地前台）

如需 Novi 自己调度多个会话，使用 `novi goal '目标及验收标准' [--policy FILE] [--check '固定检查']`。它不是 `-p --json` 事件流。stderr 提示目标 ID、阶段和执行进度；仅全部验收通过后将审查摘要写入 stdout 并以零退出。用 `novi goal status ID --json` 查看最近检查点，`history` 关联各阶段的独立会话 ID、任务、摘要和检查结果。`cost_usd` 为已知累计美元或 `null`，运行中只反映已保存的进度。`novi capabilities --json` 的 `features.goals` 表示支持此入口。

- `pending` 和 `done` 仍是标题列表；`milestones` 包含稳定的 `id`、`kind`、变更标记和退回次数。审查可以引用完成项的 ID 改名退回，退回后移回待办，需要重新验收。旧版纯标题检查点按修改任务读取。`history` 将模型摘要 `summary` 与控制器验收错误 `check_error`、实际检查结果 `check_passed` 分开记录。`evidence` 包含成功/失败计数、最多 64 个变更路径、最近 12 个操作及未解决的失败。每个新会话获取成功的规划基线、有限长度的决策及失败摘要和最近四轮记录。新会话的首次检查点保留继承的失败。检查点按操作保存全部未解决项，传给模型时每条历史记录最多展示 16 项，其余数量记作 `more_failures`。
- 规划、分析类里程碑和审查仅允许策略内的只读原生工具，关闭会话钩子。修改类里程碑默认可自动执行全部工具。使用 `--policy FILE` 时，策略必须至少允许一个只读工具，并允许指定的 `--check` 命令（如有）。检查超时为 600 秒。控制器直接执行这条用户命令，不接受模型生成的检查命令，也不经过 Agent 工具钩子；请只使用可信、无破坏性、可重复的检查。修改任务报告 `done` 必须有本里程碑内的变更证据；原生操作取工具事件，Bash 在允许 `glob` 时比对可发现文件的大小和修改时间，跳过隐藏文件、被 `.gitignore` 排除的文件和常见构建目录。Bash 已返回退出码后，即使后续模型请求失败，控制器也会比较快照并保存已发现的变更。强制终止进程可能来不及比较。元数据变化不能证明代码正确，只有 Bash 写权限却不允许 `glob` 的策略请改用原生写操作。未传 `--check` 时不保证测试通过。
- 仅修改类里程碑可报告 `already_satisfied`，表示需求原本就已满足。要求该里程碑没有变更记录、本次执行会话有成功的原生只读工具调用（`evidence.inspected`），且没有未解决的失败。单独的 Bash 成功或 `--check` 通过不能替代这些条件。仍执行指定的 `--check` 并由独立审查会话决定最终是否批准；可在 `history[].outcome` 区分这一结果与 `done`。
- 原生 `read` 按实际尝试的路径记录结果。部分成功的批次在 `evidence.succeeded` 和 `evidence.failed` 各计一次。受限、二进制或超限文件会留下未解决记录，成功重读对应路径后清除，可以单独重读。`missing_reads` 记录最多 16 条文件缺失信息。这些探测不计为成功证据，也不会作为 `unresolved` 强制重试。任务仍需其他成功证据，缺少必需输入时应报告 `blocked`。旧检查点中无路径、无错误类型的批量 `read` 标记，仅在只读分析已有一轮成功调用且无新增失败后停止继承，历史记录保留。
- `verify` 支持在同一里程碑中修正或替换探测脚本。自动匹配仅识别独立的 Node/Python 内联脚本因调用、类型或语法错误而退出 1 的情况。控制器从脚本语法树提取明确的文件、程序名称，或带执行权限检查的软件包清单；后续探测必须覆盖原目标、实际执行且退出 0。报告 `done` 时若未记录工作区改动且指定的 `--check` 没有失败，`evidence.reverified` 记录原失败和替代命令的指纹对应关系，保留 `failed` 计数和原始历史。跨会话时从原会话日志核对失败命令及结果，新会话仍须实际复验。不会重放原命令。无法确认目标、原始记录不可用、测试断言失败等情况仍需成功重试对应操作或通过授权检查。目标匹配不能证明任意脚本语义等价，关键验收请指定 `--check`。
- `verify` 中无法自动拆解的 Node/Python 内联诊断（如 `set -eu` 下的脚本及后续命令）出现可识别的脚本错误时，若没有指定 `--check`、未记录工作区变更、未解决项都是此类失败且失败后有本轮实际退出 0 的命令，`done` 会进入 `disputed`，由紧接着的只读 Replanner 独立核对。模型必须检查所有子命令（包括提前退出未执行的部分），成功使用原生只读检查，并以 `reverified` 引用足以覆盖原要求的成功命令编号。`history[].citations` 保存对应命令指纹，原失败不改写。复核上下文最多含 4 条失败、8 条后续成功，命令最多 4096 字节，输出片段最多 2048；检查点不保存这些命令和输出正文。暂停或更换进程后不能凭上次的成功直接通过。若一轮成功核查仍只继承旧失败且停滞预算有余，Replanner 可提出新方案或调度独立工作；缺少复核证据时不能免除失败。最终仍须独立终审。
- 终审 `approved` 和 `replanner` 决策必须是单独的 JSON 对象，可以使用完整的 Markdown JSON 代码围栏。带有额外说明的批准报告须先修正格式，以免把示例或引用当成最终决定。其他报告允许单个 JSON 对象外带代码围栏或说明。报告格式不合要求时，控制器先保存原会话的脱敏回答摘要和解析原因；若预算允许，在同一会话请求一次纯文本格式修正，不执行工具或钩子。这步计入 `--max-turns`、时间和费用，不占新会话。修正结果仍须通过证据和验收检查；仍无效时计一次停滞。有效的 `blocked` 报告不触发格式修正。
- 规划、执行或终审报告 `blocked` 时，控制器保存现场，启动独立的只读 `replanner` 会话。即使还没有计划或只剩一个任务，也由模型结合原始目标、规划基线、待办和已完成项、历史决策、阻塞报告及工具证据判断。它可以只读检查项目，不能执行 Bash、修改文件或批准整个目标。旧版因 `blocked` 报告停止的目标在普通恢复时也先走这一步。
- `replanner` 可用 `resume` 给原阶段新的解决方案，或用 `blocked` 说明必须人工介入的原因和恢复条件。有待办时还可用 `schedule` 按 `ready` 中的 ID 顺序先执行选定工作，或用 `prepare` 在当前项前插入同类型或只读分析类前置任务。未选任务保留，暂缓不算完成；`milestones[].deferred_at` 是原阻塞会话序号（从 1 开始）。再次排到暂缓项时，决策会话会重新拿到原报告。恢复执行时，若该里程碑上一次未完成的同类会话已不在最近四轮内，控制器会另附其摘要和受限的工具证据。重排不会清除未解决失败、改变里程碑类型或跳过 `--check` 与终审。
- 需要 Git、Node 或测试命令的核查可规划为 `verify`，工具仅限策略允许的原生只读工具与 Bash。必须有本次会话的成功 Bash 证据，不能用文件读取代替；不要求文件改动。Bash 可以写文件，**不是只读沙箱**，建议用 `--policy FILE` 的 `bash_commands` 精确限定命令。使用 `novi goal status ID --json` 查看 `history` 最近阶段及 `milestones` 中当前待办的 `kind`。仅当状态为 `blocked` 且首项待办为 `analysis` 时，可用 `novi goal resume ID --verify-analysis --policy FILE` 显式将这一项改为 `verify`；如有 `--check` 须原样重传。普通恢复不改变任务类型，规划和最终审查始终不能直接调用 Bash。新版检查点含 `verify` 时请使用新版 Novi 恢复。
- 每次规划、执行、阻塞决策和审查都计入 `--max-iterations`。`--max-turns`（或 `NOVI_MAX_TURNS`）至少为 2。步数耗尽时下一会话继承工作记录，产生变更且没有未解决失败的重试不算停滞。首次阻塞允许独立决策；在取得进展前，同一阶段或里程碑再次阻塞会计入停滞，换方案或重排本身不算进展。无效报告、无进展重试或检查失败也计入连续停滞次数；同一 ID 的退回次数单独受 `--max-stagnation` 限制。暂停不清零，人工处理 `blocked` 后恢复才重置。达到 `--max-stagnation` 或需要用户决策时 `blocked`，处理阻塞后手动恢复。达到总会话数或费用限制时 `budget_limit`。`--max-cost-usd` 限制整个目标；配置中的 `max_cost_usd` 仍按单个会话执行。
- 从另一终端执行 `novi goal pause ID` 请求在当前会话及检查后暂停，查询 `paused` 确认；如果已结束以最终状态为准。`novi goal resume ID` 在原目录、原连接开始新会话。恢复时不继承工具策略，需要限制工具时请重新传入 `--policy FILE`。原有 `--check` 必须逐字重传。需要覆盖默认模型或信任项目指令时重新指定 `--model`、`--trust-project`。恢复时的预算参数指定新的**总额**，不清零。
- Ctrl-C、SIGTERM（Unix）、总时限或工具结果未知会中断。收到 `interrupted` 先检查工作树、关联会话和外部操作，确定可继续后才在恢复命令追加 `--ack-interrupted`。`runtime.json` 每 5 秒预留下一时间片，正常停止按实耗结算，硬退出时按最后预留值计算，不计离线时间。旧检查点无预留记录且异常退出时视为用完时限。硬退出时历史费用可能无法确认，启用费用上限的目标无法继续；总时限中断还需提高 `--max-runtime`。不会自动撤销已写入的文件。
- `NOVI_HOME` 使用工程外独占目录。锁仅在同一 `NOVI_HOME` 内协调同项目的长任务，普通会话或外部进程不会被阻止。不要并发写入。状态文件含任务和工作摘要，不要接受来自仓库的替代文件。没有后台守护进程。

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

- **升级提示**　从启动参数中删除 `--yes`。`-p`、管道输入和 ACP 默认自动执行工具，包括文件写入和无沙箱 Bash。只接入可信任务和客户端。如果脚本依赖原先的默认拒绝行为，请传入 `--policy FILE`，文件内容为 `{"tools":{}}`。
- 本地 `-p --policy FILE` 和 `acp --policy FILE` 只允许显式列为 `allow` 的工具，启动时读取一次。未知工具或配置错误会停止启动。每次恢复都要重新传入策略。策略不能与 `--ask` 或 SSH 工作区混用。指定 `--ask` 时，无法在终端确认就拒绝执行工具。
- `files` 约束原生写操作。省略时，已授权的写工具可操作原生工具允许的整个工程。`writable` 是项目相对 glob 列表，`*` 不跨目录，`**` 可跨目录。`readonly` 优先，目录本身和后代可分别指定。读、搜索、图片等工具按工具名授权，仍可读取工程内符合原生规则的内容。策略不会清除已保存的历史，切换信任范围时新建会话。
- `mkdir` 创建一级目录。`move` 的源和目标都要可写，不覆盖目标。修改、移动、删除文件前使用 `read`，本次进程写入的版本也有效。macOS 和 Linux 上可移动小目录，检查每个后代路径和文件版本，最多 1024 项、合计 16 MB。移动目录后重新读取文件。`delete` 只删除文件或空目录。删除不进入回收站。
- 策略模式下默认关闭个人技能、项目技能、命令模板、Hooks 和全局 MCP。可在策略根下用 `"extensions":{"skills":true,"project_skills":true,"hooks":true,"mcp":true}` 分别启用。项目技能仍受 `config.json` 开关约束。项目指令由原有信任设置和 `--trust-project` 决定。ACP 使用策略时拒绝客户端传入的 MCP 服务。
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

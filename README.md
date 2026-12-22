# novi

一个用 Rust 写的极简终端编程助手。首版借鉴 [FreeHand](https://github.com/microsoft/FreeHand) 的任务循环，只有一个工具：Bash。模型决定下一步，novi 负责执行获准的命令、收集结果并维护上下文。

## 运行

需要稳定版 Rust、Cargo 和 `/bin/bash`。当前使用 Unix 进程组。已在 macOS 上通过本地模拟服务和 Magpie 网关验证。

```sh
cargo build --locked
# 先按下文配置本机网关，或为直连 OpenAI 设置 OPENAI_API_KEY
./target/debug/novi '读取 Cargo.toml，解释项目依赖'
./target/debug/novi                 # 连续对话，/exit 或 Ctrl-D 退出
printf '解释 Rust 的 Result' | ./target/debug/novi
```

## 会话管理

下面用 `novi` 表示已安装的命令。在源码目录也可以用 `cargo run -q --` 或 `./target/debug/novi` 代替。例如 `cargo run -q -- -c`。

```sh
novi '帮我分析这个项目'             # 首次发送消息时创建会话
novi -c '继续说明测试是如何运行的'   # 在当前目录最近的会话里追加任务
novi --continue                      # 交互式继续最近会话
novi --resume                        # 在终端按编号或 ID 选择
novi sessions                        # 最近 30 个会话，按最后活动时间排序
novi sessions --all --limit 100      # 所有目录，包括旧版未绑定项目的会话
novi sessions list --json            # 机器可读列表
```

命令中的 `ID` 可替换为完整 ID 或唯一前缀。`-c` 只查找**当前工作目录**，包括单次任务和交互对话。没有记录时会提示错误。要恢复其他目录的会话，先进入对应目录，防止工具在错误的项目中执行。旧版 `session-*` 没有目录信息，必须显式选择，首次追加消息后绑定目录。恢复使用当前模型和网关，切换模型时不会沿用原模型的加密推理项。历史内容会随下一条消息发送到当前服务。

```sh
novi --resume ID '继续上次的任务'
novi --resume ID --fork              # 在副本中继续，也可用 -c --fork
novi sessions show ID                # 查看标题、项目、更新时间和用量
novi sessions rename ID '项目分析'
novi sessions fork ID                # 仅创建分支，输出新 ID
novi sessions export ID              # Markdown 输出到 stdout
novi sessions export ID -o notes.md  # 不覆盖已有文件
novi sessions rm ID                  # 确认后移至回收站；脚本需显式加 -y
novi sessions --trash
novi sessions restore ID
```

这些 `sessions` 命令在本地执行，不需要模型密钥。分支复制上下文、历史和累计用量，**不会复制或回滚项目文件**。两个会话仍会操作同一个工作目录。删除仅将会话移至 `~/.novi/trash/`，不会删除工作目录中的改动。

### 对话内命令

| 命令 | 作用 |
| --- | --- |
| `/sessions`、`/sessions --all` | 查看当前目录或所有会话 |
| `/resume [ID]` | 选择或切换会话，显示最近回复摘要 |
| `/new`、`/clear` | 回到空上下文，原会话仍可恢复 |
| `/rename 标题` | 修改当前标题，默认用第一条消息的首行，不额外请求模型 |
| `/fork` | 创建并进入当前会话的分支 |
| `/context` | 查看会话路径、用量及上下文（不显示加密推理项） |
| `/export [文件名]` | 导出当前历史；不指定路径时打印 Markdown |
| `/delete` | 确认后将当前会话移到回收站 |
| `/help`、`/exit` | 查看帮助、退出 |

交互时用 `//` 开头发送以 `/` 开头的普通消息。会话目录同一时间仅允许一个进程操作；另一个终端仍可以列出会话。恢复不会自动重跑未完成的命令，遇到执行结果未知的操作，请先核实文件状态。

### 本地文件

[session.rs](src/session.rs) 管理会话目录，使用文件系统而非数据库。`session.json` 记录 ID、标题、项目路径、模型、UTC 时间、分支来源和累计用量。`transcript.json` 是可编辑上下文，`last_good.json` 用于恢复被拒的编辑，`pending.json` 是执行工具期间的临时检查点。`history.jsonl` 保存用户消息、助手回复、工具调用和已捕获输出，用于 Markdown 导出及防止重复调用。精简上下文不会删除历史日志。旧会话只能保留迁移时仍然存在的内容。导出文件可能包含项目代码和命令输出，分享前请先检查。

## 模型配置

novi 在新会话首次发送消息或恢复会话时读取 `~/.novi/config.json`。只读取当前用户的配置，不加载项目目录、会话目录或 FreeHand 的设置。首版采用 FreeHand 当前连接的字段，保存一个生效的连接。暂时只支持 OpenAI Responses API。

### 使用本机 Magpie

确保 Magpie 正在运行。安装 [novi 的 Magpie Agent 插件](integrations/magpie/README.md) 后，可在 Magpie 的 Agent 页面选择模型和推理强度。模型切换会在下次启动 novi 时生效。

手动配置时，以下示例中的地址和模型名应与本机网关的模型列表相符。

```json
{
  "provider": "openai-responses",
  "model": "auto/gpt-6.3-astra",
  "gateway": {
    "api_base": "http://127.0.0.1:3425/v1",
    "api_key_env": "NOVI_MAGPIE_KEY"
  },
  "reasoning_effort": "high",
  "context_window": 922000
}
```

`gateway.api_base` 填带版本号的地址，novi 追加 `/responses`。`gateway.api_key_env` 只填环境变量名。对回环地址，变量未设置时不发 Authorization 头，使用 `novi/<版本号>` 作为 User-Agent。其他地址要求 HTTPS 和非空密钥。网关连接不会自动借用直连 OpenAI 的密钥。

`reasoning_effort` 可选，按 `reasoning.effort` 传给模型。选择不支持推理强度的模型时省略此字段。`context_window` 是可选正整数，用于状态行显示，不会改变模型的实际容量。

### 直连 OpenAI

省略 `gateway` 并通过当前终端或密钥管理工具设置 `OPENAI_API_KEY`。使用账户可用的模型名，以下示例指定一个模型。

```json
{
  "provider": "openai-responses",
  "model": "gpt-5-mini"
}
```

### 临时覆盖

| 环境变量 | 行为 |
| --- | --- |
| `NOVI_MODEL` | 覆盖配置文件的 `model`。两处均未设置时使用 `gpt-6-astra`。 |
| `OPENAI_BASE_URL` | 优先于 `gateway` 并切换到 `OPENAI_API_KEY`。不设置此变量且没有网关时，默认使用 `https://api.openai.com/v1`。 |
| `NOVI_MAX_TURNS` | 每条用户消息最多请求模型 1000 次，可设为更小的正整数。 |

切换地址时请同时核对模型名、推理强度和上下文窗口。不要将密钥写进 JSON。无法解析配置、存在未知字段或协议不受支持时，novi 会在发送请求前报错。

## 命令权限

**Bash 不在沙箱内。** 命令以当前用户身份从当前目录运行，可以访问其他目录和网络。终端默认逐条展示命令并等待确认。没有交互终端时，未获授权的命令会导致程序退出。`--yes` 授权本次进程中的所有命令，仅建议在隔离环境中使用。Ctrl-C 停止任务，不撤销已写入的改动。

命令不读取登录配置，子进程只继承少量基础环境变量。命令输出会写入本地会话并发送给模型。novi 尝试遮蔽常见凭据字段和私钥，但不能识别所有敏感数据。不要批准读取凭据的命令，也不要把密钥写入任务或会话文件。

## 从一次任务读懂循环

沿 [main.rs](src/main.rs) → [cli.rs](src/cli.rs) → [Agent::submit](src/agent.rs) 阅读。一次 `submit` 可以包含多次模型请求。例如，用户要求检查依赖时会经历以下步骤。

1. 把任务作为 `user` 消息写入会话。[Model::call](src/model.rs) 将提示词、会话中的 `items` 和 Bash 定义一起发送至 Responses API。
2. 模型返回 `function_call`，例如 `cat Cargo.toml`。[Response::digest](src/model.rs) 提取本轮文本和工具调用。只执行新响应中的调用，不执行会话文件里的历史记录。
3. [bash::invoke](src/bash.rs) 依次校验、确认和执行命令，将输出和退出状态按 `call_id` 配成 `function_call_output`。非零退出码也交给模型判断。默认超时 120 秒，最多保留前 40,000 字节并标记截断。
4. [Transcript::append](src/transcript.rs) 合并上下文编辑、模型响应、工具结果和状态行。下一次模型请求带上更新后的历史。只有完成的非空纯文本回复且没有工具调用时才正常结束。中途说明和状态写 stderr，最终答案写 stdout。

每个会话的上下文位于 `~/.novi/sessions/<ID>/transcript.json`，首次发言或恢复时显示路径。Bash 可通过 `$NOVI_SESSION/transcript.json` 访问。文件为 `{"items": [...]}`，内容是 Responses API 的输入项。工具执行期间若编辑了文件，替换的是旧历史，本轮新结果仍保留。格式错误的编辑会另存备份。若服务以 HTTP 400/422 拒绝编辑，恢复先前历史并保留本轮工具结果，不重新运行命令。会话文件保留模型返回的条目 `id` 和 `status`，再次提交时去掉这些字段，保留用于配对的 `call_id`。

## 与 FreeHand 的边界

- [prompt.md](src/prompt.md) 来自 FreeHand，原文随程序编译，启动时填入会话路径和 `input_image` 类型。原项目许可见 [LICENSE-FreeHand](LICENSE-FreeHand)。运行 novi 不需要 Python 或 FreeHand。
- 使用非流式 Responses API。响应整体或其中的输出项标记为未完成时，丢弃该轮工具请求并继续，连续三次空响应则报错。费用只在服务返回 `usage.cost_usd` 时累计，不猜测价格。
- 支持在上下文中直接放入 API 接受的 `input_image` 项，未实现本地图片路径自动转换、自动压缩或其他模型协议。

## 验证

```sh
cargo test --locked --test sessions # 会话管理、跨进程恢复及伪终端测试
cargo test --locked --test runtime  # 运行参考 FreeHand 的核心流程测试
cargo test --locked                 # 运行全部测试
```

[核心流程测试](tests/runtime.rs) 参考 FreeHand 的 `tests/test_runtime.py`。建议从 `bash_result_and_encrypted_reasoning_reach_the_next_request` 读起，按顺序查看首次请求、真实文件写入、第二次请求和最终会话。连续对话用伪终端验证每条消息的轮次上限和历史延续。

[模拟服务](tests/common/mod.rs) 只在本机回环地址监听，逐轮返回预设的 Responses API 响应并核对请求次数。测试在临时目录中运行实际的 novi 和 Bash，无需密钥或外部模型。[其他循环测试](tests/loop.rs) 覆盖命令授权、超时、重复调用、错误编辑和输出脱敏。

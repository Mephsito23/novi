# novi

一个用 Rust 写的极简终端编程助手。首版借鉴 [FreeHand](https://github.com/microsoft/FreeHand) 的任务循环，只有一个工具：Bash。模型决定下一步，novi 负责执行获准的命令、收集结果并维护上下文。

## 运行

需要稳定版 Rust、Cargo 和 Bash。Unix 使用 `/bin/bash` 和进程组。Windows 需要 Git for Windows，默认查找 `%ProgramFiles%\Git\bin\bash.exe`，也可以用 `NOVI_BASH` 指定绝对路径。Windows 使用作业对象管理子进程。目前在 macOS 上做实际运行测试，Windows x86_64 GNU 目标只做过交叉编译检查。

```sh
cargo build --locked
# 先按下文配置本机网关，或为直连 OpenAI 设置 OPENAI_API_KEY
./target/debug/novi '读取 Cargo.toml，解释项目依赖'  # 全屏终端发送后继续对话
./target/debug/novi -p '总结项目结构'                # 单次执行，脚本使用这个形式
./target/debug/novi                 # 连续对话，/exit 或 Ctrl-D 退出
printf '解释 Rust 的 Result' | ./target/debug/novi
```

传入任务时，stdin、stdout、stderr 均连接终端且支持全屏交互才会进入持续对话。`-p`、输入管道、带任务重定向输出或关闭动态显示时仍按单次任务执行。`-p` 不会询问 Bash 授权，未授权的命令会被拒绝。

## 终端界面

运行 `cargo run -q` 进入对话。支持终端交互时，novi 使用独立的终端屏幕，对话在上方滚动，活动提示、输入框和页脚固定在底部。屏幕回看区最多保留 100,000 行。正常退出时恢复原有终端，回写最近的对话（最多 5,000 行），并给出会话的累计输入、输出、已知费用和恢复命令。欢迎区显示版本、工作目录、Bash 授权模式、模型、协议、主机和凭据来源，不显示密钥值。输入栏下方显示模型、已配置的推理强度和快捷键。收到模型用量后，页脚显示最近一次任务请求的输入 Token 数。这个值与累计用量分开统计。已知窗口时显示占用条或百分比，空间足够且有费用数据时显示累计费用。

| 按键 | 作用 |
| --- | --- |
| `/` | 按前缀和内部子串筛选命令，↑↓ 或 Ctrl+P/N 选择，Tab 填入，Enter 确认，Esc 收起 |
| `?` | 空输入时打开自适应多列帮助，↑↓ 或 PgUp/PgDn 翻页，Esc 或 `?` 关闭 |
| ↑ ↓、Ctrl+R | 多行草稿先按显示列上下移动，到边界后浏览历史。Ctrl+R 搜索，选中后按 ↑ 可找回被替换的草稿 |
| PgUp / PgDn、滚轮、End | 翻阅对话，End 返回最新位置 |
| Ctrl+F | 搜索对话，高亮匹配项并显示当前序号和总数。Enter 后用 n/N、Ctrl+P/N 或 ↑↓ 按匹配项跳转，Esc 退出 |
| Ctrl+O | 展开或收起所有命令组，首次展开时也加载恢复会话中较早的步骤 |
| ← →、Home / End | 按字形移动，跳到输入开头或末尾 |
| Alt+Enter、Ctrl+J 或反斜杠后按 Enter | 插入换行 |
| 鼠标拖动、双击 | 拖动高亮，释放后复制。双击选词或路径。SSH 或系统剪贴板写入失败时使用 OSC 52，要求终端允许复制，最多 100,000 字节 |
| Alt+↑↓、Ctrl+↑↓、Ctrl+L | 按用户消息跳转、强制清屏重绘 |
| Ctrl+_、Ctrl+Y | 撤销、重做，最多 100 步。折叠文本和图片可整体删除和恢复 |
| Ctrl/Alt+←→、Alt+B/F | 按词移动。Ctrl+W、Alt+退格向前删除，Alt+D 向后删除 |
| Shift+方向键 | 选择输入文本。Ctrl+C 复制、Ctrl+X 剪切到内部寄存器，Ctrl+Y 优先重做，没有重做记录时粘贴 |
| Ctrl+G、Ctrl+X 后 Ctrl+E | 用 `$VISUAL`、`$EDITOR` 或 vi 编辑草稿，任务运行中也可用。折叠文本会展开，保留图片标记即可保留附件。Vim、nano、Emacs、VS Code 等支持末尾定位 |
| Ctrl+Z | Unix 终端挂起界面，用 `fg` 恢复。已启动的命令可能继续运行 |
| Ctrl+V | 从系统剪贴板读取图片，插入 `[Image #1]` |
| Alt+P | 空闲时打开模型选择器，切换或取消后恢复原草稿和光标 |
| Ctrl+U、Esc Esc | 清空草稿。两次 Esc 需在 1 秒内，Esc 优先关闭菜单。Esc Esc 或空闲时 Ctrl+C 清空后按 ↑ 可找回草稿 |
| Esc、Ctrl+C | 任务运行时停止当前轮。空闲时 Ctrl+C 清空草稿，空输入时在 1.5 秒内连按两次 Ctrl+C 中断退出 |
| Ctrl+D | 空闲且输入为空时退出。任务运行且输入为空时，在 3 秒内连按两次停止任务并退出 |

默认从当前目录的最近 100 个会话读取最多 300 条去重输入历史。可在用户配置中设置 `"cross_project_history": true`，当前目录优先，其他目录排在后面。文件图片在输入历史中还原为路径，剪贴板图片只保留随附文字。重新发送路径时从当前目录读取，恢复会话时使用已保存的快照。

粘贴超过 1,500 个字符或 20 行的文本会显示 `[Pasted text #1 +60 lines]` 一类占位符，发送时恢复原文。输入 `@` 触发路径补全，Tab 或 Enter 选中，目录可继续下钻。按路径前缀、文件名前缀、子串、字符顺序匹配排序。索引缓存 15 秒，最多访问 30,000 个目录项，遵守忽略规则，跳过隐藏项、符号链接、常见凭据和生成目录。和 FreeHand 一样，文件引用只插入路径，需要读取文件时仍走工具授权。

**全屏输入中的图片路径会作为附件发送。** 可在消息中写 `对比 a.png 和 "b b.jpg"`，用 `@` 补全，或在支持括号粘贴的终端一次拖入多张图片。Ctrl+V 可粘贴截图。只允许读取当前工作目录内的文件，符号链接解析后也必须在目录内。若只想提及路径，请用反引号包住文件名。代码围栏和折叠粘贴的正文不扫描图片。不要发送含凭据的截图。

支持 PNG、JPEG、GIF、WebP，单文件最多 20 MB、40 MP，每条消息最多 8 张。自动校正 EXIF 方向，长边超过 4096 像素或文件超过发送预算时缩小。重新编码可能丢失动画或元数据。发送预算默认每张 4 MB，可用 `image_max_bytes` 设置全局值，用 `model_image_max_bytes` 按完整模型 ID 覆盖。最终不超过 4 MB 和服务目录报告的 `image_max_bytes`。

```json
{
  "image_max_bytes": 3000000,
  "model_image_max_bytes": {"local/vision": 1500000}
}
```

输入和历史回放显示图片名、像素尺寸和大小。新附件在会话 `images/` 中单独保存，历史日志记录引用，分支复制快照。`transcript.json` 仍使用兼容 API 的内嵌 data URL。`/context show` 隐藏图片数据。若服务以 HTTP 400/422 拒绝图片，优先回滚尚未确认的上下文编辑，否则将当前上下文中的图片替换为文字标记，保留原始附件，在请求预算内尝试一次纯文本请求。

也可在会话的 user 消息中加入 `{"type":"input_image","path":"shot.png"}`。下次请求前会确认实际路径，批准后转换为内嵌快照。非交互或目录外路径会被拒绝，`--yes` 不代替图片确认。

**请求期间仍可输入。** 输入普通消息后按 Enter 排队；输入框为空时按 ↑ 可撤回最后一条尚未交付的消息。工具批次结束后，追问随下一次模型请求发送。如果模型已经给出最终回复，排队消息会合并为下一轮。仅输入但未按 Enter 的草稿不会自动发送。授权确认使用独立输入区，不会把草稿、队列或括号粘贴内容当成确认答复。

任务运行中可用 `/help`、`/skills`、`/status`、`/usage`、`/thinking`、`/theme`、`/mouse`、`/vim`、`/copy`。此时 `/quit` 或 `/exit` 会中断并退出。`!` 和 `!!` 可以在模型工作时执行，仍须通过 Bash 授权。手动命令和模型工具可能同时修改工作目录。手动命令运行期间按 Esc 优先停止该命令，`!` 的输出进入待发送队列，`!!` 的输出只显示在终端。

**请求失败不会关闭交互会话。** 例如网关返回 `response.failed` / 502 时，novi 在对话中显示错误，保留已经提交的用户消息，未交付的追问放回输入框。HTTP 429/502/503/504 或建连失败在请求预算内最多重试两次，等待 1、2 秒，可用 Esc 中断。流内 `response.failed`、断流、超时和压缩后的请求失败不自动重试。单次命令和管道任务出错时仍返回非零退出码。

`/resume` 和 `--resume` 可用方向键选择会话，也可以输入编号、ID 或标题筛选，Enter 确认、Esc 取消。`/theme` 打开主题选择器。`/theme auto`、`/theme dark`、`/theme light`、`/mouse` 和 `/vim` 的选择会保存到 `~/.novi/config.json`，对应 `theme`、`mouse` 和 `editor_mode`（`emacs` 或 `vim`）。自动主题在启动、获得焦点和每隔约 3 秒通过 OSC 11 查询终端背景，不支持时回退到 `COLORFGBG`，再回退到深色。

全屏界面在流式预览、回复完成和历史回放时共用 Markdown 渲染。标题、粗体、链接、嵌套引用、列表、任务列表、分隔线、表格及多层围栏代码会在接收期间显示。终端宽度改变时用原文重新排版，表格太宽时保留原文。围栏代码用 syntect 识别多行注释、字符串和语法作用域。TS/TSX 复用 JavaScript 语法。未知语言及超过 8192 字节的单行使用普通代码色。

工具运行时单独计时并预览已脱敏的完整行。Ctrl+O 展开当前对话中已结束命令的捕获内容，最多 4 MB。历史回放采用日志保存的截断结果。连续命令聚合为读取、搜索、列目录和其他命令的计数，失败时显示命令和末尾输出。分类只用于显示。授权提示仍展示完整命令。命令前留空格可按普通文本发送。`!command` 在本地执行，结果随下一条消息发送。`!!command` 只在终端显示，不写入会话、输入历史或逐命令输出文件。两种方式均沿用 Bash 确认和环境限制，私有模式不会隔离命令本身的文件和网络副作用。

设置 `NO_COLOR=1`、`TERM=dumb` 或在 Unix 上未设置 `TERM` 时，使用原有的纯文本输入和状态行。stderr 不是终端时不启用交互编辑器或动态显示。重定向 stdout 保留最终答案的原始 Markdown，不插入界面装饰。

### 上下文用量条

页脚沿用 FreeHand 的计算方式。用最近一次主请求的 `usage.input_tokens` 除以 `context_window`，最高显示 100%，按最接近的整数显示百分比，恰好在两个整数之间时取偶数。输入量已包含缓存，输出 Token、会话累计用量、压缩摘要请求和预留空间不参与这个比例。窗口未知或本次没有报告正输入量时隐藏用量条。恢复同一模型的会话时读取最近保存的输入量。

在 `~/.novi/config.json` 顶层可设置 `"context_bar": "wide"`（默认）、`"line"`（短线）或 `"block"`（块状）。填充按未取整的比例计算，线条达到 0.5% 时至少亮一格。窗口为 922,000 时，389 和 506 个输入 Token 都显示 0%，空间足够时旁边的数字会随请求更新。

编辑上下文后，如有上次的实际输入量和窗口大小，页脚暂时用 `≈` 显示[编辑后的估算](src/context.rs)。文本按编辑前后 JSON 字符数的比例缩放，排除图片数据，每张图片约计 1,500 Token。连续编辑以上次估算为基准。下一次主请求返回后，恢复使用服务报告的用量。此估算只用于显示。手动编辑和模型编辑分别标明来源，显示 Token 差额、相对变化和图片数量变化。已知窗口、占用变化超过 0.5 个百分点且空间足够时，进度条会移到输入框上方演示变化，再回到页脚。按键可跳过动画。`/status` 可查看最近报告的实际输入量、窗口大小和会话累计用量。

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
novi sessions export ID --html -o notes.html  # 自包含网页，包含历史图片
novi sessions rm ID                  # 确认后移至回收站；脚本需显式加 -y
novi sessions --trash
novi sessions restore ID
```

这些 `sessions` 命令在本地执行，不需要模型密钥。分支复制上下文、历史和累计用量，**不会复制或回滚项目文件**。两个会话仍会操作同一个工作目录。删除仅将会话移至 `~/.novi/trash/`，不会删除工作目录中的改动。

恢复长会话时先排版最近约 40 个步骤，优先从一条用户消息开始。按 Ctrl+O 展开早期记录后，Ctrl+F 也能搜索它们。新会话日志包含轮次耗时、失败或中断提示，这些信息只在本地回放和导出中使用。旧日志缺失的信息不会补造。

可在用户配置中设置 `"session_titles": "auto"`，默认 `"off"`。开启后首次成功对话结束且请求预算有余时，空闲期间会将提问和回答各至多 512 个字符交给当前模型生成标题。此请求没有工具，可能产生额外费用。成功时用量计入会话，输入新消息或退出会停止等待。标题请求失败时继续使用首条消息的首行。

### 对话内命令

| 命令 | 作用 |
| --- | --- |
| `/sessions`、`/sessions --all` | 查看当前目录或所有会话 |
| `/resume [ID]` | 按编号、ID 或标题筛选，全屏时回放消息与工具记录。Ctrl+A 切换全部项目，Ctrl+R 改名，Ctrl+D 确认后移入回收站。已打开的会话用 `/rename` 和 `/delete` 管理，跨目录恢复仍须切换目录 |
| `/new`、`/clear` | 回到空上下文，原会话仍可恢复 |
| `/rename 标题` | 修改当前标题，默认用第一条消息的首行，不额外请求模型 |
| `/fork`、`/branch` | 创建并进入当前会话的分支 |
| `/status`、`/usage` | 模型、请求、工具调用、上下文编辑、缓存比例和用量。状态页另列服务、凭据来源和扩展数，ChatGPT 登录还会显示套餐用量链接 |
| `/model [ID]` | 打开可搜索的模型选择器，显示当前项和已知窗口。已有目录缓存时，直接输入未列出的 ID 会要求确认。全屏选择会更新默认值 |
| `/effort [等级]` | 无参数打开选择器，`default` 清除覆盖。优先使用目录提供的等级，未知时提供 `none`、`minimal`、`low`、`medium`、`high`、`xhigh`、`max`。全屏选择会保存 |
| `/thinking [titles/full/off]` | 全屏模式显示服务返回的推理摘要标题、完整摘要或关闭，无参数打开选择器，选择保存到 `show_thinking`。任务期间也可用 |
| `/copy [N]`、`/copy code [N]` | 两种形式的 N 都表示倒数第 N 条回复。`/copy code 2` 取倒数第二条回复，全屏时有多段代码会打开选择器 |
| `/vim [on/off]` | Esc 进入 Normal。支持 `hjkl`、`w b e 0 ^ $ gg G`、`r s`、`2dw` 和 `"ayy` 等命名寄存器操作、`dd dw ciw yy p P`、`u` 和 Ctrl+R，`v/V` 选择字符或整行，`i a I A o O` 进入 Insert。仅覆盖常用 Vim 编辑操作 |
| `/trust`、`/skills` | 显示信任状态、列出技能。可用 `/技能名` 或在文中引用技能名 |
| `/init`、`/review` | 发送项目指令编写、未提交变更审查模板，消耗模型用量 |
| `/mcp [服务器 [工具]]` | 无参数选择服务器，Enter 列出工具和说明。指定服务器和工具时查看详情 |
| `/login [服务]`、`/logout [服务]` | 交互选择服务或直接指定，需确认。见[账户](#账户) |
| `/mouse [on/off]` | 开关鼠标捕获；关闭后可用终端原生选择复制 |
| `/context` | 在终端编辑器中打开当前会话的 `transcript.json`，纯文本模式下只读查看 |
| `/context show` | 在对话内只读查看会话路径、用量及上下文，隐藏加密推理项 |
| `/export [文件名]` | 全屏默认在当前目录新建 `novi-会话ID.html`，内嵌图片。用 `/export notes.md` 保存 Markdown，`/export -` 直接输出。已有文件不会被覆盖 |
| `/delete` | 确认后将当前会话移到回收站 |
| `/theme auto\|dark\|light` | 打开选择器或直接设置并保存主题 |
| `/help`、`/exit` | 查看帮助、退出。`/quit` 也可退出 |

在全屏对话中执行 `/context`，novi 依次选用 `$VISUAL`、`$EDITOR`、`vi`（Windows 默认记事本）。编辑器会看到完整的会话文件，包括服务返回的加密推理项。使用图形编辑器时请设置等待关闭的参数，例如 `EDITOR="code --wait"`。退出编辑器后回到对话，已保存的有效修改随下一条消息发送，格式错误的内容会单独备份并恢复之前的文件。打开编辑器本身不会请求模型。

交互时用 `//` 开头发送以 `/` 开头的普通消息。会话目录同一时间仅允许一个进程操作；另一个终端仍可以列出会话。恢复不会自动重跑未完成的命令，遇到执行结果未知的操作，请先核实文件状态。

### 本地文件

[session.rs](src/session.rs) 管理会话目录，使用文件系统而非数据库。`session.json` 记录 ID、标题、项目路径、模型、UTC 时间、分支来源和累计用量。`transcript.json` 是可编辑上下文，`last_good.json` 用于恢复被拒的编辑，`pending.json` 是执行工具期间的临时检查点。`history.jsonl` 保存用户消息、助手回复、工具调用和已捕获输出，用于 Markdown 导出及防止重复调用。精简上下文不会删除历史日志。旧会话只能保留迁移时仍然存在的内容。导出文件可能包含项目代码和命令输出，分享前请先检查。

## 模型配置

novi 在启动时读取 `~/.novi/config.json` 的主题与模型标签，首次发送消息或恢复会话时重新读取并验证模型配置。只从用户配置文件加载服务、凭据来源和可执行扩展。`--model ID` 优先于 `NOVI_MODEL` 和配置文件。

切换 `/model`、`/effort`、`/thinking` 会更新用户配置。下次启动时 `--model` 和 `NOVI_MODEL` 仍优先。更换模型时原有手动窗口会按模型 ID 保存在 `model_windows` 中。新模型声明可用推理等级时会选取最接近原设置的等级。设置 `gateway.auto_route` 为 `true` 可在同一网关按模型名选择协议，包含 `claude-` 使用 Messages，包含 `gemini-` 使用 Chat Completions，其余使用 Responses。默认遵循显式配置的协议。切换时使用统一会话历史，在发送请求时转换格式，不沿用旧模型的加密推理项。

### 账户

缺少凭据时，首次发送会打开登录选择器。退出选择器后原消息仍在输入框，检查配置后按 Enter 发送。登录只管理凭据，切换服务仍需核对配置中的 `provider`、`model` 和 `gateway`。不要在对话或斜杠命令参数中粘贴密钥。

- macOS 下 `/login openai`、`/login anthropic` 经确认后优先保存已有环境变量中的 API Key，缺失时显示独立的掩码输入框。密钥存入系统钥匙串。官方直连优先使用环境变量。`/logout` 不会清除环境变量。
- macOS 下 `/login chatgpt` 使用系统浏览器和 `127.0.0.1` 回调登录，令牌存入钥匙串，仅在 OpenAI Responses 官方直连且未设置 `OPENAI_API_KEY` 时使用。`/logout chatgpt` 删除本机登录。`/usage` 提供套餐用量页面链接。网关和地址覆盖不会使用这份登录。
- `/login copilot` 使用可选 SDK 的 GitHub 设备授权。SDK 要求在 `~/.novi/copilot-sdk` 下以明文保存登录，只有明确确认后才启动。也可以仅设置 `COPILOT_GITHUB_TOKEN`。`/logout copilot` 退出 SDK 账户。

### 流式输出

默认请求 Responses API 的 SSE 流。终端会逐段显示助手文本，工具参数和加密推理项不会作为预览输出。若网关直接返回 `application/json`，novi 仍能读取完整回复。若服务不接受流式请求，在 `~/.novi/config.json` 顶层添加 `"stream": false`，下次启动时生效。

预览写入连接终端的 stderr。stdout 和 stderr 指向同一终端时，只补上尚未显示的答案。将 stdout 重定向到文件或管道时，它只收到完整的最终答案。将 stderr 重定向时关闭预览，仍记录中途说明、用量和错误。

[流式读取](src/model/stream.rs) 只在收到结束事件后提交本轮响应。`response.incomplete` 会丢弃本轮工具调用并继续请求。流内失败、连接提前结束或 300 秒内没有有效事件时停止本次请求，交互会话仍能继续。主动按 Esc 或 Ctrl+C 时，已预览的助手文本带 `[interrupted]` 标记保存。网关断流不提交预览。

### 上下文压缩

novi 在每次任务请求前检查上下文大小。默认不设置提前压缩的阈值。和 FreeHand 一样，**即使 `enabled` 为 `false`，接近已知窗口上限或服务明确报告上下文过长时仍会尝试压缩**。压缩会额外请求当前模型一次或两次，消耗 Token，可能产生费用。没有已知窗口且未启用固定阈值时，只在服务报告超限后尝试。

需要提前压缩时，将下面的 `compaction` 对象合并到 `~/.novi/config.json` 顶层，保留现有模型和网关设置。

```json
{
  "compaction": {
    "enabled": true,
    "threshold_tokens": 100000,
    "reserve_tokens": 16384,
    "keep_recent_tokens": 20000,
    "model_overrides": {
      "openai-responses/auto/gpt-6.3-astra": { "threshold_tokens": 300000 }
    }
  }
}
```

- `threshold_tokens` 默认为 `null`，设置时必须是正整数，且仅在 `enabled` 为 `true` 时生效。已知窗口时，窗口预警线为 `max(1, context_window - reserve_tokens)`。两条线都存在时取较小值，估算量超过该值才触发。
- `reserve_tokens` 和 `keep_recent_tokens` 均可为零，默认分别为 16,384 和 20,000。后者是保留近期原文的目标。切分时会保留完整的助手输出、工具调用及对应结果。若只有一条长消息、工具结果缺失或找不到合适的切分点，则跳过压缩。
- `model_overrides` 可省略。键为 `openai-responses/` 加完整模型 ID，也可以使用其他协议名作为前缀，每项只覆盖上述三个 Token 数值。启用提前压缩时，novi 会保存服务报告的输入用量，模型、提示词、工具和历史前缀仍匹配时只估算新增部分。其他情况按约四个字符一个 Token、每张图约 1,200 Token 估算。

[压缩逻辑](src/compaction.rs) 将早期对话和上次摘要合并成一条摘要。若切分点在任务中间，单独总结该任务的前半段。摘要请求禁用工具，不显示流式预览，跳过推理项和图片，单条工具结果最多取前 2,000 个字符。摘要用量计入会话和 `NOVI_MAX_TURNS` 的请求预算，不增加任务轮次。

生成更短的摘要后，novi 在会话目录保存 `compaction-*.json` 原文副本。服务接受压缩后的请求后才替换 `transcript.json`。`history.jsonl` 仍保留原始历史，导出和重复调用检查不受影响。可以用 `/context show` 查看当前上下文。

摘要失败或没有缩短上下文时保留原文。服务明确报告超限后，最多尝试一次压缩并重新请求，限流不触发这项重试。如果压缩后的请求失败，或压缩期间 `transcript.json` 被其他程序修改，novi 保留原文件并停止本次任务。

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

`reasoning_effort` 可选，按 `reasoning.effort` 传给模型。选择不支持推理强度的模型时省略此字段。`context_window` 是可选正整数，用于状态行显示和[上下文压缩](#上下文压缩)，不会改变模型的实际容量。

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
| `NOVI_MAX_TURNS` | 每条用户消息默认最多请求模型 1000 次，包含摘要和超限重试，可设为正整数。 |

切换地址时请同时核对模型名、推理强度和上下文窗口。不要将密钥写进 JSON。无法解析配置、存在未知字段或协议不受支持时，novi 会在发送请求前报错。

## 命令权限

**Bash 不在沙箱内。** 命令以当前用户身份从当前目录运行，可以访问其他目录和网络。终端默认逐条展示命令并等待确认。没有交互终端时，未获授权的命令会导致程序退出。`--yes` 授权本次进程中的所有命令，仅建议在隔离环境中使用。Ctrl-C 停止任务，不撤销已写入的改动。

命令不读取登录配置，子进程只继承少量基础环境变量。命令输出会写入本地会话并发送给模型。novi 尝试遮蔽常见凭据字段和私钥，但不能识别所有敏感数据。不要批准读取凭据的命令，也不要把密钥写入任务或会话文件。

## 从一次任务读懂循环

沿 [main.rs](src/main.rs) → [cli.rs](src/cli.rs) → [Agent::submit](src/agent.rs) 阅读。一次 `submit` 可以包含多次模型请求。例如，用户要求检查依赖时会经历以下步骤。

1. 把任务作为 `user` 消息写入会话。[Model::call](src/model.rs) 将提示词、会话中的 `items` 和 Bash 定义一起发送至 Responses API。
2. 流式响应按 `output_index` 组装 `response.output_item.done`，从结束事件读取状态和用量。模型返回 `function_call`，例如 `cat Cargo.toml`。[Response::digest](src/model.rs) 提取本轮文本和工具调用。只执行新响应中的调用，不执行会话文件里的历史记录。
3. [bash::invoke](src/bash.rs) 依次校验、确认和执行命令，将输出和退出状态按 `call_id` 配成 `function_call_output`。非零退出码也交给模型判断。默认超时 120 秒。工具回传保留前 40,000 字节及状态，另存脱敏输出至 `output-*.txt`，每条最多捕获 4 MB，超限标记截断。
4. [Transcript::append](src/transcript.rs) 合并上下文编辑、模型响应、工具结果和状态行。下一次模型请求带上更新后的历史。只有完成的非空纯文本回复且没有工具调用时才正常结束。中途说明和状态写 stderr，最终答案写 stdout。

每个会话的上下文位于 `~/.novi/sessions/<ID>/transcript.json`，首次发言或恢复时显示路径。Bash 可通过 `$NOVI_SESSION/transcript.json` 访问。文件为 `{"items": [...]}`，内容是 Responses API 的输入项。工具执行期间若编辑了文件，替换的是旧历史，本轮新结果仍保留。格式错误的编辑会另存备份。若服务以 HTTP 400/422 拒绝编辑，恢复先前历史并保留本轮工具结果，不重新运行命令。会话文件保留模型返回的条目 `id` 和 `status`，再次提交时去掉这些字段，保留用于配对的 `call_id`。

## 项目指令、技能和用户扩展

每次启动构建环境说明，包含 cwd、操作系统与架构、shell、UTC 日期和 Git 根目录。自动读取 `~/.novi/AGENTS.md`、`~/.novi/skills/*/SKILL.md` 和 `~/.novi/commands/*.md`。项目默认未信任，`--trust-project` 仅本次启用，或在配置 `trusted_projects` 数组中列出规范化的绝对 Git 根目录（非 Git 项目为工作目录）。`--yes` 不授予项目信任。

信任后从根到当前目录读取分层 `AGENTS.md`，每层缺失时尝试 `CLAUDE.md`。在根目录和当前目录发现 `.agents/skills/`、`.novi/skills/` 与 `.novi/commands/`。项目可覆盖同名用户模板，内置命令优先。模板的 `$ARGUMENTS` 替换为参数，没有该标记时追加参数。技能前言支持 `name`、`description` 和 `disable-model-invocation`。模型默认只收到技能目录信息，显式引用才附正文。项目文本不能批准命令。未知斜杠命令会回填并提示相近命令。

可选配置示例，以下程序仅在你主动配置后运行。脚本以当前用户权限在项目目录执行，应使用可信的绝对路径。

```json
{
  "trusted_projects": ["/absolute/project"],
  "show_thinking": "titles",
  "notify": "bell",
  "status_line": {"command": "printf 'local status'", "timeout_s": 2, "refresh_s": 5},
  "hooks": {"pre_bash": ["/absolute/check-command"], "post_turn": ["/absolute/report"]},
  "mcp_servers": {"demo": {"command": "/absolute/mcp-server", "args": []}}
}
```

`status_line` 默认每隔 5 秒刷新，可用 `refresh_s` 调整（1 到 86400 秒）。标准输入为 JSON，包含 cwd、模型、忙闲状态、耗时，以及会话建立后的会话 ID、协议、推理强度、上下文、累计输入输出和费用等。输出只显示在页脚上方，允许 ANSI SGR 样式，过滤光标操作、OSC 和其他控制序列。任务超过 30 秒默认响铃，`notify` 可设 `off` 或 macOS 的 `system`。`on_session_start`、`pre_bash`、`post_bash`、`post_turn` 从 stdin 接收 JSON，`pre_bash` 失败会阻止模型命令，即使指定 `--yes`。手动的 `!`、`!!` 不触发模型钩子。钩子默认 5 秒，输出限 64 KiB。MCP 使用 stdio JSON-RPC，每次调用独立启动，超时 120 秒，输出限 4 MB。模型仍通过获准的 Bash 调用 `novi mcp`，需要将 novi 放入 PATH。

## 其他协议和工具

- `provider` 默认 `openai-responses`，另支持 `openai-chat` 和 `anthropic`。三者支持普通 JSON 及 SSE，分别追加 `/responses`、`/chat/completions`、`/messages`。Anthropic 直连使用 `ANTHROPIC_API_KEY`，地址覆盖用 `ANTHROPIC_BASE_URL`（含 `/v1`）。Anthropic 暂未映射 `/effort`。设置 `keychain: true` 后，仅在官方直连且未设置对应环境变量时读取 macOS 钥匙串。网关不使用钥匙串。
- `mid_turn_steering: true` 仅对全屏 Responses 流式请求启用 WebSocket。服务需支持 `response.steer`。文本插话确认并开始续答后计入历史，图片仍排队。服务明确拒绝插话时留在队列。握手或连接失败时不自动重放，请关闭此项恢复 HTTP。
- `provider: "copilot"` 使用[可选 SDK 适配器](integrations/copilot/bridge.py)。需设置可用模型、提供 GitHub 登录或 `COPILOT_GITHUB_TOKEN`，并设置 `NOVI_COPILOT_PYTHON`，后者为已安装 `microsoft-copilot-sdk==2.0.6` 的 Python 3.11+ 解释器绝对路径。SDK 使用独立临时目录，只声明工具，不执行命令。无法确定组织策略时拒绝。其他协议不依赖 Python。
- `/model`、`novi models` 和 `novi check` 查询服务目录并缓存 24 小时，检查目录不代表已验证推理请求。已知模型自动补充窗口。费用优先使用服务 `cost_usd`，其次使用目录中 `cost.input/output/cache_read`（每百万 Token 美元）或 `pricing.prompt/completion/input_cache_read`（每 Token 美元）。无价格时不报告费用。
- `trace_requests: true` 可选记录脱敏的请求体到 `~/.novi/trace-ID.jsonl`，单会话 100 MB，不含认证头、图片或加密推理。仍可能包含代码与对话，请妥善保存。`novi trace ID --request N` 从 1 开始编号，查看脱敏版本。
- `novi acp` 在启动目录提供 ACP v1 标准输入输出服务，支持单个活动文本会话、加载、新建、提示、取消和最终文本更新。客户端传入的 MCP 配置不生效。默认拒绝模型命令，`novi acp --yes` 明确授权。

```sh
novi -p --json --model MODEL '分析项目'    # 每行一个 JSON 事件，可含 start、text、usage、tool_request、tool_result、result
novi mcp list
novi mcp tools SERVER [TOOL]
novi mcp call SERVER TOOL '{}'
novi stats --all
novi doctor
novi gc --days 30                       # 默认只预览，加 --apply 永久删除候选
novi update                             # 显示更新方式，不修改源码或安装
```

`gc` 只处理有移入时间标记的过期回收站会话和对应追踪、过期逐命令输出与目录缓存，跳过锁定会话，保留活动会话历史。`update --rev` 需要完整的 40 位 Git 提交号和终端确认，通过 Cargo 从 `Mephsito23/novi` 构建并覆盖 Cargo 安装的可执行文件。构建脚本会执行，请先审阅提交。运行源码版不会自动更新工作树。

## 来源和依赖

初始 [prompt.md](src/prompt.md)、终端交互、压缩及 Copilot 适配器参考 FreeHand，压缩部分含 pi-mono 算法与提示词，许可见 [LICENSE-FreeHand](LICENSE-FreeHand) 和 [LICENSE-pi-mono](LICENSE-pi-mono)。使用 `syntect` 解析多语言语法，`rustix` 获取 Unix 终端的窗口尺寸，`windows-sys` 管理 Windows 子进程作业和文件打开标志，`getrandom` 和 `sha2` 提供登录随机数和 PKCE 所需的 SHA-256，`ignore` 处理项目忽略规则，`arboard` 访问剪贴板，`image` 和 `base64` 校验、缩放和编码附件，`tokio-tungstenite` 实现可选 WebSocket，macOS 的 `security-framework` 访问钥匙串。

## 验证

```sh
cargo test --locked --test protocols # Chat、Anthropic 和 ACP 本地模拟
cargo test --locked --test tui      # 常驻输入、错误恢复、消息排队、授权、终端恢复和重定向
cargo test --locked --test sessions # 会话管理、跨进程恢复及伪终端测试
cargo test --locked --test compaction # 压缩边界、超限恢复、会话及工具历史保护
cargo test --locked --test stream   # 终端实时显示、流式工具调用和断流处理
cargo test --locked --test runtime  # 运行参考 FreeHand 的核心流程测试
cargo test --locked                 # 运行全部测试
```

[核心流程测试](tests/runtime.rs) 参考 FreeHand 的 `tests/test_runtime.py`。建议从 `bash_result_and_encrypted_reasoning_reach_the_next_request` 读起，按顺序查看首次请求、真实文件写入、第二次请求和最终会话。连续对话用伪终端验证每条消息的轮次上限和历史延续。

[模拟服务](tests/common/mod.rs) 只在本机回环地址监听，逐轮返回预设的 Responses API 响应并核对请求次数。测试在临时目录中运行实际的 novi 和 Bash，无需密钥或外部模型。[其他循环测试](tests/loop.rs) 覆盖命令授权、超时、重复调用、错误编辑和输出脱敏。

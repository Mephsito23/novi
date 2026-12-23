# novi

一个用 Rust 写的极简终端编程助手。首版借鉴 [FreeHand](https://github.com/microsoft/FreeHand) 的任务循环，只有一个工具：Bash。模型决定下一步，novi 负责执行获准的命令、收集结果并维护上下文。

## 运行

需要 Rust 1.95 或更新的稳定版、Cargo 和 Bash。Linux 构建还需要 pkg-config、OpenSSL 和 D-Bus 开发包。Unix 使用 `/bin/bash` 和进程组。Windows 需要 Git for Windows，默认查找 `%ProgramFiles%\Git\bin\bash.exe`，也可以用 `NOVI_BASH` 指定绝对路径。Windows 使用作业对象管理子进程。目前在 macOS 上做实际运行测试，Windows x86_64 GNU 目标只做过交叉编译检查。

```sh
cargo build --locked
# 先按下文配置本机网关，或为直连 OpenAI 设置 OPENAI_API_KEY
./target/debug/novi '读取 Cargo.toml，解释项目依赖'  # 全屏终端发送后继续对话
./target/debug/novi -p '总结项目结构'                # 单次执行，脚本使用这个形式
printf '总结项目结构\n' | ./target/debug/novi -p -  # 从 stdin 读到 EOF，去除首尾空白，空任务报错
./target/debug/novi                 # 连续对话，/exit 或 Ctrl-D 退出
printf '解释 Rust 的 Result' | ./target/debug/novi
```

单次任务的选项可以放在正文前后，例如 `novi -p '分析项目' --json --model demo`、`echo hello | novi -p - --json`。`novi skills` 执行本地子命令，`novi -p skills` 将 `skills` 当作任务发送。要把形似选项的词原样发给模型，请整体引用任务或先加 `--`，例如 `novi -p -- 解释 --model 和 --json`。不要把不可信文本拆成多个命令行参数，尤其是 `--yes`。

传入任务时，stdin、stdout、stderr 均连接终端且支持全屏交互才会进入持续对话。`-p`、输入管道、带任务重定向输出或关闭动态显示时仍按单次任务执行。全屏模式下，启动参数走与输入框相同的处理流程。`novi '/help'` 显示本地帮助，`novi '!!pwd'` 默认直接在本地运行，项目内的图片路径也会作为附件。脚本请使用 `-p`，此时 `!`、`!!` 前缀作为任务文本发送，模型请求的 Bash 命令没有授权时会被拒绝。

### macOS 本地 Homebrew 安装

在项目根目录运行[安装脚本](scripts/brew-install.sh)。除上述构建工具外，需要支持 `brew trust` 的 Homebrew 和 Python 3（用于处理本地文件路径）。

```sh
./scripts/brew-install.sh
novi --version
novi --help
```

脚本编译当前工作区的 Release 版本，包含尚未提交的源码改动。首次运行会创建本地 tap `local/novi`，只信任并安装 `local/novi/novi`。安装后会比对二进制文件并显示版本。之后可在任意项目目录运行 `novi`。

改动源码后再次运行 `./scripts/brew-install.sh` 即可更新，即使版本号没变也会重新安装。用 `brew uninstall local/novi/novi` 卸载程序，保留本地 tap 和 `~/.novi/` 配置与会话。

## 终端界面

Markdown 表格单元格支持强调、行内代码、删除线和安全的网页链接。按可见字符宽度折行，行间画分隔线。没有显式对齐标记时表头居中、正文左对齐；分隔行的冒号可以指定左对齐、居中或右对齐。全屏中围栏代码直接显示高亮正文，不另占行显示围栏和语言名。

运行 `cargo run -q` 进入对话。支持终端交互时，novi 使用独立的终端屏幕，对话在上方滚动，活动提示、输入框和页脚固定在底部。屏幕回看区最多保留 100,000 行。正常退出时恢复原有终端，回写最近的对话（最多 5,000 行），并给出会话的累计输入、输出、已知费用和恢复命令。欢迎区显示版本、工作目录、Bash 授权模式、模型、协议、主机和凭据来源，不显示密钥值。输入栏下方显示模型、已配置的推理强度和快捷键。收到模型用量后，页脚显示最近一次任务请求的输入 Token 数。这个值与累计用量分开统计。已知窗口时显示占用条或百分比，空间足够且有费用数据时显示累计费用。搜索和临时提示会优先缩短用量条，再按需隐藏部分页脚信息。全屏对话的完成行只列结果和耗时，累计用量见 `/usage`。

| 按键 | 作用 |
| --- | --- |
| `/` | 菜单滚动时尽量让选中项居中。只输入 `/` 时隐藏别名，继续输入仍可匹配。按前缀和内部子串筛选命令，↑↓ 或 Ctrl+P/N 选择，Tab 填入，Enter 确认，Esc 收起。在光标处补全命令时保留后面的参数 |
| `?` | 空输入时显示 18 个常用快捷键，按宽度排成一至三列。空间不足时 ↑↓ 或 PgUp/PgDn 翻页，Esc 或 `?` 关闭。完整编辑键位见 `/help` |
| ↑ ↓、Ctrl+P/N、Ctrl+R | 多行草稿先按显示列上下移动，到边界后浏览历史。Ctrl+R 打开历史选择器，输入筛选、PgUp/PgDn 翻页、Enter 放回输入框，Esc 保留原稿。多行输入显示首行和剩余行数，选中后按 ↑ 可找回被替换的草稿 |
| PgUp / PgDn、滚轮、End | 翻阅对话，End 返回最新位置 |
| Ctrl+F | 搜索对话和当前可见的工具预览，高亮匹配项并显示当前序号和总数。修改搜索词时保留原位置的匹配，否则选上一个，越界循环。Enter、Ctrl+F、Ctrl+P/N 或 ↑↓ 跳转后可用 n/N 向前或向后找，Esc 退出 |
| Ctrl+O | 展开或收起所有命令组，首次展开时也加载恢复会话中较早的步骤 |
| ← →、Home / End | 按字形移动，跳到输入开头或末尾 |
| Alt/Shift/Ctrl+Enter、Ctrl+J 或反斜杠后按 Enter | 插入换行。Unix 支持 CSI u 和 xterm modifyOtherKeys，终端须能区分这些键和普通 Enter |
| 鼠标拖动、双击 | 拖至对话上、下边缘可跨屏选择，释放后复制，合并自动折行并去除多行公共缩进。双击选词或路径。SSH 或系统剪贴板写入失败时使用 OSC 52，要求终端允许复制，最多 100,000 字节 |
| Alt+↑↓、Ctrl+↑↓、Ctrl+L | 按用户消息跳转、强制清屏重绘 |
| Ctrl+_、Ctrl+Y | 撤销、重做，最多 100 步。折叠文本和图片可整体删除和恢复 |
| Ctrl/Alt+←→、Alt+B/F | 按词移动。Ctrl+W、Alt+退格向前删除，Alt+D 向后删除 |
| Ctrl+B、Ctrl+K、Ctrl+T | 向左移动、剪切到行尾、交换相邻字形。连续剪切会合并，Ctrl+Y 粘贴后可用 Alt+Y 轮换剪切记录 |
| Ctrl+A/E、Alt+U/L/C | 行首或行尾；下一个词转大写、小写或首字母大写 |
| Shift+方向键 | 选择输入文本。Ctrl+C 复制、Ctrl+X 剪切到内部寄存器，Ctrl+Y 优先重做，没有重做记录时粘贴 |
| Ctrl+G、Ctrl+X 后 Ctrl+E | 用 `$VISUAL`、`$EDITOR` 或 vi 编辑草稿，任务运行中也可用。折叠文本会展开，保留图片标记即可保留附件。Vim、nano、Emacs、VS Code 等支持末尾定位 |
| Ctrl+Z | Unix 终端挂起界面，用 `fg` 恢复。已启动的命令可能继续运行 |
| Ctrl+V | 从系统剪贴板读取图片，插入 `[Image #1]` |
| Alt+P | 空闲时打开模型选择器，切换或取消后恢复原草稿和光标 |
| Ctrl+U、Esc Esc | 清空草稿。两次 Esc 需在 1 秒内，Esc 优先关闭菜单。Esc Esc 或空闲时 Ctrl+C 清空后按 ↑ 可找回草稿 |
| Esc、Ctrl+C | 任务运行时停止当前轮。空闲时 Ctrl+C 清空草稿，空输入时在 1.5 秒内连按两次 Ctrl+C 中断退出 |
| Ctrl+D | 空闲且输入为空时退出。任务运行且输入为空时，在 3 秒内连按两次停止任务并退出 |

全屏提交的消息、本地斜杠命令和共享 `!` 命令按工作目录分别保存在 `~/.novi/inputs/`，每个目录保留最多 300 条去重输入。跳过 `/login`、`/logout`、`!!`、退出指令和识别出的敏感输入。输入历史独立于会话，删除会话不会删除它，请避免在命令中输入凭据。启动时还会从最近 100 个会话补充旧版消息，最多展示 300 条。可在用户配置中设置 `"cross_project_history": true`，当前目录优先，其他目录排在后面。文件图片在输入历史中还原为路径，剪贴板图片只保留随附文字。重新发送路径时从当前目录读取，恢复会话时使用已保存的快照。

发送和回放时，超过 12 行的用户消息只展示开头 6 行和最后 3 行，历史和模型输入保留全文。粘贴超过 1,500 个字符或 20 行的文本会显示 `[Pasted text #1 +60 lines]` 一类占位符，发送时恢复原文。输入 `@` 触发路径补全，Tab 或 Enter 选中，目录可继续下钻。按路径前缀、文件名前缀、子串、字符顺序匹配排序。索引在后台加载，缓存 15 秒。在 Git 仓库优先用 `git ls-files -z -co --exclude-standard`（禁用 fsmonitor）列出已跟踪及未忽略的未跟踪文件，含 `.gitignore` 等隐藏文件。Git 不可用、超时（5 秒）或输出大于 4 MB 时回退到忽略隐藏项的目录遍历。最多检查 30,000 个条目，过滤符号链接、常见凭据和生成目录。和 FreeHand 一样，文件引用只插入路径，需要读取文件时仍走工具授权。

**全屏输入中的图片路径会作为附件发送。** 可在消息中写 `对比 a.png 和 "b b.jpg"`，用 `@` 补全，或在支持括号粘贴的终端一次拖入多张图片。Ctrl+V 可粘贴截图。只允许读取当前工作目录内的文件，符号链接解析后也必须在目录内。若只想提及路径，请用反引号包住文件名。代码围栏和折叠粘贴的正文不扫描图片。不要发送含凭据的截图。

支持 PNG、JPEG、GIF、WebP，单文件最多 20 MB、40 MP，每条消息最多 8 张。自动校正 EXIF 方向，长边超过 4096 像素或文件超过发送预算时缩小。重新编码可能丢失动画或元数据。发送预算默认每张 4 MB，可用 `image_max_bytes` 设置全局值，用 `model_image_max_bytes` 按完整模型 ID 覆盖。最终不超过 4 MB 和服务目录报告的 `image_max_bytes`。

```json
{
  "image_max_bytes": 3000000,
  "model_image_max_bytes": {"local/vision": 1500000}
}
```

输入和历史回放显示图片名、像素尺寸和大小。新附件在会话 `images/` 中单独保存，历史日志记录引用，分支复制快照。`transcript.json` 仍使用兼容 API 的内嵌 data URL。`/context show` 隐藏图片数据。服务明确拒绝图片输入时可转为纯文本请求，保留原始附件，详见[服务拒绝与历史修复](#服务拒绝与历史修复)。

也可在会话的 user 消息中加入 `{"type":"input_image","path":"shot.png"}`。下次请求前会确认实际路径，批准后转换为内嵌快照。非交互或目录外路径会被拒绝，`--yes` 不代替图片确认。

**请求期间仍可输入。** 输入普通消息后按 Enter 排队；输入框为空时按 ↑ 可撤回最后一条尚未交付的消息。工具批次结束后，追问随下一次模型请求发送。如果模型已经给出最终回复，排队消息会合并为下一轮。仅输入但未按 Enter 的草稿不会自动发送。授权确认使用独立输入区，不会把草稿、队列或括号粘贴内容当成确认答复。

任务运行中可用 `/help`、`/skills`、`/status`、`/usage`、`/thinking`、`/theme`、`/mouse`、`/vim`、`/copy`。`/init`、`/review`、自定义命令、技能和正文中的技能引用在入队时展开。按 ↑ 撤回或请求失败时可找回原稿。此时 `/quit` 或 `/exit` 会中断并退出。`!` 和 `!!` 可以在模型工作时执行，仍须通过 Bash 授权。手动命令和模型工具可能同时修改工作目录。手动命令运行期间按 Esc 优先停止该命令，`!` 的输出进入待发送队列，`!!` 的输出只显示在终端。

**请求失败不会关闭交互会话。** 例如网关返回 `response.failed` / 502 时，novi 在对话中显示错误，保留已经提交的用户消息，未交付的追问放回输入框。可恢复的网络故障按[任务循环设置](#任务循环设置)退避，等待时可按 Esc 取消。详见[流式连接中断](#流式连接中断)。单次命令和管道任务出错时仍返回非零退出码。

`/resume` 和 `--resume` 可用方向键选择会话，也可以输入编号、ID、标题、模型或目录筛选，Enter 确认、Esc 取消。全屏列表排除正在使用的会话，Ctrl+R 预填原标题。`/theme`、`/thinking`、`/effort` 是固定选项，按 ↑↓ 或 Ctrl+P/N 选择，不按输入过滤。模型等可搜索列表和文本输入支持左右移动、Home/End、删除和粘贴。重新配置同一服务时，地址参数和对应部署名预填当前值，不预填密钥。`/theme auto`、`/theme dark`、`/theme light`、`/mouse` 和 `/vim` 的选择会保存到 `~/.novi/config.json`，对应 `theme`、`mouse` 和 `editor_mode`（`emacs` 或 `vim`）。Unix 自动主题会查询终端模式 2031，支持时订阅变化并用 996 查询当前主题。切换主题时重绘已有会话内容，挂起或退出时只关闭由 novi 启用的订阅。自动主题也会在启动、获得焦点和每隔约 3 秒通过 OSC 11 查询终端背景，不支持时回退到 `COLORFGBG`，再回退到深色。

全屏界面在流式预览、回复完成和历史回放时共用 Markdown 渲染。标题、粗体、斜体、删除线、链接、嵌套引用、列表、任务列表、分隔线、表格及多层围栏代码会在接收期间显示。终端宽度改变时用原文重新排版，表格太宽时保留原文。安全的 HTTP 和 HTTPS 链接使用 OSC 8，同时显示目标地址。围栏代码用 syntect 识别多行注释、字符串和语法作用域。TS/TSX 复用 JavaScript 语法。未知语言及超过 8192 字节的单行使用普通代码色。

工具获准启动时就加入命令组，完成或停止后就地更新。折叠时活动区显示命令、耗时和最近两行实时输出。成功的命令组只显示摘要，失败时预览最近一条失败命令、末尾两行输出和退出状态。启用鼠标时，点击组尾的 `[▸ Expand]` 或 `[▾ Collapse]` 可单独展开或收起该组，不会重新执行命令。展开后命令和输出移到对话区。长命令和输出自动折行，续行保留左侧引导线并与正文对齐。停止不代表已回滚副作用。工具运行时单独计时，换行或回车都会刷新已脱敏的预览。Ctrl+O 可立即展开运行中或已结束的命令捕获内容，最多 4 MB。新记录通过 `history.jsonl` 中的 `output_file` 关联本会话内的输出文件，分支复制对应文件，恢复后展开时读取。旧记录、已清理的文件或无效引用使用日志摘录。`output_file` 字段只用于本地记录。回传正文被截断且归档成功时，模型会在省略标记中看到 `$NOVI_SESSION/output-*.txt` 的具体路径，仍须通过 Bash 授权才能按需读取。连续命令聚合为读取、搜索、列目录和其他命令的计数。分类只用于显示。授权提示仍展示完整命令。命令前留空格可按普通文本发送。`!command` 在本地执行，结果随下一条消息发送。`!!command` 只在终端显示，不写入会话、输入历史或逐命令输出文件。两种方式均沿用 Bash 授权模式和环境限制，私有模式不会隔离命令本身的文件和网络副作用。

设置 `NO_COLOR=1`、`TERM=dumb` 或在 Unix 上未设置 `TERM` 时，使用原有的纯文本输入和状态行。stderr 不是终端时不启用交互编辑器或动态显示。重定向 stdout 保留最终答案的原始 Markdown，不插入界面装饰。

### 上下文用量条

页脚沿用 FreeHand 的计算方式。用最近一次主请求的 `usage.input_tokens` 除以 `context_window`，最高显示 100%，按最接近的整数显示百分比，恰好在两个整数之间时取偶数。输入量已包含缓存，输出 Token、会话累计用量、压缩摘要请求和预留空间不参与这个比例。新会话或本次未报告输入量时，页脚显示空条和 `0 tokens · 0%`。有输入量但窗口未知时，保留数量，占比显示为 `—`。恢复同一模型的会话时读取最近保存的输入量。

在 `~/.novi/config.json` 顶层可设置 `"context_bar": "wide"`（默认）、`"line"`（短线）或 `"block"`（块状）。填充按未取整的比例计算，线条达到 0.5% 时至少亮一格。页脚用 `k` 和 `M` 分别表示千和百万。窗口为 922,000 时，389 个输入 Token 显示为 `389 tokens · 0%`，131,300 个显示为 `131.3k tokens · 14%`。

编辑上下文后，如有上次的实际输入量和窗口大小，页脚暂时用 `≈` 显示[编辑后的估算](src/context.rs)。文本按编辑前后 JSON 字符数的比例缩放，排除图片数据，每张图片约计 1,500 Token。连续编辑以上次估算为基准。下一次主请求返回后，恢复使用服务报告的用量。此估算只用于显示。手动编辑和模型编辑分别标明来源，显示 Token 差额、相对变化和图片数量变化。已知窗口、占用变化超过 0.5 个百分点且空间足够时，进度条会移到输入框上方演示变化，再回到页脚。动画期间保留已完成的对话记录，隐藏普通活动行，模型和工具继续运行。若任务已经结束，输入框提示可以直接键入跳过动画。动画结束后按原顺序显示编辑记录和新内容。按键可跳过动画，需要确认时立即显示提示。`/status` 可查看最近报告的实际输入量、窗口大小和会话累计用量。

## 会话管理

下面用 `novi` 表示已安装的命令。在源码目录也可以用 `cargo run -q --` 或 `./target/debug/novi` 代替。例如 `cargo run -q -- -c`。

```sh
novi '帮我分析这个项目'             # 开始新会话并发送第一条消息
novi -c '继续说明测试是如何运行的'   # 在当前目录最近的会话里追加任务
novi --continue                      # 交互式继续最近会话
novi --resume                        # 在终端按编号或 ID 选择
novi sessions                        # 最近 30 个会话，按最后活动时间排序
novi sessions --all --limit 100      # 所有目录，包括旧版未绑定项目的会话
novi sessions list --json            # 机器可读列表
```

命令中的 `ID` 可替换为完整 ID 或唯一前缀。`-c` 只查找**当前工作目录**。交互启动只续接交互会话（包括未标明类型的旧记录），单次执行也能续接单次任务。找不到记录时会提示并开始新会话；`-c --fork` 缺少来源时仍报错。启动时 `--resume` 不带 ID 会列出本目录的交互会话，Esc 开始新会话；对话中的 `/resume` 按 Esc 保持原会话不变。全屏选择器用 Ctrl+A 查看所有目录和单次任务，也可直接指定 ID。跨目录恢复仍须先进入对应目录。旧版 `session-*` 没有目录信息，必须显式选择，首次追加消息后绑定目录。

恢复和分支沿用已保存的模型、推理等级、协议及服务或 ChatGPT 账户别名。`--model` 和 `NOVI_MODEL` 只覆盖模型，推理等级按新模型支持的范围调整。切换模型时不沿用原模型的加密推理项。`--fork-session` 是 `--fork` 的别名。仅在本地执行的 `novi sessions fork ID` 不解析连接，副本继承原记录。

**连接变更**：会话在首次使用模型连接时记下地址、路由方式和凭据来源的指纹，不保存密钥或可用于指定请求目标的地址。实际连接仍从本机配置和环境变量解析。同一来源轮换密钥不会触发换网关提示，也无法据此识别密钥背后的账户是否变化。缺少已保存的服务、账户或协议不匹配时拒绝恢复。

如果目标或凭据来源变化，或者旧记录已有模型选择或有项目目录及模型调用记录但没有指纹，需在全屏终端运行 `novi --resume ID` 核对目标并明确确认。拒绝时不创建分支、不发送历史；`--yes` 只适用于 Bash，非全屏和 ACP 不代为确认。确认后再发送消息或创建分支才会保存对应连接；仅打开查看不会改写原连接。无目录、无模型选择的早期记录及从未连接过的空会话使用当前配置。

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

恢复时会显示模型调用次数、实际模型和已知的上下文占比及费用。超过 40 步时，只排版最后 40 步中从第一条用户消息起的记录；窗口内没有用户消息时先隐藏这一整轮。按 Ctrl+O 展开早期记录后，Ctrl+F 也能搜索它们。新会话日志包含轮次耗时、失败或中断提示、手动和模型编辑上下文的变化、确认读取的本地图片数量与尺寸，以及压缩结果。图片查看提示只写入本地历史，回放不重新读取原图。压缩成功在新上下文被接受后才会记录。压缩事件不包含压缩摘要正文。启用 `/thinking titles` 或 `/thinking full` 时，服务返回的推理摘要会单独记入本地历史，可用 `full` 回放。`off` 停止记录新的展示摘要，已有记录仍会随历史导出。旧日志缺失的信息不会补造。

可在用户配置中设置 `"session_titles": "auto"`，默认 `"off"`。开启后首次成功对话结束且请求预算有余时，空闲期间会将提问和回答各至多 512 个字符交给当前模型生成标题。此请求没有工具，可能产生额外费用。成功时用量计入会话，输入新消息或退出会停止等待。标题请求失败时继续使用首条消息的首行。

### 对话内命令

| 命令 | 作用 |
| --- | --- |
| `/sessions`、`/sessions --all` | 查看当前目录或所有会话 |
| `/resume [ID]` | 按编号、ID 或标题筛选，全屏时回放消息与工具记录。Ctrl+A 切换全部项目，Ctrl+R 改名，Ctrl+D 确认后移入回收站。已打开的会话用 `/rename` 和 `/delete` 管理，跨目录恢复仍须切换目录 |
| `/new`、`/clear` | 清空界面并显示新会话 ID，原会话仍可恢复 |
| `/rename 标题` | 修改当前标题。补全菜单中按 Enter 选中 `/rename` 后继续输入标题，默认用第一条消息的首行 |
| `/fork`、`/branch` | 创建并进入当前会话的分支，重新回放并提示来源会话 ID |
| `/status`、`/usage` | 模型、请求、工具调用、上下文编辑、缓存比例和用量。状态页另列服务、凭据来源和扩展数，ChatGPT 登录还会显示套餐用量链接 |
| `/model [ID]` | 打开可搜索的模型选择器，显示当前项和已知窗口。启用目录预热或已有目录缓存时，直接输入未列出的 ID 会要求确认。全屏选择会更新默认值 |
| `/effort [等级]` | 无参数打开选择器，`default` 清除覆盖。优先使用目录提供的等级，未知时提供 `none`、`minimal`、`low`、`medium`、`high`、`xhigh`、`max`。全屏选择会保存 |
| `/thinking [titles/full/off]` | 全屏模式显示服务返回的推理摘要标题、完整摘要或关闭，无参数打开选择器，选择保存到 `show_thinking`。任务期间也可用 |
| `/copy [N]`、`/copy code [N]` | 两种形式的 N 都表示倒数第 N 条回复。`/copy code 2` 取倒数第二条回复，全屏时有多段代码会打开选择器 |
| `/vim [on/off]` | Esc 进入 Normal。支持 `hjkl`、`w b e 0 ^ $ gg G`、`r s X ~ J`、计数组合 `2d2w`、`"ayy` 保存和 `"Ayy` 追加寄存器、`dd dw dj dk dgg dG ciw yy p P`、`f F t T` 字符查找和 `; ,` 重复查找、`di(`、`ca"`、`yi[` 等行内文本对象、`u` 和 Ctrl+R，`v/V` 选择字符或整行，`i a I A o O` 进入 Insert。仅覆盖常用 Vim 编辑操作 |
| `/trust`、`/skills` | 显示信任状态、列出技能。可用 `/技能名` 或在文中引用技能名 |
| `/init`、`/review` | 发送项目指令编写、未提交变更审查模板，消耗模型用量 |
| `/mcp [服务器 [工具]]` | 无参数选择服务器，Enter 列出工具和说明。指定服务器和工具时查看详情 |
| `/login [服务] [别名]`、`/logout [服务] [别名]` | 交互选择服务或直接指定，需确认。见[账户](#账户) |
| `/mouse [on/off]` | 开关鼠标捕获；关闭后可用终端原生选择复制 |
| `/context` | 在终端编辑器中打开当前会话的 `transcript.json`，纯文本模式下只读查看 |
| `/context show` | 在对话内只读查看会话路径、用量及上下文，隐藏加密推理项 |
| `/export [文件名]` | 全屏默认在当前目录新建 `novi-会话ID.html`，按时间展示 Markdown、图片快照和可折叠的工具记录与推理摘要。工具输出优先读本会话的脱敏归档，归档缺失或引用无效时使用历史摘录。超过 400 行保留首尾各 200 行，标明省略行数。原始 HTML 会转义，不自动加载远程图片。用 `/export notes.md` 或 `.markdown` 保存 Markdown，`/export -` 将 Markdown 写到 stdout，其他文件名默认导出 HTML。支持 `~/`，已有文件不会被覆盖。HTML 汇总工作目录、起始时间、模型、推理等级、调用次数、缓存占比和费用等信息，分享前请检查路径和内容 |
| `/delete` | 确认后将当前会话移到回收站 |
| `/theme auto\|dark\|light` | 打开选择器或直接设置并保存主题 |
| `/help`、`/exit` | 查看帮助、退出。`/quit` 也可退出 |

在全屏对话中执行 `/context`，novi 依次选用 `$VISUAL`、`$EDITOR`、`vi`（Windows 默认记事本）。编辑器会看到完整的会话文件，包括服务返回的加密推理项。使用图形编辑器时请设置等待关闭的参数，例如 `EDITOR="code --wait"`。退出编辑器后回到对话，已保存的有效修改随下一条消息发送，格式错误的内容会单独备份并恢复之前的文件。打开编辑器本身不会请求模型。

交互时 `/tmp/example.rs` 这类包含路径分隔符或扩展名的输入会作为普通消息发送。`/tmp` 这样的单段名称仍按命令处理，前置空格或 `//tmp` 可按字面发送。进入交互模式或 `/new` 时预留会话 ID，未使用即退出不留下空记录。首条消息之前，`/usage` 可查看零用量，`/rename`、`/context`、`/context show` 和 `/fork` 可直接使用并保存会话，不要求先登录或请求模型。会话目录同一时间仅允许一个进程操作；另一个终端仍可以列出会话。恢复不会自动重跑未完成的命令，遇到执行结果未知的操作，请先核实文件状态。

### 本地文件

[session.rs](src/session.rs) 管理会话目录，使用文件系统而非数据库。`session.json` 记录 ID、标题、项目路径、交互标识、模型和连接选择、UTC 时间、分支来源和累计用量。`transcript.json` 是可编辑上下文，`last_good.json` 用于恢复被拒的编辑，`pending.json` 是执行工具期间的临时检查点。`history.jsonl` 保存用户消息、助手回复、工具调用和已捕获输出，用于 Markdown 导出及防止重复调用。精简上下文不会删除历史日志。旧会话只能保留迁移时仍然存在的内容。导出文件可能包含项目代码和命令输出，分享前请先检查。

## 模型配置

novi 在启动时读取 `~/.novi/config.json` 的主题与模型标签，首次发送消息或恢复会话时重新读取并验证模型配置。服务和凭据来源可用启动参数覆盖；可执行扩展只从用户配置加载。`--model ID` 优先于 `NOVI_MODEL` 和配置文件。

```sh
novi --provider anthropic --model claude-sonnet-4-6 --effort high -p '解释项目'
novi --provider openai-chat --api-base https://gateway.example.org/v1 --api-key-env WORK_KEY --model demo -p '总结代码结构'
```

把选项放在任务文本之前。`--provider` 指定新会话的协议，绕过已保存的网关。`--api-base` 优先于地址环境变量，不自动向自定义地址发送原服务密钥；远程自定义地址必须通过 `--api-key-env NAME` 指定凭据变量名。回环地址可匿名使用。显式指定的变量必须非空。

新建会话未指定推理等级时默认选择 `high`，并按可用等级调整；不支持推理的模型不强制发送等级。模型级 `reasoning_effort: "default"` 可恢复服务默认值。Copilot 沿用原有策略。`--effort` 支持 `none`、`minimal`、`low`、`medium`、`high`、`xhigh`、`max`，须为模型可用的等级。启动参数不写入用户配置；会话仍保存模型、推理等级和连接指纹。恢复已有会话时忽略临时连接参数，`--model` 和 `--effort` 仍生效。

常规全屏会话中切换 `/model`、`/effort`、`/thinking` 会更新用户配置。临时连接下的 `/model` 和 `/effort` 不更新用户默认值；传入 `--effort` 时 `/model` 也只在会话内切换。下次启动时 `--model` 和 `NOVI_MODEL` 仍优先。更换模型时原有手动窗口会按模型 ID 保存在 `model_windows` 中。新模型声明可用推理等级时会选取最接近原设置的等级。设置 `gateway.auto_route` 为 `true` 可在同一网关按模型名选择协议，包含 `claude-` 使用 Messages，包含 `gemini-` 使用 Chat Completions，其余使用 Responses。默认遵循显式配置的协议。切换时使用统一会话历史，在发送请求时转换格式，不沿用旧模型的加密推理项。

`gateway.accounts` 按前缀指定后端账户。如 `"accounts": {"gw-": "team-a"}` 会把请求中的 `gw-gpt-6-astra` 映射到 `gw/gpt-6-astra@team-a`。按最长前缀匹配，界面和计价仍用原模型名。

`gateway.anthropic_api_base` 单独指定 Messages 地址，如 `https://claude.example.org` 或 `https://claude.example.org/v1`，两者均请求 `/v1/messages`。仅对显式选择或自动路由到 Anthropic 的请求生效。**独立地址会收到同一网关的密钥**，请只填写可信目标。命名网关的相应字段放在 `custom` 下。地址和账户映射均参与会话连接校验。

顶层 `parallel_tool_calls` 默认 `true`。设为 `false` 时 Responses 和 Chat 请求关闭并行工具调用，Messages 使用 `tool_choice.disable_parallel_tool_use`。这不改变本地逐条授权和执行规则。

模型级设置使用完整模型 ID。下例仅对 `local/example` 的主要请求设置参数，`request_extra` 只接受指定的采样、推理和服务等级字段，不能替换消息和工具。协议映射见 [protocol.rs](src/model/protocol.rs)。

```json
{
  "model_options": {
    "local/example": {
      "reasoning_effort": "medium",
      "max_output_tokens": 8192,
      "request_extra": {"temperature": 0.3}
    }
  }
}
```

### 账户

`novi login`、`novi logout` 和 `novi status` 是账户子命令，登录和撤销可能访问认证服务。前两项要求可用的全屏终端和明确确认，不能从管道读取授权。CLI 省略服务名默认为 ChatGPT；在会话中输入 `/login` 或 `/logout` 打开选择器。`novi status` 只读取本地配置和凭据来源，不登录、不请求模型。若要把 `status` 等命令名作为普通任务，请使用 `novi -- status`。

```sh
novi status
novi login gateway office --key-env OFFICE_API_KEY
novi login deepseek work --key-env WORK_DEEPSEEK_KEY
novi login deepseek personal --key-env PERSONAL_DEEPSEEK_KEY
novi login deepseek work            # 切换到已保存的连接
novi login base                     # 使用原始配置，保留已保存连接
novi logout deepseek personal       # 确认后删除指定连接及其本机存储的凭据
novi login chatgpt work --new-account --port 1455 --no-browser
```

缺少凭据时，首次发送会打开登录选择器。登录完成或取消后保留原稿，核对目标后再按 Enter 发送。选择连接后，尚未开始的对话及新会话直接采用该连接。已有消息的会话保持原连接，执行 `/new` 才切换。`/status` 可同时查看当前会话和新会话默认连接。`--model` 和 `NOVI_MODEL` 仍优先于连接的默认模型。

#### 自定义网关与命名账户

- `/login gateway office` 首次使用时依次填写 API 基础地址、协议、密钥变量名和模型 ID。多个模型用逗号分隔，首个为默认值。协议可选 Responses、Chat Completions、Anthropic Messages，或按模型自动路由。只允许 HTTPS 或回环地址上的 HTTP，地址中不能有用户名、密码、查询或片段。命名连接与地址覆盖冲突时拒绝请求，请先移除对应的 `OPENAI_BASE_URL` 或 `ANTHROPIC_BASE_URL`。
- `/login gateway office` 再次使用时选择该连接；`/login base` 恢复基础设置而不删除命名连接。`/logout gateway office` 只删除这条连接及其保存在系统凭据库中的密钥，不清除环境变量，也不撤销服务商的密钥。别名为 1–40 个英文字母、数字、短横线或下划线。相同服务的不同账户请使用不同别名和独立的环境变量。
- `--key-env` 只接受变量**名称**。不要将密钥作为命令行参数、别名或 URL。变量已设置时优先使用它；显式空值会报错。变量未设置时可在掩码输入框保存密钥，回环地址也可选择不提供密钥。命名连接的系统凭据按服务、别名、地址和变量名隔离。系统凭据库为 macOS 钥匙串、Windows 凭据管理器或 Linux Secret Service。
- `/login openai`、`/login anthropic` 会确认保存或替换直连密钥并用于新会话。`/login openai work` 等命名方式支持同一服务的独立账户。登录后基础 `gateway` 和 `provider` 配置不被覆盖。
- `/login chatgpt` 使用系统浏览器和 `127.0.0.1` 回调。令牌只用于官方 OpenAI Responses 直连；显式选择 ChatGPT 时请先移除 `OPENAI_API_KEY`。`/login chatgpt work` 添加或选择别名 `work`，旧账户沿用 `default`。`/logout chatgpt work` 经确认后尝试在 `auth.openai.com` 撤销该账户的刷新令牌，随后删除本机登录。远程撤销未获确认时仍会清理本机凭据，并提示到 ChatGPT 设置核对授权。若本机凭据库操作失败会单独报错。登录时和空闲 `/status` 中可查看身份，`/usage` 提供套餐用量链接。
- ChatGPT CLI 的 `--new-account` 使用未占用的别名注册；`--port` 固定回调端口，`--no-browser` 仅展示链接。登录期间 Ctrl+Y 手动复制，或显式加 `--copy-link` 确认自动写入剪贴板。SSH 下按提示转发回调端口并在本机浏览器打开链接，不要转发给他人。
- `novi logout --key-env WORK_KEY` 通过变量名定位系统凭据库中的 API 密钥。若多个连接共用变量名，会先让你选定一个，再确认删除。连接配置和环境变量保持不变。仍在使用的环境变量可能继续提供凭据。
- ChatGPT 订阅强制使用流式 Responses，省略 `max_output_tokens`。ChatGPT 登录和 Google ADC 在 HTTP 401 或 WebSocket 握手 401 时，若请求预算允许，可重新取令牌并重试一次。目录请求也支持一次刷新。普通 API Key 不自动重试 401，响应开始后不走该路径。
- `/login copilot` 使用可选 SDK 的 GitHub 设备授权。SDK 要求在 `~/.novi/copilot-sdk` 下以明文保存登录，只有明确确认后才启动。也可以仅设置 `COPILOT_GITHUB_TOKEN`。`/logout copilot` 退出 SDK 账户。

#### 第三方服务预设

`/login other` 打开[预设清单](src/account/services.json)，也可用 `/login deepseek`、`/login openrouter`、`/login gemini` 等直接选择。核对确认框中的目标地址、模型及凭据来源。优先使用预设指定的环境变量，缺失时可以在独立掩码输入框设置系统凭据库密钥。配置文件不会保存密钥值。切换前请移除对应的 `OPENAI_BASE_URL` 或 `ANTHROPIC_BASE_URL` 覆盖。

- 选择后用户配置中的 `service` 记录当前预设、区域或资源、模型及推理等级。原网关等配置保留。切换预设时保留旧连接的模型和推理设置到 `connections`，可从 `/login` 再次选择。已打开的对话继续使用原连接，用 `/new` 开始新对话后生效。`/logout deepseek` 等可断开当前预设并恢复基础配置。环境变量仍然生效。切换预设不会自动删除之前保存在钥匙串中的其他服务凭据。
- Bedrock 需要填写区域，Azure 需要资源名和部署名。Vertex AI 可从 `GOOGLE_CLOUD_PROJECT` 或 `GCLOUD_PROJECT` 预填项目 ID。可直接设置 `GOOGLE_OAUTH_ACCESS_TOKEN`，否则使用 `NOVI_GCLOUD` 指向的绝对路径或常见系统安装目录的 gcloud。检查 `GOOGLE_APPLICATION_CREDENTIALS`、`CLOUDSDK_CONFIG` 或默认 gcloud 目录中的 Application Default Credentials，实际请求前通过 `gcloud auth application-default print-access-token --quiet` 获取访问令牌。
- 配置完成不代表已验证服务账户或模型访问权限。部分服务没有模型目录，可用 `/model ID` 指定有权访问的模型。`NOVI_MODEL` 和启动时的 `--model` 仍可覆盖预设模型。

### 流式输出

Chat Completions 支持 `reasoning_content`、`reasoning` 和部分 `reasoning_details`，Anthropic 支持 `thinking_delta`。同轮工具续接需要的推理字段和签名仅缓存在内存中，不写入请求追踪的明文字段。

默认请求 Responses API 的 SSE 流。终端会逐段显示助手文本，工具参数和加密推理项不会作为预览输出。若网关直接返回 `application/json`，novi 仍能读取完整回复。若服务不接受流式请求，在 `~/.novi/config.json` 顶层添加 `"stream": false`，下次启动时生效。

预览写入连接终端的 stderr。stdout 和 stderr 指向同一终端时，只补上尚未显示的答案。将 stdout 重定向到文件或管道时，它只收到完整的最终答案。将 stderr 重定向时关闭预览，仍记录中途说明、用量和错误。

### 流式连接中断

[流式读取](src/model/stream.rs) 在结束信号确认后提交响应。Responses 的 `response.incomplete` 会丢弃本轮工具调用并继续请求。Chat 和 Anthropic 的纯文本回答若已有正常的 `finish_reason` 或 `stop_reason`，连接正常关闭时即使缺少最后的 `[DONE]` 或 `message_stop` 也能保留回答。此例外不适用于工具调用。

主模型请求在读取 SSE 或 WebSocket 时提前断开、空闲超时或只收到心跳，若仅有可撤回的文本、推理预览或启动事件，novi 会按原输入重新生成当前步骤。全屏预览会清除本次失败的文本和摘要，之前已完成的工具结果保留，不重新执行命令。重试从头生成，回答可能变化，服务可能对中断的请求计费。缺少最终用量时会话累计费用标为未知，启用 `max_cost_usd` 时停止重试。

以下情况不会自动重发中断的请求：已收到工具调用或参数、已发送实时插话、收到无法确认的事件、已向 JSON 输出正文或推理增量、已向非全屏终端输出正文增量、正在验证压缩后的上下文。未完成的工具请求会被丢弃，未确认的插话会回到输入框。手动按 Esc 或 Ctrl+C 时按原规则保留正在预览的文本并标记 `[interrupted]`。退避期间取消不会保存已撤回的失败预览。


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

生成更短的摘要后，novi 在会话目录保存 `compaction-*.json` 原文副本。服务接受压缩后的请求后才替换 `transcript.json`。Anthropic 续接压缩后的历史时，保留近期工具调用和结果，清除与旧前缀绑定的推理块及签名。`history.jsonl` 仍保留原始历史，导出和重复调用检查不受影响。可以用 `/context show` 查看当前上下文。

摘要失败或没有缩短上下文时保留原文。服务明确报告超限后，最多尝试一次压缩并重新请求，限流不触发这项重试。如果压缩后的请求失败，或压缩期间 `transcript.json` 被其他程序修改，novi 保留原文件并停止本次任务。

### 使用本机 Magpie

确保 Magpie 正在运行。安装 [novi 的 Magpie Agent 插件](integrations/magpie/README.md) 后，可在 Magpie 的 Agent 页面选择模型和推理强度，也可以在资源库中为 novi 分配技能和 MCP 服务。模型切换会在下次启动 novi 时生效。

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
| `NOVI_MODEL` | 覆盖配置文件的 `model`。没有指定模型或服务预设时使用 `gpt-6.1-sol`。 |
| `OPENAI_BASE_URL` | 使用基础配置时优先于 `gateway` 并切换到 `OPENAI_API_KEY`；显式选择服务时不允许冲突的地址覆盖。不设置此变量且没有网关时，默认使用 `https://api.openai.com/v1`。 |
| `NOVI_MAX_TURNS` | 每条用户消息默认最多请求模型 1000 次，包含摘要和超限重试，可设为正整数。 |

切换地址时请同时核对模型名、推理强度和上下文窗口。不要将密钥写进 JSON。无法解析配置、存在未知字段或协议不受支持时，novi 会在发送请求前报错。

## 命令权限

**Bash 不在沙箱内。** 命令以当前用户身份从当前目录运行，可以访问其他目录和网络。当 stdin 和 stderr 都连接终端且未使用 `-p` 时，模型请求的命令和手动输入的 `!`、`!!` 默认直接执行。使用 `novi --ask` 恢复逐条确认。`-p`、管道输入或没有交互终端时，模型命令仍需显式 `--yes`，否则报错退出。`--yes` 与 `--ask` 互斥，均不改变项目信任、图片读取或账户操作的授权。Ctrl-C 停止任务，不撤销已写入的改动。

命令不读取登录配置，子进程只继承少量基础环境变量。命令输出会写入本地会话并发送给模型。novi 尝试遮蔽常见凭据字段和私钥，但不能识别所有敏感数据。不要批准读取凭据的命令，也不要把密钥写入任务或会话文件。

## 从一次任务读懂循环

沿 [main.rs](src/main.rs) → [cli.rs](src/cli.rs) → [Agent::submit](src/agent.rs) 阅读。一次 `submit` 可以包含多次模型请求。例如，用户要求检查依赖时会经历以下步骤。

1. 把任务作为 `user` 消息写入会话，首条任务包含[可编辑的项目背景](#项目指令技能和用户扩展)。[Model::call](src/model.rs) 将提示词、会话中的 `items` 和 Bash 定义一起发送至 Responses API。
2. 流式响应按 `output_index` 组装 `response.output_item.done`，从结束事件读取状态和用量。模型返回 `function_call`，例如 `cat Cargo.toml`。[Response::digest](src/model.rs) 提取本轮文本和工具调用。只执行新响应中的调用，不执行会话文件里的历史记录。
3. [bash::invoke](src/bash.rs) 依次校验、按需确认和执行命令，将输出和退出状态按 `call_id` 配成 `function_call_output`。非零退出码也交给模型判断。默认超时 120 秒。工具回传按字符保留首尾，默认合计 40,000 字符，标注中间省略量，另存脱敏输出至 `output-*.txt`，每条最多捕获 4 MB，超限标记截断。
4. [Transcript::append](src/transcript.rs) 合并上下文编辑、模型响应、工具结果和状态行。下一次模型请求带上更新后的历史。只有完成的非空纯文本回复且没有工具调用时才正常结束。中途说明和状态写 stderr，最终答案写 stdout。

每个会话的上下文位于 `~/.novi/sessions/<ID>/transcript.json`，全屏中用 `/context show` 查看路径。Bash 可通过 `$NOVI_SESSION/transcript.json` 访问。文件为 `{"items": [...]}`，内容是 Responses API 的输入项。工具执行期间若编辑了文件，替换的是旧历史，本轮新结果仍保留。运行中加载有效编辑后，模型会收到 `[harness]` 回执，说明编辑前后的条目数和保留的本轮条目数。Chat Completions 以用户消息传递这类运行提示和用量状态。格式错误的编辑会另存备份。会话文件保留模型返回的条目 `id` 和 `status`，再次提交时去掉这些字段，保留用于配对的 `call_id`。

### 服务拒绝与历史修复

模型明确拒绝输入时，novi 会先区分请求参数错误和历史错误，再决定是否修改 `transcript.json`。这和连接中断后的重试不同。收到部分输出、工具片段或发出实时插话后，不根据迟到的流错误修复并重发。修复前检查磁盘文件是否改变，冲突时保留外部编辑并停止。

- 推理等级和已识别的请求选项错误直接报告，不撤回编辑。HTTP 400 排除这类错误后可恢复上次接受的历史。HTTP 422 要求错误具体指向带序号的 `messages` / `input` 条目或其 `content`，并说明字段或类型错误。流式 `error`、`response.failed` 在生成前明确报告工具配对校验失败时，也可恢复待验证的编辑。回退保留本轮新消息和工具结果。
- 没有待回退的编辑时，若服务明确报告工具配对错误，为缺结果的调用补上“中断，结果未知”，从发送上下文移除无对应调用的孤立结果。保留本地历史，不执行旧命令。缺少调用 ID 或存在重复 ID 时停止，请用 `/context` 核对。
- 服务拒绝旧加密推理或签名时，清理推理项及本轮续接数据，保留消息与工具结果。服务在请求或流开始时明确拒绝图片数据时，可将上下文中的图片替换为文字说明，不删除附件快照。临时服务故障不按坏图片清理。
- 工具配对、推理清理、图片清理各限每轮一次。无可修复内容、达到总请求上限或正在验证压缩结果时，不通过修复重发。历史中的 `tool_result_repair`、`reasoning_strip`、`image_strip` 只用于本地记录、回放与导出。

ChatGPT 套餐额度耗尽时返回 `stopped_usage_limit`，提示套餐用量页面，不再重试。模型窗口超限且无法继续压缩时返回 `context_full`，有已知窗口时显示容量。两种状态都结束当前轮而不退出交互界面；单次任务以非零退出。上述失败状态在会话、`post_turn` Hook 及 `-p --json` 最终事件中使用相同名称。费用和轮次限制分别为 `stopped_max_cost`、`stopped_max_turns`。

## 项目指令、技能和用户扩展

`novi skills` 只在本地列出技能名称、说明和路径，不请求模型，不输出技能正文。`novi --trust-project skills` 仅本次纳入项目技能。

[Project::context_block](src/project.rs) 为新会话构建 `<context>`，包含工作目录、操作系统与架构、Shell、UTC 日期、Git 根目录、允许读取的指令、技能目录和 MCP 服务名。[Session::start](src/session.rs) 将它放在第一条任务的用户正文前。模型和用户都能在 `transcript.json` 中精简这部分内容，自动压缩也会处理它。系统提示词仅包含基础说明及适用的交互和进度提示。标题、输入历史、回放和导出不自动附加背景。

续聊和分支沿用已有上下文。已有消息的旧会话不会自动补入背景，已删除的内容不会重新注入。项目指令或目录变化后，用 `/new` 获取新快照。会话里保留的背景会和其他历史一起发送，即使恢复时未使用 `--trust-project`，也请在分享会话文件前检查其内容。

默认读取 `~/.novi/AGENTS.md`、`~/.novi/skills/*/SKILL.md` 和 `~/.novi/commands/*.md`。项目默认未信任，`--trust-project` 仅本次启用，或在配置 `trusted_projects` 数组中列出规范化的绝对 Git 根目录（非 Git 项目为工作目录）。`--yes` 不授予项目信任。

信任后从根到当前目录读取分层 `AGENTS.md`，每层缺失时尝试 `CLAUDE.md`。在根目录和当前目录发现 `.agents/skills/`、`.novi/skills/` 与 `.novi/commands/`。项目可覆盖同名用户模板，内置命令优先。模板的 `$ARGUMENTS` 替换为参数，没有该标记时追加参数。提交自定义命令后，对话中的用户消息和排队预览显示拼接后的正文。撤回排队消息或从输入历史调出时保留原命令和参数。技能前言支持 `name`、`description` 和 `disable-model-invocation`。模型默认只收到技能目录信息，显式引用才展开。项目文本不能批准命令。未知斜杠命令会回填并提示相近命令。每次等待新输入、输入 `/` 和提交含斜杠的消息时重新发现本地命令和技能。新技能可直接引用，已有的背景快照保持不变。技能名称匹配忽略 ASCII 大小写，搜索范围沿用启动时已授权的目录。补全和展开使用相同的代码区判断，跳过多重反引号、未闭合示例和围栏代码。正文中 `用 /demo?` 能匹配，`/demo.rs` 和 `/demo/file` 不触发技能，重复引用只展开一次。

用户配置 `skill_mode` 默认 `"inline"`，显式引用时附上脱敏正文。技能文件超过 40,000 字节时改用路径和读取提示，避免截断指令。设置 `"skill_mode": "reference"` 可让所有技能都按路径引用。读取文件仍需遵守 Bash 授权。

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

### 状态行与 Hook

`status_line` 在任务开始、结束和切换模型时主动刷新，运行中重新检测配置。默认每隔 5 秒刷新，可用 `refresh_s` 调整（1 到 86400 秒）。命令通过 stdin 接收 JSON，包含工作目录、会话 ID、模型、协议、推理强度、上下文和用量。`elapsed_s` 从会话创建时间计算，恢复会话后继续累计，尚无会话时为 `null`。`status` 表示会话状态，如 `running`、`idle`、`interrupted` 或 `error`。原来的活动阶段改由 `phase` 提供，`busy` 仍表示当前是否忙碌。页脚显示成功命令的首行，保留 SGR 样式，过滤其他终端控制序列。任务超过 30 秒默认响铃，`notify` 可设 `off` 或 macOS 的 `system`。

Hook 可写作命令字符串、含 `command` 与可选 `timeout_s` 的对象或两者组成的数组。每次执行通过 stdin 接收带 `event`、`session`、`cwd` 的 JSON。默认超时 5 秒，stdout、stderr 分别限 64 KiB。只配置可信脚本，命令检查脚本能看到实际命令。手动 `!`、`!!` 不触发模型命令的 Hook。

在 Herdr 窗格中（`HERDR_ENV=1`），以下 Hook 额外继承 `HERDR_ENV`、`HERDR_PANE_ID`、`HERDR_BIN_PATH`、`HERDR_SOCKET_PATH` 和 `HERDR_SESSION`，可向对应窗格上报状态。状态行、模型执行的 Bash 和 MCP 服务不会自动继承这些变量。

| 事件 | 时机与附加字段 |
| --- | --- |
| `on_session_start` | 本进程首次向当前会话提交任务时执行 |
| `pre_bash` | 获得授权后、启动模型命令前检查 `command` 和 `timeout_s`。非零退出或超时会阻止执行，即使传了 `--yes`。拒绝理由优先取 stderr，否则取 stdout，清理控制字符和敏感内容后最多返回 1,000 个字符 |
| `post_bash` | 命令返回后提供 `command`、`status`、`exit_code`、`duration_s`。没有正常退出码时为 `null` |
| `post_turn` | 提供 `ok`、`status` 和本轮 `elapsed_s`。正常结束为 `done` 或 `replied`，也会报告错误、达到限制以及 TUI 或 ACP 取消 |

### MCP 服务

[Magpie 资源库](integrations/magpie/README.md#管理技能和-mcp)写入同一份用户配置的 `mcpServers`，与 novi 自管的 `mcp_servers` 合并使用。同名时报错，不覆盖。`novi mcp add` 和 `remove` 只修改自管服务，Magpie 分配的服务请在资源库中调整。两种来源的 `env` 和 `headers` 都支持 `${NAME}` 和 `${env:NAME}`。

[客户端](src/extensions/mcp.rs) 支持 stdio 和 Streamable HTTP。服务只从用户配置读取，项目文件不能注册服务器。`novi mcp` 和 `novi mcp list` 只列出名称。`add` 只保存配置，不启动服务，不覆盖同名项。`remove` 保留其余设置。不要直接把密钥写在命令行里。`--env` 和 `--header` 支持重复指定，值中的 `${NAME}` 在连接时展开，变量缺失时会在启动进程或发送请求前报错。下面的单引号用于保留变量引用。

```sh
novi mcp add docs --url https://example.org/mcp --header 'Authorization=Bearer ${DOCS_TOKEN}'
novi mcp add local --persistent --env 'TOKEN=${LOCAL_TOKEN}' -- /absolute/mcp-server --stdio
novi mcp check docs                    # 只初始化和列工具，省略服务名检查全部
novi mcp tools docs --timeout 15       # 自动翻页，默认返回带 tools 字段的对象
novi mcp tools docs search             # 查看指定工具的描述和输入结构
novi mcp tools docs --json             # 直接输出工具数组
novi mcp call docs search '{"q":"novi"}'
printf '%s' '{"q":"novi"}' | novi mcp call docs search - --text
novi mcp stop local                    # Unix 停止当前目录、配置及环境对应的持久进程
novi mcp remove local
```

`tools`、`call` 和 `check` 支持 `--timeout`，单位秒，允许正小数，默认每台服务器 120 秒。TUI `/mcp` 列表超时 30 秒。两种传输共用分页规则，最多 50 页，重复或非法游标、超出页数或 4 MB 合计限制时返回错误，不显示不完整列表。服务器的 `ping` 会得到应答，其他反向请求（例如 sampling）返回不支持。只允许 HTTPS 或回环 HTTP，地址不可包含凭据、查询串或片段。HTTP 可返回 JSON 或 SSE，禁止重定向和自动重放。工具超时或断线时应先核实副作用。

stdio 默认每次启动独立进程，`env` 为单个服务设置环境变量，`cwd` 可设置工作目录。Unix 可用 `persistent: true` 或 `--persistent` 跨进程复用同一服务器。连接按用户、项目工作目录、配置和有效环境隔离，串行处理请求。私有套接字放在 `~/.novi/mcp/`，路径过长时使用 `/tmp/novi-mcp-<uid>/`。空闲 5 分钟自动退出。移除配置时尝试停止当前匹配的进程，其他目录或旧环境的实例按空闲期限退出。Windows 仍按次启动。

`call` 默认输出 JSON，图片和音频保存到 `~/.novi/mcp-media/` 的独立文件中，返回的 `path` 替代大段 Base64。文件保留在本地，按需清理。`--text` 提取文本、资源提示和文件路径，`--json` 保留二进制数据字段，不写媒体文件。两种模式都对配置的凭据做脱敏。

HTTP 配置示例：

```json
{
  "mcp_servers": {
    "docs": {
      "url": "https://example.org/mcp",
      "headers": {"Authorization": "Bearer ${DOCS_TOKEN}"}
    }
  }
}
```

在启动 novi 的环境中设置变量后，可用 `/mcp docs` 或 `novi mcp tools docs` 检查。受限 Bash 不会自动继承凭据。模型仍通过获准的 Bash 调用 `novi mcp`，需要将 novi 放入 PATH。

## 任务循环设置

以下均为 `~/.novi/config.json` 顶层字段。网络重试沿用同一份输入，不重新执行工具，仍受 `NOVI_MAX_TURNS` 限制。

| 字段 | 默认值和行为 |
| --- | --- |
| `progress_updates` | 交互对话默认开启，单次任务默认关闭，可显式设布尔值。连续 5 次无正文响应，或已有静默步骤且距上次更新满 60 秒，随下一次请求提醒模型简短汇报。每次提醒后重新计时，连续最多 3 次，有正文后重置。不会为此新增请求。 |
| `max_cost_usd` | 默认 `null`。按会话累计美元费用在下一次请求前检查，包括压缩请求。达到上限或过往费用未知时停止；不是服务端硬限额，已发出的请求仍可超出余额。 |
| `tool_output_max_chars` | 默认 40000，按 Unicode 字符保留正文首尾，退出状态、耗时、超时和截断提示不占正文预算。0 不做二次截断。每条命令的 4 MB 捕获上限和脱敏规则仍有效。 |
| `prompt_cache_key` | 默认 `true`，Responses 使用会话 ID 作为 `prompt_cache_key` 和 `session_id` 请求头。设为 `false` 同时省略两者。 |
| `cache_keepalive_s`、`cache_keepalive_max` | Anthropic 发送临时缓存标记 `cache_control`。有可复用前缀、已知缓存价格且预期节省费用时，长时间运行的已授权模型命令可触发**额外计费**的零输出请求。默认间隔 240 秒，次数默认由节省额决定（最多 200 次/命令）。间隔设为 0 或 ≥300 秒，或次数设为 0 可禁用。不会改发生成请求，命令结束即停止等待。 |
| `request_max_retries`、`stream_max_retries` | 默认分别为 4、5，范围 0–100。前者处理建连失败和可重试 5xx；后者处理 408/409、明确限流、带 Retry-After 的 429/5xx、输出开始前明确的临时流错误及可恢复的断流。`stream_max_retries` 设为 0 可禁用断流重试和断流后的传输切换。本机拒绝连接最多重试两次。优先使用服务端等待时间，否则从 0.2 秒起指数退避并加入 ±10% 抖动。 |
| `retry_budget_s`、`unbounded_connection_retries` | 等待总预算默认 `null`，每步单独累计，不含请求耗时。后者默认 `true`，远程网络不可达等连接故障可继续等待恢复，退避 5–60 秒，仍遵守等待预算和总轮次。 |
| `stream_idle_timeout_ms` | 默认 300000，正整数。HTTP 和 WebSocket 空闲超时；只有心跳时，最多等 4 倍时限。达到时限后按[流式连接中断](#流式连接中断)处理。 |

## 其他协议和工具

**在线检查**　`novi check` 现在会查询远程目录并发送两次小型模型请求，**可能计费**。原来只需列出模型的脚本请改用 `novi check --list-only`。`novi doctor` 仍是离线检查。可用 `novi check --model MODEL --effort low` 临时指定模型和推理等级，也支持 `--provider`、`--api-base` 和 `--api-key-env`。目录不可用时，在线检查仍会尝试已配置的模型。`novi check deepseek` 等命令可直接使用服务预设，不切换默认连接。区域或部署专属服务可传 `--api-base` 和 `--api-key-env`。临时指定其他地址不会自动沿用预设的密钥。

在线检查使用固定提示，校验服务返回的工具调用，再回传模拟结果并验证最终回复。它不执行模型给出的命令，不发送项目文件和历史，不创建会话或请求追踪。默认验证 SSE；配置 `stream: false` 时检查非流式响应。轮次预算不足或首个响应费用达到 `max_cost_usd`、设置了费用上限却无法获知首个响应费用时，不会开始第二步。这项检查不验证本地 Bash 本身。

- Chat Completions 设置 `max_output_tokens` 时，o1、o3、o4、GPT-5、GPT-6 系列使用 `max_completion_tokens`，其他模型使用 `max_tokens`。流式请求被 HTTP 400 明确拒绝 `stream_options` 时，在剩余请求次数允许的情况下去掉该字段重试一次，本轮及后续同一会话请求不再附加它。其他参数错误或断流不触发这项降级。
- Mistral、Codestral、Devstral、Ministral 和 Pixtral 的 Chat 请求将工具调用及对应结果转换成相同的九位字母数字 ID。转换处理前缀冲突，本地日志和上下文保留原 ID。
- `novi models --provider anthropic` 可按协议查询目录，也支持组合 `--api-base` 和 `--api-key-env`。`novi models --sync` 主动从 `https://models.dev/api.json` 获取公共元数据，可用 `--catalog-url URL` 或配置 `model_catalog_url` 选用同格式目录。配置为空字符串或 `null` 时禁用默认同步。同步不发送账户凭据、不跟随重定向，允许 HTTPS 和回环 HTTP，最多接收 32 MB。失败保留旧文件。成功后写入 `~/.novi/model-catalog.json`，新进程可读取。
- 公共元数据只补充模型能力，不授予访问权限。手工配置和账户专属目录优先，公共价格、推理等级及最大输出按服务主机匹配，公共窗口可按模型名回退。不同服务同名模型的通用窗口取较小值。
- 模型目录按连接身份、凭据来源、协议和实际请求地址分别保存到 `~/.novi/models-<指纹>.json`，不使用密钥值生成文件名。同一来源轮换密钥不会改变缓存身份；使用不同账户请配置不同的连接别名或密钥变量。旧 `models.json` 无法确定账户归属，保留但不再读取。可用 `novi models` 查询远端目录（配置了固定清单时用 `novi check --list-only`）；过期缓存可由 `novi gc` 预览和清理。

- `provider` 默认 `openai-responses`，另支持 `openai-chat` 和 `anthropic`。三者支持普通 JSON 及 SSE，分别追加 `/responses`、`/chat/completions`、`/messages`。Anthropic 直连使用 `ANTHROPIC_API_KEY`，地址覆盖用 `ANTHROPIC_BASE_URL`（含 `/v1`）。支持自适应思考的 Claude 模型默认使用 `adaptive` 和 `high`，全屏开启摘要时请求 `summarized`。支持 `none` 的模型可显式关闭。Messages 默认最大输出为 128,000 Token，旧版不支持自适应思考的型号为 64,000；模型的 `max_output_tokens` 显式设置优先。可选等级受版本和服务目录限制，旧版不发送自适应参数。设置 `keychain: true` 后，仅在官方直连且未设置对应环境变量时读取系统凭据库。网关不使用这份凭据。
- `mid_turn_steering` 默认 `"auto"`，只在全屏、流式 Responses、`api.openai.com` 上的 GPT-6 及后续代际自动用 WebSocket，也可用 `true`/`false` 或 `"on"`/`"off"` 显式控制。文本追问按确认顺序插入续答，未被接纳的消息和图片仍在队列中。握手不支持 WebSocket 时，本会话改走 HTTP；401、429、5xx 仍按认证和重试规则处理。若 WebSocket 读取中断且可重试，耗尽流式重试次数后，本会话切换一次到 HTTP SSE。切换后流式重试次数重新计算，累计等待预算和剩余请求次数不重置。
- `provider: "copilot"` 使用[可选 SDK 适配器](integrations/copilot/bridge.py)。需设置可用模型、提供 GitHub 登录或 `COPILOT_GITHUB_TOKEN`，并设置 `NOVI_COPILOT_PYTHON`，后者为已安装 `microsoft-copilot-sdk==2.0.6` 的 Python 3.11+ 解释器绝对路径。SDK 使用独立临时目录，只声明工具，不执行命令。无法确定组织策略时拒绝。其他协议不依赖 Python。
- 连接有自定义模型清单时，`/model` 和 `novi models` 优先使用该清单、跳过后台预热，`novi check --list-only` 仍查询远程服务。其他情况下，服务目录缓存 24 小时，全屏空闲时默认预热普通远程 API 目录，过期时可先使用同一连接的缓存。回环地址、Copilot、ChatGPT、Google ADC 和配置了系统密钥库的连接默认不预热。`catalog_prefetch` 可显式开关此行为。检查目录不代表已验证推理请求。手动配置和服务目录优先，缺失的窗口与推理等级可从[离线数据](src/model/capabilities.json)补充。费用优先使用服务 `cost_usd`，其次使用目录中 `cost.input/output/cache_read/cache_write`（每百万 Token 美元）或 `pricing.prompt/completion/input_cache_read/input_cache_write`（每 Token 美元）。无价格时不报告费用。
- `trace_requests: true` 可选记录脱敏的请求体到 `~/.novi/trace-ID.jsonl`，单会话 100 MB，不含认证头、图片或加密推理。仍可能包含代码与对话，请妥善保存。`novi trace ID --request N` 从 1 开始编号，查看脱敏版本。省略 ID 时选择本项目最近的会话。`-o` 将单条请求保存到新文件，支持 `~/`。`novi trace --verify` 逐条核对保存时记录的 SHA-256 摘要，缺少摘要的旧记录仍可读取，但校验返回非零。校验范围是本地脱敏后的请求体，无法证明线上原始内容，也无法识别整行删除或请求和摘要一起被改写。
- `novi acp` 在启动目录提供 ACP v1 标准输入输出服务，支持单个活动文本会话、加载、新建、提示、取消和最终文本更新。客户端传入的 MCP 配置不生效。默认拒绝模型命令，`novi acp --yes` 明确授权。

```sh
novi -p --json --model MODEL '分析项目'    # 按行输出版本 1 的任务事件
novi -p --json-legacy '分析项目'          # 旧版事件名和成功状态
novi models --sync                      # 只下载公共模型数据
novi models --provider anthropic         # 查询指定服务
novi check deepseek --list-only          # 仅查询目录
novi stats --all
novi stats --days 7 --by-model           # 本项目近七天按模型分组
novi trace --verify                      # 核对最近会话的脱敏请求
novi trace --request 1 -o request.json   # 导出第一条请求，不覆盖
novi doctor
novi gc --days 30                       # 默认只预览，加 --apply 永久删除候选
novi update                             # 显示更新方式，不修改源码或安装
```

`novi stats` 默认统计当前项目的 novi 用量，`--all` 包含其他项目，`--days` 限定滚动天数（允许正小数），`--by-model` 按实际调用的模型分组。每次计量在会话的 `usage.jsonl` 保存时间、模型和 Token 数，不保存对话正文。分支只记录分支后的用量，避免重复累加父会话。旧版没有逐次数据，普通会话按最后更新时间和模型计入旧总量，无法区分继承用量的旧分支只统计升级后的新记录。

`gc` 只处理有移入时间标记的过期回收站会话和对应追踪、过期逐命令输出与目录缓存，跳过锁定会话，保留活动会话历史。`update --rev` 需要完整的 40 位 Git 提交号和终端确认，通过 Cargo 从 `Mephsito23/novi` 构建并覆盖 Cargo 安装的可执行文件。构建脚本会执行，请先审阅提交。运行源码版不会自动更新工作树。

### JSON 任务事件

`novi -p --json '任务'` 在 stdout 逐行写出 UTF-8 JSON 对象，每条立即刷新。进度和诊断信息写到 stderr。解析器按 `type` 分发，忽略未使用的事件和字段。会话建立后首条是 `session`。输出流可写时，任务以一条 `result` 结束。没有有效任务、凭据或会话时可能只有失败的 `result`。命令行参数解析错误仍由参数解析器写到 stderr。

**旧脚本迁移**　依赖 `start`、`tool_request`、`tool_result.output` 或 `status: "ok"` 的脚本请将 `--json` 替换为 `--json-legacy`。两个选项都要求 `-p`，不能同时使用。`sessions --json` 和 `mcp ... --json` 继续使用各自的输出格式。

| `type` | 内容和触发条件 |
| --- | --- |
| `session` | `schema` 为 1，`version` 为 novi 版本，`id` 和 `path` 标记会话，`model` 为本次模型，`resumed` 表示有无恢复已有会话 |
| `model_call` | 主模型步骤开始，`turn` 是会话中该步骤起始请求的序号。传输重试消耗请求次数，可能使序号跳跃 |
| `text`、`reasoning` | `delta` 分别为正文和服务返回的可显示推理文本。没有增量时从完整响应补发。`show_thinking` 为 `off` 时关闭推理事件，`titles` 和 `full` 均传递服务返回的文本。签名和加密续接字段不进入事件 |
| `tool_start` | 模型提出完整工具请求时提供 `name`、`call_id`、脱敏后的 `args`。仍需通过校验和授权才能执行 |
| `tool_end` | 用 `call_id` 关联请求，`name` 为工具名，`result` 为回传摘录或失败说明。拒绝或中断导致本轮终止时附加 `error: true`。中断后工具可能已有副作用 |
| `context_edit` | `when` 区分 `between turns` 和 `mid-turn`。`before`、`after` 为条目数，另含前后字节数、图片数、`tokens_before`、`tokens_after_est`。仅查看图片时 `viewed` 可含大小和尺寸 |
| `compaction_start` | `reason` 为 `threshold`、`overflow` 或 `fallback`，`tokens_before` 是压缩前用量 |
| `compaction` | 新上下文准备好，在主请求前提供 `estimated_tokens_after`、`old_items`、`new_items`、`archive`、`fallback` 等。`pending_validation: true` 表示后续请求被服务接受后才替换原文。内部摘要不作为正文或推理输出 |
| `compaction_failed` | `error` 提供原因，`stage` 区分摘要生成失败 `summary` 与准备后的验证失败 `validation`。摘要生成失败时可能继续使用原文 |
| `retry` | `layer` 为 `request`、`stream`、`connection` 或 `empty`。包含 `reason`、`status`、`attempt`、`max_retries`、`wait_s`。网络重试另含 `detail`、`retry_at`（Unix 秒）及 `waiting_for_network` |
| `transport_fallback` | `message` 和 `detail` 说明 WebSocket 降级到 HTTP 的原因。单次 JSON 任务默认走 HTTP，显式开启 `mid_turn_steering` 才会在流式 Responses 请求中尝试 WebSocket |
| `usage` | novi 额外保留的本次主响应 `input_tokens`、`output_tokens` |
| `result` | `status`、`summary`、会话目录 `session`、`model` 和累计 `usage`。新任务成功为 `done`，续聊成功为 `replied`。失败附加 `error` 并以非零状态退出，Ctrl+C 为 `interrupted`，退出码 130 |

`result.usage` 统计整个会话，含 `model_calls`、`tool_calls`、`input_tokens`、`cached_tokens`、`cache_write_tokens`、`output_tokens` 和 `cost_usd`。`model_calls` 按已计入用量的响应累计，含压缩请求，连接重试不重复计数。会话选择器、恢复汇总、状态行、`/status` 及 HTML 使用同一口径。`turns` 是主请求尝试次数，包含失败重试，不是 `model_calls`。未知费用为 `null`。老会话缺少独立计数时沿用历史 `turns` 作为起点，缓存写入量从升级后开始累计。

例如，外部程序只需最终答案时，可读取最后一条 `result.summary`，并检查任务退出码及 `status`。`text` 与最终答案有重合，避免将两者拼接。JSON 可能包含项目路径、命令、代码和服务返回的推理文本，保存或分享前请检查。实现见 [事件输出](src/cli/events.rs) 和 [二进制回归测试](tests/json_events.rs)。

## 来源和依赖

初始 [prompt.md](src/prompt.md)、终端交互、压缩及 Copilot 适配器参考 FreeHand，压缩部分含 pi-mono 算法与提示词，许可见 [LICENSE-FreeHand](LICENSE-FreeHand) 和 [LICENSE-pi-mono](LICENSE-pi-mono)。第三方服务预设参考 FreeHand 的 `session.SERVICES`。使用 `syntect` 解析多语言语法，`rustix` 获取 Unix 终端的窗口尺寸，`windows-sys` 管理 Windows 子进程作业和文件打开标志，`getrandom` 和 `sha2` 提供登录随机数和 PKCE 所需的 SHA-256，`ignore` 处理项目忽略规则，`arboard` 访问剪贴板，`image` 和 `base64` 校验、缩放和编码附件，`tokio-tungstenite` 实现可选 WebSocket，`keyring` 访问各平台系统凭据库。`pulldown-cmark` 解析终端行内样式和导出 HTML，Unix 使用 `terminput` 与 `terminput-crossterm` 分离终端报告和键盘输入。离线能力数据选自 FreeHand 的 `model-metadata.json`，原始来源为 [models.dev](https://models.dev/)。

## 验证

```sh
cargo test --locked --test recovery  # 流内拒绝、工具配对、历史保护和停止状态
cargo test --locked --test mcp       # 分页、双向 ping、持久进程和媒体结果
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

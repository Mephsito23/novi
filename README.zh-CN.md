<p align="center">
  <img src="assets/novi.svg" width="96" height="96" alt="novi Logo">
</p>
<h1 align="center">novi</h1>
<p align="center">用 Rust 编写的终端编程助手</p>
<p align="center"><a href="README.md">English</a> · <strong>简体中文</strong></p>
<p align="center">
  <a href="#设计思路">设计思路</a> ·
  <a href="#安装">安装</a> ·
  <a href="#快速开始">快速开始</a> ·
  <a href="#日常使用">日常使用</a> ·
  <a href="#保存与恢复会话">会话管理</a> ·
  <a href="#原生工具">原生工具</a> ·
  <a href="#脚本调用">脚本调用</a> ·
  <a href="integrations/magpie/README.md">Magpie 集成</a>
</p>

在项目目录里用自然语言描述任务，novi 就能查找代码、修改文件并运行测试。你可以在终端里连续追问，也可以在脚本中执行单次任务，按行读取 JSON 事件。

## 设计思路

novi 的核心是一个[任务循环](src/agent.rs)。模型根据对话决定下一步，novi 在本机或选定的 SSH 工作区执行获准的工具调用，把结果发回模型。模型可以据此继续查找、修改或验证，直到给出答复或任务停止。

- **按需读取代码。** 例如，先列出文件里的函数，再只读相关实现。查找和编辑由 Rust 内置工具完成，构建和测试沿用项目自己的命令。
- **执行过程可检查。** 用 `--ask` 在执行前核对每个操作，执行后按 Ctrl+O 查看工具输出和代码差异。
- **上下文由你管理。** 会话保存在本机。用 `/context show` 查看当前上下文，用 `/context` 在编辑器里删去无关内容，再继续对话。

## 安装

### Homebrew（macOS）

本仓库同时是 Homebrew tap，首次使用时需要指定仓库地址。首次发布前，[配方](Formula/novi.rb)从指定提交编译，不会自动跟进 `master` 的最新改动；发布后直接安装适用于 Apple Silicon 和 Intel 的通用二进制包。想试用最新代码，请用 Cargo 从当前源码构建。

```sh
brew tap mephsito23/novi https://github.com/Mephsito23/novi.git
brew install mephsito23/novi/novi
novi --version
```

升级时运行 `brew update && brew upgrade mephsito23/novi/novi`。

### Arch Linux（AUR 配方）

[`novi-bin`](aur/novi-bin/PKGBUILD) 使用 GitHub Releases 的预编译包，支持 Arch Linux（x86_64）和 Arch Linux ARM（aarch64），无需安装 Rust。在本仓库根目录执行：

```sh
sudo pacman -Syu --needed base-devel
cd aur/novi-bin
makepkg -si
novi --version
```

用普通用户运行 `makepkg`，它会校验 SHA-256 并通过 pacman 安装 `/usr/bin/novi`。更新仓库后可重新打包升级，卸载用 `sudo pacman -R novi-bin`。此方法不依赖 AUR 上架；[发布到 AUR](aur/README.md) 后也可使用 `yay -S novi-bin` 或 `paru -S novi-bin`。

### 直接下载（macOS、Linux）

在 [GitHub Releases](https://github.com/Mephsito23/novi/releases) 选择 `macos-universal`、`linux-x86_64` 或 `linux-arm64` 的 `.tar.gz` 文件。下载同一版本的 `SHA256SUMS`，用 `shasum -a 256 文件名` 对照校验值。解压后运行 `./novi --version`，再将 `novi` 放入 `PATH` 中的目录。Linux 包在 Ubuntu 24.04 上构建，需要 Bash、OpenSSL 3 和 D-Bus 运行库。

### Cargo（macOS、Linux、Windows）

从源码构建需要 Git、[Rust 1.95+ 和 Cargo](https://www.rust-lang.org/tools/install)、C 编译器和 Bash。Linux 还需要 pkg-config、OpenSSL 和 D-Bus 开发包。

| 系统 | 准备工作 |
| --- | --- |
| macOS | 运行 `xcode-select --install` 安装命令行开发工具 |
| Ubuntu / Debian | 运行 `sudo apt install git build-essential bash pkg-config libssl-dev libdbus-1-dev` |
| Arch Linux | 运行 `sudo pacman -Syu --needed base-devel git rust openssl dbus` |
| Windows | 安装 Visual Studio Build Tools 的“使用 C++ 的桌面开发”工作负载和 [Git for Windows](https://gitforwindows.org/) |

```sh
git clone https://github.com/Mephsito23/novi.git
cd novi
cargo install --path . --locked
novi --version
```

如果找不到 `novi`，请确认 Cargo 的可执行文件目录已加入 `PATH`，然后重新打开终端。默认目录为 `~/.cargo/bin`，Windows 上为 `%USERPROFILE%\.cargo\bin`。

升级时，更新仓库源码后重新运行 `cargo install --path . --locked`。

**本地开发（macOS）：** [`./scripts/brew-install.sh`](scripts/brew-install.sh) 用于通过 `local/novi` tap 安装当前工作区的代码，需要 Homebrew、Python 3 和上述构建工具。它与发布版同名，请勿混装。

## 快速开始

在终端进入项目根目录，再启动 novi。以下示例使用 novi 仓库，换成自己的项目时请相应替换文件名和测试命令。

```sh
novi
```

1. 在 novi 的输入框中输入 `/login`，选择 ChatGPT、GitHub Copilot、API 服务或自定义网关，按提示完成连接。已有可用连接时可跳过这一步。
2. 输入 `/model` 查看或选择模型，然后发送第一条消息，例如「阅读 `AGENTS.md`，告诉我怎么运行测试，先不要执行命令」。
3. 按 Ctrl+O 查看工具输出。看完答复后，可以追问「运行 `cargo test --locked --test compaction`，解释这些测试如何检查长对话的压缩行为」。
4. 输入 `/exit` 退出。全屏模式退出后，终端只显示会话保存提示，不回放对话或工具输出。下次在同一目录运行 `novi -c`，即可继续对话。

> **Bash 没有沙箱。** novi 默认自动执行工具，包括写入文件和运行命令。请只处理可信任务。需要逐条确认时，用 `novi --ask` 启动交互会话。按 Esc 停止任务不会撤销已产生的改动。

## 模型配置

在对话中用 `/login` 切换连接，已有对话会保留原连接，输入 `/new` 可使用新连接。用 `/effort` 调整推理强度。API 密钥请通过环境变量或登录流程中的专用密钥输入框提供，避免贴进对话或写入 `~/.novi/config.json`。

如果首次发送消息时提示缺少凭据，按提示登录后再按 Enter 发送。排查连接问题时，先在终端检查本地配置：

```sh
novi status  # 查看新会话使用的连接和凭据来源
novi doctor  # 在本地检查配置，不请求模型服务
```

`novi check --list-only` 检查服务端的模型列表，不发起推理请求。如需验证模型能否请求工具并接收结果，可运行 `novi check`。它会发起两次可能计费的模型请求，不执行 Shell 命令。

如果你使用 Magpie，可在仓库根目录运行 [`./scripts/magpie-install.sh`](scripts/magpie-install.sh) 注册插件，然后在 Magpie 中管理模型、技能和 MCP 服务。详见 [Magpie 集成指南](integrations/magpie/README.md)。

## 日常使用

```sh
novi                        # 开始新对话
novi -c                     # 继续当前目录的交互会话，优先恢复本标签页上次使用的会话
novi --resume               # 从列表选择会话
novi --ask --trust-project  # 加载项目指令和命令模板，逐条确认工具调用
```

`--ask` 控制工具执行前是否需要确认。`--trust-project` 允许加载仓库里的指令和命令模板，只在信任的项目中使用。输入 `/trust` 可查看项目根目录和信任状态。[项目技能](#使用项目技能)有独立的开关。

| 对话中 | 作用 |
| --- | --- |
| Enter / Ctrl+J | 发送消息 / 插入换行。任务运行时按 Enter 可将追问加入队列 |
| Ctrl+G / Ctrl+R | 用外部编辑器修改草稿 / 搜索输入历史 |
| `@` / Ctrl+V | 补全文件路径 / 粘贴截图。项目内的图片路径会作为附件发送 |
| `!git status` / `!!git status` | 在当前工作区执行命令。`!` 将结果加入模型上下文，`!!` 的结果不进入对话 |
| 滚轮 / PgUp、PgDn | 上翻暂停自动跟随。点击 `↓ … newer lines`、滚回底部或按 End 恢复跟随 |
| 鼠标拖选 | 松开后复制正文，跳过左侧指示线，保留代码缩进。若由终端接管选区，用 `/mouse on` 启用 novi 拖选 |
| Ctrl+C | 有选区时复制，否则清空草稿。只有输入框为空时才会中断正在运行的任务。 |
| Ctrl+O / Alt+O | 切换单个工具组的滚动预览 / 完整展开或收起全部工具组 |
| Alt+↑ / ↓（或 Ctrl+↑ / ↓） | 跳到上一条或下一条自己发的消息，按 End 回到最新内容 |
| Ctrl+F | 搜索对话。按 Tab 切换为只搜自己发的消息，留空可逐条浏览。↑ / ↓ 切换结果，Esc 退出搜索 |
| `/copy` / `/copy code` | 复制最近一条回复的全文 / 其中的代码块。用 `/copy 2` 复制倒数第二条回复 |
| `/review` / `/init` | 请模型审查未提交的改动 / 创建或更新 `AGENTS.md` |
| `/model` / Alt+P | 输入名称筛选模型，↑↓ 移动，Enter 确认，Esc 取消。选择 `Use “…”` 可使用列表外的模型 |
| `/context show` / `/context` | 查看上下文 / 用编辑器修改上下文 |
| `/new` / `/clear` | 保留原会话，回到欢迎页开始新对话 |
| `/status` | 查看模型、上下文占用、窗口来源、请求和会话缓存命中率以及网关信息 |
| `/usage` | 查看会话用量、费用和当前分支的工具及 Bash 命令排行 |
| `/sessions` / `/resume` | 列出已保存的会话 / 不退出 novi 直接切换会话 |
| `/fork` / `/export` | 在会话副本中继续 / 导出为 HTML。用 `/export notes.md` 导出 Markdown |
| `/help` / `/exit` | 查看命令和快捷键 / 退出 |

### SSH 远程工作区

本机需要 OpenSSH。先在独立终端用 `ssh dev 'uname -sm'` 核对主机指纹和登录配置。可用 `~/.ssh/config` 的别名、私钥和 `ssh-agent`。Novi 严格检查已知主机，不提示输入密码或密钥口令。远端不需要模型密钥或常驻服务。

远端没有 `novi` 时，只需 POSIX 系统、Bash 和 Python 3.8+。Novi 通过 SSH 临时运行内置脚本，无需安装软件。此模式支持 Bash、`read`、`edit`、`write`、`search`、`glob` 和 `view_image`（不缩放）。搜索使用 Python 正则和路径匹配规则，不解析 `.gitignore`。如需完整的语法工具、Git 忽略规则和 `nread` 等 Bash 函数，请将支持 `ssh-worker` 的同版本 `novi` 放到远端非交互 SSH 的 `PATH`，再用 `/remote reconnect`。

```text
/remote ssh dev
/remote cd /srv/app
/remote status
/remote exec git status --short
/remote disconnect
/remote reconnect
```

全屏模式下输入 `/remote `（末尾有空格）即可查看子命令和用途。用 ↑↓ 选择，Tab 或 Enter 补全，Esc 收起。输入 `/remote ssh ` 可补全 `~/.ssh/config` 中直接声明的 `Host` 别名，输入 `-` 可查看参数。补全不会发起连接，命令填好后按 Enter 执行。

也可用 `/remote ssh user@host -p 2202 -i ~/.ssh/id_ed25519 -J bastion`。连接后，状态栏和模型上下文会显示主机与目录。可用的文件工具、Bash、`!` 和 `!!` 都在远端执行；`/remote exec` 和 `!!` 一样不把结果发送给模型。用 `/remote cd` 持久切换目录，路径含空格时加引号。`/remote disconnect` 返回本地，`/remote` 可重新连接本会话上次使用的目标。

```sh
novi --ask --remote dev --remote-dir /srv/app
novi -p --remote 'user@host -p 2202' --remote-dir /srv/app '检查测试失败原因'
```

- 工作区随会话保存在本机，包含连接参数、密钥路径（如指定）和远端目录，不保存密钥内容。`/new`、`/fork` 继承当前远端，交互式 `/resume` 和 `-c` 恢复对应会话的工作区。非交互调用和恢复远端会话需显式传入 `--remote HOST`。缺少 SSH 参数或连接检查失败时，`--fork` 不会创建新会话。ACP 不加载已启用 SSH 的会话。
- 每次操作单独调用 SSH，远端命令结束后返回输出。失败不自动重放，也不回退到本地。连接或切目录失败时保留原工作区，继续操作前请核对 `/remote status`。断线或取消后请先检查是否已产生改动。
- `--ask`、文件版本检查和超时仍然生效。Bash 仍无沙箱。模型请求、会话、附件、`@` 补全、技能、MCP 配置和钩子在本机。`read` 会按完整绝对路径在本地读取已登记的 `SKILL.md` 引用，请与远端项目文件分开调用。远端 Bash 不提供本地 `$NOVI_SESSION`。切换不会清除已有对话，跨项目时建议用 `/new`。

### 流式 Markdown

流式回复只显示在主对话中，不会插入工具预览。一次收到较多文字时，显示速度会自动加快。向上滚动阅读、拖选正文或搜索时会跳过动画。回复完成后立即显示全文。

交互界面会在回复生成时排版标题、强调、链接、引用、任务列表、表格和代码块。`-p` 直接输出到彩色终端时也会排版，表格在列宽确定后对齐。重定向到文件、管道或使用 `--json` 时，回复保留 Markdown 原文。

终端支持 `mermaid` 代码块中的流程图、类图、时序图、状态图、实体关系图、思维导图和饼图。状态图按行列出转换和条件，饼图用横向百分比条显示。流程图（含 `subgraph` 分组）、类图和简单时序图也可以直接以 `flowchart TD`、`classDiagram` 或 `sequenceDiagram` 等独立一行的声明开头。对于主线清晰的自上而下流程，novi 用盲文点阵（Braille）绘制判断菱形，保留原生文字，在两侧标出分支和回线。窄屏下，任务名可以在框内换行。连线放不下时，较长的流程可以按单列步骤显示，`▸` 指向后续步骤，`↶` 指向返回的步骤编号。流程图过宽或箭头连接到分组时，novi 可以按嵌套层级列出连线，用分组标题标明连线端点，并为重名节点附上 ID。简单时序图会把消息放在生命线右侧，用 `↻─` 和 `↻┄` 区分实线和虚线自调用。图太大、仍然过宽或无法可靠排版时（如带环的类图、窄屏下带注释的时序图），会保留源码。用 `/copy code` 可复制代码块原文。

### 项目指令与命令模板

在受信任的项目中，novi 从 Git 仓库根目录逐层查到启动目录，每层优先读取 `AGENTS.md`，没有时再读取 `CLAUDE.md`。首条消息会保存这些指令。修改后用 `/new` 开始新对话即可加载新内容。

要复用提示词，可以在仓库根目录或启动目录创建 `.novi/commands/explain.md`，写入 `解释 $ARGUMENTS 并列出调用它的位置。`。输入 `/explain Agent::turn` 时，novi 会把 `$ARGUMENTS` 替换为 `Agent::turn`。放在 `~/.novi/commands/` 下的模板可跨项目使用。

### 使用项目技能

项目技能默认开启，无需 `--trust-project`。在项目里创建 `skills/check/SKILL.md`，写入技能说明。运行 `novi skills` 核对名称和来源路径，或在对话中用 `/skills` 查看可用技能，用 `/check` 调用。

novi 先加载 `~/.novi/skills/`，再从 Git 仓库根目录逐层查到启动目录。非 Git 项目只查启动目录。每层按 `skills/`、`.github/skills/`、`.cursor/skills/`、`.codex/skills/`、`.claude/skills/`、`.agents/skills/`、`.novi/skills/` 的顺序查找 `<名称>/SKILL.md`，同名技能以后加载的为准。

项目技能的名称、描述和路径默认会进入新对话的模型上下文。在技能文件的头部元数据中设置 `disable-model-invocation: true`，即可从这份列表中隐藏该技能，仍可用斜杠命令手动调用。处理不熟悉的仓库时，可在 `~/.novi/config.json` 中设置 `"project_skills": false` 并重启 novi。关闭后仍可使用全局技能，`--trust-project` 也不会重新开启项目技能。

### 查看工具执行过程

工具组默认按操作类型显示摘要，失败时会预览最近的错误正文，不单独显示退出码或失败次数。耗时达到 1 秒的操作会在命令旁显示用时。`edit` 和覆盖写入有完整差异时，摘要中的 `+3 -1` 表示新增 3 行、移除 1 行。

- **模型调用工具时**，摘要下立即展开当前命令，跟随实时输出，最多显示末尾 8 行。下一条命令开始时自动收起上一条，即使两条命令在同一组。手动展开的工具组会保留；手动收起后，当前命令不会再次自动展开。
- **本地命令**在底部窗口显示实时输出。并行运行的本地命令有独立的 `local $` 窗口。`!` 和 `!!` 结束后，结果按自动换行后的行数计算，最多显示 8 行。默认显示末尾，执行期间已上翻时则保留阅读位置。
- **查看某一组**，点击 `▸ Expand` 展开或 `▾ Collapse` 收起。已结束的工具组从头显示。Ctrl+O 默认切换最近一组，上翻时切换当前可见的最后一组。Alt+O 可完整展开或收起全部工具组。
- **回看输出时**，在窗口内上滚可暂停跟随，滚回底部后恢复。在窗口外滚动则浏览主对话。`1–8/31 ↓` 表示当前显示 31 行中的前 8 行，`↕` 表示上下都有内容，`↑` 表示已到底部。拖选到窗口边缘时，窗口会自动滚动，方便跨行复制。

阅读代码和差异时：

- `read`、`search`、`ast_search` 按文件扩展名高亮支持的代码，行号保持灰色。如果某行过长或高亮解析超过步数上限，当前片段从该行起改用单色显示，原文不变。回复中的代码块也遵循此规则。
- 修改和 `git diff` 的统一差异中，绿色 `+` 表示新增，红色 `-` 表示移除，蓝色 `@@` 标出变更位置。关闭颜色后仍保留这些符号。

以下示例省略了各步输出，`›` 表示原生工具，`$` 表示 Bash 命令。

```text
 ├─ Read 2 files, edited 1 file, ran 1 command · +3 -1
 │  › read "src/main.rs" "tests/runtime.rs"
 │  › edit "src/main.rs"
 │  $ cargo test · 7.4s
```

在 macOS 和 Linux 上，Bash 工具和 `!` / `!!` 命令不共享 novi 的控制终端。需要交互输入的程序请在单独的终端里运行。

### 统计工具使用情况

```sh
novi stats --tools                           # 当前目录，按调用次数降序排列
novi stats --tools --all --days 7 --by-model # 所有项目最近 7 天，按模型分组并汇总
```

`Tool calls` 统计通过参数校验、授权和前置钩子后开始的调用，执行失败也计入。一次 `read` 读取多个文件只算一次。未使用的内置工具显示为 0。任务运行中也可用 `/status` 查看摘要，用 `/usage` 查看完整排行。

`Bash commands` 按脚本中写出的命令名统计。例如，`rg foo | head; rg bar` 算 1 次 `bash`、2 次 `rg`、1 次 `head`。这是静态统计，不跟踪实际进程：未执行的分支也可能计入，循环体只按写出的次数计数，不展开动态命令和子脚本。手动输入的 `!` 和 `!!` 不计入。

明细从升级后开始写入本地会话的 `usage.jsonl`，只记录工具名和命令名，不额外保存参数或输出。分支不重复计算继承的历史。

### 保存与恢复会话

用 `novi -c` 或 `novi --resume` 恢复会话时，novi 会加载已保存的历史，不会重新执行命令。保存工具结果时若进程退出，恢复时会核对已写入的历史，只补齐缺失的记录。恢复后可直接上翻或按 Ctrl+F 搜索，工具组默认收起。`!` 共享的结果仍可在独立窗口里滚动查看，`!!` 的结果不会恢复。

交互式 `novi -c` 优先恢复当前终端标签页在这个目录上次使用的会话。无法识别标签页、没有记录或会话被占用时，改选当前目录最近的空闲交互会话；没有空闲会话时新建。升级前的会话没有标签页记录，可在各标签页用 `novi --resume ID` 指定一次。指定 ID、带任务、使用 `--fork` 或非交互运行时，遇到占用会报错，不会自动换会话。

用 `novi sessions` 查看会话 ID。将下面的 `ID` 替换为完整 ID 或能唯一匹配的前缀：

```sh
novi sessions --all                      # 列出所有项目的会话
novi --ask --resume ID --fork            # 在会话副本中继续，逐条确认工具调用
novi sessions export ID -o notes.md      # 在本地导出，不覆盖已有文件
novi sessions --trash                    # 查看回收站中的会话
novi sessions restore ID                 # 从回收站恢复会话
```

分支只复制会话，不复制项目文件。如提示 `session in use`，请等原任务完成，在原终端输入 `/exit` 退出。按 Esc 只停止当前任务，不会释放会话锁。

**会话历史和模型上下文是两回事。** 会话保存在 `~/.novi/sessions/`。接近上下文上限时，novi 可能额外请求模型为早期消息生成摘要，产生额外费用。用 `/context show` 查看当前上下文。用 `/context` 编辑的是下次发给模型的内容，不会改写已保存的对话历史。

状态栏、`/status` 和 `/context show` 的 `Context` 显示最近一次主请求的输入 token 数，包含缓存命中。编辑后的估算值标有 `≈`。`Window source` 标明当前窗口来自配置文件还是模型目录。`Request cache` 只统计最近一次主请求，`Session cache` 统计整个会话。自动压缩会在下次请求前检查上下文，沿用未改动部分的实测值，并估算新增的回复、工具结果和消息。`Session total` 累加整个会话的请求用量，包含摘要请求，压缩后不会减少。

## 原生工具

novi 内置 11 个在进程内运行的工具，无需另装 `rg`、`fd` 或 `ast-grep`。模型可以在一次响应中请求多个操作，novi 按顺序执行后一起回传结果。构建、测试、Git 等任务仍通过 Bash 执行。

例如，在 novi 仓库里，你可以这样问：

> 先列出 `src/agent.rs` 的代码结构，再只读 `turn` 函数，解释它如何处理工具调用。

`symbols` 给出声明和行号范围，`read` 据此读取目标代码，模型不必先接收整份文件。

| 工具 | 用法 |
| --- | --- |
| `search` | 使用 ripgrep 的 Rust 库搜索正则或字面量。支持文件过滤、上下文、文件名和匹配行计数 |
| `glob` | 用 `globset` 匹配文件名或路径，支持 `**/*.rs` 等模式 |
| `ast_search` | 用 ast-grep 匹配代码结构，例如 Rust 的 `$X.unwrap()`，不匹配注释中的同名调用 |
| `symbols` | 用 Tree-sitter 列出单个文件的声明名称、层级及起止行号。`offset` 从第 1 个符号开始，`limit` 默认 200 |
| `read` | 带行号读取 UTF-8 文本，可指定起始行及行数，一次最多读 16 个文件 |
| `edit` | 依次精确替换一或多处文本。每处必须唯一匹配，全部通过后才保存。用 `similar` 返回差异 |
| `write` | 在已有目录中新建文件。覆盖已有文件需要先读取并显式指定 `overwrite=true` |
| `mkdir` | 在已有父目录下创建一级目录 |
| `move` | 移动文件或小目录，不覆盖目标。先读取所有文件。本地目录移动支持 macOS 和 Linux |
| `delete` | 永久删除已读取的文件或空目录 |
| `view_image` | 把项目内的 PNG、JPEG、GIF 或 WebP 快照附到下一次模型请求，每轮最多 8 张 |

### 在终端直接使用只读工具

`novi tool` 在本地运行，不启动会话，也不调用模型。可以在 novi 仓库里试试：

```sh
novi tool search --glob '*.rs' --mode files 'impl Agent' src
novi tool symbols src/agent.rs --limit 10
novi tool read src/main.rs --limit 8
```

还可使用 `glob` 和 `ast_search`，完整列表见 `novi tool --help`。即使从 Git 仓库的子目录启动，工具路径也以启动目录为准。

### 在 Bash 里组合原生工具

在 novi 执行的 Bash 命令里，这 5 个只读工具都有对应的 Shell 函数。模型可以用管道和循环组合它们，例如：

```bash
nsearch --glob '*.rs' --mode files 'impl Agent' src | while IFS= read -r f; do nsymbols -- "$f"; done
nast_search rust '$X.unwrap()' src | head -30
nglob '*.rs' src | sort
nread src/main.rs --offset 10 --limit 8
```

这些函数使用当前 novi 可执行文件启动只读子进程，即使脚本中执行了 `cd`，路径仍相对启动目录。搜索结果写入标准输出，未匹配、截断等提示写入标准错误。模型的整条脚本统一确认、触发 Bash 钩子并计作一次 `bash`；函数名计入 `Bash commands`，不重复计作直接调用。

`nread` 和 `novi tool read` 都不登记会话文件版本。修改已有文件前仍需直接调用 `read`。`edit`、`write`、`mkdir`、`move`、`delete`、`view_image` 仅作为会话工具提供。

### 代码结构与语言支持

`ast_search` 和 `symbols` 支持 17 种语言：Rust、JavaScript、TypeScript、TSX、Python、Go、Java、C、C++、C#、Swift、GDScript、Lua、CSS、HTML、JSON 和 Bash。`ast_search` 需要指定 `language`；`symbols` 默认按扩展名推断，也可手动指定。

搜索 GDScript 时，`print($X)` 中的 `$X` 是模式变量，`$Sprite2D` 和 `$HUD/Score` 按 Godot 节点路径匹配。单独的全大写节点名需要转义，如 `\$HUD.hide()`，对应 JSON 字符串为 `"\\$HUD.hide()"`。

### 文件访问与写入保护

- 原生工具使用项目相对路径，拒绝 `..`、符号链接、`.env` 和常见凭据文件。文本文件上限为 4 MB。
- 会话中的 `read` 还接受技能列表中 `SKILL.md` 的完整绝对路径。用户显式调用以引用方式加载的手动技能后，本次任务也可读取该文件。超过 40,000 字节而自动切换为引用方式的技能同样适用。这样读取技能不会授予编辑权限，也不能读取相邻文件。`novi tool read` 和 `nread` 仍只接受项目相对路径。
- 目录搜索遵循 `.gitignore`，默认跳过隐藏文件和常见构建目录。
- 修改已有文件前先用 `read` 读取。写入时校验内容指纹，若文件已被外部修改则拒绝覆盖；校验通过后用同目录临时文件替换。重启 novi 后需重新读取。

进入新建或恢复的交互会话时，novi 在等待输入前触发一次 `on_session_start` 钩子。发送首条消息不会重复触发。

配置的 `pre_bash` 和 `post_bash` 钩子也会收到原生调用。`tool` 字段标明工具名，`command` 对 Bash 保留原命令，对原生工具则为工具名加完整 JSON 参数。钩子应将其作为数据处理，避免执行或记录其中的敏感内容。

## MCP 服务

在对话中输入 `/mcp` 浏览工具，也可以在终端管理服务：

```sh
novi mcp list        # 列出已配置的服务，不启动服务
novi mcp add --help  # 查看 stdio 和 HTTP 服务的接入参数
novi mcp tools demo  # 查看工具列表，将 demo 换成已配置的服务名
```

远程地址需要 HTTPS，本机回环地址也可使用 HTTP。配置中的环境变量和请求头支持 `${NAME}` 或 `${env:NAME}`，例如 `Bearer ${MCP_TOKEN}`。在 macOS 和 Linux 上，助手通过 Bash 调用已配置的 MCP 服务时，Novi 根据打开会话时的配置在主进程解析这些引用，不会为此向 Bash 导出被引用的变量。修改相关配置后需重新打开会话。

## 在编辑器中使用 ACP

在支持 Agent Client Protocol v1 的客户端中，将启动命令设为 `novi`，参数设为 `["acp"]`，工作目录设为项目根目录。先在终端配置好模型和凭据。客户端通过标准输入输出收发逐行 JSON-RPC 2.0 消息，每条输入最多 16 MiB。

- 对空闲会话，可通过 `session/set_model` 传入 `sessionId` 和 `modelId`，或用 `session/close` 传入 `sessionId` 释放会话锁，保留本地历史。
- `initialize` 后使用 `session/new` 创建会话，或使用完整的 `sessionId` 和 `session/load` 恢复历史。`cwd` 必须是启动目录的绝对路径。每条连接最多打开 64 个会话，多个会话可并发运行。不同项目请分别启动进程。
- `session/prompt` 支持文本、图片、内嵌资源和资源链接。每次最多 8 张 PNG、JPEG、GIF 或 WebP 图片。链接只作为文本传入。客户端通过 `session/update` 接收回复、可见的推理摘要和工具状态。`session/cancel` 只取消指定会话的当前请求。如果取消时模型请求尚未结束，费用可能无法确定。此时若设置了 `max_cost_usd`，Novi 会阻止该会话继续请求模型。
- `novi acp` 默认自动执行工具，包括文件写入和无沙箱 Bash。只连接可信客户端和项目。用 `novi acp --policy FILE` 限制工具并拒绝客户端提供的 MCP 服务。macOS 和 Linux 支持在创建或加载会话时传入 `mcpServers`，支持 stdio 和 Streamable HTTP，地址限制同上。环境变量值和请求头按原文传递。Novi 会对返回结果中的请求头值和凭据脱敏。普通环境设置（如 `LOG_LEVEL=info`）不会改写工具名和参数结构中的标识符。会话仅记录服务名，恢复时需重新提供连接配置。省略列表或传入 `[]` 会在加载成功后移除之前的客户端服务。加载失败时，已打开的会话和原有连接仍然保留。

## 长任务模式

`novi goal` 在本地前台持续运行。只读规划会话先拆分里程碑，执行会话逐项完成，最后由全新的只读会话审查，可退回补做。普通回复不代表整体完成。建议在目标里写清兼容性和验收标准，并用 `--check` 指定可重复执行的检查，每个里程碑和最终批准前都会执行。

```sh
novi goal '拆分解析模块，保持公共 API 兼容，所有测试通过' \
  --policy "$HOME/worker.json" --check 'cargo test' --max-cost-usd 10
novi goal status ID --json
novi goal pause ID
novi goal resume ID --policy "$HOME/worker.json" --check 'cargo test'
```

`NOVI_HOME` 必须在工作目录外。`worker.json` 示例：`{"tools":{"read":"allow","glob":"allow","search":"allow","edit":"allow","write":"allow","bash":"allow"},"bash_commands":["cargo test"]}`。检查没有沙箱，可能运行项目脚本。`novi goal` 和 `/goal 目标描述` 默认允许修改任务自动执行所有工具，仅用于可信项目。需要限制工具时，启动和恢复都要传入 `--policy FILE`。本地终端也可用 `/goal status ID`、`/goal resume ID`。长任务不继承聊天记录。保持前台进程运行，暂停在会话边界生效。中断后先核对已产生的改动，再用 `resume ID --ack-interrupted`。

里程碑由控制器分配 ID。修改类里程碑报告 `done` 必须有文件变更记录。若目标原本就已满足，可以报告 `already_satisfied`：本里程碑没有变更记录，本次会话有成功的原生只读检查，且没有未解决的工具失败。仍须通过用户指定的 `--check`（如有）和独立终审。终审批准必须使用独立的 JSON 对象，可加完整的 Markdown 代码围栏。正文中引用的批准示例需要先澄清，不能直接通过验收。

分析类里程碑只允许只读工具。命令验证类（`verify`）必须成功执行授权的 Bash 命令，不要求修改文件。如当前分析任务因需要命令而阻塞，先核对任务范围，再在 `novi goal resume ID` 后追加 `--verify-analysis`，并提供合适的策略和原验收命令。Bash **没有沙箱**。原生 `read` 按实际尝试的路径记录结果，同批次中的成功读取不会掩盖其他文件的失败。缺失路径会单独记录，不计为成功，也不会单独阻止验收。`verify` 中可识别的 Node/Python 内联探测脚本出错后，同一里程碑中成功复验相同目标的修正脚本或替代探测可以解除该失败，包括在后续会话中复验。复合命令中的探测脚本出错后，若拆分复验无法自动匹配，独立只读 Replanner 可核对原始失败与后续实际成功的命令，并在覆盖全部要求时确认复验。其他未解决的工具失败需要成功重试或通过控制器检查。允许 `glob` 时，Bash 的变更根据项目文件元数据估算，不能替代测试。

规划、执行或终审会话报告阻塞时，独立的只读 **Replanner** 会话会结合原始目标、执行证据和剩余任务，判断是换方案继续、先做独立工作、补充前置任务，还是请用户介入。暂缓项保留原验收条件和失败证据。同一阶段或里程碑无进展地再次阻塞，会计入 `--max-stagnation`。决策会话计入会话数、时间和费用，不能绕过权限、中断或配置的上限。

外部系统可用 `novi goal supervisor status ID --json` 读取监督上下文，`novi goal supervisor review ID --request-id audit-1 --json` 请求独立审查，或 `novi goal supervisor steer ID '优先推进客户查询' --request-id ticket-42 --json` 提交纠偏建议。运行中的目标在会话边界处理请求；用 `novi goal supervisor status ID --request-id ticket-42 --json` 查询单条回执。详见[自动化调用指南](docs/automation.md)。

交互执行 `/goal` 时，底栏固定显示阶段、里程碑进度、当前会话序号与上限，空间足够时还显示累计费用和目标 ID。规划摘要只显示一行预览。日志中的里程碑要求、验收结果、重试原因和阻塞报告会完整换行显示。超出一屏可用 Page Up 向上翻阅、End 返回底部。用 `/goal status ID` 重新查看，解决阻塞后用 `/goal resume ID` 继续。在另一终端用 `novi goal status ID --json` 查看完整记录，或用 `novi goal pause ID` 请求暂停；Esc 会立即中断。

默认最多 32 个会话、7200 秒运行时间、连续 3 次无进展或同一里程碑被退回 3 次。长任务每个会话至少需要 2 个模型步骤。进程被强制结束时按最后预留的时间片保守计时，可能多计最多 5 秒。可用 `--max-iterations`、`--max-runtime`、`--max-stagnation` 及单会话 `--max-turns` 调整。恢复沿用已消耗的时间、会话数和费用，增加额度需显式提高总上限。启用费用上限时，费用未知会阻止继续请求；最后一次请求可能超出额度。`$NOVI_HOME/goals/ID/state.json` 保存目标和工作记录，按敏感数据管理。详见[自动化调用指南](docs/automation.md)。

## 脚本调用

```sh
novi -p '解释 Rust 的 Result 类型'
printf '解释 Rust 的 Result 类型\n' | novi -p - --json
```

`-p` 执行一次后退出，`-p -` 从标准输入读取任务。纯文本模式下，最终答案写入 stdout，进度和错误写入 stderr。

自动标题请求即使返回了无效标题，也会按返回的用量计费。在模型生成、上下文压缩、自动标题或缓存续期请求发出前，Novi 会先在磁盘上将费用标为未知。请求期间进程被强制终止、响应被截断或格式无效、开始生成后流式请求失败时，恢复会话后费用仍为未知。设置了 `max_cost_usd` 时，若费用未知或预算已用尽，Novi 会阻止后续模型请求。被预算检查拒绝的消息不会进入历史，首条消息被拒绝后仍可恢复空会话。

`result.run_usage.tool_calls` 和 `novi stats --tools` 只统计通过授权和前置钩子后进入执行阶段的工具调用。被拒绝或拦截的调用不计入。

`-p --json` 在 stdout 输出 Schema 2 JSONL。保存 `session_id` 用于 `--resume`，按 `run_id` 和 `seq` 关联事件。脚本应检查最终 `result` 和退出码。`done` 或 `replied` 表示新会话或续跑正常结束。用 `tool_summary`、`native_file_changes` 和独立验收判断实际交付。用 `run_usage` 统计本次用量，`session_usage` 是会话累计值。

持续读取 stdout。使用 `--control` 时按 `command_id` 关联 `control_ack`，等待 `applied`、`rejected` 或 `expired`。`--max-cost-usd` 限制本次运行的费用。启用 `--record-events` 时，每次运行默认最多记录 100 MiB，回放时检查 `result.event_log_truncated`。恢复前可用 `novi sessions check ID --json` 校验会话。

工作台可用 `novi capabilities --json` 预检，设置独立的 `NOVI_HOME`，再用 `--policy` 按工具授权。CLI 和 `novi acp --policy FILE` 都支持此策略。原生 `mkdir`、`move`、`delete` 支持在禁用 Bash 时管理项目文件。参见[自动化调用指南](docs/automation.md)，包含双向控制、超时、停止、恢复和事件补取示例。

**升级提示**　请从旧脚本中删除 `--yes`。`-p` 和管道输入现在默认自动执行工具，包括写文件和运行无沙箱 Bash。若原脚本依赖默认禁用工具的行为，请用 `-p --policy FILE` 加载 `{"tools":{}}`。

更多选项见 `novi --help`。开发与测试见 [AGENTS.md](AGENTS.md)。使用本地模拟服务对比 novi 与 FreeHand 的方法见[离线基准测试](benchmarks/README.md)。

仅在创建、重新打开 PR 或向已有 PR 推送新提交时触发 [Linux CI](.github/workflows/ci.yml)，在 Ubuntu x86_64 上运行格式检查、Clippy 和完整测试。

安装 [act](https://github.com/nektos/act) 并启动 Docker 后，运行 [`./scripts/ci-local.sh`](scripts/ci-local.sh) 即可在本地执行同一工作流的 `linux` 任务，不运行发布流程。脚本优先使用 `DOCKER_HOST`，否则读取当前 Docker 上下文（支持 OrbStack），按 Docker 服务端架构运行 Ubuntu 24.04（Apple Silicon 上为 ARM64）。Rust 工具链和 Cargo 依赖缓存在 Docker 卷中，仍需联网。日志追加到 `act.log`，检查失败时脚本返回非零状态。

## 发布新版本（维护者）

启用 GitHub Actions，并确保仓库策略允许[发布工作流](.github/workflows/release.yml)使用内置 `GITHUB_TOKEN` 创建 Release 和直接向默认分支提交 `Formula/novi.rb`，无需另配个人令牌。

先选择未使用的 `vX.Y.Z` 标签，将 `Cargo.toml` 的版本改为对应的 `X.Y.Z`，运行 `cargo check` 更新 `Cargo.lock`。例如，在提交前执行 `./scripts/ci-local.sh v0.1.1`，脚本会先用本机的 Cargo 和 `jq` 执行与 Release 相同的标签校验，再运行 Linux CI。省略标签时只运行 Linux CI。

将两个版本文件和代码一起提交并推送到 `master` 后，在工作区干净的发布提交上从 Cargo 读取版本并打标签：

```sh
version=$(cargo metadata --locked --no-deps --format-version 1 | jq -er '.packages[0].version') &&
  git tag -a "v$version" -m "novi $version" &&
  git push origin "refs/tags/v$version"
```

只有推送新的 `vX.Y.Z` 标签才会触发 Release。`preflight` 统一核对版本和默认分支历史。仅当发布提交与 PR 实际测试的合并提交完全一致且检查成功时复用结果，否则先运行格式检查、Clippy 和 Linux x86_64 测试。通过后才并行构建三个平台的安装包。macOS 另跑测试，每个平台都核对二进制版本。

`publish` 创建包含安装包和校验值的 GitHub Release。独立的 `homebrew` 任务下载并校验已发布文件，再[更新本仓库的 Homebrew 和 Arch 配方](scripts/publish-release.sh)。[发布到 AUR](aur/README.md) 由维护者另行操作。如果配方推送失败，解决分支权限或冲突后，在 Actions 中单独重跑 `homebrew` 即可，不需要重新构建或发布。

下次发布前先 `git pull --ff-only` 同步配方。重跑工作流仍会使用原标签的提交。若该提交的版本有误，请修正版本并使用新标签，保留原标签。

## 来源与第三方许可

novi 的任务循环和[初始提示词](src/prompt.md)源于 [FreeHand](https://github.com/microsoft/FreeHand)。[上下文压缩模块](src/compaction.rs)改编自 FreeHand 和 pi-mono 的滚动摘要算法与提示词，因此仓库保留了 [FreeHand](LICENSE-FreeHand) 和 [pi-mono](LICENSE-pi-mono) 的许可声明。构建和运行 novi 都不需要安装 FreeHand 或 Pi。

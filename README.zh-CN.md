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
  <a href="#原生工具">原生工具</a> ·
  <a href="#脚本调用">脚本调用</a> ·
  <a href="integrations/magpie/README.md">Magpie 集成</a>
</p>

在项目目录里用自然语言描述任务，novi 就能查找代码、修改文件并运行测试。你可以在终端里连续追问，也可以在脚本中执行单次任务，按行读取 JSON 事件。

## 设计思路

novi 的核心是一个[任务循环](src/agent.rs)。模型根据对话决定下一步，novi 在本机执行获准的工具调用，把结果发回模型。模型可以据此继续查找、修改或验证，直到给出答复或任务停止。

- **按需读取代码。** 例如，先列出文件里的函数，再只读相关实现。查找和编辑由 Rust 内置工具完成，构建和测试沿用项目自己的命令。
- **执行过程可检查。** 用 `--ask` 在执行前核对每个操作，执行后按 Ctrl+O 查看工具输出和代码差异。
- **上下文由你管理。** 会话保存在本机。用 `/context show` 查看当前上下文，用 `/context` 在编辑器里删去无关内容，再继续对话。

## 安装

### Homebrew（macOS）

本仓库同时是 Homebrew tap，首次使用时需要指定仓库地址。首次发布前，[配方](Formula/novi.rb)从源码编译；发布后直接安装适用于 Apple Silicon 和 Intel 的通用二进制包。

```sh
brew tap mephsito23/novi https://github.com/Mephsito23/novi.git
brew install mephsito23/novi/novi
novi --version
```

升级时运行 `brew update && brew upgrade mephsito23/novi/novi`。

### 直接下载（macOS、Linux）

在 [GitHub Releases](https://github.com/Mephsito23/novi/releases) 选择 `macos-universal`、`linux-x86_64` 或 `linux-arm64` 的 `.tar.gz` 文件。下载同一版本的 `SHA256SUMS`，用 `shasum -a 256 文件名` 对照校验值。解压后运行 `./novi --version`，再将 `novi` 放入 `PATH` 中的目录。Linux 包在 Ubuntu 24.04 上构建，需要 Bash、OpenSSL 3 和 D-Bus 运行库。

### Cargo（macOS、Linux、Windows）

从源码构建需要 Git、[Rust 1.95+ 和 Cargo](https://www.rust-lang.org/tools/install)、C 编译器和 Bash。Linux 还需要 pkg-config、OpenSSL 和 D-Bus 开发包。

| 系统 | 准备工作 |
| --- | --- |
| macOS | 运行 `xcode-select --install` 安装命令行开发工具 |
| Ubuntu / Debian | 运行 `sudo apt install git build-essential bash pkg-config libssl-dev libdbus-1-dev` |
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
novi --ask
```

1. 在 novi 的输入框中输入 `/login`，选择 ChatGPT、GitHub Copilot、API 服务或自定义网关，按提示完成连接。已有可用连接时可跳过这一步。
2. 输入 `/model` 查看或选择模型，然后发送第一条消息，例如「阅读 `AGENTS.md`，告诉我怎么运行测试，先不要执行命令」。
3. 核对工具请求，只批准需要的读取操作。看完答复后，可以追问「运行 `cargo test --locked --test compaction`，解释这些测试如何检查长对话的压缩行为」。批准 Bash 命令前请检查具体内容。
4. 输入 `/exit` 退出。下次在同一目录运行 `novi --ask -c`，即可继续对话并保持逐条确认。

> **Bash 没有沙箱。** 交互终端默认自动执行工具。想逐条确认，每次启动时都要加 `--ask`。按 Esc 停止任务不会撤销已产生的改动。

## 模型配置

在对话中用 `/login` 切换连接，已有对话会保留原连接，输入 `/new` 可使用新连接。用 `/effort` 调整推理强度。API 密钥请通过环境变量或登录流程中的专用密钥输入框提供，避免贴进对话或写入 `~/.novi/config.json`。

如果首次发送消息时提示缺少凭据，按提示登录后再按 Enter 发送。也可以在终端检查本地配置。

```sh
novi status  # 查看当前连接和凭据来源
novi doctor  # 在本地检查配置，不请求模型服务
```

如果你使用 Magpie，可在仓库根目录运行 [`./scripts/magpie-install.sh`](scripts/magpie-install.sh) 注册插件，然后在 Magpie 中管理模型、技能和 MCP 服务。详见 [Magpie 集成指南](integrations/magpie/README.md)。

## 日常使用

```sh
novi                        # 开始新对话
novi -c                     # 继续当前目录最近的交互会话
novi --resume               # 从列表选择会话
novi --ask --trust-project  # 加载项目指令和命令模板，逐条确认工具调用
```

`--ask` 控制工具执行前是否需要确认。`--trust-project` 允许加载仓库里的指令和命令模板，只在信任的项目中使用。两者可以同时开启。

| 对话中 | 作用 |
| --- | --- |
| `@` / Ctrl+V | 补全文件路径 / 粘贴截图。项目内的图片路径会作为附件发送 |
| `!git status` / `!!git status` | 执行本地命令，前者把结果发给模型，后者仅在终端显示 |
| 滚轮 / PgUp、PgDn | 上翻暂停自动跟随。点击 `↓ … newer lines`、滚回底部或按 End 恢复跟随 |
| 鼠标拖选 | 松开后复制正文，跳过左侧指示线，保留代码缩进。若由终端接管选区，用 `/mouse on` 启用 novi 拖选 |
| Ctrl+O / Ctrl+F | 展开或收起全部工具组 / 搜索对话 |
| `/model` / Alt+P | 输入名称筛选模型，↑↓ 移动，Enter 确认，Esc 取消。选择 `Use “…”` 可使用列表外的模型 |
| `/context show` / `/context` | 查看上下文 / 用编辑器修改上下文 |
| `/new` / `/clear` | 保留原会话，回到欢迎页开始新对话 |
| `/usage` | 查看会话用量和费用 |
| `/fork` / `/export` | 在会话副本中继续 / 导出为 HTML 或 Markdown |
| `/help` / `/exit` | 查看命令和快捷键 / 退出 |

### 流式 Markdown

交互界面会在回复生成时排版标题、强调、链接、引用、任务列表、表格和代码块。`-p` 直接输出到彩色终端时也会排版，表格在列宽确定后对齐。重定向到文件、管道或使用 `--json` 时，回复保留 Markdown 原文。

### 使用项目技能

项目技能默认开启，无需 `--trust-project`。在项目里创建 `skills/check/SKILL.md`，写入技能说明。运行 `novi skills` 核对名称和来源路径，或在对话中用 `/skills` 查看可用技能，用 `/check` 调用。

novi 先加载 `~/.novi/skills/`，再从 Git 仓库根目录逐层查到启动目录。非 Git 项目只查启动目录。每层按 `skills/`、`.github/skills/`、`.cursor/skills/`、`.codex/skills/`、`.claude/skills/`、`.agents/skills/`、`.novi/skills/` 的顺序查找 `<名称>/SKILL.md`，同名技能以后加载的为准。

项目技能的名称、描述和路径默认会进入新对话的模型上下文。处理不熟悉的仓库时，可在 `~/.novi/config.json` 中设置 `"project_skills": false` 并重启 novi。关闭后仍可使用全局技能，`--trust-project` 也不会重新开启项目技能。

### 查看工具执行过程

工具组默认按操作类型显示摘要，失败时会预览最近的错误正文，不单独显示退出码或失败次数。耗时达到 1 秒的操作会在命令旁显示用时。`edit` 和覆盖写入有完整差异时，摘要中的 `+3 -1` 表示新增 3 行、移除 1 行。按 Ctrl+O 或点击 `▸ Expand` 展开详情：

- `read`、`search`、`ast_search` 按文件扩展名高亮支持的代码，行号保持灰色。
- 修改和 `git diff` 的统一差异中，绿色 `+` 表示新增，红色 `-` 表示移除，蓝色 `@@` 标出变更位置。关闭颜色后仍保留这些符号。

以下示例省略了各步输出，`›` 表示原生工具，`$` 表示 Bash 命令。

```text
 ├─ Read 2 files, edited 1 file, ran 1 command · +3 -1
 │  › read "src/main.rs" "tests/runtime.rs"
 │  › edit "src/main.rs"
 │  $ cargo test · 7.4s
```

在 macOS 和 Linux 上，Bash 工具和 `!` / `!!` 命令不共享 novi 的控制终端。需要交互输入的程序请在单独的终端里运行。

### 保存与恢复会话

如提示 `session in use`，请等原任务完成，在原终端输入 `/exit` 退出，再用 `novi --resume 会话ID` 恢复。按 Esc 只停止当前任务，不会释放会话锁。

会话保存在 `~/.novi/sessions/`。分支只复制会话，不复制项目文件。上下文接近窗口上限时，novi 会尝试生成摘要，可能产生额外费用。

## 原生工具

novi 内置 8 个在进程内运行的工具，无需另装 `rg`、`fd` 或 `ast-grep`。模型可以在一次响应中请求多个操作，novi 按顺序执行后一起回传结果。构建、测试、Git 等任务仍通过 Bash 执行。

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
| `view_image` | 把项目内的 PNG、JPEG、GIF 或 WebP 快照附到下一次模型请求，每轮最多 8 张 |

### 代码结构与语言支持

`ast_search` 和 `symbols` 支持 17 种语言：Rust、JavaScript、TypeScript、TSX、Python、Go、Java、C、C++、C#、Swift、GDScript、Lua、CSS、HTML、JSON 和 Bash。`ast_search` 需要指定 `language`；`symbols` 默认按扩展名推断，也可手动指定。

搜索 GDScript 时，`print($X)` 中的 `$X` 是模式变量，`$Sprite2D` 和 `$HUD/Score` 按 Godot 节点路径匹配。单独的全大写节点名需要转义，如 `\$HUD.hide()`，对应 JSON 字符串为 `"\\$HUD.hide()"`。

### 文件访问与写入保护

- 原生工具使用项目相对路径，拒绝 `..`、符号链接、`.env` 和常见凭据文件。文本文件上限为 4 MB。
- 目录搜索遵循 `.gitignore`，默认跳过隐藏文件和常见构建目录。
- 修改已有文件前先用 `read` 读取。写入时校验内容指纹，若文件已被外部修改则拒绝覆盖；校验通过后用同目录临时文件替换。重启 novi 后需重新读取。

配置的 `pre_bash` 和 `post_bash` 钩子也会收到原生调用。`tool` 字段标明工具名，`command` 对 Bash 保留原命令，对原生工具则为工具名加完整 JSON 参数。钩子应将其作为数据处理，避免执行或记录其中的敏感内容。

## MCP 服务

在对话中输入 `/mcp` 浏览工具，也可以在终端管理服务：

```sh
novi mcp list        # 列出已配置的服务，不启动服务
novi mcp add --help  # 查看 stdio 和 HTTP 服务的接入参数
novi mcp tools demo  # 查看工具列表，将 demo 换成已配置的服务名
```

远程地址需要 HTTPS，本机回环地址也可使用 HTTP。配置中的环境变量和请求头支持 `${NAME}` 或 `${env:NAME}`，例如 `Bearer ${MCP_TOKEN}`。

## 脚本调用

```sh
novi -p '解释 Rust 的 Result 类型'
printf '解释 Rust 的 Result 类型\n' | novi -p - --json
```

`-p` 执行一次后退出，最终答案写入 stdout，进度和错误写入 stderr。加 `--json` 后 stdout 改为逐行 JSON 事件。

`-p` 或管道输入默认禁止执行工具，包括只读工具。需要访问项目时可显式传入 `--yes`，但这也会允许写文件和执行无沙箱的 Bash 命令。

更多选项见 `novi --help`。开发与测试见 [AGENTS.md](AGENTS.md)。

## 发布新版本（维护者）

先将待发布的代码和[发布工作流](.github/workflows/release.yml)提交并推送到 `master`。启用 GitHub Actions，并确保仓库策略允许工作流使用内置 `GITHUB_TOKEN` 创建 Release 和直接向默认分支提交 `Formula/novi.rb`，无需另配个人令牌。

标签必须与 `Cargo.toml` 的版本一致。例如当前版本为 `0.1.0`，在已推送的发布提交上执行：

```sh
git tag -a v0.1.0 -m "novi 0.1.0"
git push origin v0.1.0
```

只有推送新的 `vX.Y.Z` 标签才会触发构建。工作流在 macOS 上运行测试，所有平台构建和版本检查通过后，创建带安装包和校验值的 Release，再[更新 Homebrew 配方](scripts/publish-release.sh)。如果 Release 已发布但配方推送失败，解决分支权限或冲突后，在 Actions 中重跑失败的任务。它会复用已发布的文件。

下次发布前先 `git pull --ff-only` 同步配方，修改 `Cargo.toml` 的版本并运行 `cargo check` 更新 `Cargo.lock`，提交并推送后再打新标签。不要移动已发布的标签。

## 来源与第三方许可

novi 的任务循环和[初始提示词](src/prompt.md)源于 [FreeHand](https://github.com/microsoft/FreeHand)。[上下文压缩模块](src/compaction.rs)改编自 FreeHand 和 pi-mono 的滚动摘要算法与提示词，因此仓库保留了 [FreeHand](LICENSE-FreeHand) 和 [pi-mono](LICENSE-pi-mono) 的许可声明。构建和运行 novi 都不需要安装 FreeHand 或 Pi。

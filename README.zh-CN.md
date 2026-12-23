<p align="center">
  <img src="assets/novi.svg" width="96" height="96" alt="novi Logo">
</p>
<h1 align="center">novi</h1>
<p align="center">用 Rust 编写的终端编程助手</p>
<p align="center"><a href="README.md">English</a> · <strong>简体中文</strong></p>
<p align="center">
  <a href="#快速开始">快速开始</a> ·
  <a href="#日常使用">日常使用</a> ·
  <a href="#原生工具">原生工具</a> ·
  <a href="#脚本调用">脚本调用</a> ·
  <a href="integrations/magpie/README.md">Magpie 集成</a>
</p>

在项目目录里用自然语言描述任务，novi 就能查找代码、修改文件并运行测试。你可以在终端里连续追问，也可以在脚本中执行单次任务，按行读取 JSON 事件。

## 快速开始

从源码安装需要 Rust 1.95+、Cargo、C 编译器和 Bash。Linux 还需 pkg-config、OpenSSL 和 D-Bus 开发包；Windows 需 Git for Windows。

```sh
# 在 novi 源码目录安装
cargo install --path . --locked

# 进入要处理的项目
cd /path/to/project
novi --ask '梳理项目结构，告诉我如何运行测试'
```

首次发送时若缺少凭据，按提示选择连接，登录后再按 Enter 发送。macOS 也可用 [Homebrew 安装脚本](scripts/brew-install.sh) 安装或更新。

> **Bash 没有沙箱。** 交互终端默认直接执行所有工具，使用 `--ask` 可逐条确认。按 Esc 停止任务不会撤销已产生的改动。

## 模型配置

在对话中输入 `/login` 连接 ChatGPT、API 服务或自定义网关，用 `/model` 切换模型，`/effort` 调整推理强度。配置文件位于 `~/.novi/config.json`，不要把密钥写入其中。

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
novi --ask --trust-project  # 加载项目指令、技能和命令模板，逐条确认工具调用
```

`--ask` 控制工具执行前是否需要确认。`--trust-project` 允许加载仓库里的指令、技能和命令模板，只在信任的项目中使用。两者可以同时开启。

| 对话中 | 作用 |
| --- | --- |
| `@` / Ctrl+V | 补全文件路径 / 粘贴截图。项目内的图片路径会作为附件发送 |
| `!git status` / `!!git status` | 执行本地命令，前者把结果发给模型，后者仅在终端显示 |
| 滚轮 / PgUp、PgDn | 上翻暂停自动跟随，模型继续输出。滚回底部或按 End 恢复跟随 |
| Ctrl+O / Ctrl+F | 展开或收起全部工具组 / 搜索对话 |
| `/model` / Alt+P | 输入名称筛选模型，↑↓ 移动，Enter 确认，Esc 取消。选择 `Use “…”` 可使用列表外的模型 |
| `/context show` / `/context` | 查看上下文 / 用编辑器修改上下文 |
| `/new` / `/clear` | 保留原会话，回到欢迎页开始新对话 |
| `/usage` | 查看会话用量和费用 |
| `/fork` / `/export` | 在会话副本中继续 / 导出为 HTML 或 Markdown |
| `/help` / `/exit` | 查看命令和快捷键 / 退出 |

### 查看工具执行过程

工具组默认按操作类型显示摘要，失败时会预览最近的错误。`edit` 和覆盖写入有完整差异时，摘要中的 `+3 -1` 表示新增 3 行、移除 1 行。按 Ctrl+O 或点击 `▸ Expand` 展开详情：

- `read`、`search`、`ast_search` 按文件扩展名高亮支持的代码，行号保持灰色。
- 修改和 `git diff` 的统一差异中，绿色 `+` 表示新增，红色 `-` 表示移除，蓝色 `@@` 标出变更位置。关闭颜色后仍保留这些符号。

以下示例省略了各步输出，`›` 表示原生工具，`$` 表示 Bash 命令。

```text
 ├─ Read 2 files, edited 1 file, ran 1 command · +3 -1
 │  › read "src/main.rs" "tests/runtime.rs"
 │  › edit "src/main.rs"
 │  $ cargo test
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

项目参考了 [FreeHand](https://github.com/microsoft/FreeHand) 和 pi-mono，许可见 [LICENSE-FreeHand](LICENSE-FreeHand) 和 [LICENSE-pi-mono](LICENSE-pi-mono)。

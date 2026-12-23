# novi

用 Rust 编写的终端编程助手。在项目目录里用自然语言描述任务，novi 通过 Bash 读取代码、修改文件、运行测试。可以连续对话，也可以在脚本里执行单次任务。

## 快速开始

需要 Rust 1.95+、Cargo 和 Bash。Linux 还需 pkg-config、OpenSSL 和 D-Bus 开发包；Windows 需 Git for Windows。

```sh
# 在 novi 源码目录安装
cargo install --path . --locked

# 进入要处理的项目
cd /path/to/project
novi --ask '梳理项目结构，告诉我如何运行测试'
```

首次发送时若缺少凭据，按提示选择连接，登录后再按 Enter 发送。macOS 也可用 [Homebrew 安装脚本](scripts/brew-install.sh) 安装或更新。

> **Bash 没有沙箱。** 交互终端默认直接执行命令，使用 `--ask` 可逐条确认。按 Esc 停止任务不会撤销已产生的改动。

## 模型配置

在对话中输入 `/login` 连接 ChatGPT、API 服务或自定义网关，`/model` 切换模型，`/effort` 调整推理强度。使用 Magpie 时，可通过 [Agent 插件](integrations/magpie/README.md) 管理模型、技能和 MCP 服务。

配置文件位于 `~/.novi/config.json`。用 `novi status` 查看当前连接，`novi doctor` 在本地检查配置。不要把密钥写进配置文件。

## 日常使用

```sh
novi                        # 开始新对话
novi -c                     # 继续当前目录最近的交互会话
novi --resume               # 从列表选择会话
novi --ask --trust-project  # 加载项目指令、技能和命令模板，逐条确认 Bash
```

| 对话中 | 作用 |
| --- | --- |
| `@` / Ctrl+V | 补全文件路径 / 粘贴截图。项目内的图片路径会作为附件发送 |
| `!git status` / `!!git status` | 执行本地命令，前者把结果发给模型，后者仅在终端显示 |
| Ctrl+O / Ctrl+F | 展开命令输出 / 搜索对话 |
| `/context show` / `/context` | 查看上下文 / 用编辑器修改上下文 |
| `/new` / `/clear` | 保留原会话，回到欢迎页开始新对话 |
| `/usage` | 查看会话用量和费用 |
| `/fork` / `/export` | 在会话副本中继续 / 导出为 HTML 或 Markdown |
| `/help` / `/exit` | 查看命令和快捷键 / 退出 |

如提示 `session in use`，请等原任务完成，在原终端输入 `/exit` 退出，再用 `novi --resume 会话ID` 恢复。按 Esc 只停止当前任务，不会释放会话锁。

会话保存在 `~/.novi/sessions/`。分支只复制会话，不复制项目文件。上下文接近窗口上限时，novi 会尝试生成摘要，可能产生额外费用。

### MCP 服务

用 `novi mcp list` 查看已配置的服务，`novi mcp add --help` 查看接入方式。在对话中输入 `/mcp` 浏览工具。

## 脚本调用

```sh
novi -p '解释 Rust 的 Result 类型'
printf '解释 Rust 的 Result 类型\n' | novi -p - --json
```

`-p` 执行一次后退出，最终答案写入 stdout，进度和错误写入 stderr。加 `--json` 后 stdout 改为逐行 JSON 事件。`-p` 或管道输入默认禁止执行 Bash，只有显式传入 `--yes` 才允许。

更多选项见 `novi --help`。开发与测试见 [AGENTS.md](AGENTS.md)。

项目参考了 [FreeHand](https://github.com/microsoft/FreeHand) 和 pi-mono，许可见 [LICENSE-FreeHand](LICENSE-FreeHand) 和 [LICENSE-pi-mono](LICENSE-pi-mono)。

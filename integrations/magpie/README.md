# 在 Magpie 中管理 novi

[novi.agent.js](novi.agent.js) 是单文件 Agent 插件。已在 macOS 和 Magpie 0.1.7125 验证。它使用现有的 OpenAI Responses API 接入和 `novi/` 客户端标识。

## 安装

在 novi 项目根目录运行：

```sh
./scripts/magpie-install.sh
```

脚本优先使用已安装的 Magpie，在 macOS 上也会查找应用内的 CLI。若尚未安装，macOS 会通过 `brew install --cask magpie` 安装；没有 Homebrew 或使用 Linux 时，请先[安装 Magpie](https://usemagpie.ai/)。脚本会创建缺失的 `~/.novi`、注册本地插件并显示 Agent 状态，不会切换模型。

如果终端找不到 `magpie`，可在当前终端执行 `export PATH="$PATH:$HOME/.local/bin:/Applications/magpie.app/Contents/MacOS:$HOME/Applications/magpie.app/Contents/MacOS"`，再运行下文的命令。

Magpie 按绝对路径加载本地插件，请保留该文件。移动仓库前先断开连接并移除旧插件，移动后按新路径安装。

已安装同一路径的插件无需重复添加。先更新 novi 二进制（使用本仓库 Homebrew 安装方式时运行 `./scripts/brew-install.sh`），再重启 Magpie。旧版 novi 不认识资源库写入的 `mcpServers` 字段。

## 管理技能和 MCP

在 Magpie **资源库 → 技能** 或 **资源库 → MCP** 中选择条目，勾选 **novi** 即可分配，取消勾选即可撤回。不必切换模型。也可以在终端操作，以下名称请换成资源库中已有的条目：

```sh
magpie library skill agents demo novi
magpie library mcp agents docs novi
novi skills
novi mcp list
```

`agents` 命令设置完整分配列表。如果还要保留其他 Agent，请一起列出，例如 `novi,claude`。仅查看分配状态用 `magpie library`。

- **技能**：分发到 `~/.novi/skills/`。支持副本和指向 `~/.config/magpie/library/skills/` 下同名目录的链接（设置了绝对路径 `XDG_CONFIG_HOME` 时以它替代 `~/.config`）。便携版或技能源在其他位置时，可用 `magpie library skill how copy novi` 切换为副本。[项目技能](../../README.zh-CN.md#使用项目技能)默认开启，独立于 Magpie 分发的全局技能。
- **MCP**：使用 Cursor 格式的 `~/.novi/config.json` → `mcpServers`。支持 stdio 和 Streamable HTTP。开启 Magpie 的 MCP 路由时，共享服务在 novi 中合并显示为 `magpie`。原有 `mcp_servers` 仍由 novi 管理，不会自动导入 Magpie。两边不要用相同的服务名。连接和变量规则见 [MCP 服务](../../README.md#mcp-服务)。
- `novi skills` 和 `novi mcp list` 只列本地信息。变更后新开会话，让模型在首条消息中看到更新后的目录。

## 选择模型

打开 Magpie 的 Agent 页面，找到 **novi** 并点击模型名称。如果列表尚未更新，点击「重新检测本机的 Agent」。在「详情」中可以查看推理强度。也可以在终端操作。

```sh
magpie models novi
magpie novi auto/gpt-6.3-astra  # 换成本机列表中的模型 ID
magpie novi effort high         # 选择该模型支持的强度
magpie novi                     # 查看当前连接和强度
cargo run -- '列出当前目录里的文件'
```

切换后重新启动 novi。已打开的会话保留启动时的配置。若设置了 `NOVI_MODEL` 或 `OPENAI_BASE_URL`，环境变量会覆盖文件里的模型或网关。

- Magpie 写入 `~/.novi/config.json` 的 `model`、`provider`、`gateway.api_base`、`gateway.api_key_env` 和 `context_window`。窗口未知时使用 `null`，避免继续显示旧值。
- `NOVI_MAGPIE_KEY` 为 novi 单独使用的环境变量名。本机回环网关支持免密调用，无需导出此变量。插件不会保存密钥，也不修改 shell 启动文件。
- `effort` 由 Magpie 网关按 Agent 管理。`reasoning_effort` 仍是 novi 发起请求时使用的本地设置。使用 `magpie novi effort default` 可清除网关的 Agent 强度选择。

## 断开与移除

```sh
magpie novi disconnect
magpie plugin rm "$PWD/integrations/magpie/novi.agent.js"
```

断开只恢复插件首次连接之前的模型相关配置，不撤回资源库分配。要一起撤回，请先在资源库中取消勾选 novi，再移除插件。如果原先已手动配置 Magpie 网关，恢复后请求仍会发往该网关。要改为直连，请按[模型配置说明](../../README.md#模型配置)移除 `gateway` 并设置相应的模型及密钥。

## 隔离测试

从仓库根目录执行 `cargo build && ./integrations/magpie/test.sh`。需要 Magpie CLI 和 Python 3。脚本使用临时用户目录和手动指定的测试模型，检查首次安装、重复安装时保留配置、技能接管与分发、MCP 直连与路由、模型切换、推理强度、未知窗口和断开恢复。示例供应商地址指向本机未监听的端口，自动获取模型列表可能显示连接失败；测试使用显式提供的模型名，无需真实账户。

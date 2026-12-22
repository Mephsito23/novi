# 在 Magpie 中管理 novi

[novi.agent.js](novi.agent.js) 是单文件 Agent 插件。已在 macOS 和 Magpie 0.1.7042 验证。它使用现有的 OpenAI Responses API 接入和 `novi/` 客户端标识。

## 安装

在 novi 项目根目录运行以下命令。若还没有 `~/.novi`，先执行 `mkdir -p ~/.novi`，以便 Magpie 检测到开发中的 novi。

```sh
magpie plugin add "$PWD/integrations/magpie/novi.agent.js"
magpie agents | grep novi
```

Magpie 按绝对路径加载本地插件，请保留该文件。移动仓库前先断开连接并移除旧插件，移动后按新路径安装。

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

断开会恢复插件首次连接之前的配置。如果原先已手动配置 Magpie 网关，恢复后请求仍会发往该网关。要改为直连，请按[模型配置说明](../../README.md#模型配置)移除 `gateway` 并设置相应的模型及密钥。

## 隔离测试

从仓库根目录执行 `./integrations/magpie/test.sh`。需要 Magpie CLI 和 Python 3。脚本使用临时用户目录和手动指定的测试模型，检查模型切换、推理强度、未知窗口和断开恢复。示例供应商地址指向本机未监听的端口，自动获取模型列表可能显示连接失败；测试使用显式提供的模型名，无需真实账户。

# 命令

本页列出程序的命令和对话中的命令。`hermes-rs --help` 和 `/help` 会显示适用于你的版本的相同信息。

## 程序的命令

把它们写在 `hermes-rs` 之后。

### 对话与任务

| 命令 | 用途 |
|---|---|
| 不带命令 | 打开对话 |
| `chat -q "TEXT"` | 运行一个请求后结束 |
| `send` | 向 Telegram 发送消息 |
| `cron` | 按计划时间运行任务：`list`、`create`、`delete`、`pause`、`resume`、`run`、`history` |
| `sessions` | 列出、导出、重命名和删除已保存的对话 |

### 设置

| 命令 | 用途 |
|---|---|
| `setup` | 启动设置向导 |
| `auth` | 登录和退出：`login`、`login-key`、`import`、`logout`、`status` |
| `model` | 显示模型及其访问方式和价格 |
| `config` | 显示、检查和更改设置 |
| `profile` | 列出、创建和切换配置档 |
| `memory` | 连接记忆服务：`setup`、`status`、`off` |

### 工具与扩展

| 命令 | 用途 |
|---|---|
| `tools` | 开启和关闭工具 |
| `skills` | 查找、安装和检查技能 |
| `plugins` | 安装和更新插件 |
| `mcp` | 管理 MCP 服务器 |

### 服务器

| 命令 | 用途 |
|---|---|
| `gateway` | 启动、停止和重启即时通讯软件的机器人 |
| `serve` | 启动 HTTP API，以及网关和定时任务 |
| `acp` | 连接编辑器 |
| `cloud` | 在云端运行代理 |

### 维护

| 命令 | 用途 |
|---|---|
| `doctor` | 查找设置中的问题 |
| `status` | 显示状态 |
| `logs` | 显示日志，`-f` 持续跟踪日志 |
| `backup`、`import` | 备份设置和恢复设置 |
| `update`、`version`、`uninstall` | 更新程序、显示版本、卸载程序 |
| `completion` | 输出适用于你的 shell 的补全脚本 |

### 常用选项

| 选项 | 用途 |
|---|---|
| `-c`、`--continue` | 打开最近的对话 |
| `--resume ID` | 按 ID 打开对话 |
| `-m MODEL` | 选择模型 |
| `-p NAME` | 选择配置档 |
| `-v` | 显示更多细节 |
| `--fullscreen` | 使用全屏模式 |

## 对话中的命令

输入 `/` 可查看列表。按 Enter 运行选中的命令。

### 对话与历史

| 命令 | 用途 |
|---|---|
| `/new`、`/clear` | 开始新对话。在 Telegram 中，`/clear` 会清空当前对话，与 `/reset` 相同 |
| `/reset` | 清空当前对话 |
| `/retry` | 重新发送上一条消息 |
| `/undo`、`/redo`、`/rewind` | 在消息中后退和前进 |
| `/resume [ID]`、`/sessions` | 打开已保存的对话 |
| `/save`、`/load`、`/export [PATH]` | 保存、载入和导出对话 |
| `/title`、`/history`、`/copy [N]` | 标题、消息、复制回答 |

### 控制工作

| 命令 | 用途 |
|---|---|
| `/stop [ID]` | 停止工作或一个子代理 |
| `/steer [ID] TEXT` | 在工作期间纠正代理或一个子代理 |
| `/queue TEXT` | 在当前轮次之后发送文本 |
| `/background TEXT` | 启动后台任务 |
| `/agents` | 显示子代理 |
| `/restart` | 重启程序并保持同一个对话 |

### 计划、目标与信誉

| 命令 | 用途 |
|---|---|
| `/plan`、`/sync`、`/review`、`/progress` | 处理[计划](plans-and-goals.md) |
| `/goal` | 处理[目标](plans-and-goals.md#设定目标) |
| `/honor`、`/score`、`/study` | 显示和更改[分数和教训](honor.md)。`/score` 与 `/honor` 相同 |

### 文件与图片

| 命令 | 用途 |
|---|---|
| `/cd [PATH]` | 显示或更改工作目录 |
| `/diff` | 显示 Git 中的更改 |
| `/rollback [N]` | 恢复最近几个轮次的文件 |
| `/paste`、`/image PATH` | 附加图片 |
| `/init [NOTES]` | 编写 `AGENTS.md` |

### 模型与上下文

| 命令 | 用途 |
|---|---|
| `/model [NAME]` | 显示或更改模型 |
| `/reasoning` | 隐藏或显示推理过程 |
| `/usage` | 显示 token 数、费用和额度 |
| `/context`、`/compress` | 显示上下文，或压缩上下文 |
| `/memory` | 显示代理的记忆 |
| `/personality` | 显示或更改个性 |

### 设置与工具

| 命令 | 用途 |
|---|---|
| `/config` | 显示或更改设置 |
| `/tools`、`/skills`、`/plugins`、`/mcp` | 显示已连接的内容 |
| `/reload_mcp` | 从设置中重新读取 MCP 服务器 |
| `/verbose` | 隐藏或显示工具行 |
| `/yolo` | 关闭或开启对危险命令的询问 |
| `/policy` | 管理策略。它需要 `HERMES_POLICY_ADMIN_TOKEN`。 |
| `/status`、`/help`、`/quit` | 状态、帮助、退出 |

---

[目录](README.md) · 下一页：[集成](integrations.md)

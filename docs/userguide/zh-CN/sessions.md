# 会话与历史

本页介绍如何继续以前的对话、把对话保存为文件、撤销更改，以及让长对话保持流畅。

## 继续对话

Hermes 在每一步之后都会保存对话。如果某一轮次失败或被你停止，已完成的步骤会保留。

| 命令 | 结果 |
|---|---|
| `hermes-rs -c` | 打开最近的对话 |
| `hermes-rs --resume ID` | 按 ID 或 ID 的开头部分打开对话 |
| `/resume`、`/sessions` | 显示已保存的对话 |
| `/resume ID` | 打开其中一个对话 |

代理也可以用工具 `session_search` 搜索以前对话的文本。

## 管理当前对话

| 命令 | 结果 |
|---|---|
| `/new` | 开始新对话 |
| `/reset` | 清空当前对话 |
| `/retry` | 重新发送上一条消息 |
| `/title [NAME]` | 显示或修改标题 |
| `/history` | 显示消息 |
| `/copy [N]` | 复制一条回答 |
| `/save`、`/load` | 保存对话，或载入已保存的对话 |

`/load` 会恢复进行中的目标，并让它处于暂停状态。

## 撤销消息和文件更改

| 命令 | 结果 |
|---|---|
| `/undo` | 删除最后一次问答 |
| `/redo` | 恢复它 |
| `/rewind` | 回到你选择的某条消息 |
| `/rollback [N]` | 恢复最近几个轮次修改过的文件 |
| `/diff [staged\|all] [--stat] [PATH]` | 显示 Git 中的更改 |

`/rollback` 只知道工具 `write_file` 和 `patch` 所做的更改。它无法撤销终端命令造成的更改。

## 导出对话

`/export [PATH]` 把对话写成 Markdown，包括文本、推理过程、工具调用和结果。默认文件是 `<home>/exports/<session_id>.md`。

分享之前，请先通读文件。其中可能含有密码和私人数据。

## 让长对话保持流畅

`/context` 显示上下文窗口的占用情况。当请求达到 100,000 token 或模型窗口的一半时（以较小者为准），Hermes 会压缩对话。另一个模型会为旧消息写一份摘要。如果这一步失败，历史不会改变。

| `config.yaml` 中的设置 | 结果 |
|---|---|
| `session.compression_threshold_tokens: 60000` | 更早压缩 |
| `session.compression_threshold_tokens: 0` | 只使用窗口一半这个限制 |
| `session.compression_enabled: false` | 关闭自动压缩 |

`/compress` 会立即压缩对话。

你也可以使用 billion-context 代理服务器。如果 `config.yaml` 中含有地址 `http://127.0.0.1:8787/bili/`，压缩就由这个代理服务器完成。如果 `bili` 没有运行，启动脚本会启动它。关闭 Hermes 后，代理服务器会继续运行。

## 给代理长期指令

Hermes 从 `AGENTS.md`、`AGENTS.override.md`、`CLAUDE.md` 和 `.cursorrules` 中读取项目规则。`/init` 用于创建或更新 `AGENTS.md`。

`/memory` 显示代理跨对话记住的内容。`hermes-rs memory setup` 用于连接外部记忆服务。

## 文件的位置

| 文件 | 内容 |
|---|---|
| `<home>/sessions/<session_id>.json` | 对话 |
| `<home>/exports/` | 导出的对话 |
| `<home>/images/` | 附加的图片 |
| `<home>/logs/hermes.log` | 日志 |

**日志会原样记录一切内容**：消息、回答、命令及其输出。命令中的密码在日志里清晰可见。只有文件的所有者可以读取它。切勿把整份日志附加到公开的 issue 中。

`logging.max_size_mb` 设定日志文件的大小（默认 5），`logging.backup_count` 设定旧副本的数量（默认 3）。

---

[目录](README.md) · 下一页：[计划与目标](plans-and-goals.md)

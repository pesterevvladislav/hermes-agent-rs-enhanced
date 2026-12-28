# 模型与登录

本页介绍连接模型的三种方式：使用订阅、使用 API 密钥，或在你自己的电脑上运行模型。

## 用订阅登录

```bash
hermes-rs auth login anthropic
hermes-rs auth login openai-codex
hermes-rs auth status
```

Anthropic 会在浏览器中打开登录页面。Codex 会显示一个代码，你需要在它的网站上输入。Hermes 单独保存自己的登录数据，并负责更新令牌。

`auth status` 显示登录信息的来源和到期时间。`auth logout` 用于退出登录。

## 使用 API 密钥

把密钥写入 `<home>/.env`：

```bash
ANTHROPIC_API_KEY=your-key
```

`hermes-rs auth import openrouter` 用于导入 OpenRouter 密钥。

如果同一项设置出现在多个位置，按以下顺序取值：

1. 进程的变量；
2. `.env` 文件；
3. `config.yaml`。

当一个值取代另一个值时，日志中会有记录。

## 选择模型

| 命令 | 结果 |
|---|---|
| `/model` | 显示你可以使用的模型 |
| `/model gpt-4o` | 检查该模型并切换到它 |
| `hermes-rs model` | 在对话之外显示同一份列表 |
| `hermes-rs -m MODEL` | 用该模型开始对话 |

列表实时取自 Anthropic、Codex 和 OpenAI。标签表示付费方式：`[Claude plan]` 或 `[Codex plan]` 表示订阅，`[Paid $in/$out]` 表示密钥。价格以美元计，按每 100 万 token 计算。

## 查看用量和额度

`/usage` 显示 token 数、会话费用，以及上一次请求中来自缓存的比例。对于 Anthropic、Codex 和 OpenRouter，它还会显示账户用量。

如果你使用 Claude 或 Codex 订阅，状态行会显示剩余额度：

```text
5 小时 ▰▰▰▰▰▰▰▱▱▱ 剩余 70%，2 小时 35 分后重置 │ 本周 ▰▰▱▱▱▱▱▱▱▱ 剩余 25%，8 小时 35 分后重置
```

低于 50%、25% 和 5% 时，颜色会改变。符号 `~` 表示数据已过时。短横线表示提供商没有返回数据。窗口较窄时，只保留百分比。

Hermes 可以在额度用完之前停止工作。参见[计划与目标](plans-and-goals.md#在额度用完前停止)。

## 通过 Ollama 使用本地模型

启动 [Ollama](https://ollama.com)，然后选择一个你已安装的模型：`/model ollama:qwen:latest`。不需要密钥。

要保留这个选择，请把它写入 `config.yaml`：

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

| 设置 | Hermes 的查找顺序 |
|---|---|
| 地址 | 先查 `llm_providers.ollama.base_url`，再查 `OLLAMA_HOST`，最后用 `http://127.0.0.1:11434` |
| 上下文大小 | 先查 `llm_providers.ollama.num_ctx`，再查模型的 `num_ctx`，最后用模型的窗口大小，上限为 65,536 token |

上下文越大，占用的内存越多。

## 如果请求失败

遇到数据流中断、服务器临时错误或速率限制时，Hermes 会重新发送请求。如果模型只返回了推理过程，Hermes 会要求它把回答写完。日志 `<home>/logs/hermes.log` 会记录每个错误对应的模型和请求 ID。

---

[目录](README.md) · 下一页：[终端](terminal.md)

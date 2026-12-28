# Models and sign-in

This page shows how to connect a model: with a subscription, with an API key or on your own computer.

## Sign in with a subscription

```bash
hermes-rs auth login anthropic
hermes-rs auth login openai-codex
hermes-rs auth status
```

Anthropic opens a sign-in page in the browser. Codex shows a code that you enter on its website. Hermes keeps its own sign-in data and renews the tokens.

`auth status` shows where the sign-in comes from and when it ends. `auth logout` ends it.

## Use an API key

Put the key into `<home>/.env`:

```bash
ANTHROPIC_API_KEY=your-key
```

`hermes-rs auth import openrouter` imports an OpenRouter key.

If the same setting is in several places, this order applies:

1. a variable of the process;
2. the `.env` file;
3. `config.yaml`.

The log shows when one value replaces another.

## Choose a model

| Command | Result |
|---|---|
| `/model` | Shows the models that you can use |
| `/model gpt-4o` | Checks the model and switches to it |
| `hermes-rs model` | Shows the same list outside the chat |
| `hermes-rs -m MODEL` | Starts the chat with this model |

The list comes live from Anthropic, Codex and OpenAI. A label shows how you pay: `[Claude plan]` or `[Codex plan]` for a subscription, `[Paid $in/$out]` for a key. The price is in US dollars for 1 million tokens.

## See usage and quota

`/usage` shows the tokens, the cost of the session and the part of the last request that came from the cache. For Anthropic, Codex and OpenRouter it also shows the usage of the account.

With a Claude or Codex subscription, the status row shows what is left:

```text
5 hours ▰▰▰▰▰▰▰▱▱▱ 70% left, resets in 2h 35m │ week ▰▰▱▱▱▱▱▱▱▱ 25% left, resets in 8h 35m
```

The color changes below 50%, 25% and 5%. The sign `~` marks old numbers. A dash means that the provider sent no data. In a narrow window only the percents stay.

Hermes can stop the work before the quota ends. See [Plans and goals](plans-and-goals.md#stop-before-the-quota-ends).

## Use a local model with Ollama

Start [Ollama](https://ollama.com) and select a model that you installed: `/model ollama:qwen:latest`. No key is necessary.

To keep the choice, write it into `config.yaml`:

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

| Setting | Where Hermes looks, in this order |
|---|---|
| Address | `llm_providers.ollama.base_url`, then `OLLAMA_HOST`, then `http://127.0.0.1:11434` |
| Context size | `llm_providers.ollama.num_ctx`, then `num_ctx` of the model, then the window of the model up to 65,536 tokens |

A larger context needs more memory.

## If a request fails

Hermes sends the request again after a broken stream, a temporary server error or a rate limit. If the model returned only reasoning, Hermes asks it to finish the answer. The log `<home>/logs/hermes.log` shows the model and the request id of each error.

---

[Contents](README.md) · Next: [Terminal](terminal.md)

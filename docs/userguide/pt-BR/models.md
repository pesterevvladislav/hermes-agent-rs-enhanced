# Modelos e login

Esta página mostra como conectar um modelo: com uma assinatura, com uma chave de API ou no seu próprio computador.

## Entrar com uma assinatura

```bash
hermes-rs auth login anthropic
hermes-rs auth login openai-codex
hermes-rs auth status
```

A Anthropic abre uma página de login no navegador. O Codex mostra um código que você digita no site dele. O Hermes guarda seus próprios dados de login e renova os tokens.

`auth status` mostra de onde vem o login e quando ele expira. `auth logout` encerra o login.

## Usar uma chave de API

Coloque a chave em `<home>/.env`:

```bash
ANTHROPIC_API_KEY=your-key
```

`hermes-rs auth import openrouter` importa uma chave do OpenRouter.

Se a mesma configuração estiver em vários lugares, vale esta ordem:

1. uma variável do processo;
2. o arquivo `.env`;
3. `config.yaml`.

O log mostra quando um valor substitui outro.

## Escolher um modelo

| Comando | Resultado |
|---|---|
| `/model` | Mostra os modelos que você pode usar |
| `/model gpt-4o` | Verifica o modelo e muda para ele |
| `hermes-rs model` | Mostra a mesma lista fora da conversa |
| `hermes-rs -m MODEL` | Inicia a conversa com esse modelo |

A lista vem em tempo real da Anthropic, do Codex e da OpenAI. Um rótulo mostra como você paga: `[Claude plan]` ou `[Codex plan]` para uma assinatura, `[Paid $in/$out]` para uma chave. O preço está em dólares americanos por 1 milhão de tokens.

## Ver o uso e a cota

`/usage` mostra os tokens, o custo da sessão e a parte da última requisição que veio do cache. Para a Anthropic, o Codex e o OpenRouter, ele também mostra o uso da conta.

Com uma assinatura do Claude ou do Codex, a linha de status mostra quanto resta:

```text
5 horas ▰▰▰▰▰▰▰▱▱▱ 70% restantes, renova em 2h 35m │ semana ▰▰▱▱▱▱▱▱▱▱ 25% restantes, renova em 8h 35m
```

A cor muda abaixo de 50%, 25% e 5%. O sinal `~` marca números antigos. Um travessão significa que o provedor não enviou dados. Em uma janela estreita, ficam só as porcentagens.

O Hermes pode parar o trabalho antes que a cota acabe. Consulte [Planos e metas](plans-and-goals.md#parar-antes-que-a-cota-acabe).

## Usar um modelo local com o Ollama

Inicie o [Ollama](https://ollama.com) e selecione um modelo que você instalou: `/model ollama:qwen:latest`. Não é preciso ter uma chave.

Para manter a escolha, grave-a no `config.yaml`:

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

| Configuração | Onde o Hermes procura, nesta ordem |
|---|---|
| Endereço | `llm_providers.ollama.base_url`, depois `OLLAMA_HOST`, depois `http://127.0.0.1:11434` |
| Tamanho do contexto | `llm_providers.ollama.num_ctx`, depois o `num_ctx` do modelo, depois a janela do modelo até 65.536 tokens |

Um contexto maior precisa de mais memória.

## Se uma requisição falhar

O Hermes envia a requisição de novo depois de um stream interrompido, de um erro temporário do servidor ou de um limite de requisições. Se o modelo devolver apenas raciocínio, o Hermes pede que ele termine a resposta. O log `<home>/logs/hermes.log` mostra o modelo e o id da requisição de cada erro.

---

[Sumário](README.md) · A seguir: [Terminal](terminal.md)

# Bot do Telegram

Esta página mostra como conectar seu próprio bot, escolher quem pode usá-lo e passar tarefas pelo celular.

## Configurar o bot

1. Crie um bot no [@BotFather](https://t.me/BotFather) e copie o token dele.
2. Salve o token: `hermes-rs auth login telegram`.
3. Adicione seu id numérico do Telegram ao `<home>/config.yaml`:

```yaml
platforms:
  telegram:
    enabled: true
    allowed_users: ["YOUR_TELEGRAM_ID"]
    admin_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

4. Inicie o bot:

```bash
hermes-rs gateway start
```

Para executar o bot com outro modelo, use `hermes-rs gateway -m MODEL start`.

`home_channel` é a sua conversa. O agente escreve nela quando você pede uma mensagem no Telegram. A variável `TELEGRAM_HOME_CHANNEL` faz o mesmo.

## Escolher quem pode usar o bot

O bot responde apenas aos usuários de `allowed_users` e `admin_users`. Essa regra vale nas conversas privadas, nos grupos e para os botões de aprovação. O bot descarta as mensagens de outras pessoas e grava o motivo no log.

**Defina `admin_users` quando mais de uma pessoa usar o bot.** Sem essa configuração, qualquer usuário autorizado pode mudar a pasta de trabalho de todas as conversas.

Com `platforms.telegram.unauthorized_dm_behavior: pair`, um desconhecido recebe uma instrução de como pedir acesso. O bot não avisa o administrador. Um administrador libera a pessoa com `/approve ID` ou recusa com `/deny ID`. Essa aprovação vale até o bot reiniciar. Para dar acesso permanente, adicione o id a `allowed_users`.

## Trabalhar em tópicos

Cada tópico é uma conversa separada, com seu próprio histórico. Você pode executar várias tarefas lado a lado.

Para ativar os tópicos em uma conversa privada, abra o Mini App do BotFather: My bots → seu bot → Bot Settings → Threads Settings → Threaded Mode.

- Uma mensagem normal fora de um tópico abre um novo tópico. A primeira linha vira o nome dele.
- `/new [NAME]` abre um novo tópico com uma nova sessão.
- `/reset` e `/clear` limpam a sessão no mesmo tópico.
- Em um grupo, um tópico tem uma só sessão para todos os participantes. Fora de um tópico, cada pessoa tem uma sessão separada.
- Uma sequência de respostas em um grupo comum não é um tópico.

## Acompanhar o trabalho

Enquanto o agente trabalha, o bot mostra o raciocínio, as chamadas de ferramentas e o texto em uma única mensagem e a atualiza. Depois de 3 minutos, ele também escreve o que está fazendo no momento, por exemplo `⏳ Working — 3 min — running terminal`.

A resposta final chega como uma nova mensagem, por isso seu celular mostra uma notificação. Uma resposta longa chega em partes de até 4096 caracteres. Links, listas e código mantêm a formatação.

`/reasoning` oculta ou mostra o raciocínio nesta conversa.

## Escrever enquanto o agente trabalha

| Você envia | Resultado |
|---|---|
| Uma mensagem normal | Interrompe o turno atual e inicia o próximo. O texto escrito até ali permanece. |
| `/queue TEXT` | Espera até o turno terminar |
| `/steer TEXT` | Corrige o agente depois da próxima chamada de ferramenta |
| `/btw TEXT` | Faz uma pergunta separada, sem o contexto da conversa |
| `/stop` | Interrompe o turno e os subagentes em segundo plano, limpa a fila |
| `/status`, `/usage`, `/help` | Responde imediatamente |

Uma mensagem normal não interrompe os subagentes em segundo plano.

## Comandos na conversa

A maioria dos comandos do terminal também funciona no Telegram, por exemplo planos, metas e `/undo`. `/help` mostra todos. **Eles são executados no computador do bot**, por isso alguns funcionam de outro modo:

| Comando | No Telegram |
|---|---|
| `/copy [N]` | Envia a resposta como um bloco de código. Um toque a copia. |
| `/paste`, `/image PATH` | Pega a imagem do computador do bot |
| `/cd PATH` | Muda a pasta de todas as conversas. Com `admin_users`, apenas um administrador pode fazer isso. |
| `/export NAME` | Grava o arquivo em `<home>/exports` e o envia para a conversa. Com `admin_users`, apenas um administrador pode fazer isso. |
| `/diff`, `/config` | Envia um arquivo se a saída for longa |
| `/config set` | Recusado. Use `/model`, `/personality` ou o arquivo de configuração. |
| `/init [NOTES]` | Coloca uma tarefa na fila: o agente escreve o `AGENTS.md` |

Você também pode enviar uma foto ao bot. Um modelo que consegue ver imagens a recebe como imagem.

## Aprovar comandos perigosos

O bot mostra um cartão com o comando, o motivo e botões. Se ninguém responder em 5 minutos, o comando não é executado. [Permissões e riscos](permissions.md) explica cada botão.

---

[Sumário](README.md) · A seguir: [Telegram: scripts e reinicializações](telegram-operations.md)

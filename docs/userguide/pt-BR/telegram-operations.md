# Telegram: scripts e reinicializações

Esta página é para quem administra o bot. Ela mostra como enviar mensagens por um script, vincular um tópico a uma conversa do terminal e reiniciar o bot sem perder trabalho.

## Enviar uma mensagem por um script

```bash
hermes-rs send --to telegram:CHAT_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic` cria um tópico em uma conversa privada e exibe o endereço dele, também com `-q`, que oculta a mensagem de sucesso. Para isso, o bot precisa do Threaded Mode. O comando também lê o texto da entrada padrão (stdin).

O agente não precisa desse comando. Ele envia mensagens com a própria ferramenta `send_message`.

O texto é Markdown. `platforms.telegram.parse_markdown: false` envia texto simples. Essa configuração também vale para as respostas do bot.

## De onde vem o token

O Hermes procura o token nesta ordem:

1. `TELEGRAM_BOT_TOKEN` no ambiente;
2. `TELEGRAM_BOT_TOKEN` em `<home>/.env`;
3. `platforms.telegram.token` no `config.yaml`.

`platforms.telegram.base_url: http://HOST:PORT` envia as requisições ao seu próprio servidor da Bot API.

## Continuar uma conversa do terminal no Telegram

Quando uma conversa do terminal escreve em um tópico, esse tópico passa a ser o tópico da conversa.

- Sua mensagem no tópico chega ao terminal aberto como entrada e interrompe o turno atual.
- Uma resposta a uma mensagem de um subagente vai para esse subagente.
- Se o terminal estiver fechado, o bot executa o turno na pasta da conversa e responde no tópico.
- Um texto do Telegram nunca aprova um comando perigoso do terminal.

| Configuração em `platforms.telegram` | Resultado |
|---|---|
| `autostart: false` | O terminal não inicia o bot |
| `report_turns: true` | A resposta de cada turno do terminal também vai para o tópico |

O agente lê o tópico dele com a ferramenta `read_topic`.

## Reiniciar o bot sem perder trabalho

```bash
hermes-rs gateway restart --detach
```

Um processo separado espera até que todos os turnos, subagentes, tarefas em segundo plano e tarefas agendadas terminem. A espera não tem limite de tempo, e o bot continua respondendo. Depois, o novo bot inicia com os mesmos argumentos, a mesma pasta e o mesmo ambiente.

O Hermes observa o novo bot por 15 segundos. Se ele não iniciar, o programa anterior é iniciado de novo a partir de `<home>/backup/hermes-gateway-prev`. O log é `<home>/logs/gateway-restart.log`.

Para iniciar outro build, adicione `--binary PATH`.

`gateway restart` sem `--detach` interrompe o trabalho imediatamente e inicia o bot neste terminal. Os subagentes em execução são perdidos.

## O que permanece depois de uma reinicialização

- As conversas e as configurações delas ficam em `<home>/gateway/sessions`.
- Um turno cortado pela reinicialização continua se a última atividade na conversa dele ocorreu há menos de 1 hora.
- O modo `/yolo` fica desativado depois de uma reinicialização.
- `gateway restart` responde às mensagens que chegaram durante a reinicialização. `gateway start` não responde às mensagens que chegaram enquanto o bot estava desligado.

## Se o Telegram limitar as requisições

Quando o Telegram responde com o erro 429, o `send` exibe o tempo de espera, espera e tenta de novo. Ele espera no máximo 3 vezes. Se o Telegram pedir mais de 300 segundos, o comando falha imediatamente.

`hermes-rs -v send …` mostra cada requisição sem o texto e sem o token. Para o bot, defina `RUST_LOG=hermes_gateway=debug`.

Se o terminal iniciou o bot, o log dele é `<home>/logs/gateway-autostart.log`.

---

[Sumário](README.md) · A seguir: [Permissões e riscos](permissions.md)

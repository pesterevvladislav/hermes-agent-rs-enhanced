# Permissões e riscos

O Hermes executa comandos no seu computador. Esta página explica quando ele pergunta antes, o que cada botão permite e quais riscos permanecem.

## Quando o Hermes pergunta

Antes de um comando perigoso, o Hermes mostra o comando e o motivo. No Telegram, a pergunta espera 5 minutos; depois disso, o comando é recusado. `approval.timeout` define esse tempo em segundos. No terminal, a pergunta não tem limite de tempo.

Os subagentes, as tarefas agendadas, `chat -q` e a API não podem perguntar. Nesses casos, um comando perigoso só é executado se uma regra “Always Allow” o cobrir.

> **Isto não é uma sandbox.** O Hermes compara o comando com uma lista de padrões. Um comando que nenhum padrão reconhece é executado sem pergunta. Para isolar o agente, execute-o em um contêiner ou com um usuário separado.

## O que cada opção permite

| Opção | O que permite | Por quanto tempo |
|---|---|---|
| Allow Session | Exatamente este comando | No Telegram, até `/new`; no terminal, até você fechar o programa |
| Always Allow | Todos os comandos com o mesmo início nesta pasta | Permanentemente, também depois de uma reinicialização |
| `/yolo` | Todos os comandos, sem pergunta, exceto os proibidos | No Telegram, até `/new` ou uma reinicialização; no terminal, até você fechar o programa |

## Como funciona o Always Allow

A regra é a pasta mais o início do comando. O cartão mostra o que o Hermes vai memorizar, por exemplo `Always Allow: rm in /home/user/work/x`.

| Seu comando | O Hermes memoriza |
|---|---|
| `git push origin main` | `git push` |
| `docker logs web` | `docker logs` |
| `rm -rf /tmp/build` | `rm` |

- A regra vale apenas nessa pasta, não nas subpastas dela.
- O Hermes compara palavras inteiras: `rm` permite `rm x`, mas não `rmdir x`.
- Se uma linha tem vários comandos, cada um deles precisa de uma regra.
- Uma linha com um redirecionamento (`>`) ou uma substituição (`$(…)`) sempre gera uma pergunta.
- Um script de `execute_code` não pode receber uma regra permanente.
- Os subagentes, as tarefas agendadas, `chat -q` e a API usam as mesmas regras.

## Revogar uma regra

As regras ficam em `<home>/approval_allow.yaml`. Exclua a linha da regra.

`approval.allow_permanent: false` remove o botão “Always Allow”. As regras do arquivo continuam válidas.

## Proibir um comando

Adicione um padrão a `approval.deny` no `config.yaml`. `*` substitui qualquer texto, `?` substitui um caractere:

```yaml
approval:
  deny:
    - "git push --force*"
```

Essas regras e as proibições internas do programa prevalecem sobre o “Always Allow” e o `/yolo`.

## Riscos conhecidos

1. **O “Always Allow” em um comando que executa outro (wrapper) é muito amplo.** `bash -c '…'` salva `bash`, `sudo -n …` salva `sudo`, `env A=1 …` salva `env`, `timeout 60 …` salva `timeout 60`. Depois disso, qualquer comando com esse início é executado na pasta sem pergunta. Leia o cartão antes de pressionar o botão.
2. **Sem `admin_users`, qualquer usuário autorizado pode levar o bot para qualquer pasta.** `/cd PATH` muda a pasta de todas as conversas. Defina `admin_users` quando mais de uma pessoa usar o bot.
3. **O log contém senhas.** `<home>/logs/hermes.log` guarda os comandos e a saída deles na íntegra.
4. **As linhas `MEDIA:/path` do Hermes em Python não funcionam.** Uma linha assim continua sendo texto. O agente envia arquivos com `send_message`.

Se a proteção de skills recusar uma skill, o Hermes grava a recusa em `<home>/failed-guards` e oculta os segredos contidos nela. `HERMES_REFUSAL_DIR` define outra pasta.

---

[Sumário](README.md) · A seguir: [Honra e lições](honor.md)

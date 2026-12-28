# Honra e lições

A honra (Honor) é uma pontuação que você dá ao agente. Uma pontuação baixa limita o agente, e cada erro grave vira uma lição escrita. A honra vem desativada por padrão.

## Ativar a honra

Use `/honor on` na conversa ou grave no `config.yaml`:

```yaml
honor:
  enabled: true
  mode: observe
  lessons_dir: ~/lessons
```

| Modo | Resultado |
|---|---|
| `observe` | O Hermes apenas conta os pontos e guarda as lições |
| `enforce` | Uma pontuação baixa também limita o agente. Este é o modo padrão. |

## Ler a pontuação

A pontuação vai de −25 a +25. Uma estrela equivale a 5 pontos. A linha acima do campo de entrada mostra a pontuação:

```text
H +4  │  Honor −6 ★⯪
```

`Honor` é a pontuação desta sessão. Uma nova sessão começa em 0. `H` é a pontuação de longo prazo: a mediana de três medianas, a do projeto, a do agente e a do esforço de raciocínio.

## Como a pontuação muda

Só você concede honra. O agente não pode ganhá-la com as próprias verificações.

| Evento | Pontos |
|---|---|
| Você envia `/honor +N` (N de 1 a 25) | +N |
| Sua verificação `! COMMAND` falhava antes e passa depois de uma edição que não alterou nenhum teste | +2 |
| Você envia `/honor -N` (N de 1 a 25) | −N |
| Uma edição do agente quebrou uma verificação que antes passava | −5 |
| Você proíbe o que o agente fez (“nunca mais faça isso”) | −5 |
| O agente repete a mesma chamada que falhou, sem nenhuma mudança | −1 |

Para anular um `/honor -10` errado, envie `/honor +10`.

## O que uma pontuação baixa faz

Estas etapas funcionam apenas no modo `enforce`:

| Pontuação | Resultado |
|---|---|
| −5 | O agente vê os motivos |
| −10 | O agente precisa escrever as lições |
| −15 | As ferramentas de arquivo ficam bloqueadas até que a lição seja escrita |
| −20 | As ferramentas de arquivo continuam bloqueadas até que você também eleve a pontuação acima de −15 |
| −25 | O turno é interrompido e a meta fica pausada até `/goal resume` |

O terminal continua liberado, então o agente ainda pode procurar a causa. A honra nunca altera as aprovações nem as regras de proteção.

## Lições

Depois de uma penalidade de 3 pontos ou mais, o agente escreve uma lição com as partes `What:`, `Why:` e `Right:`. A linha `Match:` é opcional. O Hermes verifica o arquivo e mostra a lição antes de uma chamada parecida.

| Comando | Resultado |
|---|---|
| `/honor` | Mostra as pontuações e os motivos |
| `/honor on`, `/honor off` | Ativa ou desativa a honra e salva a configuração |
| `/study` | Mostra as lições |
| `/study quiz` | Faz ao agente uma pergunta sobre uma lição |

No Telegram, apenas um administrador pode alterar a honra. Se nenhum administrador estiver definido, qualquer usuário de `allowed_users` pode fazer isso. No Telegram, `on` e `off` só têm efeito depois de uma reinicialização do bot.

## Onde ficam os dados

- Lições: a pasta `honor.lessons_dir`, por padrão `<home>/lessons`.
- Pontuações: `<home>/honor.db`.
- Registros: `honor-project.jsonl`, `honor-agent.jsonl`, `honor-effort.jsonl` e `honor-session.jsonl` em `/var/log/hermes-rs`. Crie essa pasta e dê ao seu usuário permissão de escrita nela. Sem a pasta, as linhas esperam no banco de dados.

O agente é executado com o seu usuário. A honra ajuda contra erros, não contra um programa que se esconde de propósito.

---

[Sumário](README.md) · A seguir: [Comandos](commands.md)

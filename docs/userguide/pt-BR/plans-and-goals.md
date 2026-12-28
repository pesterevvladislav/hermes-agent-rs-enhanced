# Planos e metas

Esta página mostra como aprovar um plano antes que o agente altere arquivos e como deixá-lo trabalhar até concluir a tarefa.

## Fazer um plano primeiro

```text
/plan Adicione uma pesquisa por título da sessão
```

O agente estuda a tarefa e responde com um checklist. O Hermes salva o checklist em `.hermes/plans/<date>_<time>-<task>.md` na pasta de trabalho. Em seguida, você aprova, devolve ou rejeita o plano. Um plano aprovado vira uma meta, e o trabalho começa.

| Comando | Resultado |
|---|---|
| `/plan use PATH` | Carrega um plano existente |
| `/plan show` | Mostra o plano atual |
| `/progress` | Mostra a porcentagem de itens concluídos, o item atual, a última revisão e a meta |
| `/sync` | Compara o plano com o Git e corrige as marcações |
| `/review [PATH]` | Pede a um subagente com contexto limpo que verifique o trabalho |

## Definir uma meta

Com uma meta, o agente continua sem as suas mensagens. Depois de cada turno, um modelo verifica o resultado. O trabalho termina quando a meta é cumprida, quando algo a bloqueia ou quando o limite de turnos é atingido.

| Comando | Resultado |
|---|---|
| `/goal TEXT` | Define uma meta sem um plano |
| `/goal status` | Mostra o estado |
| `/goal pause`, `/goal resume` | Interrompe o trabalho e o retoma |
| `/goal clear` | Remove a meta |
| `/goal add TEXT`, `/goal remove N` | Adiciona ou remove uma condição da meta |
| `/goal subgoals` | Mostra as condições |

`goals.max_turns` define o limite: 20 turnos por padrão, 255 no máximo. Enquanto há subagentes trabalhando em segundo plano, a meta espera e não gasta turnos.

## Revisão automática

Quando um plano parece concluído, a revisão começa sozinha. Ela responde `APPROVE` ou `REQUEST_CHANGES`. O agente recebe os problemas críticos e importantes e os corrige. Depois de três recusas, a meta é pausada. `/goal resume` dá mais três tentativas.

## O que o agente não pode fazer durante um plano

Durante `/plan` e `/sync`, as ferramentas de arquivo ficam bloqueadas. Durante `/plan`, o kernel do Linux (Landlock) também impede os comandos do terminal que criam, alteram, renomeiam ou excluem arquivos. Por isso, builds e `cargo test` não funcionam nesse modo.

O Landlock precisa do Linux 6.2 ou mais recente. Em um kernel mais antigo, e também com um terminal Docker, SSH ou na nuvem, o Hermes recusa esses comandos.

A proteção **não** cobre:

- permissões e datas dos arquivos;
- a rede;
- sockets Unix, por exemplo `docker.sock`;
- ferramentas de servidores MCP;
- subagentes em segundo plano iniciados antes do plano.

Durante `/sync` e `/review`, os comandos do terminal podem gravar arquivos. Apenas a instrução dada ao modelo proíbe isso.

## Parar antes que a cota acabe

Com uma assinatura do Claude ou do Codex, o Hermes monitora a cota de 5 horas e para a tempo, para que nenhuma etapa se perca.

```yaml
limits:
  warn_at: 10
  stop_at: 6
```

| Configuração | Com esta porcentagem restante |
|---|---|
| `warn_at` | Nenhum subagente novo é iniciado |
| `stop_at` | O trabalho para e o estado é salvo |

O valor `0` desativa esse limite. Em `stop_at`, acontece o seguinte:

1. O Hermes interrompe todos os subagentes e grava o estado no arquivo de plano da conversa.
2. O agente termina as anotações nesse arquivo. Ele não pode fazer mais nada.
3. O Hermes mostra o caminho do arquivo no terminal e no Telegram.
4. A meta fica pausada até você retomá-la. A restrição termina quando a cota é renovada.

O arquivo de plano é o último arquivo `.md` que a conversa alterou em `docs/tasks` ou `docs/plans`. Se não houver nenhum, o Hermes usa `<home>/plans/<chat>.md`.

---

[Sumário](README.md) · A seguir: [Subagentes](subagents.md)

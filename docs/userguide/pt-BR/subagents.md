# Subagentes

Um subagente é um agente separado que faz uma parte do trabalho. Esta página mostra como iniciar, acompanhar e corrigir subagentes.

## Iniciar um subagente

Peça com palavras simples, por exemplo: “Verifique os três módulos em paralelo com subagentes.” O agente usa a ferramenta `delegate_task`. Ele pode iniciar uma tarefa ou várias ao mesmo tempo.

Para iniciar você mesmo uma tarefa em segundo plano, use `/background TEXT`.

Cada subagente pode ter seu próprio papel, modelo e perfil. Com um perfil, ele recebe o `SOUL.md` desse perfil. Ele nunca recebe o `SOUL.md` do agente principal. Um subagente não pode iniciar outros subagentes.

## Trabalhar em segundo plano

No modo de segundo plano, o agente principal não espera. Quando um subagente termina, a conversa inicia um novo turno com o resultado dele. Se a conversa estiver ocupada, o resultado espera.

As tarefas agendadas, a API e `chat -q` não têm um turno posterior. Nesses casos, a chamada espera pelo resultado.

## Acompanhar os subagentes

Ctrl+T abre a lista. Enter abre a janela de um subagente com a tarefa, o raciocínio, as chamadas de ferramentas e as respostas dele.

| Tecla na janela | Resultado |
|---|---|
| Setas, PageUp, PageDown, roda do mouse | Rolar |
| Tab | Próximo subagente |
| `e` | Corrigir a tarefa |
| `x` | Interromper o subagente |

`/agents` mostra a lista com ordenação, filtros, histórico e uma linha do tempo. As listas mostram apenas os subagentes da conversa aberta. Se você sair da conversa, os subagentes dela continuam, e você os vê de novo quando voltar.

## Corrigir ou interromper

| Comando | Resultado |
|---|---|
| `/steer ID TEXT` | Envia uma correção a um subagente |
| `/stop ID` | Interrompe um subagente |
| `/stop` | Interrompe o turno atual e todos os subagentes em segundo plano |

Ctrl+C interrompe apenas o turno atual. Os subagentes em segundo plano continuam.

## Definir limites

Por padrão, não há limites. Você pode defini-los no `config.yaml`:

| Configuração | Limite |
|---|---|
| `delegation.max_iterations` | Número de etapas |
| `delegation.child_timeout_seconds` | Tempo sem atividade |

## Permissões de um subagente

Um subagente não pode perguntar a você sobre um comando perigoso. Um comando desse tipo só é executado se uma regra “Always Allow” o cobrir. Consulte [Permissões e riscos](permissions.md).

## Onde ficam os resultados

O Hermes guarda as etapas em `<home>/subagents/<id>.jsonl`. Apenas o dono pode ler esse arquivo. Depois de uma reinicialização do programa, o agente pode ler um relatório concluído com a ferramenta `subagents`.

---

[Sumário](README.md) · A seguir: [Bot do Telegram](telegram.md)

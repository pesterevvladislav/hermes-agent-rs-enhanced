# Sessões e histórico

Esta página mostra como continuar uma conversa antiga, salvá-la em um arquivo, desfazer alterações e manter rápida uma conversa longa.

## Continuar uma conversa

O Hermes salva a conversa depois de cada etapa. Se um turno falhar ou você o interromper, as etapas concluídas permanecem.

| Comando | Resultado |
|---|---|
| `hermes-rs -c` | Abre a conversa mais recente |
| `hermes-rs --resume ID` | Abre uma conversa pelo id ou pelo início do id |
| `/resume`, `/sessions` | Mostra as conversas salvas |
| `/resume ID` | Abre uma delas |

O agente também pode pesquisar o texto de conversas antigas com a ferramenta `session_search`.

## Gerenciar a conversa atual

| Comando | Resultado |
|---|---|
| `/new` | Inicia uma nova conversa |
| `/reset` | Limpa a conversa atual |
| `/retry` | Envia a última mensagem de novo |
| `/title [NAME]` | Mostra ou altera o título |
| `/history` | Mostra as mensagens |
| `/copy [N]` | Copia uma resposta |
| `/save`, `/load` | Salva a conversa ou carrega uma conversa salva |

`/load` restaura uma meta ativa em estado de pausa.

## Desfazer mensagens e alterações em arquivos

| Comando | Resultado |
|---|---|
| `/undo` | Remove a última troca de mensagens |
| `/redo` | Traz essa troca de volta |
| `/rewind` | Volta a uma mensagem que você escolhe |
| `/rollback [N]` | Restaura os arquivos que os últimos turnos alteraram |
| `/diff [staged\|all] [--stat] [PATH]` | Mostra as alterações no Git |

`/rollback` conhece apenas as alterações das ferramentas `write_file` e `patch`. Ele não consegue desfazer o que um comando do terminal fez.

## Exportar uma conversa

`/export [PATH]` grava a conversa em Markdown: texto, raciocínio, chamadas de ferramentas e resultados. O arquivo padrão é `<home>/exports/<session_id>.md`.

Leia o arquivo antes de compartilhá-lo. Ele pode conter senhas e dados privados.

## Manter rápida uma conversa longa

`/context` mostra o quanto a janela de contexto está cheia. O Hermes compacta a conversa quando uma requisição atinge 100.000 tokens ou metade da janela do modelo, o que for menor. Um segundo modelo escreve um resumo das mensagens antigas. Se isso falhar, o histórico não muda.

| Configuração no `config.yaml` | Resultado |
|---|---|
| `session.compression_threshold_tokens: 60000` | Compacta mais cedo |
| `session.compression_threshold_tokens: 0` | Usa apenas o limite de metade da janela |
| `session.compression_enabled: false` | Desativa a compactação automática |

`/compress` compacta a conversa imediatamente.

Você também pode usar o proxy billion-context. Se o `config.yaml` contiver o endereço `http://127.0.0.1:8787/bili/`, o proxy fará a compactação. O script de inicialização inicia o `bili` quando ele não está em execução. O proxy continua em execução depois que você fecha o Hermes.

## Dar instruções permanentes ao agente

O Hermes lê as regras do projeto em `AGENTS.md`, `AGENTS.override.md`, `CLAUDE.md` e `.cursorrules`. `/init` cria ou atualiza o `AGENTS.md`.

`/memory` mostra o que o agente lembra entre as conversas. `hermes-rs memory setup` conecta um serviço externo de memória.

## Onde ficam os arquivos

| Arquivo | Conteúdo |
|---|---|
| `<home>/sessions/<session_id>.json` | A conversa |
| `<home>/exports/` | Conversas exportadas |
| `<home>/images/` | Imagens anexadas |
| `<home>/logs/hermes.log` | O log |

**O log guarda tudo na íntegra**: mensagens, respostas, comandos e a saída deles. Uma senha em um comando fica visível ali. Apenas o dono do arquivo pode lê-lo. Nunca anexe o log inteiro a uma issue pública.

`logging.max_size_mb` define o tamanho do arquivo de log (padrão: 5), `logging.backup_count` define o número de cópias antigas (padrão: 3).

---

[Sumário](README.md) · A seguir: [Planos e metas](plans-and-goals.md)

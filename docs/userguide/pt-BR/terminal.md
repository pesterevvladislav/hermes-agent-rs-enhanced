# Terminal

Esta página mostra como trabalhar na conversa do terminal: digitar uma mensagem, anexar arquivos, ler a tela e corrigir o agente enquanto ele trabalha.

## Encontrar um arquivo com @

Digite `@` e uma parte do caminho. O Hermes pesquisa toda a árvore de pastas em segundo plano e mostra os resultados imediatamente.

A pesquisa ignora os arquivos do `.gitignore`. Defina `display.respect_gitignore: false` para vê-los também. Para encontrar um arquivo oculto, comece com um ponto, por exemplo `@.gitignore`.

## Anexar uma imagem

| Ação | Resultado |
|---|---|
| Ctrl+V ou `/paste` | Anexa a imagem da área de transferência |
| `/image PATH` | Anexa um arquivo de imagem |
| Soltar uma imagem na janela | Anexa essa imagem |

O Hermes aceita PNG, JPEG, GIF e WebP. Ele reduz as imagens grandes e guarda uma cópia em `<home>/images`.

A imagem aparece no campo de entrada como `[Image #1]`. Um único Backspace remove a marca inteira, e a imagem não é enviada. Um texto longo colado funciona da mesma forma.

Se o modelo não consegue ver imagens, o Hermes usa a ferramenta `vision_analyze`. Sem essa ferramenta, sua mensagem permanece no campo de entrada, e o Hermes informa o motivo.

## Acompanhar o trabalho

O raciocínio, o texto e as chamadas de ferramentas aparecem na ordem em que acontecem. Cada chamada de ferramenta ocupa uma linha:

```text
💻 $ cargo test  12.4s
```

Uma chamada que falhou começa com um `✗` vermelho e termina com o motivo, por exemplo `[exit 1]`. A resposta final fica abaixo do cabeçalho `☤ Hermes`.

| Para fazer isto | Use |
|---|---|
| Abrir a saída da última chamada | Enter com o campo de entrada vazio durante o trabalho |
| Ocultar ou mostrar o raciocínio | `/reasoning` |
| Ocultar o raciocínio desde o início | `display.show_reasoning: false` |
| Ocultar ou mostrar as linhas de ferramentas | `/verbose` |
| Trocar os emojis por pontos | `display.tool_icons: false` |
| Usar o modo de tela cheia | `hermes-rs --fullscreen` |

## Ler a linha de status

A linha abaixo do campo de entrada mostra o modelo, o tamanho do contexto e estes sinais:

| Sinal | Significado |
|---|---|
| `◎` | Parte do prompt que veio do cache |
| `●` ou `○ cold` | O cache de prompt está ativo (com os minutos restantes) ou já expirou |
| `◷` | Tempo médio das requisições |
| `↑` | Velocidade |
| `⏲` | Duração do último turno |
| `✓` | Tempo desde a última resposta |

A linha também mostra a idade da conversa, a pasta e o branch do Git. Uma janela estreita mostra menos itens.

## Escrever enquanto o agente trabalha

Uma mensagem que você envia durante o trabalho entra em uma fila.

| Tecla | Resultado |
|---|---|
| Enter | Coloca a mensagem no fim da fila. O turno atual continua. |
| ↑ com o campo de entrada vazio | Abre uma mensagem da fila para edição. Enter a devolve ao início da fila. |
| Ctrl+X, depois Ctrl+S | Envia a fila agora. Se houver uma mensagem normal à espera, o turno atual é interrompido. |
| Ctrl+Enter | Faz o mesmo em um terminal com o protocolo de teclado do kitty |
| Ctrl+X em uma mensagem da fila | Exclui a mensagem. Ctrl+S logo em seguida envia primeiro o texto excluído. |
| Esc depois de Ctrl+X | Cancela a espera pela segunda tecla |

O Hermes junta as mensagens normais em uma só requisição, até a primeira linha com `/command` ou `!`. Os comandos são executados um por um.

O cabeçalho da fila mostra quais teclas funcionam no seu terminal. Se Ctrl+Enter funcionar como Enter, use Ctrl+X e depois Ctrl+S. No WezTerm, defina `enable_kitty_keyboard = true` em `wezterm.lua`.

Para corrigir o agente sem interrompê-lo, digite `/steer TEXT`. O agente lê o texto depois da próxima chamada de ferramenta.

## Interromper o trabalho

| Comando | O que é interrompido |
|---|---|
| Ctrl+C | O turno atual. Os subagentes em segundo plano continuam. |
| `/stop` | O turno atual e todos os subagentes em segundo plano |

O Hermes encerra a requisição ao modelo e pede que o comando em execução pare. Depois de 2 segundos, ele encerra o comando à força. A parte pronta da resposta permanece na conversa.

## Reiniciar o programa

`/restart` inicia o Hermes de novo no mesmo terminal e abre a mesma conversa. Use-o depois de um novo build. O modelo, a meta, a fila e os subagentes em segundo plano continuam.

- Durante um turno, `/restart` primeiro interrompe o turno. O agente recebe um aviso para verificar a chamada que foi cortada.
- Um comando em segundo plano da ferramenta `terminal` continua em execução. Um processo cuja saída é lida pelo Hermes é encerrado, e o agente recebe um aviso sobre isso.
- As linhas da fila que começam com `/` ou `!` são apenas mostradas, não executadas.
- Se o arquivo do programa não existir, o Hermes recusa a reinicialização e nada é interrompido.

---

[Sumário](README.md) · A seguir: [Sessões e histórico](sessions.md)

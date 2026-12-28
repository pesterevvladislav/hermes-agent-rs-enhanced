# Guia do usuário do Hermes Agent

O Hermes é um agente de IA escrito em Rust. Ele lê e altera arquivos, executa comandos, pesquisa na web e usa o navegador. Você passa uma tarefa para ele no terminal, no Telegram ou por uma API HTTP.

É a sua primeira vez aqui? Leia [Instalação](installation.md) e depois [Modelos e login](models.md). Com essas duas páginas, você já pode iniciar a primeira conversa.

## Sumário

### Primeiros passos

| Página | O que você aprende |
|---|---|
| [Instalação](installation.md) | Compilar o programa, usá-lo ao lado do Hermes em Python, usar perfis |
| [Modelos e login](models.md) | Entrar com uma assinatura ou uma chave, trocar de modelo, usar o Ollama |

### Trabalho diário

| Página | O que você aprende |
|---|---|
| [Terminal](terminal.md) | Digitar, encontrar arquivos com `@`, anexar imagens, usar a fila de mensagens |
| [Sessões e histórico](sessions.md) | Continuar uma conversa, exportá-la, desfazer alterações, compactar o contexto |
| [Planos e metas](plans-and-goals.md) | Aprovar um plano antes do trabalho, deixar o agente trabalhar até cumprir a meta |
| [Subagentes](subagents.md) | Passar partes de uma tarefa a outros agentes e acompanhá-los ao vivo |

### Telegram

| Página | O que você aprende |
|---|---|
| [Bot do Telegram](telegram.md) | Criar o bot, escolher quem pode usá-lo, trabalhar em tópicos |
| [Telegram: scripts e reinicializações](telegram-operations.md) | Enviar mensagens por um script, vincular um tópico a um terminal, reiniciar o bot |

### Segurança e controle

| Página | O que você aprende |
|---|---|
| [Permissões e riscos](permissions.md) | Quais comandos precisam da sua aprovação e o que o “Always Allow” permite |
| [Honra e lições](honor.md) | Dar pontos ao agente e fazê-lo aprender com os erros |

### Referência

| Página | O que você aprende |
|---|---|
| [Comandos](commands.md) | Todos os comandos do programa e da conversa |
| [Integrações](integrations.md) | API HTTP, MCP, editores, hooks, terminais Docker e SSH |
| [Desenvolvimento](development.md) | Estrutura do código-fonte, aplicativos cliente, testes |

## Termos usados neste guia

| Termo | Significado |
|---|---|
| `hermes-rs` | O comando que inicia o programa. A [página de instalação](installation.md) mostra como criá-lo. |
| `<home>` | A pasta com as suas configurações, por padrão `~/.hermes-rs` |
| Turno | Uma mensagem sua e todo o trabalho do agente até a resposta |
| Sessão | Uma conversa e o histórico dela |
| Gateway | O processo que conecta o agente ao Telegram e a outros aplicativos de mensagens |

## Outros idiomas

[English](../en/README.md) · [Русский](../ru/README.md) · [日本語](../ja/README.md) · [简体中文](../zh-CN/README.md) · [繁體中文](../zh-TW/README.md) · [Français](../fr/README.md) · [Deutsch](../de/README.md) · [Srpski](../rs/README.md) · [Italiano](../it/README.md) · [Español](../es/README.md) · [Türkçe](../tr/README.md) · [Português](../pt-BR/README.md) · [العربية](../ar/README.md) · [한국어](../ko/README.md)

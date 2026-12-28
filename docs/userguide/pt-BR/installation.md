# Instalação

Esta página mostra como compilar o Hermes, iniciar a primeira conversa e manter as configurações separadas do Hermes em Python.

## Instalar com um único comando

O instalador não precisa de direitos de administrador. Ele adiciona o comando `hermes-rs` para o usuário atual e guarda as configurações em `~/.hermes-rs`.

**Linux**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**macOS**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.ps1 | iex
```

Abra um novo terminal. Depois, conecte um modelo e inicie o agente:

```bash
hermes-rs setup
hermes-rs
```

As duas seções seguintes só são necessárias se você compilar o programa a partir do código-fonte.

## Compilar e iniciar

Você precisa do Git, do Rust e do Cargo. Execute estes comandos na raiz do repositório:

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

O `setup` pede um modelo e uma chave. A chave não aparece na tela enquanto você digita.

Na conversa, escolha um modelo e passe uma tarefa:

```text
/model
Encontre o ponto de entrada da CLI e explique como uma requisição chega ao modelo.
```

Para executar uma única tarefa a partir de um script, use `chat -q`:

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## Criar o comando hermes-rs

As outras páginas usam o nome curto `hermes-rs`. Adicione `~/.local/bin` ao seu `PATH` e crie o link uma única vez:

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

O script inicia o build mais recente dos dois: `target/debug/hermes` ou `target/release/hermes`. Depois de alterar o código-fonte, compile de novo. `HERMES_USE_CARGO=1 hermes-rs` sempre inicia pelo Cargo.

## Usar ao lado do Hermes em Python

Os dois programas não compartilham configurações:

| Programa | Pasta de configurações |
|---|---|
| `hermes` em Python | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

Cada pasta tem seu próprio `config.yaml` e seu próprio `.env`. A variável `HERMES_HOME` seleciona outra pasta. Neste guia, `<home>` é a pasta em uso.

Se você iniciar o binário diretamente, sem o script, ele usará `~/.hermes`. Defina `HERMES_HOME` para manter as configurações separadas.

## Usar perfis

Um perfil é um conjunto separado de configurações em `<home>/profiles/<name>`. Selecione-o com `-p`:

```bash
hermes-rs -p work
```

O script de inicialização também reconhece dois nomes de link. Eles selecionam os perfis `master-codex` e `master-opencode`:

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

Se você copiar um perfil do Hermes em Python, confira o login, os hooks e as regras de aprovação. Um perfil do OpenCode Console pode usar a Responses API e `key_cmd`, um comando que exibe o token de acesso. Nesse caso, as regras do workspace do Console valem para cada chamada de ferramenta e podem bloqueá-la.

## Compilar uma versão de release

```bash
cargo build --release -p hermes-cli
```

O arquivo é `target/release/hermes`. Você pode copiá-lo para outro computador com o mesmo sistema e o mesmo tipo de processador.

## Executar no Docker

O `Dockerfile` deste repositório compila o programa e guarda todos os dados em `/data`. Monte um volume permanente nesse caminho. O contêiner é executado com o usuário `hermes`, não como root.

## Instalar um build da Lumio Research

Este projeto se baseia no port da Lumio Research. Os builds deles são mais antigos ou têm recursos diferentes dos deste repositório.

O instalador identifica seu sistema e seu processador:

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

O Cargo pode compilar o mesmo projeto a partir do Git:

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

Também há [arquivos prontos](https://github.com/Lumio-Research/hermes-agent-rs/releases) e a imagem Docker `ghcr.io/lumio-research/hermes-agent-rs`. Essa imagem guarda os dados em `/root/.hermes`.

---

[Sumário](README.md) · A seguir: [Modelos e login](models.md)

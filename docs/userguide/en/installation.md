# Installation

This page shows how to build Hermes, start the first chat and keep the settings apart from Python Hermes.

## Install with one command

The installer needs no administrator rights. It adds the command `hermes-rs` for the current user and keeps the settings in `~/.hermes-rs`.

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

Open a new terminal. Then connect a model and start the agent:

```bash
hermes-rs setup
hermes-rs
```

You need the next two sections only if you build the program from the source code.

## Build and start

You need Git, Rust and Cargo. Run these commands in the root of the repository:

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

`setup` asks for a model and a key. It hides the key while you type.

In the chat, choose a model and give a task:

```text
/model
Find the entry point of the CLI and explain how a request reaches the model.
```

For one task from a script, use `chat -q`:

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## Create the hermes-rs command

The other pages use the short name `hermes-rs`. Add `~/.local/bin` to your `PATH`, then create the link once:

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

The script starts the newer of the two builds, `target/debug/hermes` or `target/release/hermes`. After you change the source code, build again. `HERMES_USE_CARGO=1 hermes-rs` always starts through Cargo.

## Use it next to Python Hermes

The two programs do not share settings:

| Program | Settings folder |
|---|---|
| Python `hermes` | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

Each folder has its own `config.yaml` and `.env`. The variable `HERMES_HOME` selects another folder. In this guide `<home>` is the folder that is in use.

If you start the binary directly, without the script, it uses `~/.hermes`. Set `HERMES_HOME` to keep the settings apart.

## Use profiles

A profile is a separate set of settings in `<home>/profiles/<name>`. Select it with `-p`:

```bash
hermes-rs -p work
```

The launcher also knows two link names. They select the profiles `master-codex` and `master-opencode`:

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

If you copy a profile from Python Hermes, check the sign-in, the hooks and the approval rules. An OpenCode Console profile can use the Responses API and `key_cmd`, a command that prints the access token. The rules of the Console workspace then apply to each tool call and can block it.

## Build a release version

```bash
cargo build --release -p hermes-cli
```

The file is `target/release/hermes`. You can copy it to another computer with the same system and processor type.

## Run in Docker

The `Dockerfile` of this repository builds the program and keeps all data in `/data`. Mount a permanent volume there. The container runs as the user `hermes`, not as root.

## Install a Lumio Research build

This project is based on the port of Lumio Research. Their builds are older or have other features than this repository.

The installer finds your system and processor:

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

Cargo can build the same project from Git:

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

There are also [ready files](https://github.com/Lumio-Research/hermes-agent-rs/releases) and the Docker image `ghcr.io/lumio-research/hermes-agent-rs`. That image keeps its data in `/root/.hermes`.

---

[Contents](README.md) · Next: [Models and sign-in](models.md)

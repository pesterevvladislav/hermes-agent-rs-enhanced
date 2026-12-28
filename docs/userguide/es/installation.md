# Instalación

Esta página explica cómo compilar Hermes, empezar el primer chat y mantener la configuración separada de la de Python Hermes.

## Instalar con un solo comando

El instalador no necesita permisos de administrador. Añade el comando `hermes-rs` para el usuario actual y guarda la configuración en `~/.hermes-rs`.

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

Abre una terminal nueva. Luego conecta un modelo e inicia el agente:

```bash
hermes-rs setup
hermes-rs
```

Las dos secciones siguientes solo hacen falta si compilas el programa desde el código fuente.

## Compilar e iniciar

Necesitas Git, Rust y Cargo. Ejecuta estos comandos en la raíz del repositorio:

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

`setup` te pide un modelo y una clave. La clave no se ve mientras la escribes.

En el chat, elige un modelo y da una tarea:

```text
/model
Busca el punto de entrada de la CLI y explica cómo llega una solicitud al modelo.
```

Para lanzar una sola tarea desde un script, usa `chat -q`:

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## Crear el comando hermes-rs

Las demás páginas usan el nombre corto `hermes-rs`. Añade `~/.local/bin` a tu `PATH` y crea el enlace una sola vez:

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

El script inicia la más reciente de las dos compilaciones, `target/debug/hermes` o `target/release/hermes`. Si cambias el código fuente, vuelve a compilar. `HERMES_USE_CARGO=1 hermes-rs` siempre inicia el programa a través de Cargo.

## Usarlo junto a Python Hermes

Los dos programas no comparten la configuración:

| Programa | Carpeta de configuración |
|---|---|
| Python `hermes` | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

Cada carpeta tiene su propio `config.yaml` y su propio `.env`. La variable `HERMES_HOME` selecciona otra carpeta. En esta guía, `<home>` es la carpeta que está en uso.

Si inicias el binario directamente, sin el script, usa `~/.hermes`. Define `HERMES_HOME` para mantener separada la configuración.

## Usar perfiles

Un perfil es una configuración independiente en `<home>/profiles/<name>`. Selecciónalo con `-p`:

```bash
hermes-rs -p work
```

El script de inicio también reconoce dos nombres de enlace. Seleccionan los perfiles `master-codex` y `master-opencode`:

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

Si copias un perfil de Python Hermes, revisa el inicio de sesión, los hooks y las reglas de aprobación. Un perfil de OpenCode Console puede usar la Responses API y `key_cmd`, un comando que imprime el token de acceso. En ese caso, las reglas del espacio de trabajo de la Console se aplican a cada llamada a una herramienta y pueden bloquearla.

## Compilar una versión release

```bash
cargo build --release -p hermes-cli
```

El archivo es `target/release/hermes`. Puedes copiarlo a otro equipo con el mismo sistema y el mismo tipo de procesador.

## Ejecutar en Docker

El `Dockerfile` de este repositorio compila el programa y guarda todos los datos en `/data`. Monta ahí un volumen permanente. El contenedor se ejecuta con el usuario `hermes`, no como root.

## Instalar una compilación de Lumio Research

Este proyecto se basa en la adaptación de Lumio Research. Sus compilaciones son más antiguas o tienen funciones distintas de las de este repositorio.

El instalador detecta tu sistema y tu procesador:

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

Cargo puede compilar el mismo proyecto desde Git:

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

También hay [archivos listos para usar](https://github.com/Lumio-Research/hermes-agent-rs/releases) y la imagen de Docker `ghcr.io/lumio-research/hermes-agent-rs`. Esa imagen guarda sus datos en `/root/.hermes`.

---

[Contenido](README.md) · Siguiente: [Modelos e inicio de sesión](models.md)

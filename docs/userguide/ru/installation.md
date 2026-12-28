# Установка

Здесь описано, как собрать Hermes, открыть первый чат и не смешать настройки с Python Hermes.

## Установите одной командой

Установщику не нужны права администратора. Он добавляет команду `hermes-rs` для текущего пользователя и хранит настройки в `~/.hermes-rs`.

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

Откройте новый терминал. Затем подключите модель и запустите агента:

```bash
hermes-rs setup
hermes-rs
```

Следующие два раздела нужны, только если вы собираете программу из исходного кода.

## Соберите и запустите

Нужны Git, Rust и Cargo. Выполните команды в корне репозитория:

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

`setup` спросит модель и ключ. Ключ при вводе не виден.

В чате выберите модель и дайте задачу:

```text
/model
Найди точку входа CLI и объясни, как запрос доходит до модели.
```

Для одного запроса из скрипта есть `chat -q`:

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## Создайте команду hermes-rs

На других страницах программа запускается коротким именем `hermes-rs`. Добавьте `~/.local/bin` в `PATH` и один раз создайте ссылку:

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

Скрипт запускает более новую из двух сборок: `target/debug/hermes` или `target/release/hermes`. После правки кода соберите программу заново. `HERMES_USE_CARGO=1 hermes-rs` всегда запускает её через Cargo.

## Работайте рядом с Python Hermes

У двух программ разные настройки:

| Программа | Папка настроек |
|---|---|
| Python `hermes` | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

В каждой папке лежат свои `config.yaml` и `.env`. Другую папку задаёт переменная `HERMES_HOME`. В этом руководстве `<home>` — папка, с которой программа работает сейчас.

Если запустить сам бинарный файл, без скрипта, он возьмёт `~/.hermes`. Чтобы не смешать настройки, задайте `HERMES_HOME`.

## Заведите профили

Профиль — отдельный набор настроек в `<home>/profiles/<name>`. Его выбирает `-p`:

```bash
hermes-rs -p work
```

Скрипт запуска знает ещё два имени ссылок. Они выбирают профили `master-codex` и `master-opencode`:

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

Если профиль скопирован из Python Hermes, проверьте вход, хуки и правила подтверждений. Профиль OpenCode Console может использовать Responses API и `key_cmd` — команду, которая выводит токен доступа. Тогда правила рабочего пространства Console действуют на каждый вызов инструмента и могут его запретить.

## Соберите релизную версию

```bash
cargo build --release -p hermes-cli
```

Готовый файл — `target/release/hermes`. Его можно скопировать на другой компьютер с такой же системой и таким же типом процессора.

## Запустите в Docker

`Dockerfile` из этого репозитория собирает программу и хранит все данные в `/data`. Подключите туда постоянный том. Контейнер работает от пользователя `hermes`, а не от root.

## Поставьте сборку Lumio Research

Проект основан на порте Lumio Research. Их сборки старше этого репозитория или отличаются набором функций.

Установщик сам определит систему и процессор:

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

Тот же проект можно собрать из Git через Cargo:

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

Есть и [готовые файлы](https://github.com/Lumio-Research/hermes-agent-rs/releases), и образ Docker `ghcr.io/lumio-research/hermes-agent-rs`. Этот образ хранит данные в `/root/.hermes`.

---

[Оглавление](README.md) · Дальше: [Модели и вход](models.md)

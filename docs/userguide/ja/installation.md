# インストール

このページでは、Hermesをビルドして最初のチャットを始める方法と、Python Hermesと設定を分ける方法を説明します。

## コマンド1つでインストール

インストーラーに管理者権限は必要ありません。現在のユーザー用に `hermes-rs` コマンドを追加し、設定を `~/.hermes-rs` に保存します。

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

新しいターミナルを開きます。次に、モデルを接続してエージェントを起動します。

```bash
hermes-rs setup
hermes-rs
```

次の2つのセクションは、ソースコードからビルドする場合にだけ必要です。

## ビルドと起動

Git、Rust、Cargoが必要です。リポジトリのルートで次のコマンドを実行します。

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

`setup`はモデルとキーを尋ねます。入力中のキーは画面に表示されません。

チャットでモデルを選び、タスクを渡します。

```text
/model
CLIのエントリーポイントを見つけて、リクエストがモデルに届くまでの流れを説明して。
```

スクリプトからタスクを1つだけ実行するには、`chat -q`を使います。

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## hermes-rsコマンドの作成

ほかのページでは、短い名前の`hermes-rs`を使います。`~/.local/bin`を`PATH`に追加してから、リンクを一度だけ作成します。

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

このスクリプトは、2つのビルド`target/debug/hermes`と`target/release/hermes`のうち、新しいほうを起動します。ソースコードを変更したら、もう一度ビルドしてください。`HERMES_USE_CARGO=1 hermes-rs`は、常にCargo経由で起動します。

## Python Hermesとの併用

2つのプログラムは設定を共有しません。

| プログラム | 設定フォルダー |
|---|---|
| Python版の`hermes` | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

各フォルダーには、専用の`config.yaml`と`.env`があります。別のフォルダーを使うには、変数`HERMES_HOME`で指定します。このガイドの`<home>`は、使用中のフォルダーを表します。

スクリプトを使わずにバイナリを直接起動すると、`~/.hermes`が使われます。設定を分けるには、`HERMES_HOME`を設定してください。

## プロファイルの使用

プロファイルは、`<home>/profiles/<name>`にある独立した設定一式です。`-p`で選択します。

```bash
hermes-rs -p work
```

起動スクリプトは、次の2つのリンク名も認識します。それぞれ、プロファイル`master-codex`と`master-opencode`が選択されます。

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

Python Hermesからプロファイルをコピーした場合は、サインイン、フック、承認ルールを確認してください。OpenCode Consoleのプロファイルでは、Responses APIと、アクセストークンを出力するコマンド`key_cmd`を使えます。その場合、Consoleのワークスペースのルールがすべてのツール呼び出しに適用され、呼び出しがブロックされることもあります。

## リリース版のビルド

```bash
cargo build --release -p hermes-cli
```

生成されるファイルは`target/release/hermes`です。システムとプロセッサの種類が同じであれば、別のコンピューターにコピーできます。

## Dockerでの実行

このリポジトリの`Dockerfile`は、プログラムをビルドし、すべてのデータを`/data`に保存します。ここに永続ボリュームをマウントしてください。コンテナはrootではなく、ユーザー`hermes`で動作します。

## Lumio Research版のインストール

このプロジェクトは、Lumio Researchの移植版をもとにしています。同社のビルドは、このリポジトリより古いか、機能が異なります。

インストーラーは、システムとプロセッサを自動で判別します。

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

同じプロジェクトを、CargoでGitからビルドすることもできます。

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

[ビルド済みファイル](https://github.com/Lumio-Research/hermes-agent-rs/releases)と、Dockerイメージ`ghcr.io/lumio-research/hermes-agent-rs`もあります。このイメージは、データを`/root/.hermes`に保存します。

---

[目次](README.md) · 次：[モデルとサインイン](models.md)

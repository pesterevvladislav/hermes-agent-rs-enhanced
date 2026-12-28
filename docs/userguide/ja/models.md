# モデルとサインイン

このページでは、モデルに接続する方法を説明します。サブスクリプション、APIキー、自分のコンピューターで動くモデルのいずれかを使えます。

## サブスクリプションでのサインイン

```bash
hermes-rs auth login anthropic
hermes-rs auth login openai-codex
hermes-rs auth status
```

Anthropicの場合は、ブラウザでサインインページが開きます。Codexの場合はコードが表示されるので、CodexのWebサイトで入力します。Hermesは独自のサインイン情報を保持し、トークンを更新します。

`auth status`は、サインイン情報の取得元と有効期限を表示します。`auth logout`でサインアウトします。

## APIキーの使用

キーを`<home>/.env`に書き込みます。

```bash
ANTHROPIC_API_KEY=your-key
```

`hermes-rs auth import openrouter`は、OpenRouterのキーをインポートします。

同じ設定が複数の場所にある場合は、次の順に優先されます。

1. プロセスの環境変数
2. `.env`ファイル
3. `config.yaml`

ある値が別の値を上書きすると、ログに記録されます。

## モデルの選択

| コマンド | 結果 |
|---|---|
| `/model` | 使用できるモデルの表示 |
| `/model gpt-4o` | モデルの確認と切り替え |
| `hermes-rs model` | 同じ一覧をチャットの外で表示 |
| `hermes-rs -m MODEL` | このモデルでチャットを開始 |

一覧は、Anthropic、Codex、OpenAIからその都度取得されます。ラベルは支払い方法を示します。`[Claude plan]`と`[Codex plan]`はサブスクリプション、`[Paid $in/$out]`はキーです。価格は100万トークンあたりの米ドルです。

## 使用量と利用枠の確認

`/usage`は、トークン数、セッションの費用、直前のリクエストのうちキャッシュから読み込まれた割合を表示します。Anthropic、Codex、OpenRouterでは、アカウントの使用量も表示します。

ClaudeまたはCodexのサブスクリプションでは、ステータス行に残りの利用枠が表示されます。

```text
5時間 ▰▰▰▰▰▰▰▱▱▱ 残り70%、2時間35分後にリセット │ 週 ▰▰▱▱▱▱▱▱▱▱ 残り25%、8時間35分後にリセット
```

残りが50%、25%、5%を下回ると、色が変わります。記号`~`は、古い数値であることを示します。ダッシュは、プロバイダーからデータが届かなかったことを示します。ウィンドウの幅が狭い場合は、パーセントだけが表示されます。

Hermesは、利用枠が尽きる前に作業を止めることもできます。[計画と目標](plans-and-goals.md#利用枠が尽きる前の停止)を参照してください。

## Ollamaによるローカルモデルの使用

[Ollama](https://ollama.com)を起動し、インストール済みのモデルを選びます：`/model ollama:qwen:latest`。キーは不要です。

この選択を保存するには、`config.yaml`に書き込みます。

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

| 設定 | Hermesが参照する場所（この順） |
|---|---|
| アドレス | `llm_providers.ollama.base_url`、`OLLAMA_HOST`、`http://127.0.0.1:11434` |
| コンテキストサイズ | `llm_providers.ollama.num_ctx`、モデルの`num_ctx`、モデルのウィンドウ（最大65,536トークン） |

コンテキストを大きくすると、必要なメモリも増えます。

## リクエストが失敗した場合

ストリームの切断、一時的なサーバーエラー、レート制限が起きると、Hermesはリクエストを再送します。モデルが思考だけを返した場合は、回答を最後まで書くようモデルに求めます。ログ`<home>/logs/hermes.log`には、各エラーのモデルとリクエストIDが記録されます。

---

[目次](README.md) · 次：[ターミナル](terminal.md)

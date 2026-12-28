# 權限與風險

Hermes 會在你的電腦上執行指令。本頁說明它何時會先詢問你、每個按鈕允許什麼，以及仍然存在哪些風險。

## Hermes 何時會詢問

執行危險指令之前，Hermes 會顯示指令和原因。在 Telegram 中，詢問會等待 5 分鐘，之後指令就會遭到拒絕。`approval.timeout` 以秒為單位設定這段時間。在終端機中，詢問沒有時間限制。

子代理、排程工作、`chat -q` 和 API 無法詢問你。在這些情況下，只有「Always Allow」規則涵蓋的危險指令才會執行。

> **這不是沙箱。** Hermes 會把指令與一份比對樣式清單對照。不符合任何樣式的指令會直接執行，不會詢問。如果要隔離代理，請在容器中執行它，或用獨立的使用者帳號執行它。

## 每個選項允許什麼

| 選項 | 允許的內容 | 有效期間 |
|---|---|---|
| Allow Session | 只有這個完全相同的指令 | 在 Telegram 中直到 `/new`，在終端機中直到你關閉程式 |
| Always Allow | 在這個資料夾中，所有開頭相同的指令 | 永久，重新啟動後也有效 |
| `/yolo` | 所有指令，不再詢問，但遭到禁止的指令除外 | 在 Telegram 中直到 `/new` 或重新啟動，在終端機中直到你關閉程式 |

## Always Allow 的運作方式

規則由資料夾加上指令的開頭組成。卡片會顯示 Hermes 將記住的內容，例如 `Always Allow: rm in /home/user/work/x`。

| 你的指令 | Hermes 記住的內容 |
|---|---|
| `git push origin main` | `git push` |
| `docker logs web` | `docker logs` |
| `rm -rf /tmp/build` | `rm` |

- 規則只在這個資料夾中有效，在子資料夾中無效。
- Hermes 會比對完整的單字：`rm` 允許 `rm x`，但不允許 `rmdir x`。
- 如果一行有多個指令，每個指令都需要規則。
- 含有重新導向（`>`）或替換（`$(…)`）的指令行一律會詢問。
- `execute_code` 的腳本無法取得永久規則。
- 子代理、排程工作、`chat -q` 和 API 使用相同的規則。

## 撤銷規則

規則存放在 `<home>/approval_allow.yaml`。刪除該規則所在的那一行即可。

`approval.allow_permanent: false` 會移除「Always Allow」按鈕。檔案中的規則仍然有效。

## 禁止指令

在 `config.yaml` 的 `approval.deny` 中加入比對樣式。`*` 代表任意文字，`?` 代表一個字元：

```yaml
approval:
  deny:
    - "git push --force*"
```

這些規則和內建的禁令優先於「Always Allow」和 `/yolo`。

## 已知風險

1. **對包裝指令（wrapper）使用「Always Allow」，允許的範圍非常大。** `bash -c '…'` 會存成 `bash`，`sudo -n …` 會存成 `sudo`，`env A=1 …` 會存成 `env`，`timeout 60 …` 會存成 `timeout 60`。之後，在這個資料夾中，所有以此開頭的指令都會直接執行，不會詢問。按下按鈕之前，請先讀過卡片。
2. **沒有設定 `admin_users` 時，機器人的每個獲准使用者都能把它移到任何資料夾。** `/cd PATH` 會變更所有對話的資料夾。如果有多人使用機器人，請設定 `admin_users`。
3. **記錄檔中有密碼。** `<home>/logs/hermes.log` 會原封不動地保存指令和指令的輸出。
4. **Python 版 Hermes 的 `MEDIA:/path` 行沒有作用。** 這樣的行只會是文字。代理用 `send_message` 傳送檔案。

如果技能防護機制拒絕某個技能，Hermes 會把拒絕記錄寫入 `<home>/failed-guards`，並隱藏其中的機密資料。`HERMES_REFUSAL_DIR` 可以指定其他資料夾。

---

[目錄](README.md) · 下一頁：[榮譽值與教訓](honor.md)

# Telegram: 스크립트와 재시작

이 페이지는 봇을 운영하는 사람을 위한 것입니다. 스크립트로 메시지를 보내고, 토픽을 터미널 대화와 연결하고, 작업을 잃지 않고 봇을 재시작하는 방법을 설명합니다.

## 스크립트로 메시지 보내기

```bash
hermes-rs send --to telegram:CHAT_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID:THREAD_ID "Build finished"
hermes-rs send --to telegram:CHAT_ID --new-topic "Build" "Build started"
```

`--new-topic`은 개인 채팅에 토픽을 만들고 그 주소를 출력합니다. 성공 메시지를 숨기는 `-q`를 써도 주소는 출력됩니다. 이 기능을 쓰려면 봇에 Threaded Mode가 켜져 있어야 합니다. 이 명령은 stdin에서도 텍스트를 읽습니다.

에이전트에게는 이 명령이 필요 없습니다. 에이전트는 도구 `send_message`로 메시지를 보냅니다.

텍스트는 Markdown입니다. `platforms.telegram.parse_markdown: false`로 설정하면 일반 텍스트로 보냅니다. 이 설정은 봇의 답변에도 적용됩니다.

## 토큰을 찾는 위치

Hermes는 다음 순서로 토큰을 찾습니다.

1. 환경 변수 `TELEGRAM_BOT_TOKEN`
2. `<home>/.env`의 `TELEGRAM_BOT_TOKEN`
3. `config.yaml`의 `platforms.telegram.token`

`platforms.telegram.base_url: http://HOST:PORT`로 설정하면 요청을 직접 운영하는 Bot API 서버로 보냅니다.

## Telegram에서 터미널 대화 이어 가기

터미널 대화가 토픽에 메시지를 쓰면 그 토픽이 해당 대화의 토픽이 됩니다.

- 토픽에 보낸 메시지는 열려 있는 터미널에 입력으로 들어가고 현재 턴을 중단합니다.
- 서브에이전트의 메시지에 답장하면 그 서브에이전트에게 전달됩니다.
- 터미널이 닫혀 있으면 봇이 대화의 폴더에서 턴을 실행하고 토픽에 답합니다.
- Telegram에서 보낸 텍스트는 터미널의 위험한 명령을 절대 승인하지 않습니다.

| `platforms.telegram`의 설정 | 결과 |
|---|---|
| `autostart: false` | 터미널이 봇을 시작하지 않음 |
| `report_turns: true` | 터미널의 턴마다 답변을 토픽에도 전송 |

에이전트는 도구 `read_topic`으로 자신의 토픽을 읽습니다.

## 작업을 잃지 않고 봇 재시작하기

```bash
hermes-rs gateway restart --detach
```

별도의 프로세스가 모든 턴, 서브에이전트, 백그라운드 작업, 예약 작업이 끝날 때까지 기다립니다. 대기에는 시간제한이 없으며, 그동안 봇은 계속 답합니다. 그런 다음 같은 인수, 폴더, 환경으로 새 봇이 시작됩니다.

Hermes는 15초 동안 새 봇을 지켜봅니다. 새 봇이 시작되지 않으면 `<home>/backup/hermes-gateway-prev`에서 이전 프로그램이 다시 시작됩니다. 로그는 `<home>/logs/gateway-restart.log`입니다.

다른 빌드를 시작하려면 `--binary PATH`를 추가하세요.

`--detach` 없이 `gateway restart`를 실행하면 작업을 즉시 중지하고 이 터미널에서 봇을 시작합니다. 실행 중이던 서브에이전트는 사라집니다.

## 재시작 후에도 남는 것

- 대화와 그 설정은 `<home>/gateway/sessions`에 남습니다.
- 재시작으로 끊긴 턴은 해당 대화의 마지막 활동 후 1시간이 지나지 않았으면 이어서 진행됩니다.
- `/yolo` 모드는 재시작 후 꺼집니다.
- `gateway restart`는 재시작하는 동안 온 메시지에 답합니다. `gateway start`는 봇이 꺼져 있는 동안 온 메시지에 답하지 않습니다.

## Telegram이 요청을 제한할 때

Telegram이 오류 429로 응답하면 `send`는 대기 시간을 출력하고, 기다린 뒤 다시 시도합니다. 최대 3번까지 기다립니다. Telegram이 300초보다 긴 대기를 요구하면 명령은 즉시 실패합니다.

`hermes-rs -v send …`는 텍스트와 토큰을 빼고 각 요청을 보여 줍니다. 봇에는 `RUST_LOG=hermes_gateway=debug`를 설정하세요.

터미널이 봇을 시작했다면 봇의 로그는 `<home>/logs/gateway-autostart.log`입니다.

---

[목차](README.md) · 다음: [권한과 위험](permissions.md)

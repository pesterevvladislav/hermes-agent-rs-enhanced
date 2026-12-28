# Telegram 봇

이 페이지에서는 내 봇을 연결하고, 사용할 수 있는 사람을 지정하고, 휴대전화로 작업을 맡기는 방법을 설명합니다.

## 봇 설정하기

1. [@BotFather](https://t.me/BotFather)에서 봇을 만들고 토큰을 복사하세요.
2. 토큰을 저장하세요: `hermes-rs auth login telegram`.
3. 숫자로 된 Telegram ID를 `<home>/config.yaml`에 추가하세요.

```yaml
platforms:
  telegram:
    enabled: true
    allowed_users: ["YOUR_TELEGRAM_ID"]
    admin_users: ["YOUR_TELEGRAM_ID"]
    home_channel: "YOUR_TELEGRAM_ID"
```

4. 봇을 시작하세요.

```bash
hermes-rs gateway start
```

봇을 다른 모델로 실행하려면 `hermes-rs gateway -m MODEL start`를 사용하세요.

`home_channel`은 사용자 본인의 채팅입니다. Telegram으로 메시지를 보내 달라고 하면 에이전트가 이 채팅에 씁니다. 환경 변수 `TELEGRAM_HOME_CHANNEL`도 같은 역할을 합니다.

## 봇을 사용할 수 있는 사람 지정하기

봇은 `allowed_users`와 `admin_users`에 있는 사용자에게만 답합니다. 이 규칙은 개인 채팅, 그룹, 승인 버튼에 모두 적용됩니다. 다른 사람의 메시지는 버리고 그 이유를 로그에 기록합니다.

**두 명 이상이 봇을 사용한다면 `admin_users`를 설정하세요.** 이 설정이 없으면 허용된 사용자 누구나 모든 채팅의 작업 폴더를 바꿀 수 있습니다.

`platforms.telegram.unauthorized_dm_behavior: pair`를 설정하면 모르는 사람에게 접근 권한을 요청하는 방법을 안내합니다. 봇은 관리자에게 알리지 않습니다. 관리자는 `/approve ID`로 허용하거나 `/deny ID`로 거부합니다. 이 승인은 봇을 재시작할 때까지만 유효합니다. 영구적으로 허용하려면 ID를 `allowed_users`에 추가하세요.

## 토픽에서 작업하기

토픽마다 별도의 대화와 기록이 있습니다. 여러 작업을 나란히 진행할 수 있습니다.

개인 채팅에서 토픽을 켜려면 BotFather의 Mini App을 여세요: My bots → 내 봇 → Bot Settings → Threads Settings → Threaded Mode.

- 토픽 밖에서 일반 메시지를 보내면 새 토픽이 열립니다. 첫 줄이 토픽 이름이 됩니다.
- `/new [NAME]`은 새 세션으로 새 토픽을 엽니다.
- `/reset`과 `/clear`는 같은 토픽에서 세션을 비웁니다.
- 그룹에서는 토픽 하나에 세션이 하나 있고, 모든 참여자가 이 세션을 함께 씁니다. 토픽 밖에서는 사람마다 세션이 따로 있습니다.
- 일반 그룹의 답장 스레드는 토픽이 아닙니다.

## 작업 지켜보기

에이전트가 작업하는 동안 봇은 추론, 도구 호출, 텍스트를 메시지 하나에 표시하고 계속 업데이트합니다. 3분이 지나면 지금 하는 일도 표시합니다. 예: `⏳ Working — 3 min — running terminal`.

최종 답변은 새 메시지로 오므로 휴대전화에 알림이 표시됩니다. 긴 답변은 최대 4096자씩 나누어 옵니다. 링크, 목록, 코드의 서식은 유지됩니다.

`/reasoning`은 이 채팅에서 추론을 숨기거나 표시합니다.

## 에이전트가 작업하는 동안 입력하기

| 보내는 내용 | 결과 |
|---|---|
| 일반 메시지 | 현재 턴을 중지하고 다음 턴 시작. 그때까지 나온 텍스트는 남습니다. |
| `/queue TEXT` | 턴이 끝날 때까지 대기 |
| `/steer TEXT` | 다음 도구 호출이 끝난 뒤 에이전트를 바로잡기 |
| `/btw TEXT` | 대화의 컨텍스트 없이 별도로 질문 |
| `/stop` | 턴과 백그라운드 서브에이전트를 중지하고 대기열 비우기 |
| `/status`, `/usage`, `/help` | 즉시 답변 |

일반 메시지는 백그라운드 서브에이전트를 중지하지 않습니다.

## 채팅에서 쓰는 명령

계획, 목표, `/undo` 등 터미널의 명령은 대부분 Telegram에서도 동작합니다. `/help`는 모든 명령을 보여 줍니다. **명령은 봇이 있는 컴퓨터에서 실행됩니다**. 그래서 일부 명령은 다르게 동작합니다.

| 명령 | Telegram에서의 동작 |
|---|---|
| `/copy [N]` | 답변을 코드 블록으로 전송. 한 번 탭하면 복사됩니다. |
| `/paste`, `/image PATH` | 봇이 있는 컴퓨터에서 이미지 가져오기 |
| `/cd PATH` | 모든 채팅의 폴더 변경. `admin_users`가 있으면 관리자만 할 수 있습니다. |
| `/export NAME` | 파일을 `<home>/exports`에 쓰고 채팅으로 전송. `admin_users`가 있으면 관리자만 할 수 있습니다. |
| `/diff`, `/config` | 출력이 길면 파일로 전송 |
| `/config set` | 거부됨. `/model`, `/personality` 또는 설정 파일을 사용하세요. |
| `/init [NOTES]` | 작업을 대기열에 추가. 에이전트가 `AGENTS.md`를 작성합니다. |

봇에 사진을 보낼 수도 있습니다. 이미지를 볼 수 있는 모델은 사진을 이미지로 받습니다.

## 위험한 명령 승인하기

봇은 명령, 이유, 버튼이 있는 카드를 보여 줍니다. 5분 안에 아무도 응답하지 않으면 명령은 실행되지 않습니다. 각 버튼의 의미는 [권한과 위험](permissions.md)에서 설명합니다.

---

[목차](README.md) · 다음: [Telegram: 스크립트와 재시작](telegram-operations.md)

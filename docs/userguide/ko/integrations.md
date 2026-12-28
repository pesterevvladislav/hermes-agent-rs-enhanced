# 연동

이 페이지에서는 HTTP, MCP, 편집기, 메신저 또는 직접 만든 스크립트로 Hermes를 다른 프로그램과 연결하는 방법을 설명합니다.

## HTTP API 시작하기

```bash
hermes-rs serve                         # API, 게이트웨이, 예약 작업
hermes-rs serve --no-gateway            # API와 예약 작업
hermes-rs serve --no-gateway --no-cron  # API만
```

서버는 `127.0.0.1:3000`에서 연결을 받습니다. `--host`와 `--port`로 주소를 바꿀 수 있습니다. 다른 호스트를 쓰려면 `HERMES_HTTP_API_KEY`에 키가 있어야 하며, 없으면 서버가 시작되지 않습니다. 클라이언트는 이 키를 `Authorization: Bearer KEY` 형식으로 보냅니다.

[웹 패널과 클라이언트 앱](development.md#클라이언트-앱)이 이 API를 사용합니다.

## MCP로 도구 연결하기

`config.yaml`에 서버를 추가하세요.

```yaml
mcp_servers:
  local:
    command: my-mcp-server
  remote:
    url: https://example.com/mcp
```

`/mcp`는 서버와 서버의 도구를 보여 줍니다. `/reload_mcp`는 설정을 다시 읽습니다.

`hermes-rs mcp serve`는 반대로 동작합니다. Hermes의 도구를 다른 프로그램에 제공합니다.

## 편집기 연결하기

`hermes-rs acp start`는 [Agent Client Protocol](https://agentclientprotocol.com)을 지원하는 편집기를 위해 이 프로토콜을 시작합니다.

## 명령을 실행할 위치 선택하기

기본적으로 에이전트의 명령은 사용자의 컴퓨터에서 실행됩니다. 실행 위치를 다른 곳으로 옮길 수 있습니다.

```yaml
terminal:
  backend: docker
  timeout: 120
```

`backend`에는 `local`, `docker`, `ssh`, `daytona`, `modal`, `singularity` 중 하나를 쓸 수 있습니다. `timeout`의 단위는 초입니다.

## 이벤트가 발생할 때 스크립트 실행하기

Hermes는 모델에 요청을 보내기 전, 도구 호출 전후, 세션을 시작할 때, 사용자가 메시지를 보낼 때 지정한 명령을 실행할 수 있습니다.

```yaml
hooks:
  pre_llm_call:
    - command: "/home/user/bin/add-context"
```

`pre_llm_call`은 턴마다 한 번 실행됩니다. 서브에이전트에서도 실행되지만 백그라운드 검토에서는 실행되지 않습니다. 스크립트는 JSON으로 응답합니다.

| 응답 | 결과 |
|---|---|
| `{"context": "TEXT"}` | 메시지에 텍스트 추가 |
| `{"decision": "block", "reason": "TEXT"}` | 턴을 중지하고 이유 표시 |

## 다른 메신저 연결하기

프로그램에는 Telegram, Discord, Slack, WhatsApp, Signal, Matrix, Mattermost, DingTalk, Feishu, WeCom, Weixin, QQ, BlueBubbles, 이메일, SMS, Home Assistant용 어댑터가 있습니다. `hermes-rs gateway setup`이 설정을 도와줍니다. 이 가이드에서는 [Telegram](telegram.md)만 자세히 설명합니다.

## 메모리 서비스 연결하기

`hermes-rs memory setup`은 다음 서비스 중 하나를 연결합니다: Byterover, Hindsight, Holographic, Honcho, Mem0, OpenViking, RetainDB, Supermemory.

---

[목차](README.md) · 다음: [개발](development.md)

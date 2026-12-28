# 모델과 로그인

이 페이지에서는 구독, API 키 또는 내 컴퓨터의 로컬 모델로 Hermes에 모델을 연결하는 방법을 설명합니다.

## 구독으로 로그인하기

```bash
hermes-rs auth login anthropic
hermes-rs auth login openai-codex
hermes-rs auth status
```

Anthropic은 브라우저에서 로그인 페이지를 엽니다. Codex는 웹사이트에 입력할 코드를 보여 줍니다. Hermes는 자체 로그인 정보를 보관하고 토큰을 갱신합니다.

`auth status`는 로그인 정보의 출처와 만료 시점을 보여 줍니다. `auth logout`은 로그아웃합니다.

## API 키 사용하기

키를 `<home>/.env`에 넣으세요.

```bash
ANTHROPIC_API_KEY=your-key
```

`hermes-rs auth import openrouter`는 OpenRouter 키를 가져옵니다.

같은 설정이 여러 곳에 있으면 다음 순서로 적용됩니다.

1. 프로세스의 환경 변수
2. `.env` 파일
3. `config.yaml`

한 값이 다른 값을 대체하면 로그에 표시됩니다.

## 모델 선택하기

| 명령 | 결과 |
|---|---|
| `/model` | 사용할 수 있는 모델 표시 |
| `/model gpt-4o` | 모델을 확인하고 그 모델로 전환 |
| `hermes-rs model` | 대화 밖에서 같은 목록 표시 |
| `hermes-rs -m MODEL` | 이 모델로 대화 시작 |

목록은 Anthropic, Codex, OpenAI에서 실시간으로 가져옵니다. 레이블은 결제 방식을 나타냅니다. 구독이면 `[Claude plan]` 또는 `[Codex plan]`, 키이면 `[Paid $in/$out]`입니다. 가격은 100만 토큰당 미국 달러입니다.

## 사용량과 할당량 확인하기

`/usage`는 토큰 수, 세션 비용, 마지막 요청에서 캐시로 처리된 비율을 보여 줍니다. Anthropic, Codex, OpenRouter를 쓰면 계정 사용량도 보여 줍니다.

Claude 또는 Codex 구독을 쓰면 상태 줄에 남은 할당량이 표시됩니다.

```text
5시간 ▰▰▰▰▰▰▰▱▱▱ 70% 남음, 2시간 35분 후 초기화 │ 주간 ▰▰▱▱▱▱▱▱▱▱ 25% 남음, 8시간 35분 후 초기화
```

색은 50%, 25%, 5% 아래로 내려갈 때 바뀝니다. `~` 기호는 오래된 수치를 뜻합니다. 줄표는 제공자가 데이터를 보내지 않았다는 뜻입니다. 창이 좁으면 퍼센트만 남습니다.

Hermes는 할당량이 다 떨어지기 전에 작업을 중지할 수 있습니다. [계획과 목표](plans-and-goals.md#할당량-소진-전에-중지하기)를 참고하세요.

## Ollama로 로컬 모델 사용하기

[Ollama](https://ollama.com)를 시작하고 설치해 둔 모델을 선택하세요: `/model ollama:qwen:latest`. 키는 필요 없습니다.

선택한 모델을 계속 쓰려면 `config.yaml`에 적으세요.

```yaml
model: ollama:qwen:latest
llm_providers:
  ollama:
    num_ctx: 32768
```

| 설정 | Hermes가 값을 찾는 순서 |
|---|---|
| 주소 | `llm_providers.ollama.base_url`, `OLLAMA_HOST`, `http://127.0.0.1:11434` 순 |
| 컨텍스트 크기 | `llm_providers.ollama.num_ctx`, 모델의 `num_ctx`, 모델의 컨텍스트 창(최대 65,536토큰) 순 |

컨텍스트가 클수록 메모리가 더 필요합니다.

## 요청이 실패할 때

스트림이 끊기거나, 서버에 일시적인 오류가 생기거나, 요청 한도에 걸리면 Hermes가 요청을 다시 보냅니다. 모델이 추론만 반환하면 Hermes는 답변을 마무리하라고 모델에 요청합니다. 로그 `<home>/logs/hermes.log`에는 오류마다 모델과 요청 ID가 기록됩니다.

---

[목차](README.md) · 다음: [터미널](terminal.md)

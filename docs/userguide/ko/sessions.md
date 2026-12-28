# 세션과 기록

이 페이지에서는 이전 대화를 이어 가고, 파일로 저장하고, 변경을 되돌리고, 긴 대화를 빠르게 유지하는 방법을 설명합니다.

## 대화 이어 가기

Hermes는 단계마다 대화를 저장합니다. 턴이 실패하거나 턴을 중지해도 완료된 단계는 남습니다.

| 명령 | 결과 |
|---|---|
| `hermes-rs -c` | 가장 최근 대화 열기 |
| `hermes-rs --resume ID` | ID 또는 ID의 앞부분으로 대화 열기 |
| `/resume`, `/sessions` | 저장된 대화 표시 |
| `/resume ID` | 그중 하나 열기 |

에이전트도 도구 `session_search`로 이전 대화의 텍스트를 검색할 수 있습니다.

## 현재 대화 관리하기

| 명령 | 결과 |
|---|---|
| `/new` | 새 대화 시작 |
| `/reset` | 현재 대화 비우기 |
| `/retry` | 마지막 메시지 다시 보내기 |
| `/title [NAME]` | 제목 표시 또는 변경 |
| `/history` | 메시지 표시 |
| `/copy [N]` | 답변 복사 |
| `/save`, `/load` | 대화 저장 또는 저장된 대화 불러오기 |

`/load`는 진행 중이던 목표를 일시 중지 상태로 복원합니다.

## 메시지와 파일 변경 되돌리기

| 명령 | 결과 |
|---|---|
| `/undo` | 마지막으로 주고받은 메시지 제거 |
| `/redo` | 제거한 메시지 복원 |
| `/rewind` | 선택한 메시지로 돌아가기 |
| `/rollback [N]` | 마지막 턴들이 변경한 파일 복원 |
| `/diff [staged\|all] [--stat] [PATH]` | Git의 변경 사항 표시 |

`/rollback`은 도구 `write_file`과 `patch`의 변경만 알고 있습니다. 터미널 명령이 한 일은 되돌릴 수 없습니다.

## 대화 내보내기

`/export [PATH]`는 대화를 Markdown으로 저장합니다. 텍스트, 추론, 도구 호출과 그 결과가 들어갑니다. 기본 파일은 `<home>/exports/<session_id>.md`입니다.

파일을 공유하기 전에 내용을 읽어 보세요. 비밀번호와 개인 정보가 들어 있을 수 있습니다.

## 긴 대화를 빠르게 유지하기

`/context`는 컨텍스트 창이 얼마나 찼는지 보여 줍니다. 요청이 100,000토큰과 모델 컨텍스트 창의 절반 중 더 작은 값에 도달하면 Hermes가 대화를 압축합니다. 두 번째 모델이 이전 메시지의 요약을 작성합니다. 요약에 실패하면 기록은 바뀌지 않습니다.

| `config.yaml`의 설정 | 결과 |
|---|---|
| `session.compression_threshold_tokens: 60000` | 더 일찍 압축 |
| `session.compression_threshold_tokens: 0` | 컨텍스트 창의 절반이라는 한도만 사용 |
| `session.compression_enabled: false` | 자동 압축 끄기 |

`/compress`는 대화를 즉시 압축합니다.

billion-context 프록시를 사용할 수도 있습니다. `config.yaml`에 주소 `http://127.0.0.1:8787/bili/`가 있으면 프록시가 압축을 맡습니다. `bili`가 실행 중이 아니면 시작 스크립트가 시작합니다. 프록시는 Hermes를 닫은 뒤에도 계속 실행됩니다.

## 에이전트에게 지속적인 지침 주기

Hermes는 `AGENTS.md`, `AGENTS.override.md`, `CLAUDE.md`, `.cursorrules`에서 프로젝트 규칙을 읽습니다. `/init`은 `AGENTS.md`를 만들거나 업데이트합니다.

`/memory`는 에이전트가 대화가 바뀌어도 기억하는 내용을 보여 줍니다. `hermes-rs memory setup`은 외부 메모리 서비스를 연결합니다.

## 파일 위치

| 파일 | 내용 |
|---|---|
| `<home>/sessions/<session_id>.json` | 대화 |
| `<home>/exports/` | 내보낸 대화 |
| `<home>/images/` | 첨부한 이미지 |
| `<home>/logs/hermes.log` | 로그 |

**로그에는 모든 내용이 그대로 남습니다**. 메시지, 답변, 명령과 그 출력이 모두 들어갑니다. 명령에 들어 있는 비밀번호도 그대로 보입니다. 로그 파일은 파일 소유자만 읽을 수 있습니다. 공개 이슈에 로그 전체를 절대 첨부하지 마세요.

`logging.max_size_mb`는 로그 파일의 크기(기본값 5)를, `logging.backup_count`는 보관할 이전 파일의 수(기본값 3)를 정합니다.

---

[목차](README.md) · 다음: [계획과 목표](plans-and-goals.md)

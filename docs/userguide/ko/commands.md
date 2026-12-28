# 명령

이 페이지에는 프로그램의 명령과 대화의 명령이 정리되어 있습니다. `hermes-rs --help`와 `/help`는 사용 중인 버전에 맞는 같은 정보를 보여 줍니다.

## 프로그램의 명령

`hermes-rs` 뒤에 입력하세요.

### 대화와 작업

| 명령 | 용도 |
|---|---|
| 명령 없음 | 대화 열기 |
| `chat -q "TEXT"` | 요청 하나를 실행하고 종료 |
| `send` | Telegram으로 메시지 전송 |
| `cron` | 일정에 따라 작업 실행: `list`, `create`, `delete`, `pause`, `resume`, `run`, `history` |
| `sessions` | 저장된 대화의 목록 표시, 내보내기, 이름 변경, 삭제 |

### 설정

| 명령 | 용도 |
|---|---|
| `setup` | 설정 마법사 시작 |
| `auth` | 로그인과 로그아웃: `login`, `login-key`, `import`, `logout`, `status` |
| `model` | 접근 방식 및 가격과 함께 모델 표시 |
| `config` | 설정 표시, 확인, 변경 |
| `profile` | 프로필 목록 표시, 생성, 전환 |
| `memory` | 메모리 서비스 연결: `setup`, `status`, `off` |

### 도구와 확장

| 명령 | 용도 |
|---|---|
| `tools` | 도구 켜기와 끄기 |
| `skills` | 스킬 찾기, 설치, 검사 |
| `plugins` | 플러그인 설치와 업데이트 |
| `mcp` | MCP 서버 관리 |

### 서버

| 명령 | 용도 |
|---|---|
| `gateway` | 메신저 봇 시작, 중지, 재시작 |
| `serve` | 게이트웨이 및 예약 작업과 함께 HTTP API 시작 |
| `acp` | 편집기 연결 |
| `cloud` | 클라우드에서 에이전트 실행 |

### 유지 관리

| 명령 | 용도 |
|---|---|
| `doctor` | 설정의 문제 찾기 |
| `status` | 상태 표시 |
| `logs` | 로그 표시. `-f`는 로그를 계속 따라가며 표시 |
| `backup`, `import` | 설정 저장과 복원 |
| `update`, `version`, `uninstall` | 업데이트, 버전 표시, 프로그램 제거 |
| `completion` | 사용 중인 셸의 자동 완성 스크립트 출력 |

### 공통 옵션

| 옵션 | 용도 |
|---|---|
| `-c`, `--continue` | 가장 최근 대화 열기 |
| `--resume ID` | ID로 대화 열기 |
| `-m MODEL` | 모델 선택 |
| `-p NAME` | 프로필 선택 |
| `-v` | 더 자세한 정보 표시 |
| `--fullscreen` | 전체 화면 모드 사용 |

## 대화의 명령

`/`를 입력하면 목록이 표시됩니다. Enter를 누르면 선택된 명령이 실행됩니다.

### 대화와 기록

| 명령 | 용도 |
|---|---|
| `/new`, `/clear` | 새 대화 시작. Telegram에서 `/clear`는 `/reset`처럼 현재 대화를 비웁니다. |
| `/reset` | 현재 대화 비우기 |
| `/retry` | 마지막 메시지 다시 보내기 |
| `/undo`, `/redo`, `/rewind` | 메시지를 앞뒤로 이동 |
| `/resume [ID]`, `/sessions` | 저장된 대화 열기 |
| `/save`, `/load`, `/export [PATH]` | 대화 저장, 불러오기, 내보내기 |
| `/title`, `/history`, `/copy [N]` | 제목, 메시지, 답변 복사 |

### 작업 제어

| 명령 | 용도 |
|---|---|
| `/stop [ID]` | 작업 또는 서브에이전트 하나 중지 |
| `/steer [ID] TEXT` | 작업 중에 에이전트 또는 서브에이전트 하나를 바로잡기 |
| `/queue TEXT` | 현재 턴이 끝난 뒤 텍스트 전송 |
| `/background TEXT` | 백그라운드 작업 시작 |
| `/agents` | 서브에이전트 표시 |
| `/restart` | 같은 대화로 프로그램 재시작 |

### 계획, 목표, 명예

| 명령 | 용도 |
|---|---|
| `/plan`, `/sync`, `/review`, `/progress` | [계획](plans-and-goals.md) 다루기 |
| `/goal` | [목표](plans-and-goals.md#목표-설정하기) 다루기 |
| `/honor`, `/score`, `/study` | [점수와 교훈](honor.md) 표시와 변경. `/score`는 `/honor`와 같습니다. |

### 파일과 이미지

| 명령 | 용도 |
|---|---|
| `/cd [PATH]` | 작업 폴더 표시 또는 변경 |
| `/diff` | Git의 변경 사항 표시 |
| `/rollback [N]` | 마지막 턴들의 파일 복원 |
| `/paste`, `/image PATH` | 이미지 첨부 |
| `/init [NOTES]` | `AGENTS.md` 작성 |

### 모델과 컨텍스트

| 명령 | 용도 |
|---|---|
| `/model [NAME]` | 모델 표시 또는 변경 |
| `/reasoning` | 추론 숨기기 또는 표시 |
| `/usage` | 토큰, 비용, 할당량 표시 |
| `/context`, `/compress` | 컨텍스트 표시 또는 압축 |
| `/memory` | 에이전트의 메모리 표시 |
| `/personality` | 성격 표시 또는 변경 |

### 설정과 도구

| 명령 | 용도 |
|---|---|
| `/config` | 설정 표시 또는 변경 |
| `/tools`, `/skills`, `/plugins`, `/mcp` | 연결된 항목 표시 |
| `/reload_mcp` | 설정에서 MCP 서버 다시 읽기 |
| `/verbose` | 도구 줄 숨기기 또는 표시 |
| `/yolo` | 위험한 명령에 대한 확인 질문 끄기 또는 켜기 |
| `/policy` | 정책 관리. `HERMES_POLICY_ADMIN_TOKEN`이 필요합니다. |
| `/status`, `/help`, `/quit` | 상태, 도움말, 종료 |

---

[목차](README.md) · 다음: [연동](integrations.md)

# 개발

이 페이지는 소스 코드를 변경하는 사람을 위한 것입니다. 프로젝트 구조, 클라이언트 앱, 풀 리퀘스트 전에 할 검사를 설명합니다.

## 빌드와 검사

Rust와 Cargo가 필요합니다. 클라이언트 앱에는 Node.js 20 이상, npm, pnpm도 필요합니다.

```bash
cargo build -p hermes-cli
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all --check
```

## 소스 코드 구조

Rust 패키지는 `crates/`에 있습니다. 표에서는 접두사 `hermes-`를 생략했습니다.

| 패키지 | 용도 |
|---|---|
| `cli`, `file-search` | 명령, 터미널 인터페이스, `@` 검색 |
| `agent`, `intelligence` | 에이전트 루프, 제공자, 모델 선택, 컨텍스트, 메모리 |
| `core`, `config` | 공통 타입, 오류, 트레이트, 설정 |
| `tools`, `environments`, `skills` | 도구, 승인, 터미널, 스킬 |
| `gateway`, `server`, `cron` | 메신저, HTTP, WebSocket, 예약 작업 |
| `mcp`, `acp`, `bus`, `transport` | 프로토콜과 메시지 전송 |
| `eval`, `parity-tests`, `telemetry` | 벤치마크, 기준 구현과의 비교, OpenTelemetry와 Prometheus |

주요 트레이트는 `LlmProvider`, `ToolHandler`, `PlatformAdapter`, `TerminalBackend`, `MemoryProvider`, `AgentService`입니다. 도구 호출에는 Hermes, Anthropic, OpenAI, Qwen, Llama, DeepSeek 형식을 쓸 수 있습니다. Hermes가 형식을 스스로 알아낼 수도 있습니다.

메신저 어댑터는 `hermes-gateway`의 Cargo 기능(feature)입니다. 어댑터 하나를 테스트하려면 해당 기능을 켜세요.

```bash
cargo test -p hermes-gateway --features telegram
```

## 클라이언트 앱

각 블록은 저장소의 루트에서 시작합니다. 앱과 SDK는 포트 8787에서 서버를 찾으므로 `hermes-rs serve --port 8787`로 서버를 시작하세요. billion-context 프록시도 같은 포트를 사용합니다. 이 포트에서 둘을 함께 실행하지 마세요.

웹 패널은 React와 Vite를 사용합니다. 개발 서버는 `/api` 요청을 이 포트로 보냅니다.

```bash
cd apps/dashboard
npm install
npm run dev
```

웹 앱과 Linux, macOS, Windows용 Electron 앱은 하나의 프로젝트입니다. [Electron 체크리스트](../../../apps/web-app/electron/TAURI_PARITY.md)도 참고하세요.

```bash
cd apps/web-app
pnpm install
pnpm dev:web       # 웹 앱
pnpm dev:desktop   # Electron 앱
pnpm dist:linux    # Linux용 패키지, dist:mac과 dist:win도 있음
```

모바일 앱은 React Native와 Expo를 사용합니다. 세션과 답변을 실시간으로 보여 줍니다.

```bash
cd apps/mobile-app
pnpm install
pnpm ios       # iOS 시뮬레이터
pnpm android   # Android 에뮬레이터
pnpm start     # Expo Go
```

## 프로토콜 SDK

TypeScript SDK는 편집기나 다른 클라이언트를 연결합니다. 마지막 두 명령을 쓰려면 서버가 실행 중이어야 합니다.

```bash
cd sdk/typescript
pnpm install
pnpm build
pnpm test
HERMES_E2E_BASE=http://127.0.0.1:8787 pnpm test:e2e
HERMES_SCHEMA_BASE=http://127.0.0.1:8787 pnpm sync:protocol
```

## 풀 리퀘스트 전에

1. [행동 강령](../../../CODE_OF_CONDUCT.md)을 읽으세요. 커밋을 작성하는 방법과 커밋에 키와 개인 정보가 들어가지 않게 하는 방법이 나와 있습니다.
2. 이 페이지 첫 부분의 명령 네 개를 실행하세요.
3. 변경한 부분에 해당하는 스크립트를 실행하세요.

| `scripts/ci/`의 스크립트 | 검사 대상 |
|---|---|
| `smoke.sh` | 릴리스 빌드 |
| `keypath-e2e.sh` | 주요 시나리오 |
| `protocol-sdk-check.sh` | 프로토콜 SDK |
| `protocol-e2e-local.sh` | 로컬 서버를 사용하는 SDK. 스크립트가 서버를 직접 시작하고 중지합니다. |
| `protocol-matrix-check.sh` | Rust, TypeScript, 모바일 앱의 프로토콜이 같은지 여부 |
| `electron-check.sh` | Electron 앱 |
| `mobile-check.sh` | 모바일 앱 |

웹 패널을 변경한 뒤에는 `apps/dashboard`에서 `npm run build`를 실행하세요. 클라이언트 릴리스 방법은 [CI/CD 문서](../../../CI_CD_RUNBOOK.md)에 나와 있습니다.

## 출처와 라이선스

이 프로젝트는 [Nous Research](https://nousresearch.com)의 [Hermes Agent](https://github.com/NousResearch/hermes-agent)와 Lumio Research의 [Rust 포팅 버전](https://github.com/Lumio-Research/hermes-agent-rs)을 바탕으로 합니다. 기준 버전은 [`v2026.4.13`](https://github.com/NousResearch/hermes-agent/tree/v2026.4.13), 커밋 `1af2e18d408a9dcc2c61d6fc1eef5c6667f8e254`입니다.

라이선스: [Unlicense](../../../LICENSE).

---

[목차](README.md)

# Hermes Agent 사용자 가이드

Hermes는 Rust로 만든 AI 에이전트입니다. 파일을 읽고 수정하며, 명령을 실행하고, 웹을 검색하고, 브라우저를 다룹니다. 작업은 터미널, Telegram 또는 HTTP API로 맡길 수 있습니다.

처음 사용한다면 [설치](installation.md)를 읽은 다음 [모델과 로그인](models.md)을 읽으세요. 이 두 페이지만 읽으면 첫 대화를 시작할 수 있습니다.

## 목차

### 시작하기

| 페이지 | 내용 |
|---|---|
| [설치](installation.md) | 프로그램 빌드, Python Hermes와 함께 사용, 프로필 사용 |
| [모델과 로그인](models.md) | 구독 또는 키로 로그인, 모델 전환, Ollama 사용 |

### 일상 작업

| 페이지 | 내용 |
|---|---|
| [터미널](terminal.md) | 메시지 입력, `@`로 파일 찾기, 이미지 첨부, 메시지 대기열 사용 |
| [세션과 기록](sessions.md) | 대화 이어 가기, 내보내기, 변경 되돌리기, 컨텍스트 압축 |
| [계획과 목표](plans-and-goals.md) | 작업 전에 계획 승인, 목표를 달성할 때까지 에이전트에게 작업 맡기기 |
| [서브에이전트](subagents.md) | 작업의 일부를 다른 에이전트에게 맡기고 실시간으로 지켜보기 |

### Telegram

| 페이지 | 내용 |
|---|---|
| [Telegram 봇](telegram.md) | 봇 만들기, 사용할 수 있는 사람 지정, 토픽에서 작업 |
| [Telegram: 스크립트와 재시작](telegram-operations.md) | 스크립트로 메시지 보내기, 토픽과 터미널 연결, 봇 재시작 |

### 안전과 통제

| 페이지 | 내용 |
|---|---|
| [권한과 위험](permissions.md) | 승인이 필요한 명령과 “Always Allow”가 허용하는 범위 |
| [명예와 교훈](honor.md) | 에이전트에게 명예(Honor) 점수를 주고 실수에서 배우게 하기 |

### 참고 자료

| 페이지 | 내용 |
|---|---|
| [명령](commands.md) | 프로그램과 대화의 모든 명령 |
| [연동](integrations.md) | HTTP API, MCP, 편집기, 훅, Docker 및 SSH 터미널 |
| [개발](development.md) | 소스 코드 구조, 클라이언트 앱, 테스트 |

## 이 가이드에서 쓰는 용어

| 용어 | 뜻 |
|---|---|
| `hermes-rs` | 프로그램을 시작하는 명령. 만드는 방법은 [설치 페이지](installation.md)에 있습니다. |
| `<home>` | 설정이 들어 있는 폴더. 기본값은 `~/.hermes-rs`입니다. |
| 턴 | 사용자의 메시지 하나와, 답변이 나올 때까지 에이전트가 하는 모든 작업 |
| 세션 | 대화 하나와 그 기록 |
| 게이트웨이 | 에이전트를 Telegram과 다른 메신저에 연결하는 프로세스 |

## 다른 언어

[English](../en/README.md) · [Русский](../ru/README.md) · [日本語](../ja/README.md) · [简体中文](../zh-CN/README.md) · [繁體中文](../zh-TW/README.md) · [Français](../fr/README.md) · [Deutsch](../de/README.md) · [Srpski](../rs/README.md) · [Italiano](../it/README.md) · [Español](../es/README.md) · [Türkçe](../tr/README.md) · [Português](../pt-BR/README.md) · [العربية](../ar/README.md) · [한국어](../ko/README.md)

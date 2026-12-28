# 설치

이 페이지에서는 Hermes를 빌드하고, 첫 대화를 시작하고, 설정을 Python Hermes와 분리하는 방법을 설명합니다.

## 명령 하나로 설치

설치 프로그램에는 관리자 권한이 필요하지 않습니다. 현재 사용자용 `hermes-rs` 명령을 추가하고 설정을 `~/.hermes-rs`에 저장합니다.

**Linux**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**macOS**

```bash
curl -fsSL https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.sh | sh
```

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/pesterevvladislav/hermes-agent-rs-enhanced/refs/heads/main/scripts/install.ps1 | iex
```

새 터미널을 여세요. 그런 다음 모델을 연결하고 에이전트를 시작하세요.

```bash
hermes-rs setup
hermes-rs
```

다음 두 절은 소스 코드에서 프로그램을 빌드할 때만 필요합니다.

## 빌드와 시작

Git, Rust, Cargo가 필요합니다. 저장소의 루트에서 다음 명령을 실행하세요.

```bash
cargo build -p hermes-cli
scripts/hermes setup
scripts/hermes
```

`setup`은 모델과 키를 묻습니다. 키를 입력하는 동안에는 화면에 표시하지 않습니다.

대화에서 모델을 선택하고 작업을 맡기세요.

```text
/model
CLI의 진입점을 찾고 요청이 모델까지 전달되는 과정을 설명해 줘.
```

스크립트에서 작업 하나만 실행하려면 `chat -q`를 사용하세요.

```bash
scripts/hermes chat -q "Show which files are changed in Git"
```

## hermes-rs 명령 만들기

다른 페이지에서는 짧은 이름 `hermes-rs`를 사용합니다. `~/.local/bin`을 `PATH`에 추가한 다음 링크를 한 번만 만드세요.

```bash
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs"
hermes-rs
```

이 스크립트는 두 빌드 `target/debug/hermes`와 `target/release/hermes` 중 더 최신인 것을 시작합니다. 소스 코드를 변경한 뒤에는 다시 빌드하세요. `HERMES_USE_CARGO=1 hermes-rs`는 항상 Cargo를 통해 시작합니다.

## Python Hermes와 함께 사용하기

두 프로그램은 설정을 공유하지 않습니다.

| 프로그램 | 설정 폴더 |
|---|---|
| Python `hermes` | `~/.hermes` |
| `hermes-rs` | `~/.hermes-rs` |

각 폴더에는 자체 `config.yaml`과 `.env`가 있습니다. 다른 폴더를 쓰려면 환경 변수 `HERMES_HOME`을 지정하세요. 이 가이드에서 `<home>`은 현재 사용 중인 폴더를 뜻합니다.

스크립트 없이 바이너리를 직접 시작하면 `~/.hermes`를 사용합니다. 설정을 분리하려면 `HERMES_HOME`을 지정하세요.

## 프로필 사용하기

프로필은 `<home>/profiles/<name>`에 있는 별도의 설정 모음입니다. `-p`로 선택합니다.

```bash
hermes-rs -p work
```

실행 스크립트는 두 가지 링크 이름도 인식합니다. 이 이름은 각각 프로필 `master-codex`와 `master-opencode`를 선택합니다.

```bash
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-codex"
ln -s "$PWD/scripts/hermes" "$HOME/.local/bin/hermes-rs-opencode"
```

Python Hermes의 프로필을 복사했다면 로그인, 훅, 승인 규칙을 확인하세요. OpenCode Console 프로필은 Responses API와, 액세스 토큰을 출력하는 명령인 `key_cmd`를 사용할 수 있습니다. 이 경우 Console 워크스페이스의 규칙이 모든 도구 호출에 적용되며, 호출을 차단할 수도 있습니다.

## 릴리스 버전 빌드하기

```bash
cargo build --release -p hermes-cli
```

결과 파일은 `target/release/hermes`입니다. 운영체제와 프로세서 종류가 같은 다른 컴퓨터에 복사해서 쓸 수 있습니다.

## Docker에서 실행하기

이 저장소의 `Dockerfile`은 프로그램을 빌드하고 모든 데이터를 `/data`에 보관합니다. 이 경로에 영구 볼륨을 마운트하세요. 컨테이너는 root가 아니라 `hermes` 사용자로 실행됩니다.

## Lumio Research 빌드 설치하기

이 프로젝트는 Lumio Research의 포팅 버전을 바탕으로 합니다. Lumio Research의 빌드는 이 저장소보다 오래되었거나 기능이 다릅니다.

설치 스크립트가 운영체제와 프로세서를 자동으로 찾습니다.

```bash
curl -fsSL https://raw.githubusercontent.com/Lumio-Research/hermes-agent-rs/main/scripts/install.sh | bash
```

Cargo로 같은 프로젝트를 Git에서 빌드할 수도 있습니다.

```bash
cargo install --git https://github.com/Lumio-Research/hermes-agent-rs hermes-cli --locked
```

[미리 빌드된 파일](https://github.com/Lumio-Research/hermes-agent-rs/releases)과 Docker 이미지 `ghcr.io/lumio-research/hermes-agent-rs`도 있습니다. 이 이미지는 데이터를 `/root/.hermes`에 보관합니다.

---

[목차](README.md) · 다음: [모델과 로그인](models.md)

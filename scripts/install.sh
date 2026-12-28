#!/bin/sh
# Installs the `hermes-rs` command for the current user. It does not need root rights.
#
#   curl -fsSL https://github.com/@REPO@/releases/latest/download/install.sh | sh
#   ... | sh -s -- 0.2.1          a fixed version in place of the latest release
#
# This file holds no repository name. The release build (.github/workflows/release.yml) writes the name
# into the copy that it adds to each release.
#
# Environment:
#   INSTALL_DIR               folder of the command, default ~/.local/bin
#   HERMES_NO_MODIFY_PATH=1   do not add the folder to the start file of the shell
#   HERMES_INSTALL_BASE_URL   address of the releases; scripts/ci/install-check.sh sets a local folder
#
# The body is in main() and the last line calls it: a download that stops in the middle runs nothing.
set -eu

REPO="@REPO@"
MARK="# hermes-rs launcher, made by install.sh"

if [ -t 1 ] && [ -z "${NO_COLOR:-}" ]; then
  BOLD="$(printf '\033[1m')" DIM="$(printf '\033[2m')" OFF="$(printf '\033[0m')"
  GREEN="$(printf '\033[1;32m')" RED="$(printf '\033[1;31m')" CYAN="$(printf '\033[1;36m')"
else
  BOLD="" DIM="" OFF="" GREEN="" RED="" CYAN=""
fi

step() { printf '%s==>%s %s\n' "$CYAN" "$OFF" "$*"; }

die() {
  printf '%s==>%s %s\n' "$RED" "$OFF" "$*" >&2
  exit 1
}

fetch() {
  if command -v curl >/dev/null 2>&1; then
    if [ -t 2 ]; then bar=--progress-bar; else bar=-sS; fi
    curl -fL --retry 2 "$bar" -o "$2" "$1"
  elif command -v wget >/dev/null 2>&1; then
    wget -q -O "$2" "$1"
  else
    die "curl or wget is necessary."
  fi
}

# Sets $rc to the start file of the shell of the user and adds the folder of the command to it one time.
add_to_path() {
  line="export PATH=\"$BIN_DIR:\$PATH\""
  shell="${SHELL:-sh}"
  case "${shell##*/}" in
    zsh) rc="${ZDOTDIR:-$HOME}/.zshrc" ;;
    bash)
      rc="$HOME/.bashrc"
      # The terminal of macOS starts bash as a login shell, which does not read ~/.bashrc.
      if [ "$os" = macos ]; then rc="$HOME/.bash_profile"; fi
      ;;
    fish)
      rc="${XDG_CONFIG_HOME:-$HOME/.config}/fish/conf.d/hermes-rs.fish"
      line="fish_add_path \"$BIN_DIR\""
      ;;
    *) rc="$HOME/.profile" ;;
  esac
  mkdir -p "$(dirname "$rc")"
  grep -qsF "$BIN_DIR" "$rc" || printf '\n# hermes-rs\n%s\n' "$line" >>"$rc"
}

main() {
  VERSION="${1:-latest}"
  BIN_DIR="${INSTALL_DIR:-$HOME/.local/bin}"
  DATA_DIR="${XDG_DATA_HOME:-$HOME/.local/share}/hermes-rs"
  BASE_URL="${HERMES_INSTALL_BASE_URL:-https://github.com/$REPO/releases}"
  LAUNCHER="$BIN_DIR/hermes-rs"

  case "${HERMES_INSTALL_BASE_URL:-$REPO}" in
    @*) die "This copy of the installer has no repository name. Take install.sh from a release of the project." ;;
  esac

  case "$(uname -s)" in
    Linux) os=linux ;;
    Darwin) os=macos ;;
    MINGW* | MSYS* | CYGWIN*)
      die "On Windows, run this in PowerShell: irm https://github.com/$REPO/releases/latest/download/install.ps1 | iex"
      ;;
    *) die "There is no ready program for $(uname -s). Build from source: https://github.com/$REPO#readme" ;;
  esac
  case "$(uname -m)" in
    x86_64 | amd64) arch=x86_64 ;;
    arm64 | aarch64) arch=aarch64 ;;
    *) die "There is no ready program for the processor $(uname -m). Build from source: https://github.com/$REPO#readme" ;;
  esac

  if [ -e "$LAUNCHER" ] || [ -L "$LAUNCHER" ]; then
    grep -qsF "$MARK" "$LAUNCHER" ||
      die "$LAUNCHER exists and this installer did not make it. Remove it, or set INSTALL_DIR to another folder."
  fi

  asset="hermes-$os-$arch.tar.gz"
  if [ "$VERSION" = latest ]; then
    url="$BASE_URL/latest/download/$asset"
  else
    url="$BASE_URL/download/$VERSION/$asset"
  fi

  printf '\n  %sHermes Agent RS%s\n\n' "$BOLD" "$OFF"
  step "System: $os $arch"
  step "Downloading $url"
  TMP_DIR="$(mktemp -d)"
  trap 'rm -rf "$TMP_DIR"' EXIT
  fetch "$url" "$TMP_DIR/$asset" || die "The release '$VERSION' has no program for $os $arch: $url"
  tar -xzf "$TMP_DIR/$asset" -C "$TMP_DIR"

  # A rename inside one folder replaces the program in one step, so a running agent keeps its old file.
  mkdir -p "$BIN_DIR" "$DATA_DIR"
  cp "$TMP_DIR/hermes" "$DATA_DIR/hermes.new"
  chmod 755 "$DATA_DIR/hermes.new"
  mv -f "$DATA_DIR/hermes.new" "$DATA_DIR/hermes"

  # The program alone would use ~/.hermes, the folder of the Python Hermes. The launcher gives it ~/.hermes-rs.
  printf '%s\n' '#!/bin/sh' "$MARK" \
    'export HERMES_HOME="${HERMES_HOME:-$HOME/.hermes-rs}"' \
    "exec \"$DATA_DIR/hermes\" \"\$@\"" >"$LAUNCHER.new"
  chmod 755 "$LAUNCHER.new"
  mv -f "$LAUNCHER.new" "$LAUNCHER"

  version="$("$LAUNCHER" --version)" ||
    die "The program does not start on this system. Report it: https://github.com/$REPO/issues"

  path_step=""
  case ":$PATH:" in
    *":$BIN_DIR:"*) ;;
    *)
      if [ "${HERMES_NO_MODIFY_PATH:-}" = 1 ]; then
        path_step="Add $BIN_DIR to PATH"
      else
        add_to_path
        path_step="Open a new terminal ($rc now adds the command to PATH)"
      fi
      ;;
  esac

  printf '%s==>%s Installed: %s\n\n' "$GREEN" "$OFF" "$version"
  printf '  Command   %s\n' "$LAUNCHER"
  printf '  Settings  %s %s(the Python Hermes keeps ~/.hermes)%s\n\n' "$HOME/.hermes-rs" "$DIM" "$OFF"
  printf '  %sNext steps%s\n' "$BOLD" "$OFF"
  if [ -n "$path_step" ]; then printf '    %s\n' "$path_step"; fi
  printf '    %shermes-rs setup%s   connect a model\n' "$BOLD" "$OFF"
  printf '    %shermes-rs%s         start the agent\n\n' "$BOLD" "$OFF"
}

main "$@"

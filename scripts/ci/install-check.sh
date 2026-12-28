#!/usr/bin/env bash
# Offline check of scripts/install.sh: a fake release in a temporary folder and a temporary home folder.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

fail() {
  echo "[install-check] FAIL: $*" >&2
  exit 1
}

case "$(uname -s)" in Linux) os=linux ;; Darwin) os=macos ;; *) fail "this check runs on Linux and macOS" ;; esac
case "$(uname -m)" in x86_64 | amd64) arch=x86_64 ;; arm64 | aarch64) arch=aarch64 ;; *) fail "unknown processor" ;; esac

# The fake program prints the settings folder and the arguments that it gets.
mkdir -p "$TMP/pkg" "$TMP/rel/latest/download"
printf '#!/bin/sh\necho "fake-hermes home=$HERMES_HOME args=$*"\n' >"$TMP/pkg/hermes"
chmod +x "$TMP/pkg/hermes"
tar -czf "$TMP/rel/latest/download/hermes-$os-$arch.tar.gz" -C "$TMP/pkg" hermes

# The script comes through a pipe, as in the one-line command of the README.
run() {
  local home="$1"
  shift
  env -i HOME="$home" PATH="/usr/bin:/bin" SHELL=/bin/zsh HERMES_INSTALL_BASE_URL="file://$TMP/rel" \
    sh -s -- "$@" <"$ROOT_DIR/scripts/install.sh"
}

HOME1="$TMP/home"
mkdir -p "$HOME1"
run "$HOME1" >/dev/null || fail "the first install stopped"
[ -x "$HOME1/.local/bin/hermes-rs" ] || fail "no hermes-rs command in ~/.local/bin"
[ ! -e "$HOME1/.local/bin/hermes" ] || fail "the installer took the command name of the Python Hermes"
out="$(env -i HOME="$HOME1" "$HOME1/.local/bin/hermes-rs" a b)"
[ "$out" = "fake-hermes home=$HOME1/.hermes-rs args=a b" ] || fail "wrong settings folder or arguments: $out"

run "$HOME1" >/dev/null || fail "the second install stopped"
[ "$(grep -c '\.local/bin' "$HOME1/.zshrc")" = 1 ] || fail "~/.zshrc must hold one PATH line after two installs"

if err="$(run "$HOME1" 9.9.9 2>&1 >/dev/null)"; then fail "a version that does not exist was installed"; fi
case "$err" in *9.9.9*) ;; *) fail "the message does not name the version: $err" ;; esac

# The copy in the repository has no repository name: it stops before a download.
if err="$(env -i HOME="$HOME1" PATH="/usr/bin:/bin" sh -s <"$ROOT_DIR/scripts/install.sh" 2>&1 >/dev/null)"; then
  fail "the copy without a repository name did not stop"
fi
case "$err" in *"no repository name"*) ;; *) fail "the message does not tell where to take the installer: $err" ;; esac

# A hermes-rs command that the installer did not make stays as it is.
HOME2="$TMP/home2"
mkdir -p "$HOME2/.local/bin"
echo "own launcher" >"$TMP/own"
ln -s "$TMP/own" "$HOME2/.local/bin/hermes-rs"
if run "$HOME2" >/dev/null 2>&1; then fail "the installer replaced a hermes-rs command of the user"; fi
[ "$(cat "$TMP/own")" = "own launcher" ] || fail "the installer wrote through the link of the user"

echo "[install-check] ok"

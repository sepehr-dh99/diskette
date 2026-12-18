# Sourced by the other scripts: makes cargo/rustc and Homebrew tools available
# even when this shell didn't load your profile (e.g. a script started from Finder).
if [[ -f "$HOME/.cargo/env" ]]; then
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi
export PATH="$HOME/.cargo/bin:/opt/homebrew/bin:$HOME/.homebrew/bin:/usr/local/bin:$PATH"
if ! command -v cargo >/dev/null 2>&1; then
  # Borrow PATH from the user's login shell, which knows where rustup lives.
  login_path=$("${SHELL:-/bin/zsh}" -lic 'printf "__PATH__%s\n" "$PATH"' 2>/dev/null | grep '^__PATH__' | tail -1 | sed 's/^__PATH__//')
  [[ -n "$login_path" ]] && export PATH="$login_path:$PATH"
fi
if ! command -v cargo >/dev/null 2>&1; then
  # rustup's launchers may be missing while a toolchain is still installed.
  for tc in "$HOME"/.rustup/toolchains/stable-*/bin; do
    [[ -x "$tc/cargo" ]] && export PATH="$tc:$PATH" && break
  done
fi
if ! command -v cargo >/dev/null 2>&1; then
  echo "cargo not found. Install Rust with rustup (https://rustup.rs) and try again." >&2
  echo "PATH was: $PATH" >&2
  exit 127
fi

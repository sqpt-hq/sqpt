#!/bin/sh
# Installs the sqpt command from a GitHub release (macOS and Linux).
#
#   SQPT_VERSION      version to install, such as 0.1.0-alpha.1 (default: the latest release)
#   SQPT_INSTALL_DIR  where to put the command (default: ~/.local/bin)
#   SQPT_BASE_URL     where to download from (used by the tests)
set -eu

fail() {
  echo "error: $1" >&2
  exit 1
}

# The whole script is a function, so that a partial download does nothing
main() {
  case "$(uname -s)" in
    Darwin) os=apple-darwin ;;
    Linux) os=unknown-linux-musl ;;
    *) fail "unsupported system: $(uname -s)" ;;
  esac
  case "$(uname -m)" in
    arm64 | aarch64) arch=aarch64 ;;
    x86_64 | amd64) arch=x86_64 ;;
    *) fail "unsupported processor: $(uname -m)" ;;
  esac
  file="sqpt-$arch-$os.tar.gz"
  dir=${SQPT_INSTALL_DIR:-$HOME/.local/bin}
  releases=https://github.com/sqpt-hq/sqpt/releases
  if [ -n "${SQPT_BASE_URL:-}" ]; then
    url=$SQPT_BASE_URL
  elif [ -n "${SQPT_VERSION:-}" ]; then
    url=$releases/download/v${SQPT_VERSION#v}
  else
    url=$releases/latest/download
  fi

  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  for name in "$file" SHA256SUMS; do
    curl -fsSL -o "$tmp/$name" "$url/$name" || fail "cannot download $url/$name"
  done
  want=$(awk -v f="$file" '$2 == f { print $1 }' "$tmp/SHA256SUMS")
  if command -v sha256sum >/dev/null; then
    got=$(sha256sum "$tmp/$file")
  else
    got=$(shasum -a 256 "$tmp/$file")
  fi
  [ -n "$want" ] && [ "$want" = "${got%% *}" ] || fail "the checksum of $file does not match"

  tar -xzf "$tmp/$file" -C "$tmp" sqpt
  mkdir -p "$dir"
  # Move into place, so that a running sqpt is not overwritten
  cp "$tmp/sqpt" "$dir/.sqpt.new"
  mv -f "$dir/.sqpt.new" "$dir/sqpt"
  echo "installed $("$dir/sqpt" --version) in $dir"
  case ":$PATH:" in
    *":$dir:"*) ;;
    *) echo "note: $dir is not on your PATH" ;;
  esac
}

main

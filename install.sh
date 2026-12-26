#!/usr/bin/env bash
# Install Cartouche into ~/.local (no root needed):
#
#   curl -fsSL https://raw.githubusercontent.com/odclcslkrpb5k/cartouche/main/install.sh | bash
#
# Environment (all optional):
#   CARTOUCHE_VERSION=<hash>  install that release instead of the latest
#   CARTOUCHE_PREFIX=<dir>    install under <dir> instead of ~/.local
#   CARTOUCHE_FROM=<dir>      install files from <dir> instead of downloading (tools/install)
#   CARTOUCHE_ANY_OS=1        skip the Ubuntu 26.04 check
#
# It names each step before it starts it, so the last line printed is the one it is on. A download
# that cannot connect in 10 s, or stands still for 15 s, ends the install with an error.
#
# Everything is inside main(), called on the last line: if the download of this script is
# cut short, bash has nothing complete to run.
{
set -euo pipefail
shopt -s inherit_errexit

main() {
  local repo=odclcslkrpb5k/cartouche
  local prefix=${CARTOUCHE_PREFIX:-$HOME/.local}
  local version=${CARTOUCHE_VERSION:-}

  say() { printf '%s\n' "$*" >&2; }
  die() { say "cartouche install: $*"; exit 1; }

  # The prefix goes verbatim into the .desktop Exec line and a sed replacement: allow only
  # characters that need no quoting in either.
  [[ $prefix == /* && ! $prefix =~ [^A-Za-z0-9/._+-] ]] \
    || die "install location must be an absolute path of [A-Za-z0-9/._+-]: $prefix"
  [[ -z $version || $version =~ ^[0-9a-f]{12}$ ]] \
    || die "CARTOUCHE_VERSION must be a 12-character build hash, got: $version"

  local src
  if [[ -n ${CARTOUCHE_FROM:-} ]]; then
    src=$CARTOUCHE_FROM
  else
    # Release binaries are built on Ubuntu 26.04 (x86_64).
    [[ $(uname -m) == x86_64 ]] || die "release binaries are x86_64 only (this is $(uname -m))"
    if [[ -z ${CARTOUCHE_ANY_OS:-} ]]; then
      local id="" ver=""
      if [[ -r /etc/os-release ]]; then
        # shellcheck source=/dev/null # the system's, not ours to follow
        id=$(. /etc/os-release && printf '%s' "${ID:-}")
        # shellcheck source=/dev/null
        ver=$(. /etc/os-release && printf '%s' "${VERSION_ID:-}")
      fi
      [[ $id == ubuntu && $ver == 26.04 ]] || die "release binaries are built for Ubuntu 26.04;
this is ${id:-unknown} ${ver:-}. They may not start here. To try anyway: CARTOUCHE_ANY_OS=1.
Or build from source: see https://github.com/$repo#building"
    fi
    command -v curl >/dev/null || die "curl is required"
    command -v sha256sum >/dev/null || die "sha256sum is required"

    local base
    if [[ -n $version ]]; then
      base=https://github.com/$repo/releases/download/$version
    else
      base=https://github.com/$repo/releases/latest/download
    fi
    src=$(mktemp -d)
    # Expanded now: `src` is local and gone by the time the EXIT trap runs.
    # shellcheck disable=SC2064 # expanded now on purpose (above)
    trap "rm -rf '$src'" EXIT
    local f n=0
    local files=(cartouche cartouche.desktop.in cartouche.svg LICENSE THIRD-PARTY-NOTICES.md SHA256SUMS)
    say "downloading ${version:-the latest release} from github.com/$repo"
    for f in "${files[@]}"; do
      n=$((n + 1))
      say "downloading $f ($n of ${#files[@]}) ..."
      curl -fsSL --proto '=https' --tlsv1.2 --connect-timeout 10 --speed-limit 1000 --speed-time 15 \
        -o "$src/$f" "$base/$f" \
        || die "download failed: $base/$f
Nothing was changed. If the connection stalled, run the same command again."
    done
    say "checking the downloads against SHA256SUMS ..."
    # Catches corrupted or truncated downloads. (The sums come from the same release, so
    # this is not a defence against a compromised GitHub account.)
    (cd "$src" && sha256sum --quiet --strict -c SHA256SUMS) || die "checksum mismatch"
  fi

  local f
  for f in cartouche cartouche.desktop.in cartouche.svg; do
    [[ -f $src/$f ]] || die "missing $f in $src"
  done
  chmod 755 "$src/cartouche"
  local got
  say "starting the program, for its version and what it opens ..."
  got=$("$src/cartouche" --version) || die "the binary doesn't run here (missing libraries?)"

  # What this build opens, by its own account (HEIC is a build option). A release from before
  # 2026-12-25 has the list in its desktop file, and cannot be asked.
  local types=""
  if grep -q '@MIME_TYPES@' "$src/cartouche.desktop.in"; then
    types=$("$src/cartouche" --mime-types) || die "the binary does not say what it opens"
    [[ $types =~ ^image/[a-z0-9.+-]+(\;image/[a-z0-9.+-]+)*$ ]] || die "not a list of types: $types"
  fi

  local bindir=$prefix/bin appdir=$prefix/share/applications
  local icondir=$prefix/share/icons/hicolor/scalable/apps
  say "copying the files into $prefix ..."
  mkdir -p "$bindir" "$appdir" "$icondir"
  # Copy beside the target, then rename over it: atomic, and running instances keep the old
  # file instead of seeing a half-written one.
  cp "$src/cartouche" "$bindir/.cartouche.new"
  chmod 755 "$bindir/.cartouche.new"
  mv -f "$bindir/.cartouche.new" "$bindir/cartouche"
  sed "s|@BIN@|$bindir/cartouche|g; s|@MIME_TYPES@|$types;|" "$src/cartouche.desktop.in" >"$appdir/.cartouche.desktop.new"
  mv -f "$appdir/.cartouche.desktop.new" "$appdir/cartouche.desktop"
  cp "$src/cartouche.svg" "$icondir/.cartouche.svg.new"
  mv -f "$icondir/.cartouche.svg.new" "$icondir/cartouche.svg"
  if command -v gtk-update-icon-cache >/dev/null && [[ -f $prefix/share/icons/hicolor/index.theme ]]; then
    say "updating the icon cache ..."
    gtk-update-icon-cache -q "$prefix/share/icons/hicolor" 2>/dev/null || true
  fi
  if command -v update-desktop-database >/dev/null; then
    say "updating the list of applications ..."
    update-desktop-database "$appdir" 2>/dev/null || true
  fi

  say "installed $got"
  say "  $bindir/cartouche"
  say "  $appdir/cartouche.desktop"
  say "  $icondir/cartouche.svg"
  # Suggested, never done (plan §8): the choice of default viewer is the user's.
  types=$(sed -n 's/^MimeType=//p' "$appdir/cartouche.desktop" | tr ';' ' ')
  say "To make it the default image viewer:"
  say "  xdg-mime default cartouche.desktop $types"
}

main "$@"
exit
}

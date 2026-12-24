#!/bin/sh
# Installs tapehand on macOS and Linux, or updates it:
#
#   curl -fsSL https://tapehand.sh/install.sh | sh
#
# It does four things, and prints each with its number:
#   1  looks at your system
#   2  downloads one archive from the latest release on GitHub, and compares its SHA-256 with the one published there
#   3  copies tapeh and tapeh-plugin-host to ~/.local/bin, and the README and licences to ~/.local/share/tapeh
#   4  adds ~/.local/bin to your PATH, with one line in your shell's own file, if it isn't there yet
# It never asks for more rights than you have. To undo it, delete what 3 copied, and the line that 4 added.
#
# TAPEH_INSTALL_FROM is another address that has the archives and SHA256SUMS, such as that of one release:
#   https://github.com/captured-ventures/tapehand/releases/download/v<version>
#
# For people who change this: plain POSIX sh, because /bin/sh is dash on Debian, busybox on Alpine and an old bash on macOS.
# What it prints is in brand/install/installer-output.txt, in ASCII and at most 80 columns. install/test.sh tests it.

set -eu

say() { printf '%s\n' "$*"; }

# stop TEXT...: one line each. The last one says what was changed.
stop() {
  say "" >&2
  for text in "$@"; do say "$text" >&2; done
  exit 1
}

have() { command -v "$1" >/dev/null 2>&1; }

# Ubuntu's curl from snap isn't allowed to write where we need it to.
have_curl() {
  case $(command -v curl || :) in
    '' | */snap/*) return 1 ;;
  esac
}

# A path as people write it, with ~ for the home folder
short() {
  case $1 in
    "$HOME"/*) printf '~%s' "${1#"$HOME"}" ;;
    *) printf '%s' "$1" ;;
  esac
}

# fetch ADDRESS FILE
fetch() {
  if have_curl; then
    # an https address may not send us on to one without encryption
    case $1 in https:*) only='--proto =https' ;; *) only= ;; esac
    # shellcheck disable=SC2086  # two words, or none
    curl -fsSL $only --retry 3 --connect-timeout 20 -o "$2" "$1"
  else
    wget -q -O "$2" "$1"
  fi
}

sha256() {
  if have sha256sum; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d ' ' -f 1
}

look_at_system() {
  os=$(uname -s)
  cpu=$(uname -m)
  # a shell that runs under Rosetta is told it is on an Intel processor
  if [ "$os" = Darwin ] && [ "$cpu" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null)" = 1 ]; then cpu=arm64; fi
  case $os-$cpu in
    Darwin-arm64) system="macOS on Apple silicon" target=macos-arm64 ;;
    Darwin-x86_64) system="macOS on an Intel processor" target= ;;
    Linux-x86_64 | Linux-amd64) system="Linux on x86-64" target=linux-x64 ;;
    MINGW* | MSYS* | CYGWIN*)
      say "|1 This is Windows, which has its own script."
      stop "Run this in PowerShell instead:" "  irm https://tapehand.sh/install.ps1 | iex" "" \
        "Stopped. Nothing was downloaded, and nothing on this computer was changed."
      ;;
    *) system="$os on $cpu" target= ;;
  esac
  if [ -z "$target" ]; then
    say "|1 This is $system. There are no programs for it."
    say "|  There are for macOS on Apple silicon, and Windows and Linux on x86-64."
    stop "You can build tapehand from source, but it hasn't been tested on this system." \
      "That takes a current stable Rust (https://rustup.rs) and a few minutes:" \
      "  cargo install --locked --git https://github.com/captured-ventures/tapehand \\" \
      "    tapehand-cli tapehand-plugin-host" "" \
      "Stopped. Nothing was downloaded, and nothing on this computer was changed."
  fi
  say "|1 This is $system. There are programs for it."
}

download() {
  have_curl || have wget || stop "This needs wget, or curl if it isn't from snap." "Stopped. $unchanged"
  have sha256sum || have shasum || stop "This needs sha256sum or shasum, to check the download." "Stopped. $unchanged"

  # The list of checksums also says which version is the latest: the archives have it in their names.
  fetch "$from/SHA256SUMS" "$tmp/SHA256SUMS" || stop "Couldn't download $from/SHA256SUMS" "Stopped. $unchanged"
  archive='' published=''
  while read -r sum name; do
    case $name in tapeh-*-"$target".tar.gz) archive=$name published=$sum ;; esac
  done <"$tmp/SHA256SUMS"
  [ -n "$archive" ] || stop "The latest release has no archive for $system." "Stopped. $unchanged"

  fetch "$from/$archive" "$tmp/archive.tar.gz" || stop "Couldn't download $from/$archive" "Stopped. $unchanged"
  if [ "$(sha256 "$tmp/archive.tar.gz")" != "$published" ]; then
    stop "$archive is damaged:" "its checksum isn't the one that was published. Try again." "Stopped. $unchanged"
  fi
  say "|2 Downloaded $archive. Its checksum is right."
}

copy() {
  folder=$tmp/${archive%.tar.gz}
  if ! tar -xzf "$tmp/archive.tar.gz" -C "$tmp" || ! [ -f "$folder/tapeh" ] || ! [ -f "$folder/tapeh-plugin-host" ]; then
    stop "Couldn't unpack $archive." "Stopped. $unchanged"
  fi
  # First everything under another name, then each into its place. So a full disk leaves the old programs whole, and one that
  # is running keeps its file. macOS also refuses to start a program that was written over.
  if ! mkdir -p "$bin" "$share" ||
    ! cp "$folder/tapeh" "$bin/.tapeh.new" || ! cp "$folder/tapeh-plugin-host" "$bin/.tapeh-plugin-host.new" ||
    ! chmod 755 "$bin/.tapeh.new" "$bin/.tapeh-plugin-host.new" ||
    ! cp "$folder/README.md" "$folder/LICENSE" "$folder/THIRD-PARTY-LICENSES.txt" "$share/"; then
    stop "Couldn't write to $(short "$bin") and $(short "$share")." "Stopped. No program was installed or replaced."
  fi
  if ! mv -f "$bin/.tapeh-plugin-host.new" "$bin/tapeh-plugin-host" || ! mv -f "$bin/.tapeh.new" "$bin/tapeh"; then
    stop "Couldn't put the programs into $(short "$bin")." "Stopped. Run this again: the two programs there may not fit together."
  fi
  say "|3 Copied tapeh and tapeh-plugin-host to $(short "$bin"),"
  say "|  and the README and licences to $(short "$share")."
}

# The file that the user's shell reads when a terminal opens, the line to put there, and when it counts
shell_file() {
  when="in a new terminal"
  # shellcheck disable=SC2016  # the shell that reads the line fills these in
  line='export PATH="$HOME/.local/bin:$PATH"  # added by the tapehand installer'
  shell=${SHELL:-}
  case ${shell##*/} in
    zsh)
      # where its files are may be set in ~/.zshenv, which only zsh reads
      # shellcheck disable=SC2016
      dir=$("$SHELL" -c 'printf "%s\n" "${ZDOTDIR:-$HOME}"' 2>/dev/null </dev/null | tail -n 1)
      [ -d "$dir" ] || dir=${ZDOTDIR:-$HOME}
      file=$dir/.zshrc
      ;;
    bash)
      file=$HOME/.bashrc
      if [ "$os" = Darwin ]; then
        # Terminal on a Mac opens login shells. Bash reads only the first of these, so a new one could hide one that is there.
        file=$HOME/.bash_profile
        for f in "$HOME/.profile" "$HOME/.bash_login" "$HOME/.bash_profile"; do if [ -f "$f" ]; then file=$f; fi; done
      fi
      ;;
    fish)
      file=${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish
      # shellcheck disable=SC2016
      line='set -gx PATH "$HOME/.local/bin" $PATH  # added by the tapehand installer'
      ;;
    sh | dash | ash | ksh | mksh)
      file=$HOME/.profile
      if [ "$os" != Darwin ]; then when="after you log in again"; fi
      ;;
    *) file= ;;
  esac
}

add_to_path() {
  next="Next, go to"
  case :$PATH: in
    *:"$bin":* | *:"$bin"/:*)
      say "|4 $(short "$bin") is on your PATH already."
      first=$(command -v tapeh || :)
      case $first in
        '' | "$bin/tapeh" | "$bin//tapeh") ;;
        *)
          say "|  But another tapeh comes before it, and is the one that starts:"
          say "|  $(short "$first")"
          ;;
      esac
      return
      ;;
  esac
  shell_file
  if [ -z "$file" ]; then
    say "|4 Didn't change your PATH: this script doesn't know your shell's own file."
    say "|  Add this folder to it: $bin"
  elif [ -f "$file" ] && grep -qxF "$line" "$file"; then
    say "|4 $(short "$bin") is in $(short "$file") already."
  elif add_line 2>/dev/null; then
    say "|4 Added $(short "$bin") to your PATH, with one line in $(short "$file")."
  else
    say "|4 Couldn't write to $(short "$file"). Add this line to it:"
    say "|  $line"
  fi
  next="Next, $when, go to"
}

add_line() {
  mkdir -p "$(dirname "$file")" || return
  # a file whose last line has no end would have ours joined to it
  if [ -s "$file" ] && [ -n "$(tail -c 1 "$file")" ]; then printf '\n' >>"$file" || return; fi
  printf '%s\n' "$line" >>"$file"
}

main() {
  say "Installing tapehand"
  say ""
  [ -d "${HOME:-}" ] || stop "HOME doesn't name a folder, so there is no place to install to." "Stopped. Nothing on this computer was changed."
  from=${TAPEH_INSTALL_FROM:-https://github.com/captured-ventures/tapehand/releases/latest/download}
  from=${from%/}
  bin=$HOME/.local/bin
  share=$HOME/.local/share/tapeh
  unchanged="Nothing was installed, and nothing on this computer was changed."
  # With sudo it would be root's folder, or on a Mac the user's own with files in it that only root can change.
  if [ "$(id -u)" = 0 ] && [ "${SUDO_USER:-root}" != root ]; then
    stop "Run this without sudo: it installs tapehand for one user, and now that is root." "Stopped. $unchanged"
  fi

  look_at_system
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/tapeh.XXXXXX") || stop "Couldn't make a temporary folder." "Stopped. $unchanged"
  trap 'rm -rf "$tmp" "$bin/.tapeh.new" "$bin/.tapeh-plugin-host.new"' EXIT
  trap 'exit 129' HUP
  trap 'exit 130' INT
  trap 'exit 143' TERM
  download
  copy
  add_to_path

  say ""
  say "$next the folder with your recordings and connect"
  say "Claude Code:"
  say "  claude mcp add tapeh -- tapeh mcp show.tapeh.json --auto-mode"
  say "Or start a project yourself:"
  say "  tapeh init show.tapeh.json"
}

# On the last line, so that a download that breaks off runs nothing.
main

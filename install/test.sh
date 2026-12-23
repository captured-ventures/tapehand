#!/bin/sh
# Tests install.sh with made-up archives, in folders of its own:   sh install/test.sh
# Nothing outside them is read or changed. The real archives are tried in .github/workflows/release.yml.
#
# It runs the script in every shell there is here that some system has as /bin/sh. The system it sees is made up too, by a
# uname that says what the test wants (a function: busybox prefers its own programs to those on the PATH). What it prints is
# compared with brand/install/installer-output.txt. If zsh and fish are here, they read the line that was added for them.

set -u
here=$(cd "$(dirname "$0")" && pwd)
script=$here/install.sh
texts=$here/../brand/install/installer-output.txt
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
failed=0
tools=$PATH

fail() { failed=$((failed + 1)) && printf 'FAILED (%s) %s\n' "$sh" "$*"; }
# same WHAT EXPECTED GOT
same() {
  if [ "$2" != "$3" ]; then fail "$1" && printf -- '--- expected\n%s\n--- got\n%s\n---\n' "$2" "$3"; fi
}
has() { case $3 in *"$2"*) ;; *) fail "$1: no \"$2\" in" && printf '%s\n' "$3" ;; esac; }
sum() { if command -v sha256sum >/dev/null; then sha256sum "$@"; else shasum -a 256 "$@"; fi; }
# One of the texts in installer-output.txt, by its number
text() { awk -v n="$1" '/^== /{on = ($2 == n "."); next} on' "$texts" | awk 'NF{for (; blank > 0 && seen; blank--) print ""; blank = 0; seen = 1; print; next} {blank++}'; }

# A release: release FOLDER VERSION
release() {
  mkdir -p "$1"
  for target in macos-arm64 linux-x64; do
    d=tapeh-$2-$target
    mkdir "$work/$d"
    printf '#!/bin/sh\necho "tapeh %s"\n' "$2" >"$work/$d/tapeh"
    cp "$work/$d/tapeh" "$work/$d/tapeh-plugin-host"
    chmod 755 "$work/$d/tapeh" "$work/$d/tapeh-plugin-host"
    for f in README.md LICENSE THIRD-PARTY-LICENSES.txt; do echo "$f of $2" >"$work/$d/$f"; done
    (cd "$work" && tar -czf "$1/$d.tar.gz" "$d" && rm -r "$d")
  done
  echo "a zip" >"$1/tapeh-$2-windows-x64.zip"
  (cd "$1" && sum -- *.tar.gz *.zip >SHA256SUMS)
}

# new NAME: an empty home folder, on a Linux with bash unless the test says otherwise
new() {
  home="$work/$sh_name/$1/home of someone"
  mkdir -p "$home"
  os=Linux cpu=x86_64 login=/bin/bash path=$tools from=file://$work/release rosetta=0 user=501 sudo=
}

# run: the script as a user starts it, with curl | sh. Sets out and code.
run() {
  {
    echo "uname() { if [ \"\$1\" = -s ]; then echo $os; else echo $cpu; fi; }; sysctl() { echo $rosetta; }; id() { echo $user; }"
    # the real one can't read our file:// addresses
    # shellcheck disable=SC2016
    echo 'wget() { cp "${4#file://}" "$3"; }'
    cat "$script"
  } >"$work/script"
  # shellcheck disable=SC2086  # "busybox sh" is two words
  out=$(env -u ZDOTDIR -u XDG_CONFIG_HOME HOME="$home" SHELL="$login" PATH="$path" SUDO_USER="$sudo" TAPEH_INSTALL_FROM="$from" TMPDIR="$work/tmp" $sh <"$work/script" 2>&1)
  code=$?
  left=$(ls -A "$work/tmp" 2>/dev/null)
  [ -z "$left" ] || fail "left behind: $left"
}
# terminal SHELL OPTION COMMAND: in a new terminal, if there is such a shell here. The system's own files may print something
# first, and on some machines, CI's among them, they set HOME again at login: there the line can't be tried with a made-up home.
terminal() {
  if ! command -v "$1" >/dev/null; then installed && return; fi
  # shellcheck disable=SC2016
  its_home=$(clean "$1" "$2" 'echo "$HOME"' | tail -n 1)
  if [ "$its_home" = "$home" ]; then
    clean "$@" | tail -n 1
  else
    echo "not tried in $1 $2: HOME is $its_home there" >&2
    installed
  fi
}
clean() { env -i HOME="$home" PATH=/usr/bin:/bin:/usr/local/bin:/opt/homebrew/bin TERM=dumb "$@" 2>&1; }
installed() { "$home/.local/bin/tapeh" 2>/dev/null; }
untouched() { [ -z "$(ls -A "$home")" ] || fail "$1: changed the home folder: $(ls -A "$home")"; }

all() {
  new "a Mac with zsh"
  os=Darwin cpu=arm64 login=/bin/zsh && run
  same "a Mac" "0
$(text 1)" "$code
$out"
  same "the program" "tapeh 0.1.0" "$(installed)"
  same "the licence" "LICENSE of 0.1.0" "$(cat "$home/.local/share/tapeh/LICENSE")"
  same "the line" "tapeh 0.1.0" "$(terminal zsh -ic tapeh)"
  same "one line" 1 "$(grep -c . "$home/.zshrc")"
  run # again, in the same terminal
  has "again" "|4 ~/.local/bin is in ~/.zshrc already." "$out"
  has "again" "Next, in a new terminal, go to the folder" "$out"
  same "still one line" 1 "$(grep -c . "$home/.zshrc")"
  path=$home/.local/bin:$path from=file://$work/newer && run # an update, in a new terminal
  same "an update" "0 tapeh 0.2.0" "$code $(installed)"
  has "an update" "|4 ~/.local/bin is on your PATH already." "$out"
  has "an update" "Next, go to the folder with your recordings and connect" "$out"
  same "nothing else in the folder" "tapeh
tapeh-plugin-host" "$(ls -A "$home/.local/bin")"

  if [ -x /bin/zsh ]; then
    new "zsh with its files elsewhere"
    # shellcheck disable=SC2016
    mkdir "$home/z" && echo 'ZDOTDIR=$HOME/z' >"$home/.zshenv" && login=/bin/zsh && run
    has "ZDOTDIR" "with one line in ~/z/.zshrc." "$out"
    same "zsh reads that" "tapeh 0.1.0" "$(terminal zsh -ic tapeh)"
  fi

  new "a Mac under Rosetta"
  os=Darwin cpu=x86_64 rosetta=1 login=/bin/zsh && run
  has "Rosetta" "|1 This is macOS on Apple silicon." "$out"

  new "an Intel Mac"
  os=Darwin cpu=x86_64 && run
  same "an Intel Mac" "1
$(text 3)" "$code
$out"
  untouched "an Intel Mac"

  new "Linux on ARM"
  cpu=aarch64 && run
  has "ARM" "|1 This is Linux on aarch64. There are no programs for it." "$code $out"
  untouched "ARM"

  new "Git Bash"
  os=MINGW64_NT-10.0-26100 && run
  same "Git Bash" 1 "$code"
  has "Git Bash" "irm https://tapehand.sh/install.ps1 | iex" "$out"
  untouched "Git Bash"

  new "Linux with bash"
  printf 'alias a=b' >"$home/.bashrc" && run # no end of line
  has "bash" "|1 This is Linux on x86-64. There are programs for it." "$out"
  has "bash" "with one line in ~/.bashrc." "$out"
  same "the user's own line" "alias a=b" "$(head -n 1 "$home/.bashrc")"
  same "two lines" 2 "$(grep -c . "$home/.bashrc")"
  same "bash reads it" "tapeh 0.1.0" "$(terminal bash -ic tapeh)"

  new "a Mac with bash and a .profile"
  touch "$home/.profile" && os=Darwin cpu=arm64 && run
  has "bash on a Mac" "with one line in ~/.profile." "$out"
  [ ! -e "$home/.bash_profile" ] || fail "a new .bash_profile hides .profile"

  new "a Mac with bash"
  os=Darwin cpu=arm64 && run
  has "bash on a Mac" "with one line in ~/.bash_profile." "$out"
  same "bash on a Mac reads it" "tapeh 0.1.0" "$(terminal bash -lc tapeh)"

  new "fish"
  login=/usr/bin/fish && run
  has "fish" "with one line in ~/.config/fish/config.fish." "$out"
  same "fish's own words" 1 "$(grep -c '^set -gx PATH' "$home/.config/fish/config.fish")"
  same "fish reads it" "tapeh 0.1.0" "$(terminal fish -c tapeh)"

  new "sh"
  login=/bin/sh && run
  has "sh" "with one line in ~/.profile." "$out"
  has "sh" "Next, after you log in again, go to the folder with your recordings and connect" "$out"
  same "sh reads it" "tapeh 0.1.0" "$(terminal sh -lc tapeh)"
  path=$home/.local/bin/:$path && run
  same "a slash at the end" "" "$(echo "$out" | grep another)"

  new "sudo"
  user=0 sudo=somebody && run
  same "sudo" 1 "$code"
  has "sudo" "Run this without sudo" "$out"
  untouched "sudo"
  sudo='' && run # root itself, as in a container
  same "root" "0 tapeh 0.1.0" "$code $(installed)"

  new "curl from snap"
  mkdir -p "$home/snap/bin" && printf '#!/bin/sh\nexit 23\n' >"$home/snap/bin/curl" && chmod 755 "$home/snap/bin/curl"
  path=$home/snap/bin:$path && run
  same "wget instead" "0 tapeh 0.1.0" "$code $(installed)"

  new "a shell we don't know"
  login='' && run
  same "no shell" 0 "$code"
  has "no shell" "|  Add this folder to it: $home/.local/bin" "$out"
  same "no file" ".local" "$(ls -A "$home")"

  new "a file that can't be written"
  mkdir "$home/.bashrc" && run
  same "no write" 0 "$code"
  has "no write" "|4 Couldn't write to ~/.bashrc. Add this line to it:" "$out"

  new "another tapeh first"
  mkdir "$home/other" && printf '#!/bin/sh\necho old\n' >"$home/other/tapeh" && chmod 755 "$home/other/tapeh"
  path=$home/other:$home/.local/bin:$path && run
  has "another" "|  ~/other/tapeh" "$out"

  new "a damaged download"
  run && from=file://$work/damaged && run
  same "damaged" 1 "$code"
  has "damaged" "its checksum isn't the one that was published." "$out"
  same "the old one stays" "tapeh 0.1.0" "$(installed)"

  new "no release"
  from=file://$work/nothing && run
  same "no release" 1 "$code"
  has "no release" "Couldn't download file://$work/nothing/SHA256SUMS" "$out"
  untouched "no release"

  new "a release without this system"
  from=file://$work/windows-only && run
  same "without this system" 1 "$code"
  has "without this system" "The latest release has no archive for Linux on x86-64." "$out"
  untouched "without this system"

  new "a folder that can't be written"
  mkdir "$home/.local" && echo "a file" >"$home/.local/bin" && run
  same "no folder" 1 "$code"
  has "no folder" "Stopped. No program was installed or replaced." "$out"

  new "no temporary folder"
  mv "$work/tmp" "$work/away" && run
  mkdir "$work/tmp" && rmdir "$work/away"
  same "no temporary folder" 1 "$code"
  has "no temporary folder" "Couldn't make a temporary folder." "$out"
  untouched "no temporary folder"

  new "a script that breaks off"
  whole=$script && script=$work/half.sh && head -n "$(($(grep -c '' "$whole") - 1))" "$whole" >"$script" && run && script=$whole
  same "half a script" "0 " "$code $out"
  untouched "half a script"
}

mkdir "$work/tmp"
release "$work/release" 0.1.0
release "$work/newer" 0.2.0
release "$work/damaged" 0.3.0
echo more >>"$work/damaged/tapeh-0.3.0-linux-x64.tar.gz"
mkdir "$work/windows-only" && grep windows "$work/release/SHA256SUMS" >"$work/windows-only/SHA256SUMS"

if LC_ALL=C grep -n '[^ -~]' "$script"; then sh=- && fail "not ASCII"; fi
if grep -nE '^ *(say|stop)? *"[^"]{81,}"' "$script"; then sh=- && fail "a line of more than 80 columns"; fi
for sh in sh dash bash "busybox sh"; do
  sh_name=$(echo "$sh" | tr ' ' -)
  # shellcheck disable=SC2086
  if $sh -c : 2>/dev/null; then all && echo "tried in $sh"; fi
done
if [ "$failed" != 0 ]; then echo "$failed failed" && exit 1; fi
echo "all fine"

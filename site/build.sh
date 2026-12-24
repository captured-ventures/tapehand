#!/bin/sh
# Collects what tapehand.sh serves in site/public:   sh site/build.sh
set -eu
cd "$(dirname "$0")"
for python in python3 python ''; do
  [ -n "$python" ] || { echo "The manual needs Python with markdown-it-py: pip install --require-hashes -r site/requirements.txt" >&2 && exit 1; }
  "$python" -c 'import markdown_it' 2>/dev/null && break
done
rm -rf public
mkdir public
cp _headers ../brand/install/index.html ../install/install.sh ../install/install.ps1 public/
"$python" manual.py

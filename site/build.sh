#!/bin/sh
# Collects what tapehand.sh serves in site/public:   sh site/build.sh
set -eu
cd "$(dirname "$0")"
rm -rf public
mkdir public
cp _headers ../brand/install/index.html ../install/install.sh ../install/install.ps1 public/

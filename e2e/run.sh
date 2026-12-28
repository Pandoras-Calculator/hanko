#!/bin/sh
# Runs hanko and its wrappers with the real git, gh and glab in a microsandbox VM without a network, and checks
# which server gets a token. All tokens are made up. On this Mac, only target/e2e changes.
set -eu
command -v msb >/dev/null || { echo "microsandbox is missing: brew install microsandbox" >&2; exit 1; }
cd "$(dirname "$0")/.."

IMAGE=node:24-bookworm@sha256:e4f49ad0dd127a272ed5999706cfe7ce502759c27bae6eb4d9e18e748368ea21
GH=2.108.0
GH_SHA=46bb1b078dc84ce817b6a14dc1eeb3e1d7c7e6c16f61a84b73ed8a2f4466df02
GLAB=1.141.0
GLAB_SHA=0ecd71faac5a744fbf0abd35224d2bda3a008f6211effd7190020c1f461d0e5e

work=$(pwd -P)/target/e2e # msb takes no path through a link
mkdir -p "$work/vm/hanko"
# fetch FILE CHECKSUM URL
fetch() {
  if [ ! -f "$work/$1" ]; then
    echo "Downloading $1"
    curl -fsSL -o "$work/$1.part" "$3"
    echo "$2  $work/$1.part" | shasum -a 256 -c - >/dev/null || { echo "$1 has the wrong checksum" >&2; exit 1; }
    mv "$work/$1.part" "$work/$1"
  fi
  echo "$2  $work/$1" | shasum -a 256 -c - >/dev/null || { echo "$work/$1 has the wrong checksum" >&2; exit 1; }
}
gh=gh_${GH}_linux_arm64
glab=glab_${GLAB}_linux_arm64
fetch "$gh.tar.gz" $GH_SHA "https://github.com/cli/cli/releases/download/v$GH/$gh.tar.gz"
fetch "$glab.tar.gz" $GLAB_SHA "https://gitlab.com/gitlab-org/cli/-/releases/v$GLAB/downloads/$glab.tar.gz"

tar -xzf "$work/$gh.tar.gz" -C "$work/vm" --strip-components 2 "$gh/bin/gh"
tar -xzf "$work/$glab.tar.gz" -C "$work/vm" --strip-components 1 bin/glab
cargo run -q --locked -p hanko-core --example wrappers -- "$work/vm/hanko"
# The same code as on the Mac, without the app. The VM has Linux.
target=aarch64-unknown-linux-musl
rustup target list --installed | grep -qx $target || { echo "Rust for the VM is missing: rustup target add $target" >&2; exit 1; }
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build -q --locked -p hanko-cli --target $target
cp target/$target/debug/hanko "$work/vm/hanko/hanko"
cp e2e/*.mjs "$work/vm/"

echo "Testing hanko with gh $GH and glab $GLAB in a VM"
msb run "$IMAGE" -q --no-tty --no-stdin --no-net --timeout 3m --max-duration 5m --cpus 2 --memory 1G \
  --mount-dir "$work/vm:/e2e:ro" -- node /e2e/guest.mjs

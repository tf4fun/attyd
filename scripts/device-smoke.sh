#!/bin/sh
# BranchSync's stock C host targets reader.v1. Build its attyd schema
# specialization in isolation, including the upstream heap traps and stack bound.
set -eu
src=${BRANCHSYNC_C:-../branchsync/c}
build=$(mktemp -d)
trap 'rm -rf "$build"' EXIT
cp -R "$src"/src "$src"/include "$src"/host "$src"/Makefile "$build/"
patch -d "$build" -p1 < scripts/device-output.patch
make -C "$build" -B
node --import tsx scripts/device-smoke.ts "$build/host/verify"

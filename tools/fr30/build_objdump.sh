#!/bin/bash
# Build GNU objdump with FR30 support and disassemble STMATE.SYS (loaded at 0x100000).
# usage: tools/fr30/build_objdump.sh <workdir> <STMATE.SYS>
set -euo pipefail
W=$1; FW=$2
mkdir -p "$W" && cd "$W"
[ -d binutils-2.42 ] || { curl -sSL https://ftp.gnu.org/gnu/binutils/binutils-2.42.tar.xz | tar xJ; }
mkdir -p build && cd build
[ -f Makefile ] || ../binutils-2.42/configure --target=fr30-elf --disable-gdb --disable-sim \
  --disable-nls --disable-werror --disable-gprof --disable-ld --disable-gold >cfg.log
make -j"$(nproc)" all-binutils MAKEINFO=true >mk.log
./binutils/objdump -D -b binary -m fr30 -EB --adjust-vma=0x100000 "$FW" > "$W/stmate.dis"
echo "wrote $W/stmate.dis"

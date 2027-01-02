#!/usr/bin/env bash
# Runs clippy for each release target named in the arguments, on a machine that has no C toolchain for those targets.
#
# clippy never links, so the C code that build scripts compile (the bundled SQLite and zstd, blake3) only has to leave its object files behind. A stub compiler writes empty ones; the Rust code is still type-checked for the target's cfg and its libc types. jemalloc's build script runs configure, whose test programs a stub cannot pass, so it gets an empty library as a finished build instead.
# cc-rs puts RUSTC_WRAPPER in front of the C compiler when the wrapper is sccache, and sccache refuses the stub, so the wrapper is passed on under another name.
set -euo pipefail

[ "$#" -gt 0 ] || { echo "usage: $0 <target-triple>..." >&2; exit 2; }

stub=$(mktemp -d)
trap 'rm -rf "$stub"' EXIT

cat > "$stub/clang" <<'EOF'
#!/bin/sh
# cc-rs finds the compiler's family from two probes: -E output that holds "clang" with its quotes, and whether -? (MSVC's help flag) fails. These answers make it plain clang, so it passes -o and not MSVC's -Fo.
case " $* " in
  *" -E "*) echo '#pragma message "clang"'; exit 0 ;;
  " -? ") exit 1 ;;
esac
out=
prev=
for arg in "$@"; do
  [ "$prev" = "-o" ] && out=$arg
  case $arg in -o?*) out=${arg#-o} ;; esac
  prev=$arg
done
[ -z "$out" ] || : > "$out"
EOF
chmod +x "$stub/clang"
# sccache reads the library, so it is a valid archive without members.
printf '!<arch>\n' > "$stub/libjemalloc.a"

if [ -n "${RUSTC_WRAPPER:-}" ]; then
  printf '#!/bin/sh\nexec %q "$@"\n' "$RUSTC_WRAPPER" > "$stub/rustc-wrapper"
  chmod +x "$stub/rustc-wrapper"
  export RUSTC_WRAPPER="$stub/rustc-wrapper"
fi

for target in "$@"; do
  var=${target//-/_}
  echo "clippy-targets: $target" >&2
  env "CC_$var=$stub/clang" "AR_$var=ar" "JEMALLOC_OVERRIDE=$stub/libjemalloc.a" \
    cargo clippy --workspace --all-targets --all-features --locked --target "$target" -- -D warnings
done

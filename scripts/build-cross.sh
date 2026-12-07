#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
DIST_DIR="$PROJECT_ROOT/dist"
WSL_BRIDGE_DIR="$PROJECT_ROOT/vendor/wsl-bridge"

export PATH="$HOME/.cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:$PATH"

ARCH="all"
JOBS="$(nproc 2>/dev/null || echo 4)"
DO_CLEAN=0
DO_TEST=0
TEST_ONLY=0
SKIP_WSL_BRIDGE=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --architecture|-a)
      ARCH="${2:-all}"
      shift 2
      ;;
    --jobs|-j)
      JOBS="${2:-$JOBS}"
      shift 2
      ;;
    --clean)
      DO_CLEAN=1
      shift
      ;;
    --test)
      DO_TEST=1
      shift
      ;;
    --test-only)
      DO_TEST=1
      TEST_ONLY=1
      shift
      ;;
    --no-wsl-bridge)
      SKIP_WSL_BRIDGE=1
      shift
      ;;
    -h|--help)
      cat <<'EOF'
Usage: scripts/build-cross.sh [options]

Single-cache build & test driver. All host tests, wsl-bridge, x64, and x86 targets
share ONE Cargo cache: ${CARGO_TARGET_DIR:-${DROPBEAR_BUILD_ROOT:-~/.cache/dropbear-win}/target}

Options:
  -a, --architecture <x64|x86|all>  Target architecture (default: all)
  -j, --jobs <N>                    Parallel Cargo jobs (default: nproc)
      --test                        Run host unit tests (cargo test --bins) before cross-building
      --test-only                   Run host unit tests only (reusing the unified Cargo cache)
      --clean                       Remove dist/ and the unified Cargo cache before running
      --no-wsl-bridge               Skip rebuilding companion wsl-bridge.exe
  -h, --help                        Show this help
EOF
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

case "$ARCH" in
  x64|x86|all) ;;
  *)
    echo "Unsupported architecture '$ARCH' (supported: x64, x86, all)" >&2
    exit 2
    ;;
esac

export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="x86_64-w64-mingw32-gcc"
export CC_x86_64_pc_windows_gnu="x86_64-w64-mingw32-gcc"
export AR_x86_64_pc_windows_gnu="x86_64-w64-mingw32-ar"

export CARGO_TARGET_I686_PC_WINDOWS_GNU_LINKER="i686-w64-mingw32-gcc"
export CC_i686_pc_windows_gnu="i686-w64-mingw32-gcc"
export AR_i686_pc_windows_gnu="i686-w64-mingw32-ar"
export BINDGEN_EXTRA_CLANG_ARGS_i686_pc_windows_gnu="--target=i686-w64-mingw32 -I/usr/i686-w64-mingw32/include"

# Single canonical Cargo target cache across host unit tests, wsl-bridge, x64, and x86.
CACHE_ROOT="${DROPBEAR_BUILD_ROOT:-${XDG_CACHE_HOME:-${HOME}/.cache}/dropbear-win}"
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$CACHE_ROOT/target}"

# Eliminate any stray duplicate target directories automatically.
for dup in \
  "$CACHE_ROOT/wsl-bridge-target" \
  "$CACHE_ROOT/test-target" \
  "${HOME}/.cache/wsl-bridge-target" \
  "$PROJECT_ROOT/target" \
  "$WSL_BRIDGE_DIR/target" \
  "$WSL_BRIDGE_DIR/dist"; do
  if [[ -e "$dup" && "$dup" != "$CARGO_TARGET_DIR" ]]; then
    echo "=== Removing duplicate build cache: $dup ==="
    rm -rf "$dup"
  fi
done

prune_old_crate_hashes() {
  local pkg_build_dir="$1"
  if [[ -d "$pkg_build_dir" ]]; then
    # Keep only the 2 most recently modified hash subdirectories per crate/profile.
    ls -1dt "$pkg_build_dir"/* 2>/dev/null | tail -n +3 | xargs -r rm -rf
  fi
}

if [[ "$DO_CLEAN" -eq 1 ]]; then
  echo "=== Cleaning dist/ and unified Cargo target cache ($CARGO_TARGET_DIR) ==="
  rm -rf "$DIST_DIR" "$CARGO_TARGET_DIR"
fi

mkdir -p "$CARGO_TARGET_DIR"

echo "=== DropbearWin Unified Build Pipeline ==="
echo "  mode   : $([[ "$TEST_ONLY" -eq 1 ]] && echo 'test-only' || echo "cross ($ARCH)")"
echo "  rustc  : $(rustc --version)"
echo "  cargo  : $(cargo --version)"
echo "  jobs   : $JOBS"
echo "  target : $CARGO_TARGET_DIR"

if [[ "$DO_TEST" -eq 1 ]]; then
  echo "=== [test] Running host unit tests (cargo test --bins) ==="
  (cd "$PROJECT_ROOT" && cargo test --bins -j "$JOBS")
  prune_old_crate_hashes "$CARGO_TARGET_DIR/debug/build/dropbear-win"
fi

if [[ "$TEST_ONLY" -eq 1 ]]; then
  exit 0
fi

if [[ "$SKIP_WSL_BRIDGE" -eq 0 ]]; then rm -rf "$DIST_DIR"; fi
mkdir -p "$DIST_DIR"

if command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
  echo "  x64cc  : $(x86_64-w64-mingw32-gcc --version | head -n 1)"
fi
if command -v i686-w64-mingw32-gcc >/dev/null 2>&1; then
  echo "  x86cc  : $(i686-w64-mingw32-gcc --version | head -n 1)"
fi

# 1. Build companion wsl-bridge (sharing the same CARGO_TARGET_DIR)
if [[ "$SKIP_WSL_BRIDGE" -eq 0 ]] && [[ -f "$WSL_BRIDGE_DIR/Cargo.toml" ]] && command -v x86_64-w64-mingw32-gcc >/dev/null 2>&1; then
  if [[ -f "$WSL_BRIDGE_DIR/src/broker_linux.rs" ]]; then
    echo "=== [1/4] Compiling static Rust Linux broker (x86_64-unknown-linux-musl) ==="
    rustc --edition 2021 --target x86_64-unknown-linux-musl \
      -C opt-level=z -C lto=fat -C codegen-units=1 -C panic=abort \
      -C strip=symbols -C target-feature=+crt-static \
      "$WSL_BRIDGE_DIR/src/broker_linux.rs" \
      -o "$WSL_BRIDGE_DIR/src/broker-linux.bin"
    echo "  broker-linux.bin: $(stat -c%s "$WSL_BRIDGE_DIR/src/broker-linux.bin") bytes"
  fi

  echo "=== [2/4] Cross-compiling wsl-bridge.exe (x86_64-pc-windows-gnu) ==="
  (cd "$WSL_BRIDGE_DIR" && cargo build --release --target x86_64-pc-windows-gnu -j "$JOBS")
  cp -f "$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/wsl-bridge.exe" "$DIST_DIR/wsl-bridge.exe"
  prune_old_crate_hashes "$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/build/wsl-bridge"
fi

# 2. Build DropbearWin x64
if [[ "$ARCH" == "x64" || "$ARCH" == "all" ]]; then
  echo "=== [3/4] Cross-compiling dropbear-win-x64.exe (x86_64-pc-windows-gnu) ==="
  (cd "$PROJECT_ROOT" && cargo build --release --target x86_64-pc-windows-gnu -j "$JOBS")
  cp -f "$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/dropbear-win.exe" "$DIST_DIR/dropbear-win-x64.exe"
  prune_old_crate_hashes "$CARGO_TARGET_DIR/x86_64-pc-windows-gnu/release/build/dropbear-win"
fi

# 3. Build DropbearWin x86
if [[ "$ARCH" == "x86" || "$ARCH" == "all" ]]; then
  echo "=== [4/4] Cross-compiling dropbear-win-x86.exe (i686-pc-windows-gnu) ==="
  (cd "$PROJECT_ROOT" && cargo build --release --target i686-pc-windows-gnu --features rquickjs/bindgen -j "$JOBS")
  cp -f "$CARGO_TARGET_DIR/i686-pc-windows-gnu/release/dropbear-win.exe" "$DIST_DIR/dropbear-win-x86.exe"
  prune_old_crate_hashes "$CARGO_TARGET_DIR/i686-pc-windows-gnu/release/build/dropbear-win"
fi

# 4. Verify PE headers & generate dist/build-manifest.json
echo "=== Verifying PE artifacts ==="
if [[ -f "$DIST_DIR/dropbear-win-x64.exe" ]]; then
  file "$DIST_DIR/dropbear-win-x64.exe"
  x86_64-w64-mingw32-objdump -p "$DIST_DIR/dropbear-win-x64.exe" | grep 'DLL Name:' | sort -u
fi
if [[ -f "$DIST_DIR/dropbear-win-x86.exe" ]]; then
  file "$DIST_DIR/dropbear-win-x86.exe"
  i686-w64-mingw32-objdump -p "$DIST_DIR/dropbear-win-x86.exe" | grep 'DLL Name:' | sort -u
fi

python3 - "$DIST_DIR" <<'PYEOF'
import datetime, hashlib, json, pathlib, sys

dist = pathlib.Path(sys.argv[1])
specs = [
    ("dropbear-win-x64.exe", "x64"),
    ("dropbear-win-x86.exe", "x86"),
    ("wsl-bridge.exe", "x64"),
]
artifacts = []
for name, arch in specs:
    p = dist / name
    if not p.is_file():
        continue
    data = p.read_bytes()
    artifacts.append({
        "file": name,
        "architecture": arch,
        "bytes": len(data),
        "sha256": hashlib.sha256(data).hexdigest().upper(),
        "minimumNt": "6.1",
    })

manifest = {
    "builtAtUtc": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ"),
    "buildPipeline": "rust-cross-mingw",
    "artifacts": artifacts,
}
out = dist / "build-manifest.json"
out.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")
for a in artifacts:
    print(f"Built {a['file']} ({a['architecture']}): {a['bytes']} bytes, SHA-256 {a['sha256']}")
print(f"Manifest written to {out}")
PYEOF

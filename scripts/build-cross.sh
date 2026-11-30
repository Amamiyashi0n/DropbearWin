#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
DIST_DIR="$PROJECT_ROOT/dist"

ARCH="x64"
JOBS="$(nproc 2>/dev/null || echo 4)"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --architecture|-a)
      ARCH="${2:-x64}"
      shift 2
      ;;
    --jobs|-j)
      JOBS="${2:-$JOBS}"
      shift 2
      ;;
    -h|--help)
      echo "Usage: $0 [--architecture x64|all] [--jobs N]"
      exit 0
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

case "$ARCH" in
  x64|all) ;;
  *)
    echo "Unsupported architecture '$ARCH' on pure-Rust next branch (supported: x64, all)" >&2
    exit 2
    ;;
esac

export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER="x86_64-w64-mingw32-gcc"
export CC_x86_64_pc_windows_gnu="x86_64-w64-mingw32-gcc"
export AR_x86_64_pc_windows_gnu="x86_64-w64-mingw32-ar"

DROPBEAR_TARGET_DIR="${DROPBEAR_BUILD_ROOT:-${HOME}/.cache/dropbear-win-rs-target}"
WSL_BRIDGE_DIR="$PROJECT_ROOT/vendor/wsl-bridge"
WSL_BRIDGE_TARGET="${WSL_BRIDGE_TARGET_DIR:-${HOME}/.cache/wsl-bridge-target}"

mkdir -p "$DIST_DIR" "$DROPBEAR_TARGET_DIR" "$WSL_BRIDGE_TARGET"

echo "=== DropbearWin (next) Pure Rust Cross-Compilation ==="
echo "  rustc : $(rustc --version)"
echo "  cargo : $(cargo --version)"
echo "  mingw : $(x86_64-w64-mingw32-gcc --version | head -n 1)"
echo "  jobs  : $JOBS"

# 1. Build companion wsl-bridge (embedded Rust musl Linux broker + Windows x64 binary)
if [[ -f "$WSL_BRIDGE_DIR/Cargo.toml" ]]; then
  if [[ -f "$WSL_BRIDGE_DIR/src/broker_linux.rs" ]]; then
    echo "=== [1/3] Compiling static Rust Linux broker (x86_64-unknown-linux-musl) ==="
    rustc --edition 2021 --target x86_64-unknown-linux-musl \
      -C opt-level=z -C lto=fat -C codegen-units=1 -C panic=abort \
      -C strip=symbols -C target-feature=+crt-static \
      "$WSL_BRIDGE_DIR/src/broker_linux.rs" \
      -o "$WSL_BRIDGE_DIR/src/broker-linux.bin"
    echo "  broker-linux.bin: $(stat -c%s "$WSL_BRIDGE_DIR/src/broker-linux.bin") bytes"
  fi

  echo "=== [2/3] Cross-compiling wsl-bridge.exe (x86_64-pc-windows-gnu) ==="
  (
    cd "$WSL_BRIDGE_DIR"
    CARGO_TARGET_DIR="$WSL_BRIDGE_TARGET" \
      cargo build --release --target x86_64-pc-windows-gnu -j "$JOBS"
  )
  cp -f "$WSL_BRIDGE_TARGET/x86_64-pc-windows-gnu/release/wsl-bridge.exe" "$DIST_DIR/wsl-bridge.exe"
fi

# 2. Build DropbearWin pure Rust SSH2/SFTP server
echo "=== [3/3] Cross-compiling dropbear-win-x64.exe (x86_64-pc-windows-gnu) ==="
(
  cd "$PROJECT_ROOT"
  CARGO_TARGET_DIR="$DROPBEAR_TARGET_DIR" \
    cargo build --release --target x86_64-pc-windows-gnu -j "$JOBS"
)
cp -f "$DROPBEAR_TARGET_DIR/x86_64-pc-windows-gnu/release/dropbear-win.exe" "$DIST_DIR/dropbear-win-x64.exe"

# 3. Verify PE headers & generate dist/build-manifest.json
echo "=== Verifying PE artifacts ==="
file "$DIST_DIR/dropbear-win-x64.exe"
x86_64-w64-mingw32-objdump -p "$DIST_DIR/dropbear-win-x64.exe" | grep 'DLL Name:' | sort -u

python3 - "$DIST_DIR" <<'PYEOF'
import datetime, hashlib, json, pathlib, sys

dist = pathlib.Path(sys.argv[1])
artifacts = []
for name in ("dropbear-win-x64.exe", "wsl-bridge.exe"):
    p = dist / name
    if not p.is_file():
        continue
    data = p.read_bytes()
    artifacts.append({
        "file": name,
        "architecture": "x64",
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
    print(f"Built {a['file']}: {a['bytes']} bytes, SHA-256 {a['sha256']}")
print(f"Manifest written to {out}")
PYEOF

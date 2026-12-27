#!/usr/bin/env bash
set -euo pipefail
# Builds an unsigned APK with zero secrets in Gradle, then injects assets/config.json,
# zipaligns, and signs with apksigner in a separate post-build step.
#
# Usage:
#   tools/build-apk.sh [app|supervisor] [server_url]
#
# Keys expected under .local/keys/:
#   - tablet-token.txt
#   - bundle-pubkey-spki.b64  (for app)
#   - tier2-pin.txt           (for app)
#   - dadboard-release.jks + keystore-pass.txt       (for app)
#   - supervisor-release.jks + supervisor-pass.txt   (for supervisor; stays offline on kaho!)

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
KEYS="$ROOT/.local/keys"

TARGET="${1:-app}"
SERVER_URL="${2:-https://dad.brage.info}"

if [[ "$TARGET" != "app" && "$TARGET" != "supervisor" ]]; then
  echo "Usage: $0 [app|supervisor] [server_url]" >&2
  exit 1
fi

# 1. Secret-free Gradle build
gradle -p "$ROOT/android" ":${TARGET}:assembleRelease" --no-daemon

UNSIGNED="$ROOT/android/$TARGET/build/outputs/apk/release/${TARGET}-release-unsigned.apk"
if [[ ! -f "$UNSIGNED" ]]; then
  echo "Expected unsigned APK not found: $UNSIGNED" >&2
  exit 1
fi

# 2. Prepare config.json + signing parameters (separate from Gradle!)
TOKEN="$(tr -d '\n' < "$KEYS/tablet-token.txt")"
WORKDIR="$(mktemp -d)"
trap 'rm -rf "$WORKDIR"' EXIT
mkdir -p "$WORKDIR/assets"

if [[ "$TARGET" == "app" ]]; then
  PUBKEY="$(tr -d '\n' < "$KEYS/bundle-pubkey-spki.b64")"
  PIN="$(tr -d '\n' < "$KEYS/tier2-pin.txt")"
  KEYSTORE="$KEYS/dadboard-release.jks"
  KPASS="$(tr -d '\n' < "$KEYS/keystore-pass.txt")"
  ALIAS="dadboard"
  python3 - "$WORKDIR/assets/config.json" "$SERVER_URL" "$TOKEN" "$PUBKEY" "$PIN" <<'PY'
import json, sys
out, url, tok, pub, pin = sys.argv[1:]
with open(out, "w", encoding="utf-8") as f:
    json.dump({
        "server_base_url": url,
        "tablet_token": tok,
        "bundle_pubkey_spki_b64": pub,
        "tier2_pin": pin,
    }, f, indent=2)
PY
else
  KEYSTORE="$KEYS/supervisor-release.jks"
  KPASS="$(tr -d '\n' < "$KEYS/supervisor-pass.txt")"
  ALIAS="supervisor"
  python3 - "$WORKDIR/assets/config.json" "$SERVER_URL" "$TOKEN" <<'PY'
import json, sys
out, url, tok = sys.argv[1:]
with open(out, "w", encoding="utf-8") as f:
    json.dump({
        "server_base_url": url,
        "tablet_token": tok,
    }, f, indent=2)
PY
fi

# 3. Inject assets/config.json, zipalign, and sign
WORK_APK="$WORKDIR/${TARGET}-injected.apk"
ALIGNED_APK="$WORKDIR/${TARGET}-aligned.apk"
SIGNED_APK="$ROOT/android/$TARGET/build/outputs/apk/release/${TARGET}-release-signed.apk"

cp "$UNSIGNED" "$WORK_APK"
(cd "$WORKDIR" && zip -q -0 "$WORK_APK" assets/config.json)

ZIPALIGN="$(command -v zipalign || echo "${ANDROID_HOME:?}/build-tools/36.0.0/zipalign")"
APKSIGNER="$(command -v apksigner || echo "${ANDROID_HOME:?}/build-tools/36.0.0/apksigner")"

"$ZIPALIGN" -p -f 4 "$WORK_APK" "$ALIGNED_APK"
"$APKSIGNER" sign \
  --ks "$KEYSTORE" \
  --ks-key-alias "$ALIAS" \
  --ks-pass "pass:$KPASS" \
  --key-pass "pass:$KPASS" \
  --out "$SIGNED_APK" \
  "$ALIGNED_APK"

echo "Built and signed: $SIGNED_APK"

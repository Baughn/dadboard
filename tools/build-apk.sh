#!/usr/bin/env bash
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
KEYS="$ROOT/.local/keys"

SERVER_URL="${1:-https://dad.brage.info}"
TASK="${2:-:app:assembleRelease}"

PUBKEY="$(tr -d '\n' < "$KEYS/bundle-pubkey-spki.b64")"
TOKEN="$(tr -d '\n' < "$KEYS/tablet-token.txt")"
PIN="$(tr -d '\n' < "$KEYS/tier2-pin.txt")"
KPASS="$(tr -d '\n' < "$KEYS/keystore-pass.txt")"

export DADBOARD_KEYSTORE_PATH="$KEYS/dadboard-release.jks"
export DADBOARD_KEYSTORE_PASS="$KPASS"
export DADBOARD_KEY_ALIAS="dadboard"
export DADBOARD_KEY_PASS="$KPASS"

gradle -p "$ROOT/android" "$TASK" --no-daemon \
  "-PDADBOARD_SERVER_URL=$SERVER_URL" \
  "-PDADBOARD_TABLET_TOKEN=$TOKEN" \
  "-PDADBOARD_PUBKEY_SPKI_B64=$PUBKEY" \
  "-PDADBOARD_TIER2_PIN=$PIN"

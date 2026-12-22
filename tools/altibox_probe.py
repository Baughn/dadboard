#!/usr/bin/env python3
"""Minimal read/probe tool for Altibox Modell A (Android TV Remote Protocol v2)."""

from __future__ import annotations

import argparse
import asyncio
import json
import sys
from pathlib import Path

from androidtvremote2 import AndroidTVRemote, CannotConnect, ConnectionClosed, InvalidAuth

DEFAULT_HOST = "192.168.10.87"
CERT_DIR = Path(__file__).resolve().parent.parent / ".local" / "altibox"
CERT_FILE = CERT_DIR / "dadboard-tv-cert.pem"
KEY_FILE = CERT_DIR / "dadboard-tv-key.pem"


def state_snapshot(remote: AndroidTVRemote) -> dict:
    return {
        "is_on": remote.is_on,
        "current_app": remote.current_app,
        "volume_info": remote.volume_info,
        "device_info": remote.device_info,
    }


def make_remote(host: str, name: str) -> AndroidTVRemote:
    CERT_DIR.mkdir(parents=True, exist_ok=True)
    return AndroidTVRemote(
        client_name=name,
        certfile=str(CERT_FILE),
        keyfile=str(KEY_FILE),
        host=host,
    )


async def cmd_pair(args: argparse.Namespace) -> int:
    remote = make_remote(args.host, args.name)
    created = await remote.async_generate_cert_if_missing()
    print(f"Cert path: {CERT_FILE} (newly generated: {created})", flush=True)
    print(f"Starting pairing with {args.host}:6467 ...", flush=True)
    await remote.async_start_pairing()
    print("PAIRING_PIN_PROMPT: Look at the TV screen and enter the 6-character code:", flush=True)

    loop = asyncio.get_running_loop()
    pin = (await loop.run_in_executor(None, sys.stdin.readline)).strip()
    if not pin:
        print("Aborted: empty PIN.", flush=True)
        return 1

    print(f"Submitting PIN ({len(pin)} chars)...", flush=True)
    try:
        await remote.async_finish_pairing(pin)
    except InvalidAuth as exc:
        print(f"Pairing failed (InvalidAuth): {exc}", flush=True)
        return 2

    print("Pairing succeeded! Connecting to control port 6466...", flush=True)
    await remote.async_connect()
    await asyncio.sleep(1.0)
    print("STATE:", json.dumps(state_snapshot(remote), indent=2, default=str), flush=True)
    remote.disconnect()
    return 0


async def connect_ready(remote: AndroidTVRemote) -> None:
    if not CERT_FILE.exists() or not KEY_FILE.exists():
        raise SystemExit(f"Missing cert/key in {CERT_DIR}. Run 'pair' first.")
    await remote.async_connect()
    await asyncio.sleep(0.8)


async def cmd_status(args: argparse.Namespace) -> int:
    remote = make_remote(args.host, args.name)
    await connect_ready(remote)
    print("STATE:", json.dumps(state_snapshot(remote), indent=2, default=str), flush=True)
    remote.disconnect()
    return 0


async def cmd_key(args: argparse.Namespace) -> int:
    remote = make_remote(args.host, args.name)
    await connect_ready(remote)
    print("BEFORE:", json.dumps(state_snapshot(remote), default=str), flush=True)
    for k in args.keys:
        key_val: int | str = int(k) if k.isdigit() else k
        print(f"Sending key: {key_val!r}", flush=True)
        remote.send_key_command(key_val)
        await asyncio.sleep(args.delay)
    await asyncio.sleep(1.0)
    print("AFTER:", json.dumps(state_snapshot(remote), indent=2, default=str), flush=True)
    remote.disconnect()
    return 0


async def cmd_launch(args: argparse.Namespace) -> int:
    remote = make_remote(args.host, args.name)
    await connect_ready(remote)
    print("BEFORE:", json.dumps(state_snapshot(remote), default=str), flush=True)
    print(f"Launching: {args.app!r}", flush=True)
    remote.send_launch_app_command(args.app)
    await asyncio.sleep(2.0)
    print("AFTER:", json.dumps(state_snapshot(remote), indent=2, default=str), flush=True)
    remote.disconnect()
    return 0


async def cmd_watch(args: argparse.Namespace) -> int:
    remote = make_remote(args.host, args.name)
    remote.add_is_on_updated_callback(lambda v: print(f"[event] is_on={v}", flush=True))
    remote.add_current_app_updated_callback(lambda v: print(f"[event] current_app={v!r}", flush=True))
    remote.add_volume_info_updated_callback(lambda v: print(f"[event] volume_info={v}", flush=True))
    await connect_ready(remote)
    print("INITIAL:", json.dumps(state_snapshot(remote), indent=2, default=str), flush=True)
    await asyncio.sleep(args.seconds)
    remote.disconnect()
    return 0


def main() -> int:
    parser = argparse.ArgumentParser(description="Altibox Android TV Remote v2 probe")
    parser.add_argument("--host", default=DEFAULT_HOST)
    parser.add_argument("--name", default="Dadboard")
    sub = parser.add_subparsers(dest="cmd", required=True)

    sub.add_parser("pair", help="Pair with TV (prompts on TV screen)")
    sub.add_parser("status", help="Print current TV power/app/volume/device info")

    p_key = sub.add_parser("key", help="Send one or more keycodes (name or int)")
    p_key.add_argument("keys", nargs="+")
    p_key.add_argument("--delay", type=float, default=0.5)

    p_launch = sub.add_parser("launch", help="Launch an app link or package")
    p_launch.add_argument("app")

    p_watch = sub.add_parser("watch", help="Watch state updates for N seconds")
    p_watch.add_argument("--seconds", type=int, default=30)

    args = parser.parse_args()
    handlers = {
        "pair": cmd_pair,
        "status": cmd_status,
        "key": cmd_key,
        "launch": cmd_launch,
        "watch": cmd_watch,
    }
    try:
        return asyncio.run(handlers[args.cmd](args))
    except (CannotConnect, ConnectionClosed, InvalidAuth) as exc:
        print(f"Error: {type(exc).__name__}: {exc}", file=sys.stderr, flush=True)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())

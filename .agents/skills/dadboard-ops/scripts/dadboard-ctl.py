#!/usr/bin/env python3
"""Zero-dependency CLI for managing a live Dadboard server via its local family API."""

import argparse
import datetime
import json
import os
import sys
import time
import urllib.error
import urllib.request
from zoneinfo import ZoneInfo

DEFAULT_URL = os.environ.get("DADBOARD_URL", "http://127.0.0.1:8787").rstrip("/")
OSLO = ZoneInfo("Europe/Oslo")


def api_request(method, path, payload=None, headers=None, timeout=15, raw=False):
    url = f"{DEFAULT_URL}{path}"
    hdrs = dict(headers or {})
    data = None
    if payload is not None:
        data = json.dumps(payload).encode("utf-8")
        hdrs.setdefault("Content-Type", "application/json")
    req = urllib.request.Request(url, data=data, headers=hdrs, method=method)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as resp:
            body = resp.read()
            if raw:
                return resp.status, body, dict(resp.headers)
            if not body:
                return resp.status, None, dict(resp.headers)
            return resp.status, json.loads(body.decode("utf-8")), dict(resp.headers)
    except urllib.error.HTTPError as e:
        err_body = e.read().decode("utf-8", errors="replace").strip()
        sys.exit(f"HTTP {e.code} {method} {path}: {err_body}")
    except urllib.error.URLError as e:
        sys.exit(f"Request failed {method} {path}: {e}")


def parse_ts(value, default_time="00:00"):
    """Parse unix timestamp or ISO date/datetime (naive assumed Europe/Oslo)."""
    s = value.strip()
    if s.isdigit():
        return int(s)
    if len(s) == 10 and s[4] == "-" and s[7] == "-":
        s = f"{s}T{default_time}"
    dt = datetime.datetime.fromisoformat(s)
    if dt.tzinfo is None:
        dt = dt.replace(tzinfo=OSLO)
    return int(dt.timestamp())


def fmt_ts(ts):
    if ts is None:
        return "-"
    return datetime.datetime.fromtimestamp(ts, OSLO).strftime("%Y-%m-%d %H:%M %Z")


def cmd_diag(args):
    _, data, _ = api_request("GET", "/api/family/diagnostics", timeout=10)
    if args.json:
        print(json.dumps(data, indent=2, ensure_ascii=False))
        return
    print(f"tablet_ws_connected: {data.get('tablet_ws_connected')}")
    print(f"bundle:              {data.get('latest_bundle_version')} (seq {data.get('latest_bundle_seq')})")
    print(f"altibox_ip:          {data.get('last_resolved_altibox_ip')}")
    entries = data.get("entries", [])[: args.limit]
    if entries:
        print("recent events:")
        for e in entries:
            print(f"  [{fmt_ts(e.get('ts'))}] ({e.get('category')}) {e.get('message')}")


def cmd_overview(args):
    _, data, _ = api_request("GET", "/api/family/overview", timeout=45)
    if args.json:
        print(json.dumps(data, indent=2, ensure_ascii=False))
        return
    if args.unapproved:
        unapproved = [m for m in data.get("all_messages", []) if not m.get("approved")]
        print(f"Unapproved messages ({len(unapproved)}):")
        for m in unapproved:
            kind = m.get("kind", "email")
            print(f"  #{m['id']} [{kind}] [{fmt_ts(m.get('received_at'))}] {m.get('sender')} | {m.get('subject')}")
            snip = (m.get("summary") or m.get("body") or "").replace("\n", " ")[:200]
            print(f"      {snip}")
        return

    tel = data.get("telemetry", {})
    print(
        f"Tablet: {tel.get('active_version')} ({tel.get('mode')}, {tel.get('active_slot')}), "
        f"battery={tel.get('battery_pct')}%, last_hb={fmt_ts(tel.get('last_heartbeat_at'))}"
    )
    print(f"TV:     {data.get('tv_status')}")

    board = data.get("board", {})
    sits = board.get("situations", [])
    print(f"\nActive Situations ({len(sits)}):")
    for idx, s in enumerate(sits, 1):
        ack = "acked" if s.get("acked_at") else "NEW"
        vis = "HOME" if idx == 1 else "open"
        pri = ",URGENT" if (s.get("priority") or 0) > 0 else ""
        print(
            f"  #{s['id']} [{vis},{ack}{pri}] {s['title']} | {s['status_badge']} "
            f"(expires {fmt_ts(s.get('expires_at'))})"
        )
        print(f"      {s.get('reassurance', '')}")

    evs = board.get("events", [])
    print(f"\nUpcoming Events ({len(evs)}):")
    for ev in evs:
        end = f"–{fmt_ts(ev['ends_at'])}" if ev.get("ends_at") else ""
        tag = "[birthday] " if ev.get("kind") == "birthday" else ""
        print(f"  #{ev['id']} {tag}[{fmt_ts(ev.get('starts_at'))}{end}] {ev['title']}")
        if ev.get("notes"):
            print(f"      {ev['notes']}")

    bdays = data.get("all_birthdays", [])
    if bdays:
        print(f"\nSaved Birthdays ({len(bdays)}):")
        for b in bdays:
            yr = f" (b. {b['birth_year']})" if b.get("birth_year") else ""
            tag = " [SELF]" if b.get("is_self") else ""
            note = f" — {b['notes']}" if b.get("notes") else ""
            print(f"  #{b['id']} {b['day']:02d}.{b['month']:02d} {b['name']}{yr}{tag}{note}")

    msgs = board.get("messages", [])
    print(f"\nApproved Wall Messages ({len(msgs)}):")
    for idx, m in enumerate(msgs, 1):
        ack = "acked" if m.get("acked_at") else "NEW"
        vis = "HOME" if idx <= 2 else "open"
        print(f"  #{m['id']} [{vis},{ack}] {m['sender']} — {m['subject']}")
        print(f"      {m.get('summary', '')}")

    unapproved = [m for m in data.get("all_messages", []) if not m.get("approved")]
    print(f"\nUnapproved Triage Queue ({len(unapproved)}):")
    for m in unapproved:
        kind = m.get("kind", "email")
        print(f"  #{m['id']} [{kind}] [{fmt_ts(m.get('received_at'))}] {m['sender']} | {m['subject']}")


def cmd_add_situation(args):
    if len(args.reassurance) > 140:
        print(
            f"WARNING: reassurance is {len(args.reassurance)} chars (>140 may truncate on overview)",
            file=sys.stderr,
        )
    payload = {
        "title": args.title,
        "status_badge": args.badge,
        "reassurance": args.reassurance,
        "expires_at": parse_ts(args.expires, default_time="23:00"),
        "priority": 1 if args.urgent else 0,
    }
    headers = {"Remote-User": args.by} if args.by else {}
    _, res, _ = api_request("POST", "/api/family/situations", payload=payload, headers=headers)
    print(json.dumps(res, indent=2, ensure_ascii=False))


def cmd_add_event(args):
    payload = {
        "title": args.title,
        "starts_at": parse_ts(args.start, default_time="09:00"),
        "ends_at": parse_ts(args.end, default_time="10:00") if args.end else None,
        "notes": args.notes or "",
    }
    headers = {"Remote-User": args.by} if args.by else {}
    _, res, _ = api_request("POST", "/api/family/events", payload=payload, headers=headers)
    print(json.dumps(res, indent=2, ensure_ascii=False))


def cmd_birthdays(args):
    _, data, _ = api_request("GET", "/api/family/birthdays", timeout=10)
    if args.json:
        print(json.dumps(data, indent=2, ensure_ascii=False))
        return
    print(f"Saved Birthdays ({len(data)}):")
    for b in data:
        yr = f" (b. {b['birth_year']})" if b.get("birth_year") else ""
        tag = " [SELF]" if b.get("is_self") else ""
        note = f" — {b['notes']}" if b.get("notes") else ""
        print(f"  #{b['id']} {b['day']:02d}.{b['month']:02d} {b['name']}{yr}{tag}{note}")


def cmd_add_birthday(args):
    payload = {
        "name": args.name,
        "month": args.month,
        "day": args.day,
        "birth_year": args.year,
        "notes": args.notes or "",
        "is_self": bool(args.is_self),
    }
    headers = {"Remote-User": args.by} if args.by else {}
    _, res, _ = api_request("POST", "/api/family/birthdays", payload=payload, headers=headers)
    print(json.dumps(res, indent=2, ensure_ascii=False))


def cmd_add_message(args):
    payload = {
        "kind": args.kind,
        "sender": args.sender,
        "subject": args.subject,
        "summary": args.summary,
        "body": args.body if args.body is not None else args.summary,
        "received_at": parse_ts(args.received_at) if args.received_at else int(time.time()),
        "approved": bool(args.approved),
    }
    _, res, _ = api_request("POST", "/api/family/messages", payload=payload)
    print(json.dumps(res, indent=2, ensure_ascii=False))


def cmd_approve(args):
    status, _, _ = api_request(
        "POST",
        f"/api/family/messages/{args.id}/approve",
        payload={"approved": not args.unapprove},
    )
    print(f"OK (HTTP {status})")


def cmd_summary(args):
    status, _, _ = api_request(
        "POST",
        f"/api/family/messages/{args.id}/summary",
        payload={"summary": args.text},
    )
    print(f"OK (HTTP {status})")


def cmd_delete(args):
    plural = {
        "situation": "situations",
        "event": "events",
        "birthday": "birthdays",
        "message": "messages",
    }[args.kind]
    status, _, _ = api_request("DELETE", f"/api/family/{plural}/{args.id}")
    print(f"Deleted {args.kind} #{args.id} (HTTP {status})")


def cmd_screenshot(args):
    _, diag, _ = api_request("GET", "/api/family/diagnostics", timeout=10)
    if not diag.get("tablet_ws_connected"):
        sys.exit("Tablet WebSocket is OFFLINE; cannot capture a live screenshot.")
    if args.sync:
        api_request("POST", "/api/family/tablet/command", payload={"type": "sync_now"})
        time.sleep(args.sync_wait)
    api_request("POST", "/api/family/tablet/command", payload={"type": "request_screenshot"})
    time.sleep(args.wait)
    status, data, hdrs = api_request("GET", "/api/family/screenshot", raw=True, timeout=15)
    out_dir = os.path.dirname(os.path.abspath(args.output))
    if out_dir:
        os.makedirs(out_dir, exist_ok=True)
    with open(args.output, "wb") as f:
        f.write(data)
    print(f"Saved live screenshot ({len(data)} bytes, HTTP {status}) -> {args.output}")


def cmd_search_mail(args):
    payload = {"limit": args.limit}
    if args.query:
        payload["query"] = args.query
    if args.sender:
        payload["from"] = args.sender
    if args.subject:
        payload["subject"] = args.subject
    if args.since:
        payload["since"] = args.since
    if args.before:
        payload["before"] = args.before
    if args.max_body_chars:
        payload["max_body_chars"] = args.max_body_chars
    _, data, _ = api_request("POST", "/api/family/imap/search", payload=payload, timeout=30)
    if args.json:
        print(json.dumps(data, indent=2, ensure_ascii=False))
        return
    emails = data.get("emails", [])
    print(f"mailbox={data.get('mailbox')} total={data.get('total_matches')} returned={len(emails)}")
    for e in emails:
        print(f"  [{fmt_ts(e.get('received_at'))}] uid={e.get('uid')} {e.get('from_name')} <{e.get('from_email')}> | {e.get('subject')}")
        if args.full:
            print("-" * 60)
            print(e.get("body", ""))
            print("-" * 60)
        else:
            print(f"      {(e.get('snippet') or '')[:220]}")


def cmd_send_digest(_args):
    _, res, _ = api_request("POST", "/api/family/digest/send", timeout=35)
    print(json.dumps(res, indent=2, ensure_ascii=False))


def cmd_chat(args):
    if args.chat_cmd == "list":
        _, data, _ = api_request("GET", "/api/family/chat", timeout=10)
        if args.json:
            print(json.dumps(data, indent=2, ensure_ascii=False))
            return
        msgs = data.get("messages", []) if isinstance(data, dict) else data
        for m in msgs:
            print(f"  #{m['id']} [{fmt_ts(m.get('created_at'))}] {m['sender']}: {m['body']}")
    elif args.chat_cmd == "reply":
        _, res, _ = api_request("POST", "/api/family/chat/reply", payload={"body": args.text})
        print(json.dumps(res, indent=2, ensure_ascii=False))


def main():
    p = argparse.ArgumentParser(description="Dadboard local family API helper")
    sub = p.add_subparsers(dest="cmd", required=True)

    sp = sub.add_parser("diag", help="Instant WS/bundle/log diagnostics")
    sp.add_argument("--limit", type=int, default=15)
    sp.add_argument("--json", action="store_true")
    sp.set_defaults(func=cmd_diag)

    sp = sub.add_parser("overview", help="Board snapshot, telemetry, and triage queue")
    sp.add_argument("--unapproved", action="store_true", help="Only list unapproved emails")
    sp.add_argument("--json", action="store_true")
    sp.set_defaults(func=cmd_overview)

    sp = sub.add_parser("add-situation", help="Create a Pågående & Viktig card")
    sp.add_argument("--title", required=True)
    sp.add_argument("--badge", required=True)
    sp.add_argument("--reassurance", required=True)
    sp.add_argument("--expires", required=True, help="YYYY-MM-DD, ISO datetime, or unix ts")
    sp.add_argument("--by", default="Familie")
    sp.add_argument("--urgent", action="store_true", help="Pin above routine items with calm amber badge")
    sp.set_defaults(func=cmd_add_situation)

    sp = sub.add_parser("add-event", help="Create an I dag & Uken calendar event")
    sp.add_argument("--title", required=True)
    sp.add_argument("--start", required=True, help="ISO datetime (Europe/Oslo) or unix ts")
    sp.add_argument("--end", help="Optional end ISO datetime or unix ts")
    sp.add_argument("--notes", default="")
    sp.add_argument("--by", default="Familie")
    sp.set_defaults(func=cmd_add_event)

    sp = sub.add_parser("birthdays", help="List all recurring family/friend birthdays")
    sp.add_argument("--json", action="store_true")
    sp.set_defaults(func=cmd_birthdays)

    sp = sub.add_parser("add-birthday", help="Add a recurring birthday (shown 14 days upfront)")
    sp.add_argument("--name", required=True)
    sp.add_argument("--month", type=int, required=True)
    sp.add_argument("--day", type=int, required=True)
    sp.add_argument("--year", type=int, help="Optional birth year (shows turning age)")
    sp.add_argument("--notes", default="")
    sp.add_argument("--self", dest="is_self", action="store_true", help="Dad's own birthday (congrats on day itself only)")
    sp.add_argument("--by", default="Familie")
    sp.set_defaults(func=cmd_add_birthday)

    sp = sub.add_parser("add-message", help="Create a family_note, email, or sms message")
    sp.add_argument("--kind", default="family_note", choices=["family_note", "email", "sms"])
    sp.add_argument("--sender", required=True)
    sp.add_argument("--subject", required=True)
    sp.add_argument("--summary", required=True)
    sp.add_argument("--body")
    sp.add_argument("--received-at")
    sp.add_argument("--approved", action="store_true")
    sp.set_defaults(func=cmd_add_message)

    sp = sub.add_parser("approve", help="Approve (or unapprove) a message")
    sp.add_argument("id", type=int)
    sp.add_argument("--unapprove", action="store_true")
    sp.set_defaults(func=cmd_approve)

    sp = sub.add_parser("summary", help="Update a message summary")
    sp.add_argument("id", type=int)
    sp.add_argument("text")
    sp.set_defaults(func=cmd_summary)

    sp = sub.add_parser("delete", help="Delete a situation, event, birthday, or message")
    sp.add_argument("kind", choices=["situation", "event", "birthday", "message"])
    sp.add_argument("id", type=int)
    sp.set_defaults(func=cmd_delete)

    sp = sub.add_parser("screenshot", help="Capture a live PixelCopy JPEG from the tablet")
    sp.add_argument("output", help="Output JPEG path")
    sp.add_argument("--sync", action="store_true", help="Send sync_now before screenshot")
    sp.add_argument("--sync-wait", type=float, default=1.5)
    sp.add_argument("--wait", type=float, default=3.5)
    sp.set_defaults(func=cmd_screenshot)

    sp = sub.add_parser("search-mail", help="Read-only Gmail IMAP search")
    sp.add_argument("--query")
    sp.add_argument("--from", dest="sender")
    sp.add_argument("--subject")
    sp.add_argument("--since")
    sp.add_argument("--before")
    sp.add_argument("--limit", type=int, default=10)
    sp.add_argument("--max-body-chars", type=int)
    sp.add_argument("--full", action="store_true")
    sp.add_argument("--json", action="store_true")
    sp.set_defaults(func=cmd_search_mail)

    sp = sub.add_parser("send-digest", help="Send the weekly Dadboard digest email now to allowlisted recipients")
    sp.set_defaults(func=cmd_send_digest)

    sp = sub.add_parser("chat", help="Read or reply to tablet chat")
    chat_sub = sp.add_subparsers(dest="chat_cmd", required=True)
    cl = chat_sub.add_parser("list")
    cl.add_argument("--json", action="store_true")
    cr = chat_sub.add_parser("reply")
    cr.add_argument("text")
    sp.set_defaults(func=cmd_chat)

    args = p.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()

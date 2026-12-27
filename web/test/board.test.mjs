import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const rootDir = path.resolve(__dirname, "..");

import Core from "../app/board.js";

test("clock-skew guard switches from relative countdown to literal Norwegian dates when RTC < BUILD_EPOCH", () => {
  // Event: 2026-12-28T12:00:00Z
  const eventSec = Math.floor(Date.UTC(2026, 11, 28, 12, 0, 0) / 1000);

  // Trusted clock (2026-12-23T12:00:00Z -> 5 days before)
  const trustedNowMs = Date.UTC(2026, 11, 23, 12, 0, 0);
  assert.equal(Core.isClockTrusted(trustedNowMs), true);
  const rel = Core.formatEventWhen(eventSec, trustedNowMs);
  assert.match(rel, /^Om 5 dager/);

  // Untrusted RTC reset (2020-01-01)
  const resetNowMs = Date.UTC(2020, 0, 1, 0, 0, 0);
  assert.equal(Core.isClockTrusted(resetNowMs), false);
  const literal = Core.formatEventWhen(eventSec, resetNowMs);
  assert.doesNotMatch(literal, /Om \d+ dager/);
  assert.match(literal, /28\. desember/);
});

test("night dim schedule activates strictly between 23:00 and 06:30", () => {
  const mk = (h, m) => new Date(2026, 11, 23, h, m, 0);
  assert.equal(Core.isNightDimTime(mk(22, 59), 23, 6, 30), false);
  assert.equal(Core.isNightDimTime(mk(23, 0), 23, 6, 30), true);
  assert.equal(Core.isNightDimTime(mk(3, 15), 23, 6, 30), true);
  assert.equal(Core.isNightDimTime(mk(6, 29), 23, 6, 30), true);
  assert.equal(Core.isNightDimTime(mk(6, 30), 23, 6, 30), false);
  assert.equal(Core.isNightDimTime(mk(14, 0), 23, 6, 30), false);
});

test("validateBoardSnapshot rejects malformed or partial payloads (two-phase JSON protection)", () => {
  assert.equal(Core.validateBoardSnapshot(null).ok, false);
  assert.equal(Core.validateBoardSnapshot({}).ok, false);
  assert.equal(Core.validateBoardSnapshot({ content_hash: "short", situations: [], events: [], messages: [], tv_channels: [] }).ok, false);
  assert.equal(Core.validateBoardSnapshot({ content_hash: "0123456789abcdef", situations: "bad", events: [], messages: [], tv_channels: [] }).ok, false);
  assert.equal(Core.validateBoardSnapshot({ content_hash: "0123456789abcdef", situations: [], events: [], messages: [], tv_channels: [] }).ok, true);
});

test("formatTvStatus maps every state to calm Norwegian copy", () => {
  assert.equal(Core.formatTvStatus({ state: "live_tv" }), "Vanlig TV");
  assert.equal(Core.formatTvStatus({ state: "app", package: "no.nrk.tv", label: "NRK TV" }), "I app: NRK TV");
  assert.equal(Core.formatTvStatus({ state: "unreachable", detail: "timeout" }), "TV-boksen svarer ikke akkurat nå");
});

test("factory/index.html obeys zero-storage zero-network invariant", () => {
  const html = fs.readFileSync(path.join(rootDir, "factory", "index.html"), "utf8");
  assert.doesNotMatch(html, /localStorage|sessionStorage|indexedDB|fetch\(|XMLHttpRequest|WebSocket|http:\/\/|https:\/\//);
  assert.match(html, /Tavlen oppdaterer seg — alt er i orden/);
  assert.match(html, /Dadboard\.ready\("factory"\)/);
  assert.match(html, /Dadboard\.heartbeat\(\)/);
});

test("property test: formatEventWhen never throws or emits NaN/undefined for arbitrary timestamps", () => {
  let seed = 0x51a7c0de;
  const nextRand = () => {
    seed = (seed * 1664525 + 1013904223) >>> 0;
    return seed;
  };
  for (let i = 0; i < 500; i++) {
    const nowMs = (nextRand() % 2_500_000_000) * 1000;
    const evSec = nextRand() % 2_500_000_000;
    const out = Core.formatEventWhen(evSec, nowMs);
    assert.equal(typeof out, "string");
    assert.ok(out.length > 0);
    assert.doesNotMatch(out, /NaN|undefined|null/);
  }
});

test("app.js HTML has zero external CDN dependencies and obeys >=64px / >=80px CSS target sizes", () => {
  const html = fs.readFileSync(path.join(rootDir, "app", "index.html"), "utf8");
  const css = fs.readFileSync(path.join(rootDir, "app", "style.css"), "utf8");
  assert.doesNotMatch(html, /https?:\/\//);
  assert.doesNotMatch(css, /https?:\/\//);
  assert.match(css, /\.tv-btn\s*\{[^}]*min-height:\s*(6[4-9]|7[0-9]|8[0-9])px/);
  assert.match(css, /\.tv-escape\s*\{[^}]*min-height:\s*(6[4-9]|7[0-9]|8[0-9])px/);
  assert.match(css, /\.rail-tab\s*\{[^}]*min-height:\s*8[0-9]px/);
  assert.match(css, /\.btn-ack\s*\{[^}]*min-height:\s*6[4-9]px/);
  assert.match(css, /\.btn-chat-top\s*\{[^}]*min-height:\s*6[4-9]px/);
  assert.match(css, /\.btn-chat-send\s*\{[^}]*min-height:\s*6[4-9]px/);
  assert.match(css, /\.btn-chat-voice\s*\{[^}]*min-height:\s*6[4-9]px/);
  assert.match(css, /input,\s*textarea\s*\{[^}]*user-select:\s*text/);
});

test("chatWaitingCopy transitions calmly after 2 minutes and handles clock skew", () => {
  const nowSec = Math.floor(Date.UTC(2026, 11, 27, 15, 0, 0) / 1000);
  const nowMs = nowSec * 1000;
  assert.equal(Core.chatWaitingCopy(null, nowMs, false), null);
  assert.equal(Core.chatWaitingCopy({ sender: "assistant", created_at: nowSec }, nowMs, false), null);
  assert.equal(Core.chatWaitingCopy(null, nowMs, true), "Sender meldingen…");
  assert.equal(
    Core.chatWaitingCopy({ sender: "dad", created_at: nowSec - 30 }, nowMs, false),
    "Hjelperen tenker og svarer straks…"
  );
  assert.equal(
    Core.chatWaitingCopy({ sender: "dad", created_at: nowSec - 125 }, nowMs, false),
    "Meldingen er lagret, svaret kommer litt senere."
  );
  // Untrusted RTC falls back calmly to short waiting copy rather than negative/bogus elapsed time
  assert.equal(
    Core.chatWaitingCopy({ sender: "dad", created_at: nowSec - 500 }, Date.UTC(2020, 0, 1), false),
    "Hjelperen tenker og svarer straks…"
  );
});

test("two-phase JSON commit and per-quadrant error boundary in simulated DOM", () => {
  const elements = new Map();
  const mkEl = (id) => ({
    id,
    innerHTML: "",
    textContent: "",
    classes: new Set(),
    classList: {
      add(c) { this._s.add(c); },
      remove(c) { this._s.delete(c); },
      toggle(c, f) { if (f) this._s.add(c); else this._s.delete(c); },
      contains(c) { return this._s.has(c); }
    }
  });
  for (const id of [
    "night-dim", "ambient-date", "ambient-time", "sync-pill", "tv-status-pill",
    "btn-open-chat", "rail-tab-chat",
    "overview-grid", "focus-shell", "zone-situations", "zone-schedule",
    "zone-messages", "zone-tv", "focus-title", "focus-content"
  ]) {
    const el = mkEl(id);
    el.classList._s = el.classes;
    elements.set(id, el);
  }

  const ackedHashes = [];
  let readyVersion = null;
  const ctx = {
    Date,
    Math,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Error,
    JSON,
    location: { hostname: "v9.appassets.dadboard.internal" },
    setTimeout: () => 1,
    clearTimeout: () => {},
    setInterval: () => 1,
    document: {
      getElementById: (id) => elements.get(id) || null,
      querySelectorAll: () => [],
      addEventListener: () => {}
    },
    Dadboard: {
      ready: (v) => { readyVersion = v; },
      heartbeat: () => {},
      ackDataRender: (h) => { ackedHashes.push(h); },
      setNightDim: () => {}
    }
  };
  ctx.window = ctx;
  ctx.globalThis = ctx;

  vm.runInNewContext(fs.readFileSync(path.join(rootDir, "app", "board.js"), "utf8"), ctx);
  vm.runInNewContext(fs.readFileSync(path.join(rootDir, "app", "app.js"), "utf8"), ctx);

  assert.equal(readyVersion, "v9");
  assert.match(elements.get("sync-pill").textContent, /· v9$/);

  // 1. Valid snapshot -> ackDataRender MUST fire
  const valid = {
    generated_at: 1798000000,
    content_hash: "aaaa1111bbbb2222cccc3333dddd4444",
    night_dim_start_hour: 23,
    night_dim_end_hour: 6,
    night_dim_end_minute: 30,
    situations: [{ id: 1, title: "Oslo-tur 28. des", status_badge: "✓ Billett er allerede kjøpt", reassurance: "Alt er ordnet.", acked_at: null }],
    events: [{ id: 1, title: "Fly til Oslo", starts_at: 1798459200, notes: "" }],
    messages: [{ id: 1, sender: "Svein", summary: "Ringer kl. 19", body: "", acked_at: null }],
    tv_channels: [{ number: 1, name: "NRK1", logo_key: "nrk1" }]
  };
  assert.equal(ctx.DadboardApp.receiveBoardJson(JSON.stringify(valid)), true);
  assert.deepEqual(ackedHashes, ["aaaa1111bbbb2222cccc3333dddd4444"]);
  assert.match(elements.get("zone-situations").innerHTML, /Oslo-tur 28\. des/);
  // Without Dadboard.sendChat AND board.chat_messages, chat entry buttons stay hidden
  assert.equal(elements.get("btn-open-chat").classList.contains("hidden"), true);
  assert.equal(elements.get("rail-tab-chat").classList.contains("hidden"), true);

  // When both APK sendChat and server chat_messages are present, chat buttons appear
  ctx.Dadboard.sendChat = () => {};
  const withChat = structuredClone(valid);
  withChat.content_hash = "cccc1111dddd2222eeee3333ffff4444";
  withChat.chat_messages = [];
  assert.equal(ctx.DadboardApp.receiveBoardJson(JSON.stringify(withChat)), true);
  assert.equal(elements.get("btn-open-chat").classList.contains("hidden"), false);
  assert.equal(elements.get("rail-tab-chat").classList.contains("hidden"), false);
  ackedHashes.pop();

  // 2. Unparseable poison JSON -> MUST NOT ackDataRender, preserves previous board
  assert.equal(ctx.DadboardApp.receiveBoardJson("{broken json"), false);
  assert.equal(ackedHashes.length, 1);

  // 3. Single-quadrant corrupt item (non-string summary in messages) ->
  //    situations/schedule/tv STILL render cleanly, messages shows calm fallback,
  //    and ackDataRender MUST NOT fire so last_good_data.json is NOT overwritten!
  const partialBad = structuredClone(valid);
  partialBad.content_hash = "badbadbadbadbadbad";
  partialBad.messages = [{ id: 9, sender: "X", summary: 12345 }];
  assert.equal(ctx.DadboardApp.receiveBoardJson(JSON.stringify(partialBad)), false);
  assert.equal(ackedHashes.length, 1);
  assert.match(elements.get("zone-messages").innerHTML, /Kunne ikke vise dette feltet/);
  assert.match(elements.get("zone-situations").innerHTML, /Oslo-tur 28\. des/);
});

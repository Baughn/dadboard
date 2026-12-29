# Dadboard — Elder UX, Cognitive Ergonomics & Interaction Design

Designed specifically for an 84-year-old living alone who handles simple menus comfortably, struggles with **stateful navigation** and remembering whether an action is already done, and views the tablet both from **2–3 meters away (ambient glance)** and **0.5 meters away (standing touch)**.

---

## 1. Layout Decision: Fixed-Anchor 2-State Board (Evolving the "Hyperbolic Map")

### Why Literal 3-Size Hyperbolic Reflow Was Refined
The core intuition behind a hyperbolic map—**zero hidden state / continuous object permanence**—is exactly right. Turning *recall* ("where was TV?") into *recognition* ("TV is always bottom-right") removes navigation anxiety.

However, a literal 3-size fisheye/hyperbolic zoom backfires for older users:
1. **Spatial reflow breaks motor memory:** When expanding box A shifts boxes B, C, D, stable physical landmarks disappear ("everything jumped!").
2. **The 3rd "zoomed-out" size creates tiny, accidental-tap traps:** Targets below 48dp cause mis-taps and chaotic layout jumps.
3. **3 states create ambiguity:** "Do I tap again to enlarge more, or to close?"

### Converged Design: Fixed-Anchor 2-State Board (`1280 × 800 dp` Landscape)
- **Visual Language:**
  - High-contrast **warm paper** palette (`#FAF8F4` background, `#1A1A1A` primary text, crisp card borders & distinct semantic color-accent bars) — easier on aging eyes/astigmatism than pure dark mode.
  - **Night mode (`23:00–06:30`, server-configurable):** Dim screen to ~2% (keep display on with tap-to-wake; **no front-camera motion wake** — unreliable in dark Norwegian winter and feels intrusive).
  - **Viewing distances:** Ambient strip (day/date/clock) ≥36–48px readable from 2.5m; interactive standing touch finishes in **1–2 taps** (avoids "gorilla arm" fatigue).
  - **Touch hygiene:** Tap-only (no swipes, pinch-zoom, long-presses, or hidden scrollbars; large `Neste / Forrige` paging buttons where needed), **≥64–80dp targets**, **≥16dp gutters**, **400ms double-tap debounce**, and unmistakable tactile press animations on fast taps.
- **State 1 — Calm Overview (Default, 100% Spatial Constancy):**
  - **Top Ambient Strip:** Large Norwegian day/date/clock (*Mandag 28. des · 14:35*), **`▦ Sudoku`** button (NYTimes-style daily puzzles), optional **`💬 Spør hjelperen`** button (shown only when both APK and server support chat), and quiet sync freshness + bundle version indicator (`v8`).
  - **Fixed 2×2 Grid (~620 × 350 dp per quadrant):**
    1. *Top-Left (Hero):* **Pågående & Viktig** (Ongoing Situations)
    2. *Bottom-Left:* **I dag & Uken** (Today & This Week)
    3. *Top-Right:* **Meldinger & E-post** (Curated Emails & Family Notes, newest-approved first via `approved_at DESC`)
    4. *Bottom-Right:* **TV** (Quick channel buttons + live status)
- **State 2 — Focus Sheet (1 tap on any quadrant or `💬 Spør hjelperen`):**
  - Expands that view to ~75% of the screen while keeping the other zones pinned in a **fixed-order landmark rail of large ≥80dp labeled tabs** (never shrunken unreadable mini-widgets).
  - Always displays one identical, prominent return button in the same spot: **`← Tilbake til oversikt`**.
  - **Self-healing Idle Return:** Smoothly returns to Overview after **90 seconds** idle (**60 seconds** in TV focus, **5 minutes** in Chat focus, **15 minutes** in Daily Sudoku so Dad has plenty of time to think, with progress auto-saved in `localStorage`). The board is permanently stateless—he can never leave it stuck in a sub-screen.

---

## 2. Information Architecture for Memory & Dignity

Older users don't merely forget *that* an event exists—they forget **whether an action is already completed** (e.g., nearly buying a second plane ticket to Oslo). The board must feel like a dignified living-room bulletin board, never a medical monitor or nagging tracker.

### Five Semantic Surfaces
1. **Pågående saker (Ongoing Situations — Closed-Loop Status):**
   - Built to answer *"Trenger jeg å gjøre noe?"* at a glance.
   - Fixed 3-line structure:
     - Title: *Oslo-tur mandag 28. desember*
     - Unmistakable status badge: **`✓ Flybillett er bestilt`**
     - Reassurance line: *Alt er ordnet.*
   - **Mandatory auto-expiry timestamp** so stale cards disappear automatically and never erode trust.
2. **I dag & Kommende (Schedule):**
   - Anchored to *I dag* (prominent) and *Denne uken* with relative time (*I dag kl. 10:55 — Fly til Oslo (SK 4083)*).
   - If the tablet RTC ever resets (`clock < BUILD_EPOCH`), automatically fall back to literal calendar dates (`28. desember`) so nonsensical countdowns never appear.
3. **Viktig e-post (Curated Only — NEVER Raw Inbox):**
   - Raw email exposes Posten/BankID/SAS phishing scams on a trusted living-room screen.
   - Live read-only Gmail IMAP poller (`EXAMINE` every 3 min) enforces a **strict authenticated sender allowlist** (RFC 5322 `From:` + DMARC/DKIM verification) plus a **Fixer AI / Family triage queue** (`dismissed_emails` tombstones prevent junk from returning). Plain-Norwegian summaries appear in Overview; full text opens in Focus mode.
4. **Fra familien (Warm Presence):**
   - Short notes/updates from Svein & sister (*"Ringer deg kl. 19 — Svein"*). Newly published items surface at the top (`COALESCE(approved_at, received_at) DESC`).
5. **Spør hjelperen (Single-Stream Tablet Chat):**
   - One calm conversation thread backed by the **Fixer** agent (wakes within ~1s via `tablet-chat` trigger; can answer questions and add calendar items directly while posting an FYI to family Discord).
   - Top-pinned composer (so the Android on-screen keyboard with `adjustResize` never hides what he's typing), starter chips for common questions, optional **`🎤 Snakk`** dictation button (auto-mutes Altibox TV while listening), in-place sync without losing his draft, and calm 2-minute fallback copy if a reply takes a while.
   - *Voice field-test note (2026-12-27):* Android's built-in `SpeechRecognizer` cut off prematurely before Dad finished speaking; Gemini Live / push-to-talk audio transcription is under design review as the next iteration.

### Dignified "He Saw This" Confirmation
- Never show surveillance cues (*"Svein kan se dette"*) or nagging read-receipt prompts.
- On new critical items, show one calm, user-empowering button: **`✓ Fint, har sett det`** — framed as *tidying his own board* (dims the "NY" badge).
- On Svein & sister's web UI (`tsugumi`):
  - Show whether he tapped `Har sett det`.
  - Show coarse last-tap activity (*"Sist brukt kl. 18:40"*).
  - Show the read-only *Samtale fra tavlen* chat log.
  - Provide an on-demand **`PixelCopy` mirror ("What Dad sees right now")** for effortless phone coaching.

---

## 3. 90s-Style Stateless TV Control UX (Altibox Modell A)

90s TVs worked because pressing `1` *always* tuned NRK1 regardless of prior state. Altibox's Android TV UI leaks modal/app state into every button.

- **Outcome-First TV Panel (hide D-pad, Menu, Guide, Info from the main UI):**
  - 5 huge (≥80dp) tiles for his favorite channels (**NRK1, NRK2, TV 2, TVNorge, NRK3**) with crisp labels.
  - One always-visible friendly escape button: **`Tilbake til vanlig TV`** (never technical jargon like "Restart app").
  - Clear live status pill read back from ADB (`no.altibox.stb` vs. `no.nrk.tv` / `no.tv2.sumo` / standby).
  - **Volume:** Left to his physical armchair TV remote (Altibox `STREAM_MUSIC` stays at default **`6/15`** since it controls connected Bluetooth headphones; voice dictation temporarily lowers stream 3 to `0` and restores the exact saved volume automatically).
  - **Physical remote hygiene:** Tape/cover the unused `SOURCE/INPUT` button on his physical TV remote so he can't accidentally switch the TV to an empty HDMI port ("No Signal").
- **Stateless Macro Execution (Live via `:ops` WS-to-TCP ADB Tunnel):**
  - Tapping **NRK1** runs: wake if needed → `input keyevent KEYCODE_TV` (fires `GLOBAL_BUTTON` to `no.altibox.stb`, escaping NRK/YouTube/Settings/launcher) → pause → `KEYCODE_1`.
  - Shows immediate transitional visual feedback (*"Bytter til NRK1…"*) and **locks TV buttons for 2.5 seconds** to prevent panic-mashing; reconciles displayed status against actual device readback.
- **Wall Mounting Ergonomics:**
  - Mount along his natural walking path at comfortable **bifocal eye level** (mounting too high forces neck tilt; watch window glare).

---

## 4. Zero-Panic Degraded & Offline States

Never display blank white screens, Android error pages, stack traces, or scary red banners:
- **Internet / `tsugumi` unreachable:** Keep rendering the **last cached board** + ticking local clock. Show only a calm, non-blocking top-right pill: *"Sist oppdatert kl. 18:10 · Venter på nett"*.
- **Altibox box unreachable:** Rest of board unaffected; TV quadrant calmly reads *"TV-boksen svarer ikke akkurat nå"*.
- **`factory/` safe-mode fallback:** Always renders **Big Norwegian Clock + Date + "Tavlen oppdaterer seg — alt er i orden" + Svein & sister's phone numbers**, with zero network or storage calls.

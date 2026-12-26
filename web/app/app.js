(function () {
  var BUNDLE_VERSION = (typeof window !== "undefined" &&
    window.location &&
    typeof window.location.hostname === "string" &&
    window.location.hostname.indexOf(".appassets.dadboard.internal") !== -1)
      ? window.location.hostname.split(".")[0]
      : "v1";
  var DEBOUNCE_MS = 400;
  var IDLE_OVERVIEW_MS = 90000;
  var IDLE_TV_MS = 60000;
  var TV_LOCK_MS = 2500;

  var Core = window.DadboardCore;
  var state = {
    board: {
      generated_at: Math.floor(Date.now() / 1000),
      content_hash: "bootstrap",
      night_dim_start_hour: 23,
      night_dim_end_hour: 6,
      night_dim_end_minute: 30,
      situations: [],
      events: [],
      messages: [],
      tv_channels: [
        { number: 1, name: "NRK1", logo_key: "nrk1" },
        { number: 2, name: "NRK2", logo_key: "nrk2" },
        { number: 3, name: "TV 2", logo_key: "tv2" },
        { number: 4, name: "TVNorge", logo_key: "tvnorge" },
        { number: 5, name: "NRK3", logo_key: "nrk3" }
      ]
    },
    online: true,
    lastSyncMs: Date.now(),
    focusZone: null, // null = Overview; 'situations' | 'schedule' | 'messages' | 'tv'
    focusPage: 0,
    tvStatus: { state: "live_tv" },
    tvLockedUntilMs: 0,
    tvBusyLabel: null,
    tvTuningChannel: null,
    tvTuningEscape: false,
    lastTapMs: 0,
    idleTimer: null,
    nightAwakeUntilMs: 0
  };

  var ZONE_TITLES = {
    situations: "Pågående & Viktig",
    schedule: "I dag & Uken",
    messages: "Meldinger & E-post",
    tv: "TV"
  };

  function bridge() {
    return window.Dadboard || null;
  }

  function debouncedTap() {
    var now = Date.now();
    if (now - state.lastTapMs < DEBOUNCE_MS) return false;
    state.lastTapMs = now;
    if (bridge() && typeof bridge().onUserTap === "function") {
      try { bridge().onUserTap(); } catch (_) {}
    }
    resetIdleTimer();
    return true;
  }

  function resetIdleTimer() {
    if (state.idleTimer) {
      clearTimeout(state.idleTimer);
      state.idleTimer = null;
    }
    if (state.focusZone) {
      var timeoutMs = state.focusZone === "tv" ? IDLE_TV_MS : IDLE_OVERVIEW_MS;
      state.idleTimer = setTimeout(function () {
        state.focusZone = null;
        state.focusPage = 0;
        renderAll();
      }, timeoutMs);
    }
  }

  function renderClockAndNight() {
    var now = new Date();
    document.getElementById("ambient-date").textContent = Core.formatAmbientDate(now);
    document.getElementById("ambient-time").textContent = Core.formatClock(now);

    var pill = document.getElementById("sync-pill");
    var syncTime = Core.formatClock(new Date(state.lastSyncMs));
    if (state.online) {
      pill.textContent = "Oppdatert kl. " + syncTime + " · " + BUNDLE_VERSION;
      pill.classList.remove("offline");
    } else {
      pill.textContent = "Sist oppdatert kl. " + syncTime + " · Venter på nett · " + BUNDLE_VERSION;
      pill.classList.add("offline");
    }

    var shouldDim = Core.isNightDimTime(
      now,
      state.board.night_dim_start_hour,
      state.board.night_dim_end_hour,
      state.board.night_dim_end_minute
    ) && Date.now() >= state.nightAwakeUntilMs;

    var overlay = document.getElementById("night-dim");
    if (shouldDim) {
      overlay.classList.remove("hidden");
    } else {
      overlay.classList.add("hidden");
    }
    if (bridge() && typeof bridge().setNightDim === "function") {
      try { bridge().setNightDim(shouldDim); } catch (_) {}
    }
  }

  // Per-quadrant independent error boundaries:
  // If one quadrant throws on corrupt data, the other 3 still render cleanly.
  function renderBoundary(elId, fn) {
    var el = document.getElementById(elId);
    if (!el) return false;
    try {
      el.innerHTML = fn();
      return true;
    } catch (err) {
      el.innerHTML = '<div class="empty-calm">Kunne ikke vise dette feltet akkurat nå.</div>';
      return false;
    }
  }

  function renderSituationsHtml(limit, page) {
    var list = state.board.situations || [];
    if (!list.length) {
      return '<div class="empty-calm">Alt er i orden — ingen pågående saker.</div>';
    }
    var start = (page || 0) * limit;
    var slice = list.slice(start, start + limit);
    return slice.map(function (s) {
      if (typeof s.title !== "string" || typeof s.status_badge !== "string") {
        throw new Error("invalid situation item");
      }
      var acked = Boolean(s.acked_at);
      return (
        '<div class="card-sit">' +
          '<div class="sit-top">' +
            '<span class="sit-title">' + Core.escapeHtml(s.title) + '</span>' +
            (acked ? "" : '<span class="badge-new">NY</span>') +
          '</div>' +
          '<div><span class="badge-ok">' + Core.escapeHtml(s.status_badge) + '</span></div>' +
          '<div class="sit-reassurance">' + Core.escapeHtml(s.reassurance || "") + '</div>' +
          '<button class="btn-ack ' + (acked ? "acked" : "") + '" data-ack-kind="situation" data-ack-id="' + s.id + '" type="button">' +
            (acked ? "✓ Sett" : "✓ Fint, har sett det") +
          '</button>' +
        '</div>'
      );
    }).join("");
  }

  function renderScheduleHtml(limit, page) {
    var list = state.board.events || [];
    if (!list.length) {
      return '<div class="empty-calm">Ingen avtaler registrert de neste dagene.</div>';
    }
    var nowMs = Date.now();
    var start = (page || 0) * limit;
    var slice = list.slice(start, start + limit);
    return slice.map(function (ev) {
      if (typeof ev.title !== "string" || typeof ev.starts_at !== "number") {
        throw new Error("invalid event item");
      }
      return (
        '<div class="list-row">' +
          '<div>' +
            '<div class="row-main">' + Core.escapeHtml(ev.title) + '</div>' +
            '<div class="row-sub">' + Core.escapeHtml(Core.formatEventWhen(ev.starts_at, nowMs)) +
              (ev.notes ? " · " + Core.escapeHtml(ev.notes) : "") + '</div>' +
          '</div>' +
        '</div>'
      );
    }).join("");
  }

  function renderMessagesHtml(limit, page, showBody) {
    var list = state.board.messages || [];
    if (!list.length) {
      return '<div class="empty-calm">Ingen nye meldinger akkurat nå.</div>';
    }
    var start = (page || 0) * limit;
    var slice = list.slice(start, start + limit);
    return slice.map(function (m) {
      if (typeof m.summary !== "string") {
        throw new Error("invalid message item");
      }
      var acked = Boolean(m.acked_at);
      return (
        '<div class="list-row">' +
          '<div style="flex:1">' +
            '<div class="row-main">' + Core.escapeHtml(m.sender || "Familie") +
              (acked ? "" : ' <span class="badge-new">NY</span>') + '</div>' +
            '<div class="row-sub">' + Core.escapeHtml(m.summary) + '</div>' +
            (showBody && m.body && m.body !== m.summary
              ? '<div class="row-sub" style="margin-top:8px">' + Core.escapeHtml(m.body) + '</div>'
              : "") +
          '</div>' +
          '<button class="btn-ack ' + (acked ? "acked" : "") + '" data-ack-kind="message" data-ack-id="' + m.id + '" type="button">' +
            (acked ? "✓ Sett" : "✓ Fint, har sett det") +
          '</button>' +
        '</div>'
      );
    }).join("");
  }

  function renderTvHtml() {
    var channels = state.board.tv_channels || [];
    var locked = Date.now() < state.tvLockedUntilMs;
    var disabledAttr = locked ? " disabled" : "";
    var tiles = channels.slice(0, 6).map(function (ch) {
      var tuningThis = locked && String(state.tvTuningChannel) === String(ch.number);
      return (
        '<button class="tv-btn' + (tuningThis ? " is-tuning" : "") + '" data-tv-ch="' + ch.number + '" data-tv-name="' + Core.escapeHtml(ch.name) + '"' + disabledAttr + ' type="button">' +
          '<span>' + Core.escapeHtml(tuningThis ? (ch.name + " …") : ch.name) + '</span>' +
          '<span class="ch-num">' + (tuningThis ? "Bytter kanal…" : ("Kanal " + ch.number)) + '</span>' +
        '</button>'
      );
    }).join("");
    return (
      '<div class="tv-grid">' + tiles + '</div>' +
      '<button class="tv-escape' + (locked && state.tvTuningEscape ? " is-tuning" : "") + '" data-tv-escape="1"' + disabledAttr + ' type="button">' +
        (locked && state.tvBusyLabel ? Core.escapeHtml(state.tvBusyLabel) : "Tilbake til vanlig TV") +
      '</button>'
    );
  }

  function renderPager(totalItems, pageSize) {
    var totalPages = Math.max(1, Math.ceil(totalItems / pageSize));
    if (totalPages <= 1) return "";
    return (
      '<div class="pager-bar">' +
        '<button class="btn-page" data-page-delta="-1"' + (state.focusPage <= 0 ? " disabled" : "") + ' type="button">← Forrige</button>' +
        '<span style="font-size:22px">Side ' + (state.focusPage + 1) + ' av ' + totalPages + '</span>' +
        '<button class="btn-page" data-page-delta="1"' + (state.focusPage >= totalPages - 1 ? " disabled" : "") + ' type="button">Neste →</button>' +
      '</div>'
    );
  }

  function renderAll() {
    renderClockAndNight();

    var tvPill = document.getElementById("tv-status-pill");
    tvPill.textContent = (Date.now() < state.tvLockedUntilMs && state.tvBusyLabel)
      ? state.tvBusyLabel
      : Core.formatTvStatus(state.tvStatus);

    var overviewEl = document.getElementById("overview-grid");
    var focusEl = document.getElementById("focus-shell");

    if (!state.focusZone) {
      overviewEl.classList.remove("hidden");
      focusEl.classList.add("hidden");
      var ok1 = renderBoundary("zone-situations", function () { return renderSituationsHtml(1, 0); });
      var ok2 = renderBoundary("zone-schedule", function () { return renderScheduleHtml(3, 0); });
      var ok3 = renderBoundary("zone-messages", function () { return renderMessagesHtml(2, 0, false); });
      var ok4 = renderBoundary("zone-tv", function () { return renderTvHtml(); });
      return ok1 && ok2 && ok3 && ok4;
    } else {
      overviewEl.classList.add("hidden");
      focusEl.classList.remove("hidden");
      document.getElementById("focus-title").textContent = ZONE_TITLES[state.focusZone] || "";
      document.querySelectorAll(".rail-tab").forEach(function (btn) {
        btn.classList.toggle("active", btn.getAttribute("data-focus") === state.focusZone);
      });
      var okFocus = renderBoundary("focus-content", function () {
        if (state.focusZone === "situations") {
          return renderSituationsHtml(2, state.focusPage) + renderPager((state.board.situations || []).length, 2);
        }
        if (state.focusZone === "schedule") {
          return renderScheduleHtml(4, state.focusPage) + renderPager((state.board.events || []).length, 4);
        }
        if (state.focusZone === "messages") {
          return renderMessagesHtml(2, state.focusPage, true) + renderPager((state.board.messages || []).length, 2);
        }
        return renderTvHtml();
      });
      return okFocus;
    }
  }

  function handleAck(kind, id) {
    var list = kind === "situation" ? state.board.situations : state.board.messages;
    var nowSec = Math.floor(Date.now() / 1000);
    for (var i = 0; i < list.length; i++) {
      if (String(list[i].id) === String(id)) {
        list[i].acked_at = list[i].acked_at || nowSec;
      }
    }
    renderAll();
    var ackBtn = document.querySelector('[data-ack-kind="' + kind + '"][data-ack-id="' + id + '"]');
    if (ackBtn) {
      ackBtn.classList.add("just-acked");
    }
    if (bridge() && typeof bridge().ackItem === "function") {
      try { bridge().ackItem(kind, Number(id)); } catch (_) {}
    }
  }

  function lockTvButtons(label, channelNum, isEscape) {
    state.tvLockedUntilMs = Date.now() + 4500;
    state.tvBusyLabel = label;
    state.tvTuningChannel = channelNum || null;
    state.tvTuningEscape = Boolean(isEscape);
    renderAll();
    setTimeout(function () {
      if (Date.now() >= state.tvLockedUntilMs - 50) {
        state.tvLockedUntilMs = 0;
        state.tvBusyLabel = null;
        state.tvTuningChannel = null;
        state.tvTuningEscape = false;
        renderAll();
      }
    }, 4500);
  }

  // Instant tactile visual feedback on first finger contact (touchstart + pointerdown)
  // Kept visible for >=220ms so even a brief dry-finger tap is unmistakably confirmed.
  function markPressed(ev) {
    var btn = ev.target && ev.target.closest && ev.target.closest("button");
    if (btn && !btn.disabled) {
      btn.classList.add("is-pressed");
      setTimeout(function () {
        btn.classList.remove("is-pressed");
      }, 220);
    }
  }
  document.addEventListener("pointerdown", markPressed, { passive: true });
  document.addEventListener("touchstart", markPressed, { passive: true });

  document.addEventListener("click", function (ev) {
    if (ev.target && ev.target.id === "night-dim") {
      // Tap-to-wake during night mode for 2 minutes
      state.nightAwakeUntilMs = Date.now() + 120000;
      renderClockAndNight();
      return;
    }
    var target = ev.target.closest("button");
    if (!target) return;
    if (!debouncedTap()) return;

    if (target.id === "btn-back-overview") {
      setTimeout(function () {
        state.focusZone = null;
        state.focusPage = 0;
        resetIdleTimer();
        renderAll();
      }, 90);
      return;
    }
    var focus = target.getAttribute("data-focus");
    if (focus) {
      setTimeout(function () {
        state.focusZone = focus;
        state.focusPage = 0;
        resetIdleTimer();
        renderAll();
      }, 90);
      return;
    }
    var delta = target.getAttribute("data-page-delta");
    if (delta) {
      state.focusPage = Math.max(0, state.focusPage + Number(delta));
      renderAll();
      return;
    }
    var ackKind = target.getAttribute("data-ack-kind");
    if (ackKind) {
      handleAck(ackKind, target.getAttribute("data-ack-id"));
      return;
    }
    var tvCh = target.getAttribute("data-tv-ch");
    if (tvCh) {
      var name = target.getAttribute("data-tv-name") || ("kanal " + tvCh);
      lockTvButtons("Bytter til " + name + "…", tvCh, false);
      if (bridge() && typeof bridge().tvTune === "function") {
        try { bridge().tvTune(Number(tvCh)); } catch (_) {}
      }
      return;
    }
    if (target.getAttribute("data-tv-escape")) {
      lockTvButtons("Går til vanlig TV…", null, true);
      if (bridge() && typeof bridge().tvEscape === "function") {
        try { bridge().tvEscape(); } catch (_) {}
      }
    }
  });

  // Two-phase JSON commit entrypoint invoked by native :ops -> WebView
  window.DadboardApp = {
    receiveBoardJson: function (rawJson) {
      var parsed;
      try {
        parsed = typeof rawJson === "string" ? JSON.parse(rawJson) : rawJson;
      } catch (_) {
        // Poison JSON: preserve existing board and do NOT ackDataRender!
        return false;
      }
      var check = Core.validateBoardSnapshot(parsed);
      if (!check.ok) {
        return false;
      }
      var prevBoard = state.board;
      state.board = parsed;
      state.lastSyncMs = Date.now();
      var allClean = renderAll();
      if (allClean) {
        if (bridge() && typeof bridge().ackDataRender === "function") {
          bridge().ackDataRender(parsed.content_hash);
        }
        return true;
      } else {
        // One or more quadrants failed to render cleanly -> do NOT overwrite last_good_data.json
        state.board = prevBoard;
        return false;
      }
    },
    setOnline: function (isOnline) {
      state.online = Boolean(isOnline);
      renderClockAndNight();
    },
    setTvStatus: function (statusObj) {
      state.tvStatus = statusObj || { state: "unreachable" };
      state.tvLockedUntilMs = 0;
      state.tvBusyLabel = null;
      state.tvTuningChannel = null;
      state.tvTuningEscape = false;
      renderAll();
    },
    getState: function () {
      return state;
    }
  };

  renderAll();
  setInterval(renderClockAndNight, 5000);

  if (bridge() && typeof bridge().ready === "function") {
    bridge().ready(BUNDLE_VERSION);
  }
  setInterval(function () {
    if (bridge() && typeof bridge().heartbeat === "function") {
      bridge().heartbeat();
    }
  }, 10000);
})();

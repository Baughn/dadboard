// Pure, deterministic formatting, clock-skew guard, and night-dim logic.
// Shared by browser app (window.DadboardCore) and Node unit tests (module.exports).
(function (root) {
  // Build epoch: 2026-12-22T00:00:00Z — if device RTC resets below this,
  // suppress relative countdowns ("Om 6 dager") and show literal calendar dates.
  var BUILD_EPOCH_MS = 1797897600000;

  var DAYS_NO = ["Søndag", "Mandag", "Tirsdag", "Onsdag", "Torsdag", "Fredag", "Lørdag"];
  var MONTHS_SHORT_NO = ["jan", "feb", "mar", "apr", "mai", "jun", "jul", "aug", "sep", "okt", "nov", "des"];
  var MONTHS_LONG_NO = [
    "januar", "februar", "mars", "april", "mai", "juni",
    "juli", "august", "september", "oktober", "november", "desember"
  ];

  function pad2(n) {
    return n < 10 ? "0" + n : String(n);
  }

  function isClockTrusted(nowMs) {
    return typeof nowMs === "number" && Number.isFinite(nowMs) && nowMs >= BUILD_EPOCH_MS;
  }

  function formatAmbientDate(nowDate) {
    return DAYS_NO[nowDate.getDay()] + " " + nowDate.getDate() + ". " + MONTHS_SHORT_NO[nowDate.getMonth()];
  }

  function formatClock(nowDate) {
    return pad2(nowDate.getHours()) + ":" + pad2(nowDate.getMinutes());
  }

  function formatLiteralDate(epochSec, allDay) {
    var d = new Date(epochSec * 1000);
    var datePart = d.getDate() + ". " + MONTHS_LONG_NO[d.getMonth()];
    if (allDay) return datePart;
    return datePart + " kl. " + pad2(d.getHours()) + ":" + pad2(d.getMinutes());
  }

  function eventDayDiff(startsAtSec, nowMs) {
    var evDate = new Date(startsAtSec * 1000);
    var now = new Date(nowMs);
    var startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    var startOfEvDay = new Date(evDate.getFullYear(), evDate.getMonth(), evDate.getDate()).getTime();
    return Math.round((startOfEvDay - startOfToday) / 86400000);
  }

  function formatEventWhen(startsAtSec, nowMs, allDay) {
    var evDate = new Date(startsAtSec * 1000);
    if (!isClockTrusted(nowMs)) {
      return formatLiteralDate(startsAtSec, Boolean(allDay));
    }
    var diffDays = eventDayDiff(startsAtSec, nowMs);
    var shortDate = evDate.getDate() + ". " + MONTHS_SHORT_NO[evDate.getMonth()];

    if (allDay) {
      if (diffDays === 0) return "I dag · " + shortDate;
      if (diffDays === 1) return "I morgen · " + shortDate;
      if (diffDays === -1) return "I går · " + shortDate;
      if (diffDays > 1 && diffDays <= 14) {
        return "Om " + diffDays + " dager (" + shortDate + ")";
      }
      return formatLiteralDate(startsAtSec, true);
    }

    var hm = pad2(evDate.getHours()) + ":" + pad2(evDate.getMinutes());
    if (diffDays === 0) return "I dag kl. " + hm;
    if (diffDays === 1) return "I morgen kl. " + hm;
    if (diffDays > 1 && diffDays <= 14) {
      return "Om " + diffDays + " dager (" + shortDate + ")";
    }
    return formatLiteralDate(startsAtSec, false);
  }

  function isNightDimTime(nowDate, startHour, endHour, endMinute) {
    var mins = nowDate.getHours() * 60 + nowDate.getMinutes();
    var startMins = (startHour != null ? startHour : 23) * 60;
    var endMins = (endHour != null ? endHour : 6) * 60 + (endMinute != null ? endMinute : 30);
    if (startMins > endMins) {
      return mins >= startMins || mins < endMins;
    }
    return mins >= startMins && mins < endMins;
  }

  function validateBoardSnapshot(obj) {
    if (!obj || typeof obj !== "object") return { ok: false, reason: "not_object" };
    if (typeof obj.content_hash !== "string" || obj.content_hash.length < 8) {
      return { ok: false, reason: "missing_content_hash" };
    }
    if (!Array.isArray(obj.situations) || !Array.isArray(obj.events) ||
        !Array.isArray(obj.messages) || !Array.isArray(obj.tv_channels)) {
      return { ok: false, reason: "missing_required_arrays" };
    }
    return { ok: true };
  }

  function formatTvStatus(status) {
    if (!status || typeof status !== "object") return "TV klar";
    if (status.state === "live_tv") return "Vanlig TV";
    if (status.state === "app") return "I app: " + (status.label || status.package || "Ukjent");
    if (status.state === "standby") return "TV-boks i hvilemodus";
    if (status.state === "unreachable") return "TV-boksen svarer ikke akkurat nå";
    return "TV klar";
  }

  function escapeHtml(s) {
    return String(s == null ? "" : s).replace(/[&<>"']/g, function (c) {
      return { "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c];
    });
  }

  function formatChatTime(epochSec, nowMs) {
    if (typeof epochSec !== "number" || !Number.isFinite(epochSec)) return "";
    if (!isClockTrusted(nowMs)) {
      return formatLiteralDate(epochSec);
    }
    var msgDate = new Date(epochSec * 1000);
    var now = new Date(nowMs);
    var startOfToday = new Date(now.getFullYear(), now.getMonth(), now.getDate()).getTime();
    var startOfMsgDay = new Date(msgDate.getFullYear(), msgDate.getMonth(), msgDate.getDate()).getTime();
    var diffDays = Math.round((startOfMsgDay - startOfToday) / 86400000);
    var hm = pad2(msgDate.getHours()) + ":" + pad2(msgDate.getMinutes());
    if (diffDays === 0) return "I dag kl. " + hm;
    if (diffDays === -1) return "I går kl. " + hm;
    return formatLiteralDate(epochSec);
  }

  function chatWaitingCopy(latestMsg, nowMs, sending) {
    if (sending) return "Sender meldingen…";
    if (!latestMsg || latestMsg.sender !== "dad") return null;
    if (isClockTrusted(nowMs) && typeof latestMsg.created_at === "number") {
      var ageSec = Math.floor(nowMs / 1000) - latestMsg.created_at;
      if (ageSec >= 120) {
        return "Meldingen er lagret, svaret kommer litt senere.";
      }
    }
    return "Hjelperen tenker og svarer straks…";
  }

  var api = {
    BUILD_EPOCH_MS: BUILD_EPOCH_MS,
    isClockTrusted: isClockTrusted,
    formatAmbientDate: formatAmbientDate,
    formatClock: formatClock,
    formatLiteralDate: formatLiteralDate,
    eventDayDiff: eventDayDiff,
    formatEventWhen: formatEventWhen,
    formatChatTime: formatChatTime,
    chatWaitingCopy: chatWaitingCopy,
    isNightDimTime: isNightDimTime,
    validateBoardSnapshot: validateBoardSnapshot,
    formatTvStatus: formatTvStatus,
    escapeHtml: escapeHtml
  };

  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
  if (root) {
    root.DadboardCore = api;
  }
})(typeof window !== "undefined" ? window : globalThis);

// Pure, deterministic Daily Sudoku engine, fast MRV bitmask solver, and board helpers.
// Shared by browser app (window.DadboardSudoku) and Node unit tests (module.exports).
(function (root) {
  // Day 0 anchor: 2026-12-29 (UTC midnight day number)
  var SUDOKU_EPOCH_DAY = Math.floor(Date.UTC(2026, 11, 29) / 86400000);

  var DIFFICULTIES = [
    { key: "easy", label: "Lett", file: "puzzles/easy.js" },
    { key: "medium", label: "Middels", file: "puzzles/medium.js" },
    { key: "hard", label: "Vanskelig", file: "puzzles/hard.js" }
  ];

  // Precompute peer lists for each of the 81 cells (20 unique peers per cell)
  var PEERS = [];
  var CELL_ROW = new Int8Array(81);
  var CELL_COL = new Int8Array(81);
  var CELL_BOX = new Int8Array(81);

  for (var i = 0; i < 81; i++) {
    var r = Math.floor(i / 9);
    var c = i % 9;
    var b = Math.floor(r / 3) * 3 + Math.floor(c / 3);
    CELL_ROW[i] = r;
    CELL_COL[i] = c;
    CELL_BOX[i] = b;
  }

  for (var idx = 0; idx < 81; idx++) {
    var set = {};
    var rr = CELL_ROW[idx];
    var cc = CELL_COL[idx];
    var bb = CELL_BOX[idx];
    var list = [];
    for (var j = 0; j < 81; j++) {
      if (j === idx) continue;
      if (CELL_ROW[j] === rr || CELL_COL[j] === cc || CELL_BOX[j] === bb) {
        if (!set[j]) {
          set[j] = true;
          list.push(j);
        }
      }
    }
    PEERS.push(list);
  }

  function pad2(n) {
    return n < 10 ? "0" + n : String(n);
  }

  function getLocalDayKey(nowMs, isTrusted) {
    if (!isTrusted) return "default";
    var d = new Date(nowMs);
    return d.getFullYear() + "-" + pad2(d.getMonth() + 1) + "-" + pad2(d.getDate());
  }

  function getDailyIndex(nowMs, bankCount, isTrusted) {
    if (!bankCount || bankCount <= 0) return 0;
    if (!isTrusted) return 0;
    var d = new Date(nowMs);
    var localDayNum = Math.floor(Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()) / 86400000);
    var offset = localDayNum - SUDOKU_EPOCH_DAY;
    return ((offset % bankCount) + bankCount) % bankCount;
  }

  function extractPuzzle(bankStr, index) {
    if (typeof bankStr !== "string" || bankStr.length < 81) return null;
    var count = Math.floor(bankStr.length / 81);
    if (count <= 0) return null;
    var safeIdx = ((index % count) + count) % count;
    var p = bankStr.slice(safeIdx * 81, safeIdx * 81 + 81);
    return p.length === 81 ? p : null;
  }

  function popcount9(mask) {
    var c = 0;
    var m = mask;
    while (m) {
      m &= m - 1;
      c++;
    }
    return c;
  }

  // Fast bitmask MRV Sudoku solver.
  // Returns { count, solution } where count is capped at maxSolutions (default 1).
  function solveWithLimit(puzzle81, maxSolutions) {
    if (typeof puzzle81 !== "string" || puzzle81.length !== 81) {
      return { count: 0, solution: null };
    }
    var limit = maxSolutions || 1;
    var board = new Int8Array(81);
    var rowMask = new Int16Array(9);
    var colMask = new Int16Array(9);
    var boxMask = new Int16Array(9);
    var empties = [];

    for (var i = 0; i < 81; i++) {
      var ch = puzzle81.charCodeAt(i);
      if (ch === 48 || ch === 46) {
        board[i] = 0;
        empties.push(i);
      } else if (ch >= 49 && ch <= 57) {
        var digit = ch - 48;
        var bit = 1 << digit;
        var r = CELL_ROW[i];
        var c = CELL_COL[i];
        var b = CELL_BOX[i];
        if ((rowMask[r] & bit) || (colMask[c] & bit) || (boxMask[b] & bit)) {
          return { count: 0, solution: null };
        }
        board[i] = digit;
        rowMask[r] |= bit;
        colMask[c] |= bit;
        boxMask[b] |= bit;
      } else {
        return { count: 0, solution: null };
      }
    }

    var nEmpty = empties.length;
    var emptyIdx = new Int8Array(nEmpty);
    for (var k = 0; k < nEmpty; k++) emptyIdx[k] = empties[k];

    var foundCount = 0;
    var firstSolution = null;

    function dfs(pos) {
      if (pos === nEmpty) {
        foundCount++;
        if (!firstSolution) {
          var chars = new Array(81);
          for (var z = 0; z < 81; z++) chars[z] = String(board[z]);
          firstSolution = chars.join("");
        }
        return foundCount >= limit;
      }

      // Pick empty cell with fewest valid candidates (MRV heuristic)
      var bestPos = pos;
      var bestCell = emptyIdx[pos];
      var bestMask = 0;
      var bestCount = 10;

      for (var p = pos; p < nEmpty; p++) {
        var cell = emptyIdx[p];
        var used = rowMask[CELL_ROW[cell]] | colMask[CELL_COL[cell]] | boxMask[CELL_BOX[cell]];
        var avail = (~used) & 0x3FE; // bits 1..9
        if (avail === 0) return false;
        var cnt = popcount9(avail);
        if (cnt < bestCount) {
          bestCount = cnt;
          bestPos = p;
          bestCell = cell;
          bestMask = avail;
          if (cnt === 1) break;
        }
      }

      // Swap bestPos into pos
      emptyIdx[bestPos] = emptyIdx[pos];
      emptyIdx[pos] = bestCell;

      var r = CELL_ROW[bestCell];
      var c = CELL_COL[bestCell];
      var b = CELL_BOX[bestCell];
      var m = bestMask;

      while (m) {
        var bit = m & -m;
        m ^= bit;
        // Convert single bit (1<<d) to digit d in 1..9
        var d = 0;
        var tmp = bit;
        while (tmp > 1) {
          tmp >>= 1;
          d++;
        }
        board[bestCell] = d;
        rowMask[r] |= bit;
        colMask[c] |= bit;
        boxMask[b] |= bit;

        if (dfs(pos + 1)) {
          rowMask[r] ^= bit;
          colMask[c] ^= bit;
          boxMask[b] ^= bit;
          board[bestCell] = 0;
          emptyIdx[pos] = emptyIdx[bestPos];
          emptyIdx[bestPos] = bestCell;
          return true;
        }

        rowMask[r] ^= bit;
        colMask[c] ^= bit;
        boxMask[b] ^= bit;
        board[bestCell] = 0;
      }

      emptyIdx[pos] = emptyIdx[bestPos];
      emptyIdx[bestPos] = bestCell;
      return false;
    }

    dfs(0);
    return { count: foundCount, solution: firstSolution };
  }

  function solveSudoku(puzzle81) {
    return solveWithLimit(puzzle81, 1).solution;
  }

  function hasUniqueSolution(puzzle81) {
    var res = solveWithLimit(puzzle81, 2);
    return res.count === 1;
  }

  function findConflicts(values) {
    var conflicts = {};
    if (!Array.isArray(values) || values.length !== 81) return conflicts;
    for (var i = 0; i < 81; i++) {
      var v = values[i];
      if (!v) continue;
      var peers = PEERS[i];
      for (var p = 0; p < peers.length; p++) {
        var j = peers[p];
        if (values[j] === v) {
          conflicts[i] = true;
          conflicts[j] = true;
        }
      }
    }
    return conflicts;
  }

  function isSolved(values, solution81) {
    if (!Array.isArray(values) || values.length !== 81) return false;
    if (typeof solution81 === "string" && solution81.length === 81) {
      for (var i = 0; i < 81; i++) {
        if (values[i] !== Number(solution81.charAt(i))) return false;
      }
      return true;
    }
    // Fallback structural check if solution string not provided
    for (var k = 0; k < 81; k++) {
      if (values[k] < 1 || values[k] > 9) return false;
    }
    return Object.keys(findConflicts(values)).length === 0;
  }

  function countRemainingDigits(values) {
    var counts = [0, 9, 9, 9, 9, 9, 9, 9, 9, 9];
    if (!Array.isArray(values)) return counts;
    for (var i = 0; i < 81; i++) {
      var v = values[i];
      if (v >= 1 && v <= 9) {
        counts[v]--;
      }
    }
    return counts;
  }

  function prunePeerNotes(notes, cellIdx, digit) {
    if (!Array.isArray(notes) || !digit) return notes;
    var bit = 1 << digit;
    var peers = PEERS[cellIdx] || [];
    for (var i = 0; i < peers.length; i++) {
      notes[peers[i]] = (notes[peers[i]] || 0) & ~bit;
    }
    return notes;
  }

  function isPeer(cellA, cellB) {
    if (cellA == null || cellB == null || cellA < 0 || cellB < 0 || cellA >= 81 || cellB >= 81) {
      return false;
    }
    if (cellA === cellB) return false;
    return CELL_ROW[cellA] === CELL_ROW[cellB] ||
      CELL_COL[cellA] === CELL_COL[cellB] ||
      CELL_BOX[cellA] === CELL_BOX[cellB];
  }

  var api = {
    SUDOKU_EPOCH_DAY: SUDOKU_EPOCH_DAY,
    DIFFICULTIES: DIFFICULTIES,
    PEERS: PEERS,
    getLocalDayKey: getLocalDayKey,
    getDailyIndex: getDailyIndex,
    extractPuzzle: extractPuzzle,
    solveSudoku: solveSudoku,
    hasUniqueSolution: hasUniqueSolution,
    findConflicts: findConflicts,
    isSolved: isSolved,
    countRemainingDigits: countRemainingDigits,
    prunePeerNotes: prunePeerNotes,
    isPeer: isPeer
  };

  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
  if (root) {
    root.DadboardSudoku = api;
  }
})(typeof window !== "undefined" ? window : globalThis);

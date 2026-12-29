#!/usr/bin/env node
// Fetches 5,000 puzzles per difficulty (easy, medium, hard) from the Public Domain
// grantm/sudoku-exchange-puzzle-bank dataset, verifies every single puzzle has a
// unique solution via web/app/sudoku.js, and writes web/app/puzzles/{easy,medium,hard}.js.

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import Sudoku from "../web/app/sudoku.js";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const rootDir = path.resolve(__dirname, "..");
const outDir = path.join(rootDir, "web", "app", "puzzles");

const COUNT_PER_DIFF = 5000;
const BASE_URL = "https://raw.githubusercontent.com/grantm/sudoku-exchange-puzzle-bank/master";
const DIFFS = ["easy", "medium", "hard"];

fs.mkdirSync(outDir, { recursive: true });

for (const diff of DIFFS) {
  const url = `${BASE_URL}/${diff}.txt`;
  console.log(`Fetching ${diff}.txt ...`);
  const resp = await fetch(url);
  if (!resp.ok) {
    throw new Error(`HTTP ${resp.status} fetching ${url}`);
  }
  const text = await resp.text();
  const lines = text.split(/\r?\n/);

  const puzzles = [];
  const seen = new Set();
  const t0 = Date.now();
  let maxSolveMs = 0;

  for (const line of lines) {
    if (puzzles.length >= COUNT_PER_DIFF) break;
    if (!line.trim()) continue;
    const parts = line.trim().split(/\s+/);
    const grid = parts[1];
    if (!grid || !/^[0-9]{81}$/.test(grid)) continue;
    if (seen.has(grid)) continue;

    const s0 = performance.now();
    const unique = Sudoku.hasUniqueSolution(grid);
    const elapsed = performance.now() - s0;
    if (elapsed > maxSolveMs) maxSolveMs = elapsed;
    if (!unique) {
      console.warn(`Skipping non-unique puzzle in ${diff}: ${grid}`);
      continue;
    }

    seen.add(grid);
    puzzles.push(grid);
  }

  if (puzzles.length !== COUNT_PER_DIFF) {
    throw new Error(`Expected ${COUNT_PER_DIFF} puzzles for ${diff}, got ${puzzles.length}`);
  }

  // Pack 10 puzzles per line (810 chars/line, 500 lines) for clean git diffs & instant V8 parse
  const chunks = [];
  for (let i = 0; i < puzzles.length; i += 10) {
    chunks.push(`  "${puzzles.slice(i, i + 10).join("")}"`);
  }

  const js = [
    `// Source: grantm/sudoku-exchange-puzzle-bank (${diff}.txt, Unlicense / Public Domain).`,
    `// ${puzzles.length} verified unique-solution 9x9 puzzles (81 digits each, 0 = empty).`,
    `window.DadboardSudokuBanks = window.DadboardSudokuBanks || {};`,
    `window.DadboardSudokuBanks.${diff} = [`,
    chunks.join(",\n"),
    `].join("");`,
    ""
  ].join("\n");

  const outPath = path.join(outDir, `${diff}.js`);
  fs.writeFileSync(outPath, js, "utf8");
  const totalMs = Date.now() - t0;
  console.log(
    `Wrote ${outPath}: ${puzzles.length} puzzles (${(js.length / 1024).toFixed(1)} KB), ` +
    `verified unique in ${totalMs}ms (max single solve ${maxSolveMs.toFixed(2)}ms)`
  );
}

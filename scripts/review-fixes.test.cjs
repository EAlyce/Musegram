"use strict";
// 0.26.0 review fixes: isolated assertions (no client, no config writes).
// Run: node --test scripts/review-fixes.test.cjs
const fs = require("node:fs");
const path = require("node:path");
const assert = require("node:assert/strict");
const { test } = require("node:test");
const esbuild = require("esbuild");
const root = path.resolve(__dirname, "..");
const read = (p) => fs.readFileSync(path.join(root, p), "utf8");

function loadExtractCommandNames() {
  const src = read("src/utils/pluginManager.ts");
  const start = src.indexOf("function extractCommandNames");
  assert.ok(start >= 0, "extractCommandNames exists");
  const end = src.indexOf("\nfunction extractDescription", start);
  assert.ok(end > start, "extractCommandNames end marker");
  const fnSrc = src.slice(start, end);
  const { code } = esbuild.transformSync(fnSrc, { loader: "ts" });
  return eval(code + "\n;extractCommandNames;");
}

test("lazy registration: comment line does not drop next command (music_bot netease)", () => {
  const extract = loadExtractCommandNames();
  const cmds = extract(read("plugins-available/music_bot.ts"));
  assert.ok(cmds && cmds.includes("music_bot"), JSON.stringify(cmds));
  assert.ok(cmds.includes("netease"), "netease registered: " + JSON.stringify(cmds));
  const synthetic = "class X { cmdHandlers = {\n a: async () => {},\n // comment with, comma and } brace\n b: async () => {},\n /* block } comment */\n c: async () => {},\n}; }";
  assert.deepEqual(extract(synthetic), ["a", "b", "c"]);
  const inString = "class X { cmdHandlers = { a: async () => { const s = \"// not comment\"; }, b: async () => {} }; }";
  assert.deepEqual(extract(inString), ["a", "b"]);
});

test("git: every write command is ownerOnly, read commands are not", () => {
  const src = read("plugins-available/git.ts");
  const write = ["gitlogin","gitmerge","gitmergeall","gitstar","gitunstar","gitfork","gitclose","gitreopen","gitdeleterepo","gitgistcreate","gitgistedit","gitgistdelete"];
  const lines = src.split("\n");
  let cur = null; const owner = new Set(); const all = [];
  for (const l of lines) {
    const m = l.match(/^    (\w+): wrap\(/);
    if (m) { cur = m[1]; all.push(cur); }
    if (l.includes("}, true)") && cur) owner.add(cur);
  }
  for (const w of write) assert.ok(owner.has(w), w + " ownerOnly");
  assert.equal(owner.size, write.length, "no extra ownerOnly: " + [...owner]);
  assert.ok(all.length >= 28, "flat commands: " + all.length);
});

test("getstickers: dataDir defined inside downloadStickers scope", () => {
  const src = read("plugins-available/getstickers.ts");
  const idx = src.indexOf("private async downloadStickers");
  assert.ok(src.slice(idx, idx + 400).includes("createDirectoryInAssets"));
});

test("no @ts-nocheck left in plugins-available", () => {
  for (const f of fs.readdirSync(path.join(root, "plugins-available"))) {
    if (f.endsWith(".ts")) assert.ok(!read("plugins-available/" + f).includes("@ts-nocheck"), f);
  }
});

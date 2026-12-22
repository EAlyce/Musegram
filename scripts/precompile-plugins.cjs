'use strict';
/**
 * Precompile all .ts plugin files to .js with shared CJS helpers.
 * Run this script to generate the plugin cache.
 * Usage: node scripts/precompile-plugins.cjs
 */
let esbuild = null; // 懒加载：缓存全命中时不加载 esbuild 本体
const fs = require('node:fs');
const path = require('node:path');

const PROJECT_ROOT = path.join(__dirname, '..');
const PLUGIN_DIRS = [
  path.join(PROJECT_ROOT, 'plugins'),
  path.join(PROJECT_ROOT, 'src'),
];
const HELPERS_PATH = path.join(PROJECT_ROOT, 'scripts', 'cjs-helpers.js');
const CACHE_DIR = path.join(PROJECT_ROOT, '.plugin-cache');

// Read target from tsconfig.json
let target = 'es2020';
try {
  const tsconfig = JSON.parse(fs.readFileSync(path.join(PROJECT_ROOT, 'tsconfig.json'), 'utf8'));
  if (tsconfig.compilerOptions && tsconfig.compilerOptions.target) {
    target = tsconfig.compilerOptions.target;
  }
} catch {
  // fall back to es2020
}

function stripHelpers(code) {
  if (!code.startsWith('var __')) return code;
  // helpers 块以第一个非 __ 的 var 结束（xxx_exports）；压缩后全在一行，
  // 旧的按行正则会误切，故按 exports 标记定位。
  const m = /(?:^|;)var [A-Za-z_$][\w$]*_exports\s*=/.exec(code);
  if (m) return code.slice(m.index + (code[m.index] === ';' ? 1 : 0));
  const match = code.match(/^var [^_]/m);
  return match ? code.slice(match.index) : code;
}

function precompileFile(tsPath, relPath) {
  if (!esbuild) esbuild = require('esbuild');
  const source = fs.readFileSync(tsPath, 'utf8');
  const ext = path.extname(tsPath);
  const result = esbuild.transformSync(source, {
    loader: ext === '.tsx' ? 'tsx' : 'ts',
    target: target,
    format: 'cjs',
    sourcemap: false,
    minifyWhitespace: false,
    minifySyntax: true,
    sourcefile: tsPath,
  });

  // Strip the inline CJS helpers (only if present)
  let code = result.code;
  let helpersWereStripped = code.startsWith('var __');
  if (helpersWereStripped) {
    code = stripHelpers(code);
    // Prepend require for shared helpers
    const helpersRequire = `const { __create, __defProp, __getOwnPropDesc, __getOwnPropNames, __getProtoOf, __hasOwnProp, __defNormalProp, __export, __copyProps, __toESM, __toCommonJS, __publicField, __typeError, __accessCheck, __privateGet, __privateAdd, __privateSet, __privateMethod } = require(${JSON.stringify(HELPERS_PATH)});\n`;
    code = helpersRequire + code;
  }

  // Write to cache
  const cachePath = path.join(CACHE_DIR, relPath.replace(/\.ts$/, '.js'));
  fs.mkdirSync(path.dirname(cachePath), { recursive: true });
  fs.writeFileSync(cachePath, code, 'utf8');

  return cachePath;
}

function walk(dir, out) {
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    if (e.name === 'node_modules') continue;
    const full = path.join(dir, e.name);
    if (e.isDirectory()) walk(full, out);
    else if (/\.tsx?$/.test(e.name) && !e.name.endsWith('.d.ts')) out.push(full);
  }
  return out;
}

function main() {
  const t0 = Date.now();
  fs.mkdirSync(CACHE_DIR, { recursive: true });
  fs.copyFileSync(path.join(PROJECT_ROOT, 'scripts', 'cjs-helpers.js'),
    path.join(CACHE_DIR, 'cjs-helpers.js'));
  // 缓存格式版本：转译选项变更时全量重编，避免旧缓存长期命中
  const stamp = path.join(CACHE_DIR, ".version");
  const CACHE_VERSION = "4-syntax-only";
  let forceAll = true;
  try { forceAll = fs.readFileSync(stamp, "utf8") !== CACHE_VERSION; } catch {}
  let compiled = 0, skipped = 0, failed = 0;
  for (const dir of PLUGIN_DIRS) {
    if (!fs.existsSync(dir)) continue;
    for (const tsPath of walk(dir, [])) {
      const relPath = path.relative(PROJECT_ROOT, tsPath);
      const cachePath = path.join(CACHE_DIR, relPath.replace(/\.tsx?$/, '.js'));
      try {
        // 增量：缓存不旧于源文件则跳过（启动/reload 零转译）
        if (!forceAll && fs.statSync(cachePath).mtimeMs >= fs.statSync(tsPath).mtimeMs) { skipped++; continue; }
      } catch { /* 无缓存，编译 */ }
      try { precompileFile(tsPath, relPath); compiled++; }
      catch (err) { failed++; console.error(`  x ${relPath}: ${err.message}`); }
    }
  }
  if (!failed) fs.writeFileSync(stamp, CACHE_VERSION);
  console.log(`[precompile] compiled ${compiled}, cached ${skipped}, failed ${failed}, ${Date.now() - t0}ms`);
}

main();
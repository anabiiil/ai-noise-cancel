// Checks that the Arabic and English string trees in app/ui/strings.js match:
// the same keys, the same array lengths and the same {placeholder} names in
// every string. Run with: node app/dev/check-strings.mjs
// Exits 1 and lists every difference when they do not match.
import { readFileSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';

const file = process.argv[2] || join(dirname(fileURLToPath(import.meta.url)), '..', 'ui', 'strings.js');
const src = readFileSync(file, 'utf8');
// strings.js is a classic browser script whose top-level `const` is not a
// global property; evaluate it in a function and return the binding.
const STRINGS = new Function(`${src}\nreturn STRINGS;`)();

const problems = [];
const kind = (v) => (Array.isArray(v) ? 'array' : v === null ? 'null' : typeof v);
const placeholders = (s) => [...s.matchAll(/\{(\w+)\}/g)].map((m) => m[1]).sort().join(',');

function compare(a, b, path) {
  const ka = kind(a);
  const kb = kind(b);
  if (ka !== kb) {
    problems.push(`${path}: ar is ${ka}, en is ${kb}`);
    return;
  }
  if (ka === 'string') {
    if (!a.trim() || !b.trim()) problems.push(`${path}: empty string`);
    const [pa, pb] = [placeholders(a), placeholders(b)];
    if (pa !== pb) problems.push(`${path}: placeholders ar {${pa}} vs en {${pb}}`);
  } else if (ka === 'array') {
    if (a.length !== b.length) problems.push(`${path}: ar has ${a.length} items, en has ${b.length}`);
    for (let i = 0; i < Math.min(a.length, b.length); i++) compare(a[i], b[i], `${path}[${i}]`);
  } else if (ka === 'object') {
    for (const k of Object.keys(a)) {
      if (!(k in b)) problems.push(`${path}.${k}: missing in en`);
      else compare(a[k], b[k], `${path}.${k}`);
    }
    for (const k of Object.keys(b)) {
      if (!(k in a)) problems.push(`${path}.${k}: missing in ar`);
    }
  } else {
    problems.push(`${path}: unexpected ${ka}`);
  }
}

const langs = Object.keys(STRINGS).sort().join(',');
if (langs !== 'ar,en') problems.push(`languages: expected ar,en, found ${langs}`);
compare(STRINGS.ar, STRINGS.en, 'STRINGS');

if (problems.length) {
  console.error(`strings.js: ar and en differ (${problems.length}):`);
  for (const p of problems) console.error('  ' + p);
  process.exit(1);
}
console.log('strings.js: ar and en match.');

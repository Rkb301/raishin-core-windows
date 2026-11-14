// Static accessibility checks complement (and do not replace) native visual QA.
import { readFileSync, readdirSync } from 'node:fs';
import assert from 'node:assert/strict';
const css = readFileSync(new URL('../src/styles.css', import.meta.url), 'utf8');
const root = css.match(/:root\s*\{([^}]+)\}/s)?.[1];
assert(root, 'Theme token block is required');
const tokens = Object.fromEntries([...root.matchAll(/--([\w-]+):\s*([^;]+);/g)].map(m => [m[1], m[2].trim()]));
const resolve = key => tokens[key]?.startsWith('var(') ? resolve(tokens[key].slice(6, -1)) : tokens[key];
for (const match of css.matchAll(/var\(--([\w-]+)\)/g)) assert(tokens[match[1]], `Undefined token ${match[1]}`);
assert(!/#[\da-f]{3,8}\b/i.test(css.slice(css.indexOf('}', css.indexOf(':root')) + 1)), 'Palette literals belong only in :root');
for (const file of readdirSync(new URL('../src/', import.meta.url)).filter(name => name.endsWith('.css') && name !== 'styles.css')) {
  const componentCss = readFileSync(new URL(`../src/${file}`, import.meta.url), 'utf8');
  assert(!/#[\da-f]{3,8}\b/i.test(componentCss), `${file}: use semantic palette tokens`);
  const localRoles = new Set([...componentCss.matchAll(/--([\w-]+):/g)].map(match => match[1]));
  for (const match of componentCss.matchAll(/var\(--([\w-]+)\)/g)) assert(tokens[match[1]] || localRoles.has(match[1]), `${file}: undefined token ${match[1]}`);
}
const luminance = hex => {
  assert(/^#[\da-f]{6}$/i.test(hex), `Expected opaque RGB: ${hex}`);
  const rgb = [1, 3, 5].map(i => parseInt(hex.slice(i, i + 2), 16) / 255).map(v => v <= .04045 ? v / 12.92 : ((v + .055) / 1.055) ** 2.4);
  return rgb[0] * .2126 + rgb[1] * .7152 + rgb[2] * .0722;
};
const results = [];
function check(foreground, background, minimum = 4.5) {
  const a = luminance(resolve(foreground)), b = luminance(resolve(background));
  const ratio = (Math.max(a, b) + .05) / (Math.min(a, b) + .05);
  results.push({ foreground, background, ratio: +ratio.toFixed(2), minimum });
  assert(ratio >= minimum, `${foreground} on ${background}: ${ratio.toFixed(2)} < ${minimum}`);
}
for (const bg of ['background', 'surface', 'surface-elevated', 'surface-selected', 'surface-hover']) {
  for (const fg of ['text-primary', 'text-secondary', 'text-muted', 'accent-operator', 'accent-raishin', 'accent-tech', 'status-offline']) check(fg, bg);
  check('focus-ring', bg, 3);
}
for (const state of ['success', 'warning', 'error']) check(`status-${state}`, `surface-${state}`);
check('text-on-accent', 'accent-operator');
check('text-on-accent', 'accent-operator-strong');
check('border-control', 'surface-inset', 3);
const config = JSON.parse(readFileSync(new URL('../src-tauri/tauri.conf.json', import.meta.url), 'utf8'));
assert.equal(config.app.windows[0].backgroundColor.toUpperCase(), resolve('background').toUpperCase(), 'Native launch surface must match theme');
console.log(JSON.stringify({ checks: results.length, results }, null, 2));

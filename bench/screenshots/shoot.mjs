// Screenshots of the viewer (compose.yaml) at given places and zooms, once every tile is loaded.
// Usage: node shoot.mjs <viewer url> <source> <out dir> <views.json>
// views.json: [{ "name": "alps-z8", "lon": 10.5, "lat": 46.5, "zoom": 8 }, ...]
import { chromium } from 'playwright';
import { readFileSync } from 'node:fs';

const [viewer, source, out, viewsFile] = process.argv.slice(2);
const views = JSON.parse(readFileSync(viewsFile, 'utf8'));
const browser = await chromium.launch({ args: ['--use-angle=swiftshader', '--enable-unsafe-swiftshader'] });
const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
page.on('pageerror', (e) => console.error('page error:', e.message));
for (const v of views) {
  const url = `${viewer}/?source=${encodeURIComponent(source)}#${v.zoom}/${v.lat}/${v.lon}`;
  await page.goto('about:blank');
  const t = Date.now();
  await page.goto(url);
  await page.waitForFunction(() => window.viewerMap && window.viewerMap.loaded() && window.viewerMap.areTilesLoaded(),
    null, { timeout: 120000, polling: 250 });
  // Labels and fades settle after the last tile.
  await page.waitForTimeout(1500);
  await page.screenshot({ path: `${out}/${v.name}.png` });
  console.log(`${v.name}: ${Date.now() - t} ms`);
}
await browser.close();

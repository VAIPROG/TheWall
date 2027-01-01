// Exercise the MAIN-world bundle only. The default fixtures make no site requests.
// Set WALL_LIVE=1 to also smoke-test the public pages in fresh contexts.
import assert from "node:assert/strict";
import { chromium } from "playwright-core";
import manifest from "../extension/manifest.json" with { type: "json" };

const browser = await chromium.launch({
  executablePath: process.env.CHROMIUM_PATH || "/usr/bin/chromium",
});
try {
  const main = manifest.content_scripts.find(script => script.world === "MAIN");
  for (const pattern of main.matches) {
    const url = new URL("/", pattern).href;
    for (const live of process.env.WALL_LIVE === "1" ? [false, true] : [false]) {
      const page = await browser.newPage({ serviceWorkers: "block" });
      page.setDefaultTimeout(10000);
      if (!live) {
        await page.route("**/*", route => route.request().url() === url
          ? route.fulfill({ contentType: "text/html", body: "<!doctype html><body class='paint-layers'><canvas></canvas></body>" })
          : route.abort());
      }
      await page.addInitScript({ path: "dist/wall-core.js" });
      const response = await page.goto(url, { waitUntil: "domcontentloaded", timeout: 30000 });
      assert.ok(response?.ok(), url);
      assert.equal(new URL(page.url()).origin, new URL(url).origin);
      const panel = page.locator("#walldev-tool");
      await panel.waitFor({ state: "visible" });
      if (!live) {
        const dialogs = [];
        page.on("dialog", dialog => {
          dialogs.push(dialog.type());
          return dialog.dismiss();
        });
        await page.evaluate(() => {
          alert("test");
          if (confirm("test") !== false || prompt("test") !== null)
            throw new Error("Host dialogs lost synchronous cancellation");
        });
        assert.deepEqual(dialogs, ["alert", "confirm", "prompt"]);
      }
      for (const id of ["tp", "se", "ov"]) {
        await panel.locator(`.wp-tab[data-p="${id}"]`).click();
        assert.equal(await panel.locator(".wp-tab.active").getAttribute("data-p"), id);
      }
      // Upload locally, then reload inside the 800 ms autosave debounce.
      const png = await page.evaluate(() => {
        const canvas = document.createElement("canvas");
        canvas.width = 7;
        canvas.height = 5;
        canvas.getContext("2d").fillRect(0, 0, 7, 5);
        return canvas.toDataURL().split(",")[1];
      });
      const readout = panel.locator("#ov-card-readout").filter({ hasText: "7×5" });
      await panel.locator("#file-upload").setInputFiles({
        name: "sample.png", mimeType: "image/png", buffer: Buffer.from(png, "base64"),
      });
      await readout.waitFor({ state: "visible" });
      const before = await readout.textContent();
      await page.reload({ waitUntil: "domcontentloaded", timeout: 30000 });
      await readout.waitFor({ state: "visible", timeout: 5000 });
      assert.equal(await readout.textContent(), before);
      if (!live) {
        const rendered = page.locator("#walldev-overlay");
        await page.waitForFunction(() => document.querySelector("#walldev-overlay")?.naturalWidth === 7);
        const initial = await rendered.getAttribute("src");
        const encodes = await page.evaluate(async () => {
          const input = document.querySelector("#scale-input");
          const original = HTMLCanvasElement.prototype.toDataURL;
          let count = 0;
          HTMLCanvasElement.prototype.toDataURL = function (...args) {
            count++;
            return original.apply(this, args);
          };
          try {
            // Return to the cached size before the intermediate decode finishes.
            for (const scale of [100, 200, 100]) {
              input.value = String(scale);
              input.dispatchEvent(new Event("change"));
            }
            await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
            return count;
          } finally {
            HTMLCanvasElement.prototype.toDataURL = original;
          }
        });
        assert.equal(encodes, 0);
        assert.equal(await rendered.getAttribute("src"), initial);
        const scale = panel.locator("#scale-input");
        await scale.fill("200");
        await scale.dispatchEvent("change");
        await page.waitForFunction(() => document.querySelector("#walldev-overlay")?.naturalWidth === 14);
        await page.reload({ waitUntil: "domcontentloaded" });
        await readout.waitFor({ state: "visible" });
        assert.equal(await scale.inputValue(), "200");
        await page.waitForFunction(() => document.querySelector("#walldev-overlay")?.naturalWidth === 14);
        const slider = panel.locator("#scale-range");
        await slider.evaluate(el => {
          el.value = "300";
          el.dispatchEvent(new Event("input"));
          el.dispatchEvent(new Event("change"));
        });
        await page.reload({ waitUntil: "domcontentloaded" });
        await readout.waitFor({ state: "visible" });
        assert.equal(await slider.inputValue(), "300");
        await page.waitForFunction(() => document.querySelector("#walldev-overlay")?.naturalWidth === 21);
        await panel.locator("#btn-clear-overlay").click();
        await page.locator("#walldev-dialogs .wd-ok").click();
        await panel.locator("#ov-card-empty").waitFor({ state: "visible" });
        await page.reload({ waitUntil: "domcontentloaded" });
        await panel.waitFor({ state: "visible" });
        // Check the persisted record, since the empty card also appears before restore.
        const cleared = await page.evaluate(async () => new Promise((resolve, reject) => {
          const db = indexedDB.open("walldev");
          db.onerror = () => reject(db.error);
          db.onsuccess = () => {
            const get = db.result.transaction("kv").objectStore("kv").get("lastOverlay");
            get.onsuccess = () => resolve(get.result === undefined);
            get.onerror = () => reject(get.error);
            db.result.close();
          };
        }));
        assert.equal(cleared, true);
      }
      console.log("PASS", live ? "live" : "fixture", url);
      await page.close();
    }
  }
} finally {
  await browser.close();
}

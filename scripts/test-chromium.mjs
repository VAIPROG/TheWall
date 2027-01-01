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
          ? route.fulfill({ contentType: "text/html", body: "<!doctype html><body><canvas></canvas></body>" })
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
      console.log("PASS", live ? "live" : "fixture", url);
      await page.close();
    }
  }
} finally {
  await browser.close();
}

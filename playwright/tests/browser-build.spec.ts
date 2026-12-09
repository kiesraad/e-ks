// The browser build (see web/README.md): the application runs in a service
// worker and keeps its data, encrypted, in the browser itself.
//
// Run against a served `web/dist` with EKS_BROWSER_BUILD=1; the specs that
// need a login or the CSB section do not apply to it.

import { expect, type Page } from "@playwright/test";
import { startWithNewKey, test } from "./fixtures.ts";
import { ListDesignationPage } from "./pages/pg/listDesignationPage.ts";
import { OverviewPage } from "./pages/pg/overviewPage.ts";

test.describe("browser build", () => {
  test.skip(
    !process.env.EKS_BROWSER_BUILD,
    "needs the browser build (bin/build-web)",
  );

  // Record one change, so the audit log has a first entry.
  async function enterData(page: Page) {
    await new OverviewPage(page).linkGeneralInformation.click();
    const listDesignationPage = new ListDesignationPage(page);
    await listDesignationPage.selectStandalone.check();
    await listDesignationPage.buttonSaveAndNext.click();
    await page.waitForURL("/political-group/information*");
  }

  async function hasData(page: Page) {
    const response = await page.goto("/audit-log/1");
    return response?.status() === 200;
  }

  // The browser stops an idle worker on its own. Force that: the next page is
  // answered by a new instance, which starts from what is stored.
  async function restartWorker(page: Page, browserName: string) {
    await stopWorker(page, browserName);
    await page.goto("/");
    await page.locator("form.language-switch").waitFor();
  }

  async function stopWorker(page: Page, browserName: string) {
    if (browserName === "chromium") {
      const devtools = await page.context().newCDPSession(page);
      await devtools.send("ServiceWorker.enable");
      await devtools.send("ServiceWorker.stopAllWorkers");
    } else {
      // No such switch here; a replaced registration is a new instance too.
      await page.evaluate(async () => {
        const registration = await navigator.serviceWorker.getRegistration();
        await registration?.unregister();
      });
    }
  }

  test("keeps the data when the worker restarts", async ({
    noExistingData: page,
    browserName,
  }) => {
    await enterData(page);

    await restartWorker(page, browserName);

    expect(await hasData(page)).toBe(true);
  });

  test("works without a network", async ({
    noExistingData: page,
    browserName,
  }) => {
    test.skip(browserName !== "chromium", "cannot restart the worker offline");
    await page.context().setOffline(true);

    // A new instance has to load the application without the host as well.
    await restartWorker(page, browserName);
    await enterData(page);

    expect(await hasData(page)).toBe(true);
    const stylesheet = await page.evaluate(async () => {
      const response = await fetch("/static/index.css", { cache: "no-store" });
      return response.ok;
    });
    expect(stylesheet).toBe(true);
  });

  test("saves a form sent after the worker stopped", async ({
    noExistingData: page,
    browserName,
  }) => {
    test.skip(browserName !== "chromium", "cannot stop the worker");
    await new OverviewPage(page).linkGeneralInformation.click();
    const listDesignationPage = new ListDesignationPage(page);
    await listDesignationPage.selectStandalone.check();

    // The new instance has to get the key from the page that sends the form.
    const devtools = await page.context().newCDPSession(page);
    await devtools.send("ServiceWorker.enable");
    await devtools.send("ServiceWorker.stopAllWorkers");
    await listDesignationPage.buttonSaveAndNext.click();
    await page.waitForURL("/political-group/information*");

    expect(await hasData(page)).toBe(true);
  });

  test("shares the key with a second tab", async ({
    noExistingData: page,
    browserName,
  }) => {
    await enterData(page);

    const second = await page.context().newPage();
    await second.goto("/");
    await second.locator("form.language-switch").waitFor();
    await page.close();
    await restartWorker(second, browserName);

    expect(await hasData(second)).toBe(true);
  });

  test("asks for the key once no tab has it", async ({ page, browserName }) => {
    await page.goto("/");
    const key = await startWithNewKey(page);
    expect(key).toMatch(/^([A-HJ-NP-Z2-9]{4}-){5}[A-HJ-NP-Z2-9]{4}$/);
    await enterData(page);

    // What closing the browser does to sessionStorage.
    await page.evaluate(() => sessionStorage.clear());
    await stopWorker(page, browserName);
    await page.goto("/");

    await page.locator("#key").fill("AAAA-AAAA-AAAA-AAAA-AAAA-AAAA");
    await page.locator("#unlock").click();
    await expect(page.locator("#wrong")).toBeVisible();

    // As typed from paper: the case and the separators do not matter.
    await page.locator("#key").fill(key.toLowerCase().replaceAll("-", " "));
    await page.locator("#unlock").click();
    await page.locator("form.language-switch").waitFor();
    expect(await hasData(page)).toBe(true);
  });

  test("logs out, and starts over on request", async ({
    noExistingData: page,
  }) => {
    await enterData(page);

    await page.getByRole("button", { name: "Afmelden" }).click();
    await page.locator("#erase").click();
    await expect(page.locator("#erases")).toBeVisible();
    await startWithNewKey(page);

    expect(await hasData(page)).toBe(false);
  });

  test("asks for the key when a form is sent after logging out", async ({
    noExistingData: page,
  }) => {
    const second = await page.context().newPage();
    await second.goto("/");
    await new OverviewPage(second).linkGeneralInformation.click();
    const listDesignationPage = new ListDesignationPage(second);
    await listDesignationPage.selectStandalone.check();

    await page.getByRole("button", { name: "Afmelden" }).click();
    await page.locator("#locked").waitFor();
    await listDesignationPage.buttonSaveAndNext.click();

    await expect(second.locator("#locked")).toBeVisible();
  });

  test("stores nothing readable", async ({ noExistingData: page }) => {
    await enterData(page);

    const stored = await page.evaluate(
      () =>
        new Promise<string>((resolve) => {
          const open = indexedDB.open("eks");
          open.onsuccess = () => {
            const records = open.result
              .transaction("records")
              .objectStore("records");
            const values = records.getAll();
            values.onsuccess = () =>
              resolve(
                values.result
                  .map((value: Uint8Array) =>
                    new TextDecoder("latin1").decode(value),
                  )
                  .join("\n"),
              );
          };
        }),
    );

    expect(stored.length).toBeGreaterThan(0);
    // The event names its type in plain text when not encrypted.
    expect(stored).not.toContain("ListDesignation");
  });
});

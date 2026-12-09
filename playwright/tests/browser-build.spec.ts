// The browser build (see web/README.md): the application runs in a service
// worker and keeps its data, encrypted, in the browser itself.
//
// Run against a served `web/dist` with EKS_BROWSER_BUILD=1; the specs that
// need a login or the CSB section do not apply to it.

import { expect, type Locator, type Page } from "@playwright/test";
import { startWithNewKey, test } from "./fixtures.ts";
import { ListDesignationPage } from "./pages/pg/listDesignationPage.ts";
import { OverviewPage } from "./pages/pg/overviewPage.ts";
import { SelectElectionPage } from "./pages/pg/selectElectionPage.ts";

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
    // Erased at once: a reload does not ask for the key again.
    await page.locator("#fresh").waitFor();
    await page.reload();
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

  test("goes on when the browser has closed the database", async ({
    noExistingData: page,
    browserName,
  }) => {
    test.skip(browserName !== "chromium", "cannot clear the storage");
    await enterData(page);

    // What clearing the site's data in the browser does while the worker runs.
    const devtools = await page.context().newCDPSession(page);
    await devtools.send("Storage.clearDataForOrigin", {
      origin: new URL(page.url()).origin,
      storageTypes: "indexeddb",
    });

    // The data is gone, the key is not: the application starts empty.
    await expect(async () => {
      const response = await page.goto("/");
      expect(response?.status()).toBe(200);
      await expect(new SelectElectionPage(page).buttonContinue).toBeVisible({
        timeout: 500,
      });
    }).toPass({ timeout: 5000 });
    await new SelectElectionPage(page).buttonContinue.click();
    await enterData(page);
    await restartWorker(page, browserName);
    expect(await hasData(page)).toBe(true);
  });

  test("offers to start over when what is stored is damaged", async ({
    noExistingData: page,
    browserName,
  }) => {
    await enterData(page);
    await page.evaluate(() => sessionStorage.clear());
    await stopWorker(page, browserName);

    // A database without the record store.
    await page.evaluate(
      () =>
        new Promise((resolve, reject) => {
          const gone = indexedDB.deleteDatabase("eks");
          gone.onerror = reject;
          gone.onsuccess = () => {
            const open = indexedDB.open("eks", 1);
            open.onerror = reject;
            open.onsuccess = () => {
              open.result.close();
              resolve(null);
            };
          };
        }),
    );
    await page.goto("/");

    await expect(page.locator("#broken")).toBeVisible();
    await startWithNewKey(page);
    expect(await hasData(page)).toBe(false);
  });

  // An application file that is damaged.
  async function damageApplication(page: Page) {
    await page.evaluate(async () => {
      const [name] = await caches.keys();
      const cache = await caches.open(name);
      await cache.put("/eks_web_bg.wasm", new Response("damaged"));
    });
  }

  test("takes the application from the host when its copy is damaged", async ({
    noExistingData: page,
    browserName,
  }) => {
    test.skip(browserName !== "chromium", "a new worker has a new cache");
    await enterData(page);
    await damageApplication(page);

    await restartWorker(page, browserName);

    expect(await hasData(page)).toBe(true);
  });

  test("offers a way out when the application cannot start", async ({
    noExistingData: page,
    browserName,
  }) => {
    test.skip(browserName !== "chromium", "cannot reach into the worker");
    await enterData(page);
    const [worker] = page.context().serviceWorkers();
    await worker.evaluate(() => {
      Object.assign(self, { start: () => Promise.reject(new Error("test")) });
      // biome-ignore lint/security/noGlobalEval: the instance is not a property
      globalThis.eval("app = undefined");
    });
    await page.goto("/");

    // The start page gives up, and logs out without the application.
    await page.locator("#logout").click();
    await page.locator("#logout").waitFor();
    await stopWorker(page, browserName);
    await page.goto("/");

    await expect(page.locator("#locked")).toBeVisible();
  });

  // Ways in which what is stored can be damaged.
  const DAMAGE = [
    "newer version",
    "other store",
    "junk values",
    "junk check",
    "huge value",
    "missing event",
    "odd key",
  ];

  async function damage(page: Page, kind: string) {
    await page.evaluate(async (kind) => {
      const done = <T>(request: IDBRequest<T>) =>
        new Promise<T>((resolve, reject) => {
          request.onsuccess = () => resolve(request.result);
          request.onerror = () => reject(request.error);
        });

      if (kind === "newer version" || kind === "other store") {
        await done(indexedDB.deleteDatabase("eks"));
        const newer = kind === "newer version";
        const open = indexedDB.open("eks", newer ? 2 : 1);
        open.onupgradeneeded = () =>
          open.result.createObjectStore(newer ? "records" : "other");
        (await done(open)).close();
        return;
      }

      const database = await done(indexedDB.open("eks"));
      const transaction = database.transaction("records", "readwrite");
      const store = transaction.objectStore("records");
      const keys = (await done(store.getAllKeys())) as string[];
      const events = keys.filter((key) => key.startsWith("event/")).sort();
      if (kind === "junk values") {
        for (const key of keys) {
          store.put("junk", key);
        }
      } else if (kind === "junk check") {
        store.put(new Uint8Array(40), "check");
      } else if (kind === "huge value") {
        store.put(1e12, events[0]);
      } else if (kind === "missing event") {
        store.delete(events[0]);
      } else {
        store.put({ odd: true }, 5);
      }
      await new Promise((resolve) => {
        transaction.oncomplete = resolve;
      });
      database.close();
    }, kind);
  }

  test("can always start over, however damaged what is stored", async ({
    noExistingData: page,
    browserName,
  }) => {
    test.slow();
    const newKey = page.locator("#fresh");
    const keyPrompt = page.locator("#locked");
    // Of the application, or of the start page when it is stuck.
    const logout = page.getByRole("button", { name: "Afmelden" });

    for (const kind of DAMAGE) {
      await test.step(kind, async () => {
        await enterData(page);
        await page.goto("/");
        await enterData(page);
        await stopWorker(page, browserName);
        await damage(page, kind);
        await page.goto("/");

        const shown = (screens: Locator) =>
          expect(screens.filter({ visible: true }).first()).toBeVisible();
        await shown(newKey.or(keyPrompt).or(logout));
        if (await logout.isVisible()) {
          await logout.click();
          await shown(newKey.or(keyPrompt));
        }
        if (await keyPrompt.isVisible()) {
          await page.locator("#erase").click();
        }
        await startWithNewKey(page);
        expect(await hasData(page)).toBe(false);
        await page.goto("/");
      });
    }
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

// Shown when the worker cannot answer: on the first visit, when it is not
// installed, and for a page the application fails on. It installs the worker
// and loads the page again, which the application then answers: with its key
// page first (see src/app/browser/key.rs).

const TEXTS = {
  nl: {
    loading: "Bezig met laden…",
    unsupported:
      "Deze browser wordt niet ondersteund. Gebruik een recente versie van Chrome, Edge, Firefox of Safari, niet in een privévenster.",
    download: "De toepassing kon niet worden gedownload. Controleer de internetverbinding en laad de pagina opnieuw.",
    failed: "De toepassing kon niet worden gestart. Laad de pagina opnieuw.",
    reloads: "Deze pagina kon niet worden geladen.",
    escape:
      "Helpt opnieuw laden niet? Ga naar de startpagina, of meld u af: daarna kunt u uw sleutel opnieuw invoeren of alle gegevens wissen.",
    home: "Naar de startpagina",
    logout: "Afmelden",
  },
  en: {
    loading: "Loading…",
    unsupported:
      "This browser is not supported. Use a recent version of Chrome, Edge, Firefox or Safari, not in a private window.",
    download: "The application could not be downloaded. Check the internet connection and reload the page.",
    failed: "The application could not be started. Reload the page.",
    reloads: "This page could not be loaded.",
    escape:
      "Does reloading not help? Go to the start page, or sign out: after that you can enter your key again or erase all data.",
    home: "To the start page",
    logout: "Sign out",
  },
};
const LANGUAGE = navigator.language.startsWith("nl") ? "nl" : "en";
const TEXT = TEXTS[LANGUAGE];

const $ = (id) => document.getElementById(id);

// With `stuck`, a failure that may not pass: show the ways out as well.
function status(text, stuck = false) {
  $("status").textContent = text;
  $("escape").hidden = !stuck;
}

function fail(error) {
  console.error(error);
  status(TEXT.failed, true);
}

// The worker answered with this page: the application failed on the one asked for.
const FAILED = Boolean(navigator.serviceWorker?.controller);
const RELOADS = "eks-boot-reloads";

// Gives up on a page the application keeps failing on.
function reload() {
  if (FAILED) {
    const now = Date.now();
    let reloads = [];
    try {
      reloads = JSON.parse(sessionStorage.getItem(RELOADS)).filter((time) => now - time < 60_000);
    } catch {
      // Nothing kept yet, or not what this page wrote.
    }
    if (reloads.length >= 3) {
      status(TEXT.reloads, true);
      return;
    }
    sessionStorage.setItem(RELOADS, JSON.stringify([...reloads, now]));
  }
  location.reload();
}

// Works without the application: every tab forgets the key, so the key page
// answers, which can erase everything.
async function logout() {
  // `KEY` is from key.js.
  sessionStorage.removeItem(KEY);
  try {
    const { active } = await navigator.serviceWorker.ready;
    await new Promise((resolve, reject) => {
      const { port1, port2 } = new MessageChannel();
      port1.onmessage = resolve;
      active.postMessage("lock", [port2]);
      // A worker the browser replaced or stopped never answers.
      setTimeout(() => reject(new Error("no answer from the worker")), 30_000);
    });
  } finally {
    location.assign("/");
  }
}

async function boot() {
  document.documentElement.lang = LANGUAGE;
  for (const element of document.querySelectorAll("[data-text]")) {
    element.textContent = TEXT[element.dataset.text];
  }
  $("logout").addEventListener("click", () => logout().catch(console.error));
  status(TEXT.loading);

  if (!("serviceWorker" in navigator)) {
    status(TEXT.unsupported);
    return;
  }

  const registration = await navigator.serviceWorker.register("/sw.js");
  // The install downloads the whole application; a failed one never gets ready.
  registration.installing?.addEventListener("statechange", (event) => {
    if (event.target.state === "redundant") {
      status(TEXT.download);
    }
  });
  await navigator.serviceWorker.ready;
  reload();
}

boot().catch(fail);

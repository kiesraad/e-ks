// Shown when the worker cannot answer yet: on the first visit, when it is not
// installed, and whenever no tab has the key of the stored data (see key.js).
// The user gets a new key here or enters theirs; then a reload lets the worker
// answer this page.

const TEXTS = {
  nl: {
    loading: "Bezig met laden…",
    unsupported:
      "Deze browser wordt niet ondersteund. Gebruik een recente versie van Chrome, Edge, Firefox of Safari, niet in een privévenster.",
    download: "De toepassing kon niet worden gedownload. Controleer de internetverbinding en laad de pagina opnieuw.",
    failed: "De toepassing kon niet worden gestart. Laad de pagina opnieuw.",
    reloads: "De toepassing kon niet worden gestart. Sluit dit tabblad en probeer het opnieuw.",
    freshTitle: "Uw sleutel",
    freshIntro:
      "Deze toepassing werkt volledig in uw browser. Wat u invoert, wordt versleuteld op dit apparaat opgeslagen en niet verstuurd.",
    freshKeep:
      "Hieronder staat de sleutel van uw gegevens. Bewaar die goed: nadat u de browser heeft gesloten of u heeft afgemeld, heeft u de sleutel nodig om verder te werken. De sleutel wordt nergens bewaard en kan niet worden hersteld.",
    copy: "Sleutel kopiëren",
    copied: "Gekopieerd",
    erases: "Als u start, worden de gegevens die nu in deze browser zijn opgeslagen definitief gewist.",
    saved: "Ik heb de sleutel bewaard",
    start: "Starten",
    back: "Terug",
    lockedTitle: "Voer uw sleutel in",
    lockedIntro:
      "In deze browser zijn versleutelde gegevens opgeslagen. Voer de sleutel in die u bij de start heeft gekregen om verder te werken.",
    wrong: "Deze sleutel is niet juist. Controleer de sleutel en probeer het opnieuw.",
    key: "Sleutel",
    unlock: "Verder",
    lost: "Heeft u de sleutel niet meer? Dan kunt u alleen opnieuw beginnen. De opgeslagen gegevens worden dan gewist.",
    erase: "Alle gegevens wissen en opnieuw beginnen",
  },
  en: {
    loading: "Loading…",
    unsupported:
      "This browser is not supported. Use a recent version of Chrome, Edge, Firefox or Safari, not in a private window.",
    download: "The application could not be downloaded. Check the internet connection and reload the page.",
    failed: "The application could not be started. Reload the page.",
    reloads: "The application could not be started. Close this tab and try again.",
    freshTitle: "Your key",
    freshIntro:
      "This application runs entirely in your browser. What you enter is stored encrypted on this device and is not sent anywhere.",
    freshKeep:
      "Below is the key of your data. Keep it safe: after you close the browser or sign out, you need the key to continue. The key is not stored anywhere and cannot be recovered.",
    copy: "Copy key",
    copied: "Copied",
    erases: "When you start, the data that is now stored in this browser is erased for good.",
    saved: "I have saved the key",
    start: "Start",
    back: "Back",
    lockedTitle: "Enter your key",
    lockedIntro:
      "This browser holds encrypted data. Enter the key you were given at the start to continue.",
    wrong: "This key is not correct. Check the key and try again.",
    key: "Key",
    unlock: "Continue",
    lost: "No longer have the key? Then you can only start over. The stored data is erased.",
    erase: "Erase all data and start over",
  },
};
// The language chosen in the application is stored encrypted: not known here.
const LANGUAGE = navigator.language.startsWith("nl") ? "nl" : "en";
const TEXT = TEXTS[LANGUAGE];

const $ = (id) => document.getElementById(id);

// Show one of the three parts of the page: "status", "fresh" or "locked".
function show(part) {
  for (const id of ["status", "fresh", "locked"]) {
    $(id).hidden = id !== part;
  }
}

function status(text) {
  $("status").textContent = text;
  show("status");
}

function fail(error) {
  console.error(error);
  status(TEXT.failed);
}

// No I, O, 0 or 1: easy to mix up when read from paper.
const ALPHABET = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

// 24 characters of 5 bits: 120 bits, shown in groups of four.
function randomKey() {
  const bytes = crypto.getRandomValues(new Uint8Array(24));
  // 256 is a multiple of 32, so every character is as likely as the others.
  const characters = Array.from(bytes, (byte) => ALPHABET[byte % 32]).join("");
  return characters.match(/.{4}/g).join("-");
}

// What the tab keeps and the application encrypts with: never the key itself.
async function derive(key) {
  const text = `e-KS browser key:${key.toUpperCase().replace(/[^A-Z0-9]/g, "")}`;
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  return Array.from(new Uint8Array(digest), (byte) => byte.toString(16).padStart(2, "0")).join("");
}

// Send `message` to the worker (sw.js); resolves with its answer.
const ask = (worker, message) =>
  new Promise((resolve) => {
    const { port1, port2 } = new MessageChannel();
    port1.onmessage = ({ data }) => resolve(data);
    worker.postMessage(message, [port2]);
  });

// A forced reload bypasses the worker and lands here again, so this page may
// reload more than once; it gives up when that keeps happening.
const RELOADS = "eks-boot-reloads";

function reload() {
  const now = Date.now();
  const reloads = JSON.parse(sessionStorage.getItem(RELOADS) ?? "[]").filter(
    (time) => now - time < 10_000,
  );
  if (reloads.length >= 3) {
    status(TEXT.reloads);
    return;
  }
  sessionStorage.setItem(RELOADS, JSON.stringify([...reloads, now]));
  location.reload();
}

async function boot() {
  document.documentElement.lang = LANGUAGE;
  for (const element of document.querySelectorAll("[data-text]")) {
    element.textContent = TEXT[element.dataset.text];
  }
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
  const { active } = await navigator.serviceWorker.ready;

  // "open": a tab has the key. "locked": data is stored, without its key.
  // "empty": nothing is stored.
  const state = await ask(active, "state");
  if (state === "open") {
    reload();
    return;
  }
  if (state !== "locked" && state !== "empty") {
    throw new Error(`worker: ${state}`);
  }
  // `KEY` is from key.js. A key this tab still has is not that of the data.
  sessionStorage.removeItem(KEY);

  // Hand the worker a key; false when the stored data is not of that key.
  // A `fresh` key is a new one: the worker first erases what is stored.
  async function open(key, fresh) {
    const secret = await derive(key);
    const answer = await ask(active, { key: secret, fresh });
    if (answer === "locked") {
      return false;
    }
    if (answer !== "open") {
      throw new Error(`worker: ${answer}`);
    }
    sessionStorage.setItem(KEY, secret);
    reload();
    return true;
  }

  let newKey;
  function offerNewKey() {
    newKey = randomKey();
    $("new-key").textContent = newKey;
    $("saved").checked = false;
    show("fresh");
  }

  $("fresh").addEventListener("submit", (event) => {
    event.preventDefault();
    open(newKey, true).catch(fail);
  });
  $("copy").addEventListener("click", () => {
    navigator.clipboard.writeText(newKey).then(() => {
      $("copy").textContent = TEXT.copied;
    }, console.error);
  });
  $("locked").addEventListener("submit", (event) => {
    event.preventDefault();
    open($("key").value, false).then((opened) => {
      $("wrong").hidden = opened;
    }, fail);
  });
  // Nothing is erased before the user starts with the new key.
  $("erase").addEventListener("click", () => {
    $("erases").hidden = false;
    $("back").hidden = false;
    offerNewKey();
  });
  $("back").addEventListener("click", () => show("locked"));

  if (state === "locked") {
    show("locked");
  } else {
    offerNewKey();
  }
}

boot().catch(fail);

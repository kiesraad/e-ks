// Shown when the worker cannot answer yet: on the first visit, when it is not
// installed, and in a new tab, when no tab has the key of the stored data
// (see key.js). Sets that up, then reloads so the worker answers this page.

const status = (text) => {
  document.getElementById("status").textContent = text;
};

// A forced reload bypasses the worker and lands here again, so this page may
// reload more than once; it gives up when that keeps happening.
const RELOADS = "eks-boot-reloads";

function randomKey() {
  const bytes = crypto.getRandomValues(new Uint8Array(32));
  return Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
}

async function boot() {
  if (!("serviceWorker" in navigator)) {
    status(
      "Deze browser wordt niet ondersteund. Gebruik een recente versie van Chrome, Edge, Firefox of Safari, niet in een privévenster.",
    );
    return;
  }

  const registration = await navigator.serviceWorker.register("/sw.js");
  // The install downloads the whole application; a failed one never gets ready.
  registration.installing?.addEventListener("statechange", (event) => {
    if (event.target.state === "redundant") {
      status("De toepassing kon niet worden gedownload. Controleer de internetverbinding en laad de pagina opnieuw.");
    }
  });
  const { active } = await navigator.serviceWorker.ready;

  // `KEY` is from key.js. No key (any more): what is stored can never be read
  // again, so the worker drops it and this tab starts with a new one.
  const fresh = !sessionStorage.getItem(KEY);
  const key = sessionStorage.getItem(KEY) ?? randomKey();
  // The worker has it before the reload it must answer.
  await new Promise((resolve) => {
    const { port1, port2 } = new MessageChannel();
    port1.onmessage = resolve;
    active.postMessage({ key, fresh }, [port2]);
  });
  sessionStorage.setItem(KEY, key);

  const now = Date.now();
  const reloads = JSON.parse(sessionStorage.getItem(RELOADS) ?? "[]").filter(
    (time) => now - time < 10_000,
  );
  if (reloads.length >= 3) {
    status("De toepassing kon niet worden gestart. Sluit dit tabblad en probeer het opnieuw.");
    return;
  }
  sessionStorage.setItem(RELOADS, JSON.stringify([...reloads, now]));
  location.reload();
}

boot().catch((error) => {
  console.error(error);
  status("De toepassing kon niet worden gestart.");
});

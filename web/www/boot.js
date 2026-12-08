// First visit: install the service worker that runs the application, then
// reload so it answers this page. Once it controls the page, `/` is the
// application's own index and this file is no longer loaded.

const status = (text) => {
  document.getElementById("status").textContent = text;
};

// A forced reload bypasses the worker and lands here again, so this page may
// reload more than once; it gives up when that keeps happening.
const RELOADS = "eks-boot-reloads";

async function boot() {
  if (!("serviceWorker" in navigator) || !("cookieStore" in window)) {
    status(
      "Deze browser wordt niet ondersteund. Gebruik een recente versie van Chrome, Edge, Firefox of Safari, niet in een privévenster.",
    );
    return;
  }

  await navigator.serviceWorker.register("/sw.js");
  await navigator.serviceWorker.ready;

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

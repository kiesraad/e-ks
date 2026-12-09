// The secret of the stored data, derived from the key the user has (see
// src/app/browser/key.rs), lives here, in the sessionStorage of the tab: gone when the
// tab is closed, and never sent to the host. The worker cannot read it, so it
// asks for it (see sw.js). Loaded by every page.

const KEY = "eks-key";

navigator.serviceWorker.addEventListener("message", ({ data, ports: [port] }) => {
  if (data === "key") {
    port.postMessage(sessionStorage.getItem(KEY));
    return;
  }
  // Another tab got the key from the user, or the user logged out.
  if (data.key) {
    sessionStorage.setItem(KEY, data.key);
  } else {
    sessionStorage.removeItem(KEY);
  }
  port?.postMessage(null);
});
// Answer right away, not only once the page has loaded.
navigator.serviceWorker.startMessages();

// A tab opened next to another one gets the key from the running worker.
if (!sessionStorage.getItem(KEY) && navigator.serviceWorker.controller) {
  const { port1, port2 } = new MessageChannel();
  port1.onmessage = ({ data }) => data && sessionStorage.setItem(KEY, data);
  navigator.serviceWorker.controller.postMessage("key", [port2]);
}

// The button of the page that hands out a new key.
document.addEventListener("click", ({ target }) => {
  if (target.id === "copy") {
    navigator.clipboard.writeText(document.getElementById("new-key").textContent).then(() => {
      target.textContent = target.dataset.copied;
    }, console.error);
  }
});

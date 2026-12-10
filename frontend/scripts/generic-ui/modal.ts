// Wire up modal dialog open/close controls. The reorder error dialog is opened
// by the sortable table's script instead.
export default function setupModal() {
  const modal: HTMLDialogElement | null = document.querySelector(
    "dialog.modal:not(.reorder-error)",
  );

  if (modal) {
    const openButton = document.querySelector("button.open-modal");
    const closeButton = modal.querySelector("button.close-modal");
    const cancelButton = modal.querySelector("button.close");

    if (closeButton) {
      closeButton.addEventListener("click", (e) => {
        e.preventDefault();
        modal.close();
      });
    }

    if (cancelButton) {
      cancelButton.addEventListener("click", (e) => {
        e.preventDefault();
        modal.close();
      });
    }

    if (openButton) {
      openButton.addEventListener("click", (e) => {
        e.preventDefault();
        modal.showModal();
      });
    }
  }
}

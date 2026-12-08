const EVENT_NAME = "service-ledger:vault-synced";

export function notifyVaultSynced(): void {
  window.dispatchEvent(new CustomEvent(EVENT_NAME));
}

export function onVaultSynced(listener: () => void): () => void {
  window.addEventListener(EVENT_NAME, listener);
  return () => window.removeEventListener(EVENT_NAME, listener);
}

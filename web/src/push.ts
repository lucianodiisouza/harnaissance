import { api } from "./api";

/** A VAPID public key, base64url, as served by the backend and required by `pushManager.subscribe`. */
function urlBase64ToUint8Array(base64url: string): Uint8Array {
  const padded = base64url + "=".repeat((4 - (base64url.length % 4)) % 4);
  const raw = atob(padded.replace(/-/g, "+").replace(/_/g, "/"));
  return Uint8Array.from(raw, (c) => c.charCodeAt(0));
}

export function pushSupported(): boolean {
  return "serviceWorker" in navigator && "PushManager" in window && "Notification" in window;
}

/** Registers the service worker, asks for permission, subscribes and tells the backend. Throws with a message fit for an inline error. */
export async function subscribeToPush(): Promise<void> {
  if (!pushSupported()) throw new Error("This browser does not support push notifications.");
  const registration = await navigator.serviceWorker.register("/sw.js");
  const permission = await Notification.requestPermission();
  if (permission !== "granted") throw new Error("Notification permission was denied.");
  const { key } = await api<{ key: string }>("GET", "/api/push/vapid-public-key");
  const subscription = await registration.pushManager.subscribe({
    userVisibleOnly: true,
    applicationServerKey: urlBase64ToUint8Array(key),
  });
  await api("POST", "/api/push/subscribe", subscription.toJSON());
}

/** Unsubscribes this browser and tells the backend, best-effort. */
export async function unsubscribeFromPush(): Promise<void> {
  if ("serviceWorker" in navigator) {
    const registration = await navigator.serviceWorker.getRegistration("/sw.js");
    const subscription = await registration?.pushManager.getSubscription();
    await subscription?.unsubscribe();
  }
  await api("DELETE", "/api/push/subscribe");
}

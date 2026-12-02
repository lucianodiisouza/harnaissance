/**
 * Sends the web app's own errors to harn's error log (`POST /api/errors`),
 * where they become cards like the server's. The same message is sent at most
 * once a minute.
 */
const sent = new Map<string, number>();

export function reportError(message: string, detail = "") {
  const msg = message.trim().split("\n")[0].slice(0, 300) || "error";
  const now = Date.now();
  if ((sent.get(msg) ?? 0) > now - 60_000) return;
  sent.set(msg, now);
  fetch("/api/errors", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({
      source: "web",
      message: msg,
      detail: `${detail}\n\nat ${location.hash || "#/"}`.trim(),
    }),
  }).catch(() => {});
}

export function installErrorReporting() {
  window.addEventListener("error", (e) => {
    const err = e.error as Error | undefined;
    reportError(
      err?.message ?? e.message,
      err?.stack ?? `${e.filename}:${e.lineno}:${e.colno}`,
    );
  });
  window.addEventListener("unhandledrejection", (e) => {
    const r = e.reason as Error | string | undefined;
    if (r instanceof Error) reportError(r.message, r.stack ?? "");
    else reportError(String(r ?? "unhandled rejection"));
  });
}

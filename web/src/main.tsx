import React from "react";
import ReactDOM from "react-dom/client";
import "./index.css";
import "./ui/tokens.css";
import "./styles.css";
import "./ui";
import { App } from "./App";
import { ErrorBoundary } from "./ErrorBoundary";
import { installErrorReporting } from "./report";

installErrorReporting();
import { TooltipProvider } from "@/components/ui/tooltip";

if ("serviceWorker" in navigator) {
  navigator.serviceWorker.register("/sw.js").catch(() => {
    // no SW support in this context (e.g. an older browser): the app still works, just not installable
  });
}

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <TooltipProvider>
      <ErrorBoundary>
        <App />
      </ErrorBoundary>
    </TooltipProvider>
  </React.StrictMode>,
);

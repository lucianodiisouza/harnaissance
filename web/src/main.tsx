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

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <TooltipProvider>
      <ErrorBoundary>
        <App />
      </ErrorBoundary>
    </TooltipProvider>
  </React.StrictMode>,
);

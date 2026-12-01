import React from "react";
import ReactDOM from "react-dom/client";
import "./ui/tokens.css";
import "./styles.css";
import "./ui";
import { App } from "./App";

ReactDOM.createRoot(document.getElementById("root")!).render(
  <React.StrictMode>
    <App />
  </React.StrictMode>,
);

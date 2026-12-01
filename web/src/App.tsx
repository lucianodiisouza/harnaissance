import { useEffect, useState } from "react";
import { Runs } from "./Runs";
import { Run } from "./Run";
import { Evals } from "./Evals";

function useHash() {
  const [hash, setHash] = useState(window.location.hash || "#/");
  useEffect(() => {
    const on = () => setHash(window.location.hash || "#/");
    window.addEventListener("hashchange", on);
    return () => window.removeEventListener("hashchange", on);
  }, []);
  return hash;
}

export function App() {
  const hash = useHash();
  const run = hash.match(/^#\/runs\/(.+)$/);
  const page = hash.startsWith("#/evals") ? "evals" : "runs";
  return (
    <div className="shell">
      <header className="top">
        <a className="brand" href="#/">
          harn<span>aissance</span>
        </a>
        <nav>
          <a className={page === "runs" ? "on" : ""} href="#/">
            Runs
          </a>
          <a className={page === "evals" ? "on" : ""} href="#/evals">
            Evals
          </a>
        </nav>
      </header>
      <main>
        {run ? <Run id={decodeURIComponent(run[1])} /> : page === "evals" ? <Evals /> : <Runs />}
      </main>
    </div>
  );
}

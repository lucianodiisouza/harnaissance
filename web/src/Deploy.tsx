import { useState } from "react";
import { api, usePoll, type DeployState } from "./api";
import { ago, clock, duration } from "./format";
import { Actions, Button, Card, CodeBlock, FieldError, Pill, Pulse } from "./ui";

/** The project's deploy state, or null when there is nothing deploy-related to show. */
export function useDeploy(project: string, ms = 4000) {
  const url = `/api/projects/${encodeURIComponent(project)}/deploy`;
  const { data, reload } = usePoll<DeployState>(url, ms);
  const shown = data && (data.configured || data.last) ? data : null;
  return { deploy: shown, reload, url };
}

function Log({ text }: { text?: string | null }) {
  if (!text) return <p className="muted small">The log is empty.</p>;
  return (
    <details>
      <summary className="muted small">Deploy log</summary>
      <CodeBlock>{text}</CodeBlock>
    </details>
  );
}

/** The project Overview's deploy card: latest deploy, Deploy button, Retry and Clear. */
export function DeployCard({ project }: { project: string }) {
  const { deploy: d, reload, url } = useDeploy(project);
  const [err, setErr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  if (!d) return null;
  const act = async (path: string) => {
    setBusy(true);
    setErr(null);
    try {
      await api("POST", `${url}${path}`);
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
      reload();
    }
  };
  const last = d.last;
  return (
    <Card className="overview-section">
      <h2>
        Deploy <span className="muted small">{d.when === "auto" ? "after each push" : "manual"}</span>
      </h2>
      <p>
        {d.running ? (
          <Pill tone="info" outline compact>
            <Pulse />
            Deploying…
          </Pill>
        ) : d.held ? (
          <Pill tone="bad" outline compact>
            Deploy failed
          </Pill>
        ) : last ? (
          <Pill tone={last.ok ? "ok" : "bad"} outline compact>
            {last.ok ? "Succeeded" : "Failed"}
          </Pill>
        ) : (
          <span className="muted small">Nothing deployed yet.</span>
        )}{" "}
        {last && (
          <span className="muted small">
            {last.sha && <code>{last.sha}</code>} {ago(last.started)} at {clock(last.started)}
            {!d.running && ` · took ${duration(last.ended - last.started)}`}
            {last.rolledBack && " · rolled back"}
          </span>
        )}
      </p>
      {last && !last.ok && last.reason && <FieldError>{last.reason}</FieldError>}
      <Actions start>
        {d.held && !d.running ? (
          <>
            <Button variant="primary" disabled={busy} onClick={() => act("/retry")}>
              Retry
            </Button>
            <Button variant="ghost" disabled={busy} onClick={() => act("/clear")}>
              Clear
            </Button>
          </>
        ) : (
          d.configured &&
          d.when === "manual" && (
            <Button variant="primary" disabled={busy || d.running} onClick={() => act("")}>
              Deploy
            </Button>
          )
        )}
      </Actions>
      {err && <FieldError>{err}</FieldError>}
      {last && <Log text={d.log} />}
    </Card>
  );
}

/** On a card: how its deploy went, with the log, when this card triggered the latest one. */
export function CardDeploy({ project, card }: { project: string; card: string }) {
  const { deploy: d } = useDeploy(project, 6000);
  const last = d?.last;
  if (!last || last.card !== card) return null;
  return (
    <div className="card-deploy">
      <p>
        <Pill tone={last.ok ? "ok" : "bad"} outline compact>
          {last.ok ? "Deployed" : "Deploy failed"}
        </Pill>{" "}
        <span className="muted small">
          {last.sha && <code>{last.sha}</code>} {ago(last.started)}
          {last.reason && ` · ${last.reason}`}
          {last.rolledBack && " · rolled back"}
        </span>
      </p>
      <Log text={d?.log} />
    </div>
  );
}

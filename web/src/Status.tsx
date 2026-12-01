import type { Status as S } from "./api";

const LABEL: Record<S, string> = {
  passed: "passed",
  failed: "failed",
  agent_error: "agent error",
  running: "running",
  interrupted: "interrupted",
};

export function Status({ status }: { status: S }) {
  return (
    <span className={`pill ${status}`}>
      {status === "running" && <i className="pulse" />}
      {LABEL[status] ?? status}
    </span>
  );
}

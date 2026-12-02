import type { Status as S } from "./api";
import { Pill, type Tone } from "./ui";

const LABEL: Record<S, string> = {
  passed: "passed",
  failed: "failed",
  agent_error: "agent error",
  running: "running",
  interrupted: "interrupted",
};

const TONE: Record<S, Tone> = {
  passed: "ok",
  failed: "bad",
  agent_error: "bad",
  running: "info",
  interrupted: "warn",
};

/** A run's status as a Pill. */
export function Status({ status }: { status: S }) {
  return (
    <Pill tone={TONE[status]} pulse={status === "running"}>
      {LABEL[status] ?? status}
    </Pill>
  );
}

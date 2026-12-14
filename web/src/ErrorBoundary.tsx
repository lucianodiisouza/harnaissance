import { Component, type ErrorInfo, type ReactNode } from "react";
import { reportError } from "./report";
import { Button, Card, ErrorBlock } from "./ui";

/** Catches a render crash, logs it to harn, and offers a reload instead of a blank page. */
export class ErrorBoundary extends Component<
  { children: ReactNode },
  { error: Error | null }
> {
  state = { error: null as Error | null };

  static getDerivedStateFromError(error: Error) {
    return { error };
  }

  componentDidCatch(error: Error, info: ErrorInfo) {
    reportError(
      error.message,
      `${error.stack ?? ""}\n\nComponent stack:${info.componentStack ?? ""}`,
    );
  }

  render() {
    if (!this.state.error) return this.props.children;
    return (
      <Card as="div" className="offline">
        <h2>The page crashed</h2>
        <p className="muted">
          It is in the Logs and, unless muted, on harn's own board as a card.
        </p>
        <ErrorBlock boxed>{this.state.error.message}</ErrorBlock>
        <Button
          onClick={() => {
            this.setState({ error: null });
            location.hash = "#/logs";
          }}
        >
          Open Logs
        </Button>{" "}
        <Button onClick={() => location.reload()}>Reload</Button>
      </Card>
    );
  }
}

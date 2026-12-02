import "./Progress.css";

/** Done out of total, as a thin bar and "3 of 7 done". */
export function Progress({ done, total, className }: { done: number; total: number; className?: string }) {
  const pct = total ? Math.round((done / total) * 100) : 0;
  return (
    <div className={`progress ${className ?? ""}`}>
      <div className="progress-bar" role="progressbar" aria-valuenow={done} aria-valuemin={0} aria-valuemax={total}>
        <i style={{ width: `${pct}%` }} />
      </div>
      <span>{total ? `${done} of ${total} done` : "no cards yet"}</span>
    </div>
  );
}

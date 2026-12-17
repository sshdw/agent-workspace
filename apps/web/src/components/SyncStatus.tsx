import { LIVE_UNSUPPORTED, type EventStreamState } from "../hooks/useEventStream.ts";

export function SyncStatus() {
  return (
    <div className="aw-banner aw-banner--neutral" role="status" aria-live="polite">
      <p>
        <strong>Events</strong> — bounded poll not started
        {` · ${LIVE_UNSUPPORTED}`}
      </p>
      <p>Select a task to poll authorized task events after snapshot.</p>
    </div>
  );
}

export function TaskSyncStatus({ stream }: { stream: EventStreamState }) {
  if (stream.unavailable) {
    return (
      <div className="aw-banner aw-banner--neutral" role="status" aria-live="polite">
        Event synchronization is unavailable for this task.
      </div>
    );
  }
  const label = stream.syncing
    ? "Synchronizing…"
    : stream.live
      ? "Live"
      : "As of " + (stream.lastSyncedAt ?? "unknown");
  return (
    <div className="aw-banner aw-banner--neutral" role="status" aria-live="polite">
      <p>
        <strong>{label}</strong> — {stream.delivery ?? "not connected"}
        {!stream.live ? ` · ${stream.unsupportedMessage}` : null}
      </p>
      {stream.error ? (
        <p role="alert">
          {stream.error.permissionDenied
            ? "You don't have access to this action."
            : stream.error.message}
        </p>
      ) : null}
    </div>
  );
}
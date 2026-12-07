import { useEventStream } from "../hooks/useEventStream.ts";

export function SyncStatus() {
  const stream = useEventStream("workspace");
  return <SyncStatusBody stream={stream} />;
}

function SyncStatusBody({ stream }: { stream: ReturnType<typeof useEventStream> }) {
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
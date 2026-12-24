import { useLayoutEffect, useState } from "react";
import { contractHeaders, hubClient } from "../api/client.ts";
import { HubRequestError, isTaskUnavailable, readHubError } from "../api/errors.ts";
import { useWorkspace } from "../context/WorkspaceContext.tsx";

export type EventStreamState = {
  unavailable: boolean;
  live: boolean;
  delivery: string | null;
  syncing: boolean;
  lastSyncedAt: string | null;
  error: HubRequestError | null;
  resumeCursor: string | null;
  eventCount: number;
  unsupportedMessage: string;
};

type PollPayload = {
  delivery?: string;
  live?: boolean;
  events?: unknown[];
  resume_cursor?: string;
};

const POLL_INTERVAL_MS = 30_000;

function needsFreshSnapshot(error: unknown) {
  return error instanceof HubRequestError && (
    (error.status === 400 && error.code === "cursor_invalid") ||
    (error.status === 410 && (error.code === "cursor_expired" || error.code === "snapshot_expired")) ||
    (error.status === 409 && error.code === "scope_changed")
  );
}

export const LIVE_UNSUPPORTED =
  "Live event delivery is unsupported. The Hub serves bounded JSON polling on streamEvents, not browser SSE.";

export function idleEventStreamState(): EventStreamState {
  return {
    unavailable: false, live: false, delivery: null, syncing: false, lastSyncedAt: null, error: null,
    resumeCursor: null, eventCount: 0, unsupportedMessage: LIVE_UNSUPPORTED,
  };
}

/** The Hub serves bounded JSON polls scoped to the current task. */
export function useEventStream(taskId: string | null, onProjectionDenied: (status: number) => void) {
  const { workspaceId } = useWorkspace();
  const [state, setState] = useState<EventStreamState>(idleEventStreamState);

  useLayoutEffect(() => {
    setState(idleEventStreamState());
    if (!workspaceId || !taskId) return;
    const workspace = workspaceId;
    const task = taskId;
    const controller = new AbortController();
    const { signal } = controller;
    let cursor: string | null = null;
    let pending = false;
    let denied = false;
    let resumeQueued = false;
    let recovering = false;
    let recoveryFailures = 0;
    let retryAt = 0;

    async function readSnapshot() {
      let pageCursor: string | undefined;
      do {
        const snap = await hubClient.GET("/v1/workspaces/{workspace_id}/events/snapshot", {
          params: {
            path: { workspace_id: workspace },
            query: {
              projection: "task", task_id: task, limit: 100,
              ...(pageCursor ? { page_cursor: pageCursor } : {}),
            },
          },
          headers: contractHeaders(),
          cache: "no-store",
          signal,
        });
        if (signal.aborted) return null;
        if (!snap.response.ok || !snap.data) throw await readHubError(snap.response);
        pageCursor = snap.data.next_cursor ?? undefined;
        if (!pageCursor && snap.data.resume_cursor) return snap.data.resume_cursor;
      } while (pageCursor);
      throw new HubRequestError(412, undefined, "Snapshot did not return a resume cursor");
    }

    async function readEvents(resumeCursor: string) {
      const polled = await hubClient.GET("/v1/workspaces/{workspace_id}/events", {
        params: {
          path: { workspace_id: workspace },
          query: { projection: "task", task_id: task, cursor: resumeCursor },
        },
        headers: contractHeaders(),
        signal,
      });
      if (signal.aborted) return null;
      if (!polled.response.ok || !polled.data) throw await readHubError(polled.response);
      return polled.data as PollPayload;
    }

    async function poll() {
      if (signal.aborted || denied || pending || !navigator.onLine || Date.now() < retryAt) return;
      pending = true;
      setState((s) => ({ ...s, syncing: true, error: null }));
      try {
        for (let attempt = 0; attempt < 2; attempt++) {
          try {
            const resumeCursor = cursor ?? await readSnapshot();
            if (signal.aborted || !resumeCursor) return;
            cursor = resumeCursor;
            if (!navigator.onLine) throw new HubRequestError(0, undefined, "Offline");
            const body = await readEvents(resumeCursor);
            if (signal.aborted || !body) return;
            cursor = body.resume_cursor ?? resumeCursor;
            recovering = false;
            recoveryFailures = 0;
            retryAt = 0;
            setState({
              unavailable: false,
              live: body.live === true,
              delivery: body.delivery ?? "bounded_poll",
              syncing: false,
              lastSyncedAt: new Date().toISOString(),
              error: null,
              resumeCursor: cursor,
              eventCount: body.events?.length ?? 0,
              unsupportedMessage: LIVE_UNSUPPORTED,
            });
            return;
          } catch (error) {
            if (signal.aborted || !needsFreshSnapshot(error)) throw error;
            cursor = null;
            recovering = true;
            setState({ ...idleEventStreamState(), syncing: true });
            // Renew at most once per cycle, even if the replacement cursor is rejected too.
            if (attempt > 0 || !navigator.onLine) throw error;
          }
        }
      } catch (error) {
        if (signal.aborted) return;
        if (isTaskUnavailable(error)) {
          denied = true;
          cursor = null;
          clearInterval(timer);
          window.removeEventListener("online", reconnect);
          // Event authority is independent of task authority. Stop this projection;
          // discard its cursor and let the canonical task read decide visibility.
          setState({ ...idleEventStreamState(), unavailable: true });
          onProjectionDenied(error.status);
          return;
        }
        const requestError = error instanceof HubRequestError ? error : new HubRequestError(0, undefined, String(error));
        if (recovering) {
          recoveryFailures = Math.min(recoveryFailures + 1, 3);
          const delay = POLL_INTERVAL_MS * 2 ** (recoveryFailures - 1) * (1 - Math.random() / 4);
          retryAt = Date.now() + Math.max(delay, (requestError.retryAfterSeconds ?? 0) * 1000);
        }
        setState((s) => ({
          ...s, syncing: false,
          error: requestError,
        }));
      } finally {
        pending = false;
        if (resumeQueued) {
          resumeQueued = false;
          void poll();
        }
      }
    }

    function reconnect() {
      if (pending) resumeQueued = true;
      else void poll();
    }

    const timer = setInterval(() => void poll(), POLL_INTERVAL_MS);
    window.addEventListener("online", reconnect);
    void poll();
    return () => {
      controller.abort();
      clearInterval(timer);
      window.removeEventListener("online", reconnect);
    };
  }, [workspaceId, taskId, onProjectionDenied]);

  return state;
}

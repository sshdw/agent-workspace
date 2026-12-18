import { useEffect, useState } from "react";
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

  useEffect(() => {
    if (!workspaceId || !taskId) return;
    const workspace = workspaceId;
    const task = taskId;
    const controller = new AbortController();
    const { signal } = controller;
    let cursor: string | null = null;
    let pending = false;
    let denied = false;
    let resumeQueued = false;
    setState(idleEventStreamState());

    async function poll() {
      if (signal.aborted || denied || pending) return;
      pending = true;
      setState((s) => ({ ...s, syncing: true, error: null }));
      try {
        if (!cursor) {
          let pageCursor: string | undefined;
          for (;;) {
            const snap = await hubClient.GET("/v1/workspaces/{workspace_id}/events/snapshot", {
              params: {
                path: { workspace_id: workspace },
                query: {
                  projection: "task", task_id: task, limit: 100,
                  ...(pageCursor ? { page_cursor: pageCursor } : {}),
                },
              },
              headers: contractHeaders(),
              signal,
            });
            if (signal.aborted) return;
            if (!snap.response.ok || !snap.data) throw await readHubError(snap.response);
            if (snap.data.next_cursor) {
              pageCursor = snap.data.next_cursor;
              continue;
            }
            cursor = snap.data.resume_cursor ?? null;
            break;
          }
          if (!cursor) {
            throw new HubRequestError(412, undefined, "Snapshot did not return a resume cursor");
          }
        }

        const polled = await hubClient.GET("/v1/workspaces/{workspace_id}/events", {
          params: {
            path: { workspace_id: workspace },
            query: { projection: "task", task_id: task, cursor },
          },
          headers: contractHeaders(),
          signal,
        });
        if (signal.aborted) return;
        if (!polled.response.ok || !polled.data) throw await readHubError(polled.response);
        const body = polled.data as PollPayload;
        cursor = body.resume_cursor ?? cursor;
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
        setState((s) => ({
          ...s, syncing: false,
          error: error instanceof HubRequestError ? error : new HubRequestError(0, undefined, String(error)),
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

    const timer = setInterval(() => void poll(), 30_000);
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

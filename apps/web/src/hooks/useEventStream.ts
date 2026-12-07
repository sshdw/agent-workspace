import { useCallback, useEffect, useRef, useState } from "react";
import { contractHeaders, hubClient } from "../api/client.ts";
import { HubRequestError, readHubError } from "../api/errors.ts";
import { useWorkspace } from "../context/WorkspaceContext.tsx";

export type EventStreamState = {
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
    live: false,
    delivery: null,
    syncing: false,
    lastSyncedAt: null,
    error: null,
    resumeCursor: null,
    eventCount: 0,
    unsupportedMessage: LIVE_UNSUPPORTED,
  };
}

/** Hub fixture path: projection=task with task_id only. */
export function useEventStream(taskId: string) {
  const { workspaceId } = useWorkspace();
  const [state, setState] = useState<EventStreamState>(idleEventStreamState);
  const cursorRef = useRef<string | null>(null);
  const timerRef = useRef<ReturnType<typeof setInterval> | null>(null);

  const poll = useCallback(async () => {
    if (!workspaceId || !taskId) return;
    setState((s) => ({ ...s, syncing: true, error: null }));
    try {
      let cursor = cursorRef.current;
      if (!cursor) {
        let pageCursor: string | undefined;
        for (;;) {
          const snap = await hubClient.GET("/v1/workspaces/{workspace_id}/events/snapshot", {
            params: {
              path: { workspace_id: workspaceId },
              query: {
                projection: "task",
                task_id: taskId,
                limit: 100,
                ...(pageCursor ? { page_cursor: pageCursor } : {}),
              },
            },
            headers: contractHeaders(),
          });
          if (!snap.response.ok || (snap.error && snap.response.status !== 204)) {
            throw await readHubError(snap.response);
          }
          if (!snap.data && snap.response.status !== 204) {
            throw await readHubError(snap.response);
          }
          const page = snap.data!;
          if (page.next_cursor) {
            pageCursor = page.next_cursor;
            continue;
          }
          cursor = page.resume_cursor ?? null;
          break;
        }
        if (!cursor) {
          throw new HubRequestError(412, undefined, "Snapshot did not return a resume cursor");
        }
        cursorRef.current = cursor;
      }

      const polled = await hubClient.GET("/v1/workspaces/{workspace_id}/events", {
        params: {
          path: { workspace_id: workspaceId },
          query: {
            projection: "task",
            task_id: taskId,
            cursor: cursorRef.current!,
          },
        },
        headers: contractHeaders(),
      });
      if (!polled.response.ok || (polled.error && polled.response.status !== 204)) {
        throw await readHubError(polled.response);
      }
      if (!polled.data && polled.response.status !== 204) {
        throw await readHubError(polled.response);
      }
      const body = polled.data as PollPayload;
      const events = body.events ?? [];
      if (body.resume_cursor) {
        cursorRef.current = body.resume_cursor;
      }
      setState({
        live: body.live === true,
        delivery: body.delivery ?? "bounded_poll",
        syncing: false,
        lastSyncedAt: new Date().toISOString(),
        error: null,
        resumeCursor: cursorRef.current,
        eventCount: events.length,
        unsupportedMessage: LIVE_UNSUPPORTED,
      });
    } catch (err) {
      setState((s) => ({
        ...s,
        syncing: false,
        error: err instanceof HubRequestError ? err : new HubRequestError(0, undefined, String(err)),
      }));
    }
  }, [workspaceId, taskId]);

  useEffect(() => {
    cursorRef.current = null;
    void poll();
    timerRef.current = setInterval(() => void poll(), 30_000);
    return () => {
      if (timerRef.current) clearInterval(timerRef.current);
    };
  }, [poll]);

  return { ...state, refresh: poll };
}
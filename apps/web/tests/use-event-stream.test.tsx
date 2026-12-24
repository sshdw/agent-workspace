import { act, cleanup, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useEventStream } from "../src/hooks/useEventStream.ts";

const mocks = vi.hoisted(() => ({ get: vi.fn(), workspaceId: "workspace-1" }));
vi.mock("../src/api/client.ts", () => ({
  hubClient: { GET: mocks.get }, contractHeaders: () => ({ "X-AW-Version": "1.0" }),
}));
vi.mock("../src/context/WorkspaceContext.tsx", () => ({
  useWorkspace: () => ({ workspaceId: mocks.workspaceId }),
}));

const POLL_INTERVAL_MS = 30_000;

function snapshot(cursor?: string, nextCursor: string | null = null) {
  return { response: new Response(), data: { resume_cursor: cursor, next_cursor: nextCursor } };
}

function events(cursor: string, eventCount = 0) {
  return {
    response: new Response(),
    data: { delivery: "bounded_poll", live: false, resume_cursor: cursor, events: Array(eventCount).fill({}) },
  };
}

function failure(status: number, code: string, headers?: HeadersInit) {
  return { response: Response.json({ error: { code, message: code } }, { status, headers }) };
}

function deferred<T>() {
  let resolve!: (data: T) => void;
  const promise = new Promise<T>((complete) => { resolve = complete; });
  return { promise, resolve };
}

function start(task = "task-1") {
  const denied = vi.fn();
  const hook = renderHook((taskId) => useEventStream(taskId, denied), { initialProps: task });
  return { ...hook, denied };
}

function requests() {
  return mocks.get.mock.calls.map(([route, { params }]) =>
    route.endsWith("/snapshot") ? "snapshot" : `poll:${params.query.cursor}`);
}

async function tick(ms = POLL_INTERVAL_MS) {
  await act(async () => { await vi.advanceTimersByTimeAsync(ms); });
}

async function reconnect() {
  await act(async () => { window.dispatchEvent(new Event("online")); });
}

beforeEach(() => {
  vi.useFakeTimers();
  vi.spyOn(Math, "random").mockReturnValue(0);
  vi.spyOn(navigator, "onLine", "get").mockReturnValue(true);
  mocks.workspaceId = "workspace-1";
});

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  mocks.get.mockReset();
});

describe("bounded task event poll recovery", () => {
  it.each([
    [410, "cursor_expired"],
    [400, "cursor_invalid"],
    [410, "snapshot_expired"],
    [409, "scope_changed"],
  ])(
    "clears the event projection and resumes from a fresh authorized snapshot after %s %s",
    async (status, code) => {
      const replacement = deferred<ReturnType<typeof snapshot>>();
      mocks.get.mockResolvedValueOnce(snapshot("initial"))
        .mockResolvedValueOnce(events("old", 3))
        .mockResolvedValueOnce(failure(status, code))
        .mockReturnValueOnce(replacement.promise)
        .mockResolvedValueOnce(events("advanced", 1))
        .mockResolvedValueOnce(events("latest"));
      const { result, denied } = start();
      await tick(0);
      expect(result.current).toMatchObject({ resumeCursor: "old", eventCount: 3, delivery: "bounded_poll" });

      await tick();
      expect(requests()).toEqual(["snapshot", "poll:initial", "poll:old", "snapshot"]);
      expect(result.current).toMatchObject({ syncing: true, resumeCursor: null, eventCount: 0, lastSyncedAt: null, delivery: null });
      expect(mocks.get.mock.calls[3][1]).toMatchObject({
        cache: "no-store",
        params: { path: { workspace_id: "workspace-1" }, query: { projection: "task", task_id: "task-1" } },
      });
      await tick();
      expect(mocks.get).toHaveBeenCalledTimes(4);

      await act(async () => { replacement.resolve(snapshot("fresh")); });
      expect(result.current).toMatchObject({ resumeCursor: "advanced", eventCount: 1, live: false, error: null });
      await tick();
      expect(requests()).toEqual(["snapshot", "poll:initial", "poll:old", "snapshot", "poll:fresh", "poll:advanced"]);
      expect(denied).not.toHaveBeenCalled();
    },
  );

  it("discards a late poll response after a new task and workspace take over", async () => {
    const stale = deferred<ReturnType<typeof events>>();
    mocks.get.mockResolvedValueOnce(snapshot("old-snapshot"))
      .mockReturnValueOnce(stale.promise)
      .mockResolvedValueOnce(snapshot("new-snapshot"))
      .mockResolvedValueOnce(events("new", 2));
    const { result, rerender, denied } = start();
    await tick(0);
    const oldSignal = mocks.get.mock.calls[1][1].signal;
    mocks.workspaceId = "workspace-2";
    rerender("task-2");
    await tick(0);
    expect(oldSignal.aborted).toBe(true);
    expect(mocks.get.mock.calls[3][1].params).toMatchObject({
      path: { workspace_id: "workspace-2" }, query: { task_id: "task-2", cursor: "new-snapshot" },
    });
    await act(async () => { stale.resolve(events("obsolete", 99)); });
    expect(result.current).toMatchObject({ resumeCursor: "new", eventCount: 2, error: null });
    expect(denied).not.toHaveBeenCalled();
    expect(mocks.get).toHaveBeenCalledTimes(4);
  });

  it("paces a failed recovery despite queued reconnects and honors Retry-After", async () => {
    const replacement = deferred<ReturnType<typeof failure>>();
    mocks.get.mockResolvedValueOnce(snapshot("old"))
      .mockResolvedValueOnce(failure(410, "cursor_expired"))
      .mockReturnValueOnce(replacement.promise)
      .mockResolvedValueOnce(snapshot("fresh"))
      .mockResolvedValueOnce(events("advanced"));
    const { result } = start();
    await tick(0);
    await reconnect();
    await reconnect();
    await act(async () => { replacement.resolve(failure(503, "service_unavailable", { "Retry-After": "60" })); });
    expect(result.current).toMatchObject({ resumeCursor: null, syncing: false, error: { status: 503 } });
    await tick();
    await reconnect();
    expect(requests()).toEqual(["snapshot", "poll:old", "snapshot"]);

    await tick();
    expect(requests()).toEqual(["snapshot", "poll:old", "snapshot", "snapshot", "poll:fresh"]);
    expect(result.current).toMatchObject({ resumeCursor: "advanced", error: null });
  });

  it("retires a rejected replacement cursor and waits before trying another snapshot", async () => {
    mocks.get.mockResolvedValueOnce(snapshot("old"))
      .mockResolvedValueOnce(failure(410, "cursor_expired"))
      .mockResolvedValueOnce(snapshot("replacement"))
      .mockResolvedValueOnce(failure(409, "scope_changed"))
      .mockResolvedValueOnce(snapshot("fresh"))
      .mockResolvedValueOnce(events("advanced"));
    const { result } = start();
    await tick(0);
    await reconnect();
    expect(requests()).toEqual(["snapshot", "poll:old", "snapshot", "poll:replacement"]);
    expect(result.current).toMatchObject({ resumeCursor: null, error: { status: 409, code: "scope_changed" } });
    await tick();
    expect(requests()).toEqual(["snapshot", "poll:old", "snapshot", "poll:replacement", "snapshot", "poll:fresh"]);
  });

  it("waits while offline after a reset and resnapshots on reconnect", async () => {
    const oldPoll = deferred<ReturnType<typeof failure>>();
    const online = vi.mocked(Object.getOwnPropertyDescriptor(navigator, "onLine")!.get!);
    mocks.get.mockResolvedValueOnce(snapshot("old"))
      .mockReturnValueOnce(oldPoll.promise)
      .mockResolvedValueOnce(snapshot("fresh"))
      .mockResolvedValueOnce(events("advanced"));
    const { result } = start();
    await tick(0);
    online.mockReturnValue(false);
    await act(async () => { oldPoll.resolve(failure(409, "scope_changed")); });
    await tick(POLL_INTERVAL_MS * 3);
    expect(requests()).toEqual(["snapshot", "poll:old"]);
    expect(result.current).toMatchObject({ resumeCursor: null, syncing: false });

    online.mockReturnValue(true);
    await reconnect();
    expect(requests()).toEqual(["snapshot", "poll:old", "snapshot", "poll:fresh"]);
    expect(result.current).toMatchObject({ resumeCursor: "advanced", error: null });
  });

  it.each([
    [400, "invalid_request"],
    [400, "cursor_expired"],
    [409, "revision_conflict"],
    [409, "cursor_expired"],
    [409, "snapshot_expired"],
    [410, "scope_changed"],
    [410, "cursor_invalid"],
    [401, "invalid_credential"],
  ])(
    "uses existing error handling for %s %s without a snapshot reset",
    async (status, code) => {
      mocks.get.mockResolvedValueOnce(snapshot("initial"))
        .mockResolvedValueOnce(events("current"))
        .mockResolvedValueOnce(failure(status, code));
      const { result, denied } = start();
      await tick(0);
      await tick();
      expect(requests()).toEqual(["snapshot", "poll:initial", "poll:current"]);
      expect(result.current).toMatchObject({ resumeCursor: "current", error: { status, code } });
      expect(denied).not.toHaveBeenCalled();
    },
  );

  it.each([403, 404])("keeps the existing projection-denial path for a %s recovery snapshot", async (status) => {
    mocks.get.mockResolvedValueOnce(snapshot("old"))
      .mockResolvedValueOnce(failure(409, "scope_changed"))
      .mockResolvedValueOnce(failure(status, status === 403 ? "permission_denied" : "not_found"));
    const { result, denied } = start();
    await tick(0);
    await tick();
    await reconnect();
    expect(requests()).toEqual(["snapshot", "poll:old", "snapshot"]);
    expect(result.current).toMatchObject({ unavailable: true, resumeCursor: null, eventCount: 0 });
    expect(denied).toHaveBeenCalledExactlyOnceWith(status);
  });

  it("requires a resume cursor from the replacement snapshot", async () => {
    mocks.get.mockResolvedValueOnce(snapshot("old"))
      .mockResolvedValueOnce(failure(410, "cursor_expired"))
      .mockResolvedValueOnce(snapshot());
    const { result } = start();
    await tick(0);
    await reconnect();
    expect(requests()).toEqual(["snapshot", "poll:old", "snapshot"]);
    expect(result.current).toMatchObject({ resumeCursor: null, error: { status: 412 } });
  });

  it.each([[410, "snapshot_expired"], [400, "cursor_invalid"]])(
    "restarts a paged snapshot once after %s %s and paces repeated snapshot failures",
    async (status, code) => {
      mocks.get
        .mockResolvedValueOnce(snapshot(undefined, "page-2"))
        .mockResolvedValueOnce(failure(status, code))
        .mockResolvedValueOnce(snapshot("fresh"))
        .mockResolvedValueOnce(events("advanced", 1));
      const { result, denied } = start();
      await tick(0);
      expect(requests()).toEqual(["snapshot", "snapshot", "snapshot", "poll:fresh"]);
      expect(mocks.get.mock.calls[1][1].params.query).toMatchObject({ page_cursor: "page-2" });
      expect(mocks.get.mock.calls[2][1].params.query.page_cursor).toBeUndefined();
      expect(result.current).toMatchObject({ resumeCursor: "advanced", eventCount: 1, error: null });
      expect(denied).not.toHaveBeenCalled();
    },
  );

  it.each([[410, "snapshot_expired"], [400, "cursor_invalid"]])(
    "does not tight-loop when repeated %s %s occurs during snapshot recovery",
    async (status, code) => {
      mocks.get
        .mockResolvedValueOnce(failure(status, code))
        .mockResolvedValueOnce(failure(status, code))
        .mockResolvedValueOnce(snapshot("fresh"))
        .mockResolvedValueOnce(events("advanced"));
      const { result } = start();
      await tick(0);
      expect(requests()).toEqual(["snapshot", "snapshot"]);
      expect(result.current).toMatchObject({ resumeCursor: null, syncing: false, error: { status, code } });

      await reconnect();
      expect(requests()).toEqual(["snapshot", "snapshot"]);

      await tick();
      expect(requests()).toEqual(["snapshot", "snapshot", "snapshot", "poll:fresh"]);
      expect(result.current).toMatchObject({ resumeCursor: "advanced", error: null });
    },
  );
});

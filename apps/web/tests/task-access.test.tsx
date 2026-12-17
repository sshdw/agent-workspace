import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter, Route, Routes } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { HubRequestError } from "../src/api/errors.ts";
import { TaskDetailScreen } from "../src/screens/TaskDetailScreen.tsx";

const mocks = vi.hoisted(() => ({ get: vi.fn(), eventGet: vi.fn() }));
vi.mock("../src/api/client.ts", () => ({
  hubGet: mocks.get, hubClient: { GET: mocks.eventGet }, contractHeaders: () => ({}),
}));
vi.mock("../src/context/WorkspaceContext.tsx", () => ({
  useWorkspace: () => ({ workspaceId: "workspace", identity: { web_session_id: "session-1" } }),
}));

const prefix = ["task-detail", "session-1", "workspace", "task-1"];
const taskPath = "/v1/workspaces/{workspace_id}/tasks/{task_id}";
const task = { title: "Synthetic protected task", status: "review", revision: "5" };
const reviews = { items: [{ review_id: "review-1", status: "requested", validity: "current" }] };
const context = { source: "Synthetic protected context" };
const ok = { response: { ok: true }, data: { resume_cursor: "cursor-1", delivery: "bounded_poll" } };
const denied = (status: number) => new HubRequestError(status, undefined, "Private denial detail");
const eventMessage = "Event synchronization is unavailable for this task.";

function deferred<T>() {
  let resolve!: (data: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}
function makeClient() {
  return new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } });
}
function show(client: QueryClient) {
  return render(
    <QueryClientProvider client={client}>
      <MemoryRouter initialEntries={["/tasks/task-1"]}>
        <Routes><Route path="/tasks/:taskId" element={<TaskDetailScreen />} /></Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  );
}
function body(path: string) {
  return path.endsWith("/reviews") ? reviews : path.endsWith("/context") ? context : task;
}
const taskReads = () => mocks.get.mock.calls.filter(([path]) => path === taskPath);
function expectProtected(visible: boolean) {
  expect(Boolean(screen.queryByRole("heading", { name: task.title }))).toBe(visible);
  expect(Boolean(screen.queryByTestId("review-validity-label"))).toBe(visible);
  expect(Boolean(screen.queryByText(/Synthetic protected context/))).toBe(visible);
}
beforeEach(() => {
  mocks.get.mockImplementation(async (path: string) => body(path));
  mocks.eventGet.mockResolvedValue(ok);
});
afterEach(() => { cleanup(); vi.resetAllMocks(); });

describe("task detail authorization boundary", () => {
  it.each(["snapshot", "poll"])("stops %s on event-only 403, freshly verifies and keeps authorized detail", async (source) => {
    const client = makeClient();
    mocks.eventGet.mockImplementation(async (path: string) => {
      if (source === "snapshot" || !path.endsWith("/snapshot")) throw denied(403);
      return ok;
    });
    show(client);
    await screen.findByText(eventMessage);
    await waitFor(() => expect(taskReads()).toHaveLength(2));
    expect(taskReads()[1][1].cache).toBe("no-store");
    expectProtected(true);
    const calls = mocks.eventGet.mock.calls.length;
    await act(async () => { window.dispatchEvent(new Event("online")); });
    expect(calls).toBe(source === "snapshot" ? 1 : 2);
    expect(mocks.eventGet).toHaveBeenCalledTimes(calls);
    client.clear();
  });

  it("supersedes a pre-denial task read rather than accepting its late 200", async () => {
    const client = makeClient();
    const poll = deferred<typeof ok>();
    const old = deferred<typeof task>();
    mocks.eventGet.mockImplementation((p: string) => p.endsWith("/snapshot") ? Promise.resolve(ok) : poll.promise);
    show(client);
    await screen.findByRole("heading", { name: task.title });
    let oldSignal!: AbortSignal;
    mocks.get.mockImplementationOnce((_path, init) => { oldSignal = init.signal; return old.promise; });
    const staleRead = client.refetchQueries({ queryKey: [...prefix, "record"], exact: true });
    await waitFor(() => expect(oldSignal).toBeDefined());
    mocks.get.mockRejectedValueOnce(denied(404));
    await act(async () => { poll.reject(denied(403)); });
    await screen.findByText("This task is unavailable.");
    expect(taskReads()).toHaveLength(3);
    expect(oldSignal.aborted).toBe(true);
    await act(async () => { old.resolve(task); await staleRead; });
    expectProtected(false);
    client.clear();
  });

  it("clears on confirmed task 404, cancels a stale review and does not restore from history caches", async () => {
    const client = makeClient();
    const poll = deferred<typeof ok>();
    mocks.eventGet.mockImplementation((p: string) => p.endsWith("/snapshot") ? Promise.resolve(ok) : poll.promise);
    client.setQueryData(["tasks", "workspace", null], { items: [task] });
    const mounted = show(client);
    await screen.findByRole("heading", { name: task.title });
    expectProtected(true);
    const held = deferred<typeof reviews>();
    let signal!: AbortSignal;
    mocks.get.mockImplementationOnce((_path, init) => { signal = init.signal; return held.promise; });
    const late = client.refetchQueries({ queryKey: [...prefix, "reviews"], exact: true });
    await waitFor(() => expect(signal).toBeDefined());
    mocks.get.mockRejectedValueOnce(denied(404));
    await act(async () => { poll.reject(denied(404)); });
    expect(await screen.findByRole("alert")).toHaveTextContent("This task is unavailable.");
    expect(taskReads()).toHaveLength(2);
    expectProtected(false);
    expect(signal.aborted).toBe(true);
    await act(async () => { held.resolve(reviews); await late; });
    for (const part of ["record", "reviews", "context"]) {
      expect(client.getQueryData([...prefix, part])).toBeUndefined();
    }
    expect(client.getQueryData(["tasks", "workspace", null])).toBeUndefined();
    mounted.unmount();
    const reads = mocks.get.mock.calls.length;
    show(client);
    await screen.findByText("This task is unavailable.");
    expectProtected(false);
    expect(mocks.get).toHaveBeenCalledTimes(reads);
    client.clear();
  });

  it("does not turn an event 404 plus a transient task read failure into permanent denial", async () => {
    const client = makeClient();
    const poll = deferred<typeof ok>();
    mocks.eventGet.mockImplementation((p: string) => p.endsWith("/snapshot") ? Promise.resolve(ok) : poll.promise);
    show(client);
    await screen.findByRole("heading", { name: task.title });
    const probe = deferred<typeof task>();
    mocks.get.mockImplementationOnce(() => probe.promise);
    await act(async () => { poll.reject(denied(404)); });
    await waitFor(() => expectProtected(false));
    await act(async () => { probe.reject(new Error("Temporary network failure")); });
    await screen.findByText("Temporary network failure");
    expectProtected(false);
    expect(client.getQueryData([...prefix, "unavailable"])).not.toBe(true);
    await act(async () => { screen.getByRole("button", {name: "Retry"}).click(); });
    await screen.findByText(eventMessage);
    expectProtected(true);
    expect(mocks.eventGet).toHaveBeenCalledTimes(2);
    client.clear();
  });

  it("clears on direct task 404 without exposing cached title or denial detail", async () => {
    const client = makeClient();
    show(client);
    await screen.findByRole("heading", { name: task.title });
    mocks.get.mockRejectedValueOnce(denied(404));
    await act(async () => { await client.refetchQueries({ queryKey: [...prefix, "record"], exact: true }); });
    expect(await screen.findByRole("alert")).toHaveTextContent("This task is unavailable.");
    expectProtected(false);
    expect(screen.queryByText("Private denial detail")).not.toBeInTheDocument();
    client.clear();
  });
});

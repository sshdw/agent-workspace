import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter, Route, Routes } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { HubRequestError } from "../src/api/errors.ts";
import { TaskDetailScreen } from "../src/screens/TaskDetailScreen.tsx";

const mocks = vi.hoisted(() => ({
  get: vi.fn(),
  pollDenied: undefined as (() => void) | undefined,
  sessionId: "session-1",
}));
vi.mock("../src/api/client.ts", () => ({ hubGet: mocks.get }));
vi.mock("../src/context/WorkspaceContext.tsx", () => ({
  useWorkspace: () => ({ workspaceId: "workspace", identity: { web_session_id: mocks.sessionId } }),
}));
vi.mock("../src/components/SyncStatus.tsx", () => ({
  TaskSyncStatus: ({ onUnavailable }: { onUnavailable: () => void }) => {
    mocks.pollDenied = onUnavailable;
    return null;
  },
}));

const prefix = ["task-detail", "session-1", "workspace", "task-1"];
const task = { title: "Synthetic protected task", status: "review", revision: "5" };
const reviews = { items: [{ review_id: "review-1", status: "requested", validity: "current" }] };
const context = { source: "Synthetic protected context" };

function show(client: QueryClient) {
  return render(
    <QueryClientProvider client={client}>
      <MemoryRouter initialEntries={["/tasks/task-1"]}>
        <Routes><Route path="/tasks/:taskId" element={<TaskDetailScreen />} /></Routes>
      </MemoryRouter>
    </QueryClientProvider>,
  );
}

function returnAuthorized() {
  mocks.get.mockImplementation(async (path: string) =>
    path.endsWith("/reviews") ? reviews : path.endsWith("/context") ? context : task);
}

afterEach(() => {
  cleanup();
  mocks.get.mockReset();
  mocks.pollDenied = undefined;
  mocks.sessionId = "session-1";
});

describe("task detail authorization boundary", () => {
  it("purges protected data after a task poll denial and fences late success and remount", async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    returnAuthorized();
    const mounted = show(client);
    await screen.findByRole("heading", { name: task.title });
    expect(screen.getByTestId("review-validity-label")).toBeVisible();
    let release!: (data: typeof reviews) => void;
    let signal!: AbortSignal;
    mocks.get.mockImplementationOnce((_path, init) => {
      signal = init.signal;
      return new Promise((resolve) => { release = resolve; });
    });
    const late = client.refetchQueries({ queryKey: [...prefix, "reviews"], exact: true });
    await waitFor(() => expect(signal).toBeDefined());

    act(() => mocks.pollDenied!());
    expect(await screen.findByRole("alert")).toHaveTextContent("This task is unavailable.");
    expect(screen.queryByText(task.title)).not.toBeInTheDocument();
    expect(screen.queryByTestId("review-validity-label")).not.toBeInTheDocument();
    expect(screen.queryByText(/Synthetic protected context/)).not.toBeInTheDocument();
    expect(signal.aborted).toBe(true);
    await act(async () => { release(reviews); await late; });
    for (const part of ["record", "reviews", "context"]) {
      expect(client.getQueryData([...prefix, part])).toBeUndefined();
    }

    mounted.unmount();
    const reads = mocks.get.mock.calls.length;
    show(client);
    expect(await screen.findByRole("alert")).toHaveTextContent("This task is unavailable.");
    expect(screen.queryByTestId("review-validity-label")).not.toBeInTheDocument();
    expect(mocks.get).toHaveBeenCalledTimes(reads);
    client.clear();
  });

  it("shows a generic unavailable state for direct detail 404 without leaking a cached title", async () => {
    const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
    returnAuthorized();
    show(client);
    await screen.findByRole("heading", { name: task.title });

    mocks.get.mockRejectedValueOnce(new HubRequestError(404, undefined, "Synthetic private detail"));
    await act(async () => { await client.refetchQueries({ queryKey: [...prefix, "record"], exact: true }); });
    expect(await screen.findByRole("alert")).toHaveTextContent("This task is unavailable.");
    expect(screen.queryByText(task.title)).not.toBeInTheDocument();
    expect(screen.queryByText("Synthetic private detail")).not.toBeInTheDocument();
    client.clear();
  });
});

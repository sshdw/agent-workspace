import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { onlineManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AgentsScreen } from "../src/screens/AgentsScreen.tsx";
import { HubRequestError, readHubError } from "../src/api/errors.ts";

const mocks = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn() }));
vi.mock("../src/api/client.ts", () => ({ hubGet: mocks.get, hubPost: mocks.post }));
vi.mock("../src/context/WorkspaceContext.tsx", () => ({
  useWorkspace: () => ({ workspaceId: "w", projectId: null, identity: { web_session_id: "s", deployment_incarnation: "i" } }),
}));
const task = { task_id: "t", title: "QA task", revision: "3", status: "working", hold: null };
const capability = (permitted: boolean) => ({ deployment_incarnation: "i", capabilities: Object.fromEntries(
  ["lifecycle.pause","lifecycle.kill","lifecycle.stop","tasks.pause"].map((k) =>
    [k, { status: k === "tasks.pause" ? "available" : "unsupported", permitted: k === "tasks.pause" && permitted }])),
});
function show() {
  const client = new QueryClient();
  render(<QueryClientProvider client={client}><MemoryRouter><AgentsScreen /></MemoryRouter></QueryClientProvider>);
}
beforeEach(() => {
  mocks.get.mockImplementation(async (path: string) => path.endsWith("/{task_id}") ? task
    : { items: path.endsWith("/tasks") ? [task] : [], next_cursor: null });
});
afterEach(() => { cleanup(); onlineManager.setOnline(true); vi.resetAllMocks(); });
async function prepare() {
  fireEvent.change(await screen.findByLabelText("Task to hold"), { target: { value: "t" } });
  fireEvent.change(screen.getByLabelText("Reason for hold"), { target: { value: "QA pause" } });
  fireEvent.click(screen.getByRole("button", {name:"Hold scheduling"}));
}
describe("Agent process limitation and scheduling alternative", () => {
  it("does not offer a mutation when the Hub denies the capability", async () => {
    mocks.post.mockResolvedValue(capability(false));
    show();
    await screen.findByRole("heading", {name:"Process control unavailable"});
    expect(screen.getByText("No scheduling alternative is confirmed for this session.")).toBeInTheDocument();
    expect(screen.queryByLabelText("Task to hold")).toBeNull();
    expect(mocks.get.mock.calls.filter(([path]) => path.endsWith("/tasks"))).toHaveLength(0);
  });
  it("requires explicit confirmation; retry of an unknown outcome preserves the command", async () => {
    const calls: any[] = [];
    mocks.post.mockImplementation(async (path: string, init: any) => {
      if (!path.endsWith("/hold")) return capability(true);
      calls.push(init); if (calls.length === 1) throw new Error("Response lost");
      return { ...task, revision: "4", hold: { reason:"QA pause", lease_disposition:"retain" } };
    });
    show(); await prepare(); expect(calls).toHaveLength(0);
    fireEvent.click(screen.getByRole("button",{name:"Confirm scheduling hold"}));
    await screen.findByText(/Outcome unknown/);
    expect(screen.queryByText("Scheduling hold confirmed.")).toBeNull();
    fireEvent.click(screen.getByRole("button",{name:"Retry same request"}));
    expect(await screen.findByText("Scheduling hold confirmed.")).toBeInTheDocument();
    expect(calls).toHaveLength(2); expect(calls[1]).toEqual(calls[0]);
    expect(calls[0]).toMatchObject({params:{path:{workspace_id:"w",task_id:"t"}},body:{
      expected_revision:"3",reason:"QA pause",lease_disposition:"retain"},idempotencyKey:expect.any(String)});
    expect(screen.queryByText("Stopped")).toBeNull();
  });
  it("retries operation_pending with the same key and body, only after Retry-After", async () => {
    const calls: unknown[] = [];
    mocks.post.mockImplementation(async (path: string, init: unknown) => {
      if (!path.endsWith("/hold")) return capability(true);
      calls.push(init);
      if (calls.length === 1) {
        throw await readHubError(new Response(JSON.stringify({ error: { code: "operation_pending" } }), {
          status: 409, headers: { "Retry-After": "1" },
        }));
      }
      return { ...task, revision: "4", hold: { reason: "QA pause", lease_disposition: "retain" } };
    });
    show(); await prepare();
    fireEvent.click(screen.getByRole("button", { name: "Confirm scheduling hold" }));
    await screen.findByText(/hold request is still pending/);
    const retry = screen.getByRole("button", { name: "Retry same request" });
    expect(retry).toBeDisabled();
    expect(screen.queryByRole("button", { name: "Cancel" })).toBeNull();
    fireEvent.click(retry);
    expect(calls).toHaveLength(1);
    await waitFor(() => expect(retry).toBeEnabled(), { timeout: 2000 });
    expect(calls).toHaveLength(1);
    fireEvent.click(retry);
    expect(await screen.findByText("Scheduling hold confirmed.")).toBeInTheDocument();
    expect(calls).toHaveLength(2);
    expect(calls[1]).toEqual(calls[0]);
  });
  it("reconciles an expired receipt without claiming rejection or offering a new request", async () => {
    const calls: unknown[] = [];
    mocks.post.mockImplementation(async (path: string, init: unknown) => {
      if (!path.endsWith("/hold")) return capability(true);
      calls.push(init);
      if (calls.length === 1) throw new Error("Response lost");
      throw new HubRequestError(410, { error: { code: "idempotency_expired" } }, "Gone");
    });
    show(); await prepare();
    fireEvent.click(screen.getByRole("button", { name: "Confirm scheduling hold" }));
    fireEvent.click(await screen.findByRole("button", { name: "Retry same request" }));
    await screen.findByText(/receipt expired. The original outcome is not confirmed/);
    expect(await screen.findByRole("link", { name: "Check current task" })).toHaveAttribute("href", "/tasks/t");
    expect(screen.queryByRole("button", { name: "Retry same request" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Hold scheduling" })).toBeNull();
    expect(screen.queryByText(/did not accept this request|scheduling hold confirmed/i)).toBeNull();
    expect(calls).toHaveLength(2);
    expect(calls[1]).toEqual(calls[0]);
  });
  it("does not show confirmation for a 200 that does not advance the task revision", async () => {
    mocks.post.mockImplementation(async (path: string) => path.endsWith("/hold")
      ? { ...task, hold: { reason: "QA pause", lease_disposition: "retain" } } : capability(true));
    show(); await prepare();
    fireEvent.click(screen.getByRole("button", { name: "Confirm scheduling hold" }));
    await screen.findByText(/Outcome unknown/);
    expect(screen.queryByText("Scheduling hold confirmed.")).toBeNull();
    expect(screen.getByRole("button", { name: "Retry same request" })).toBeEnabled();
  });
  it("blocks offline confirmation and rechecks the canonical revision after reconnection", async () => {
    const writes = vi.fn();
    mocks.post.mockImplementation(async (path: string) => path.endsWith("/hold") ? writes() : capability(true));
    show(); await prepare();
    let confirm = screen.getByRole("button", { name: "Confirm scheduling hold" });
    await act(async () => onlineManager.setOnline(false));
    expect(confirm).toBeDisabled();
    expect(screen.getByText(/Offline. Reconnect/)).toBeInTheDocument();
    fireEvent.click(confirm);
    expect(writes).not.toHaveBeenCalled();
    expect(mocks.get.mock.calls.filter(([path]) => path.endsWith("/{task_id}"))).toHaveLength(0);
    mocks.get.mockImplementation(async (path: string) => path.endsWith("/{task_id}")
      ? { ...task, revision: "4" } : { items: path.endsWith("/tasks") ? [task] : [], next_cursor: null });
    await act(async () => onlineManager.setOnline(true));
    confirm = screen.getByRole("button", { name: "Confirm scheduling hold" });
    expect(confirm).toBeEnabled();
    expect(writes).not.toHaveBeenCalled();
    fireEvent.click(confirm);
    await screen.findByText(/task changed. No hold was sent/i);
    expect(writes).not.toHaveBeenCalled();
    expect(mocks.get.mock.calls.filter(([path]) => path.endsWith("/{task_id}"))).toHaveLength(1);
    expect(mocks.post.mock.calls.filter(([path]) => path.endsWith("/negotiate")).length).toBeGreaterThanOrEqual(2);
  });
  it("does not show success or offer a repeat after a definitive task denial", async () => {
    mocks.post.mockImplementation(async (path: string) => {
      if (!path.endsWith("/hold")) return capability(true);
      throw new HubRequestError(403,undefined,"Protected detail");
    });
    show(); await prepare(); fireEvent.click(screen.getByRole("button",{name:"Confirm scheduling hold"}));
    await screen.findByText("This action is unavailable.");
    await waitFor(() => expect(screen.queryByRole("button",{name:"Hold scheduling"})).toBeNull());
    expect(screen.queryByText(/Protected detail/)).toBeNull();
    expect(screen.queryByText("Scheduling hold confirmed.")).toBeNull();
  });
});

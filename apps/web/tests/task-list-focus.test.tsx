import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter, Route, Routes } from "react-router";
import { afterEach, expect, it, vi } from "vitest";
import { HubRequestError } from "../src/api/errors.ts";
import { TasksScreen } from "../src/screens/TasksScreen.tsx";

const mocks = vi.hoisted(() => ({ get: vi.fn(), events: vi.fn() }));
vi.mock("../src/api/client.ts", () => ({
  hubGet: mocks.get, hubClient: { GET: mocks.events }, contractHeaders: () => ({}),
}));
vi.mock("../src/context/WorkspaceContext.tsx", () => ({
  useWorkspace: () => ({ workspaceId: "w", projectId: null, identity: { web_session_id: "s" } }),
}));

const task = { task_id: "t", title: "Accessible task", status: "in_review", priority: 1, updated_at: "2026-12-17T12:00:00Z" };
const recordPath = "/v1/workspaces/{workspace_id}/tasks/{task_id}";
const recordKey = ["task-detail", "s", "w", "t", "record"];
const forbidden = (code: number) => new HubRequestError(code, undefined, "Rejected");
function mount(path: string) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false, staleTime: Infinity } } });
  render(<QueryClientProvider client={client}><MemoryRouter initialEntries={[path]}>
    <Routes><Route path="/tasks/*" element={<TasksScreen />} /></Routes>
  </MemoryRouter></QueryClientProvider>);
  return client;
}
function serve(denied = false) {
  mocks.get.mockImplementation(async (path) => {
    if (path === recordPath) {
      if (denied) throw forbidden(404);
      return task;
    }
    if (path.endsWith("/tasks")) return { items: [task] };
    if (path.endsWith("/reviews")) return { items: [] };
    if (path.endsWith("/context")) return { summary: "permitted context" };
    return { role: "member" };
  });
}
afterEach(() => { cleanup(); vi.resetAllMocks(); });

it("exposes one task link with the same ordered column associations and compact labels", async () => {
  serve();
  const client = mount("/tasks");
  const table = await screen.findByRole("table", { name: "Tasks" });
  const columns = ["Title", "State", "Priority", "Updated"];
  expect(within(table).getAllByRole("columnheader").map((h) => h.textContent)).toEqual(columns);
  const row = within(table).getAllByRole("row")[1]!;
  const cells = within(row).getAllByRole("cell");
  expect(cells.map((cell) => cell.querySelector('[aria-hidden="true"]')?.textContent)).toEqual(columns);
  expect(within(row).getAllByRole("link")).toHaveLength(1);
  expect(within(row).getByRole("link", { name: task.title })).toHaveAttribute("href", "/tasks/t");
  expect(row.querySelector("time")).toHaveAttribute("datetime", task.updated_at);
  client.clear();
});

it("leaves keyboard focus in place on event-only denial, then focuses the safe heading once on task loss", async () => {
  serve();
  let denyEvents!: (reason: unknown) => void;
  mocks.events.mockImplementation(() => new Promise((_, reject) => { denyEvents = reject; }));
  const client = mount("/tasks/t");
  const back = await screen.findByRole("link", { name: /Tasks/ });
  back.focus();
  await waitFor(() => expect(denyEvents).toBeTypeOf("function"));
  await act(async () => { denyEvents(forbidden(403)); });
  expect(await screen.findByText("Event synchronization is unavailable for this task.")).toBeVisible();
  expect(back).toHaveFocus();
  expect(screen.getByRole("heading", { name: task.title })).toBeVisible();

  serve(true);
  await act(async () => { await client.refetchQueries({ queryKey: recordKey, exact: true }); });
  const heading = await screen.findByRole("heading", { name: "Task", exact: true });
  expect(heading).toHaveFocus();
  expect(heading).toHaveAttribute("tabindex", "-1");
  expect(screen.queryByText(/permitted context/)).not.toBeInTheDocument();
  const safeBack = screen.getByRole("link", { name: /Tasks/ });
  safeBack.focus();
  await act(async () => { window.dispatchEvent(new Event("online")); });
  expect(safeBack).toHaveFocus();
  client.clear();
});

it("does not take focus on an initially concealed deep link", async () => {
  serve(true);
  const externalControl = document.createElement("button");
  document.body.append(externalControl);
  try {
    externalControl.focus();
    const client = mount("/tasks/t");
    expect(await screen.findByText("This task is unavailable.")).toBeVisible();
    expect(externalControl).toHaveFocus();
    client.clear();
  } finally {
    externalControl.remove();
  }
});

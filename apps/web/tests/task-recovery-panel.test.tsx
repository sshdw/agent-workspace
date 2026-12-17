import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, it, vi } from "vitest";
import { TaskRecoveryPanel } from "../src/components/TaskRecoveryPanel.tsx";

const { get } = vi.hoisted(() => ({ get: vi.fn() }));
vi.mock("../src/api/client.ts", () => ({ hubGet: get }));
afterEach(() => { cleanup(); vi.resetAllMocks(); });
const row = { recovery_id: "r", status: "blocked", completeness: "unknown", cause: "released", missing: [] };
const open = () => fireEvent.click(screen.getByRole("button", { name: "View recovery summaries" }));
it("loads only approved summaries on demand, follows the returned cursor, and clears on denial", async () => {
  get.mockResolvedValueOnce({ items: [row], next_cursor: "server-cursor" }).mockRejectedValueOnce(new Error("concealed"));
  render(<TaskRecoveryPanel workspaceId="w" taskId="t" />);
  expect(get).not.toHaveBeenCalled();
  open();
  expect(await screen.findByText("Package status: blocked")).toBeVisible();
  expect(screen.getByText("Evidence completeness: unknown")).toBeVisible();
  fireEvent.click(screen.getByRole("button", { name: "Next recovery page" }));
  expect(await screen.findByRole("alert")).toHaveTextContent("unavailable");
  expect(screen.queryByText("Package status: blocked")).toBeNull();
  expect(get.mock.calls.every(([p]) => p === "/v1/workspaces/{workspace_id}/tasks/{task_id}/recovery")).toBe(true);
  expect(get.mock.calls[1]![1]).toMatchObject({params:{path:{workspace_id:"w",task_id:"t"},query:{page_cursor:"server-cursor"}},cache:"no-store"});
});
it("drops late reads after browser history suspension; reopening checks afresh", async () => {
  let finish!: (p: unknown) => void;
  get.mockImplementationOnce(() => new Promise(r => { finish = r; })).mockResolvedValueOnce({items:[],next_cursor:null});
  render(<TaskRecoveryPanel workspaceId="w" taskId="t" />);
  open();
  fireEvent(window, new Event("pagehide"));
  expect(get.mock.calls[0]![1].signal.aborted).toBe(true);
  await act(async () => finish({items:[row],next_cursor:null}));
  expect(screen.queryByText("Package status: blocked")).toBeNull();
  open();
  expect(await screen.findByText("No recovery packages are visible for this task.")).toBeVisible();
});

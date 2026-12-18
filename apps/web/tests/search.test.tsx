import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { onlineManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { SearchScreen } from "../src/screens/SearchScreen.tsx";

const { get, scope } = vi.hoisted(() => ({
  get: vi.fn(), scope: { workspaceId: "workspace", projectId: "restricted", identityError: null,
    identity: { principal_id: "reader", web_session_id: "session", deployment_incarnation: "incarnation" } },
}));
vi.mock("../src/api/client.ts", () => ({ hubGet: get }));
vi.mock("../src/context/WorkspaceContext.tsx", () => ({ useWorkspace: () => scope }));
const result = { items: [{ ref: { kind: "task", id: "t1" }, title: "Integration sample" }], next_cursor: null };
const empty = { items: [], next_cursor: null };
afterEach(() => { cleanup(); get.mockReset(); onlineManager.setOnline(true); });

function mount() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const tree = () => <QueryClientProvider client={client}><MemoryRouter><SearchScreen /></MemoryRouter></QueryClientProvider>;
  const view = render(tree());
  return { client, refresh: () => view.rerender(tree()) };
}
function search(term = "Integration sample") {
  fireEvent.change(screen.getByLabelText("Query"), { target: { value: term } });
  fireEvent.click(screen.getByRole("button", { name: "Search" }));
}
describe("authorized search pages", () => {
  it("keeps the real paging request and replaces already-open results after revalidation", async () => {
    get.mockResolvedValueOnce(result).mockResolvedValueOnce(empty);
    const { client } = mount(); search();
    expect(await screen.findByRole("link", { name: "Integration sample" })).toHaveAttribute("href", "/tasks/t1");
    expect(get.mock.calls[0][1]).toMatchObject({ cache: "no-store", params: {
      path: { workspace_id: "workspace" }, query: { q: "Integration sample", project_id: "restricted", limit: 40 },
    } });
    await act(async () => { await client.invalidateQueries({ queryKey: ["search"] }); });
    await screen.findByText("No results in scope.");
    expect(screen.queryByRole("link")).toBeNull();
  });
  it("hides already-rendered results on a failed authorization check and while offline", async () => {
    get.mockResolvedValueOnce(result).mockRejectedValueOnce(new Error("Denied")).mockResolvedValue(empty);
    const { client } = mount(); search();
    await screen.findByRole("link", { name: "Integration sample" });
    await act(async () => { await client.invalidateQueries({ queryKey: ["search"] }); });
    await screen.findByRole("alert");
    expect(screen.queryByRole("link")).toBeNull();
    act(() => onlineManager.setOnline(false));
    await screen.findByText(/Offline/);
    act(() => onlineManager.setOnline(true));
    await screen.findByText("No results in scope.");
    expect(screen.queryByRole("link")).toBeNull();
  });
  it("does not paint a late response for a changed session or project", async () => {
    let oldResolve!: (v: unknown) => void;
    get.mockImplementationOnce(() => new Promise(resolve => { oldResolve = resolve; })).mockResolvedValue(empty);
    const { refresh } = mount(); search();
    await waitFor(() => expect(get).toHaveBeenCalledTimes(1));
    const old = scope.projectId;
    try {
      scope.projectId = "other"; refresh(); search();
      await screen.findByText("No results in scope.");
      expect(get.mock.calls[0][1].signal.aborted).toBe(true);
      await act(async () => { oldResolve(result); });
      expect(screen.queryByRole("link")).toBeNull();
    } finally { scope.projectId = old; }
  });
});

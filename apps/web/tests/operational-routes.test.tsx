import { act, cleanup, render, screen, waitFor, within } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { MemoryRouter } from "react-router";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { HubRequestError } from "../src/api/errors.ts";
import { ActivityScreen, InboxScreen, ReviewsGitScreen } from "../src/screens/OperationalScreens.tsx";

const { get, workspace } = vi.hoisted(() => ({ get: vi.fn(), workspace: vi.fn() }));
vi.mock("../src/api/client.ts", () => ({ hubGet: get }));
vi.mock("../src/context/WorkspaceContext.tsx", () => ({ useWorkspace: workspace }));

const context = { workspaceId: "w", projectId: "p", identityLoading: false, identityError: null,
  identity: { principal_id: "reader", web_session_id: "s", deployment_incarnation: "i" } };
beforeEach(() => { workspace.mockReturnValue(context); });
vi.mock("../src/hooks/usePermissions.ts", () => ({ usePermissions: () => ({ can: () => false }) }));
afterEach(() => { cleanup(); get.mockReset(); });

const empty = { items: [], next_cursor: null };
function mount(component: React.ReactElement) {
  const client = new QueryClient({defaultOptions: {queries: {retry: false}}});
  const wrapper = ({ children }: { children: React.ReactNode }) =>
    <QueryClientProvider client={client}><MemoryRouter>{children}</MemoryRouter></QueryClientProvider>;
  return { client, ...render(component, { wrapper }) };
}
describe("independent Hub read surfaces", () => {
  it("renders a persisted operation even when there are no Git links", async () => {
    get.mockImplementation(async (path: string) => path.endsWith("/git/links") ? empty
      : { items: [{ external_operation_id: "o", action: "create_branch", state: "intent" }], next_cursor: null });
    mount(<ReviewsGitScreen />);
    expect(await screen.findByText("create_branch — intent")).toBeVisible();
  });

  it("conceals both Git projections after an explicit same-snapshot rejection", async () => {
    const link = { items: [{ git_link_id: "l", kind: "branch", state: "reported", branch: "fixture-branch" }] };
    const operations = { items: [{ external_operation_id: "o", action: "create_branch", state: "intent" }] };
    let deny = false;
    get.mockImplementation(async (path: string) => {
      if (path.endsWith("/git/links")) return link;
      if (deny) throw new HubRequestError(403, undefined, "HTTP 403");
      return operations;
    });
    const { client } = mount(<ReviewsGitScreen />);
    expect(await screen.findByText("fixture-branch")).toBeVisible();
    expect(screen.getByText("create_branch — intent")).toBeVisible();
    const query = client.getQueryCache().find({ queryKey: ["external-ops"], exact: false })!;

    deny = true;
    await act(async () => {
      await client.refetchQueries({ queryKey: query.queryKey, exact: true });
    });
    expect(await screen.findByRole("alert")).toHaveTextContent("HTTP 403");
    expect(query.state.data).toEqual(operations);
    expect(screen.queryByText("fixture-branch")).not.toBeInTheDocument();
    expect(screen.queryByText("create_branch — intent")).not.toBeInTheDocument();
  });

  it("does not carry Git rows between sessions or fetch after a known identity denial", async () => {
    const initial = { items: [{ external_operation_id: "old", action: "create_branch", state: "intent" }] };
    const current = { items: [{ external_operation_id: "new", action: "create_worktree", state: "intent" }] };
    get.mockImplementation(async (path: string) => path.endsWith("/git/links") ? empty : initial);
    const { rerender } = mount(<ReviewsGitScreen />);
    expect(await screen.findByText("create_branch — intent")).toBeVisible();
    expect(get).toHaveBeenCalledTimes(2);

    workspace.mockReturnValue({ ...context, identityError: new HubRequestError(401, undefined, "HTTP 401") });
    rerender(<ReviewsGitScreen />);
    expect(await screen.findByRole("alert")).toHaveTextContent("Select an authenticated workspace");
    expect(screen.queryByText("create_branch — intent")).not.toBeInTheDocument();
    expect(get).toHaveBeenCalledTimes(2);

    let resolveCurrent!: (value: typeof current) => void;
    get.mockImplementation(async (path: string) => path.endsWith("/git/links") ? empty
      : new Promise(resolve => { resolveCurrent = resolve; }));
    workspace.mockReturnValue({ ...context, identity: { ...context.identity, web_session_id: "new-session" } });
    rerender(<ReviewsGitScreen />);
    await waitFor(() => expect(get).toHaveBeenCalledTimes(4));
    expect(screen.queryByText("create_branch — intent")).not.toBeInTheDocument();
    await act(async () => { resolveCurrent(current); });
    expect(await screen.findByText("create_worktree — intent")).toBeVisible();
    expect(screen.queryByText("create_branch — intent")).not.toBeInTheDocument();
  });

  it("reads Inbox without listing Messages or changing read/processing state", async () => {
    get.mockResolvedValue({ items: [{ inbox_item_id: "r", kind: "request", delivery_status: "delivered",
      read_status: "unread", processing_status: "pending" }], next_cursor: null });
    mount(<InboxScreen />);
    expect(await screen.findByText("request — delivery delivered, read unread, processing pending")).toBeVisible();
    expect(get.mock.calls.map(([path]) => path)).toEqual(["/v1/workspaces/{workspace_id}/inbox"]);
  });

  for (const unavailable of ["Audit", "Timeline"]) {
    it(`keeps the independent panel when ${unavailable} fails`, async () => {
      get.mockImplementation(async (path: string) => {
        if (path.endsWith("/" + unavailable.toLowerCase())) throw Error("HTTP 404");
        return {items: [{audit_id: "a", action: "tasks.create", at: "2000-01-01T00:00:00Z"}], next_cursor: null};
      });
      mount(<ActivityScreen />);
      const panel = screen.getByRole("region", {name: unavailable});
      expect(await within(panel).findByRole("alert")).toHaveTextContent(unavailable + " unavailable: HTTP 404");
      const available = screen.getByRole("region", {name: unavailable === "Audit" ? "Timeline" : "Audit"});
      expect(await within(available).findByText(/tasks\.create/)).toBeVisible();
      expect(get.mock.calls.every(([, req]) => req.params.query.project_id === "p")).toBe(true);
    });
  }
});

import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { MemoryRouter } from "react-router";
import { afterEach, describe, expect, it, vi } from "vitest";
import { HubRequestError } from "../src/api/errors.ts";
import { WorkspaceShell } from "../src/components/WorkspaceShell.tsx";
import { WorkspaceProvider } from "../src/context/WorkspaceContext.tsx";

const get = vi.hoisted(() => vi.fn());
vi.mock("../src/api/client.ts", () => ({ hubGet: get, setCsrfToken: vi.fn() }));
vi.mock("../src/components/SyncStatus.tsx", () => ({ SyncStatus: () => null }));

const projectPath = "/v1/workspaces/{workspace_id}/projects";
const session = {
  principal_id: "principal-a",
  web_session_id: "session-a",
  deployment_incarnation: "deployment-a",
  display_name: "Fixture reader",
  csrf_token: "fixture",
  expires_at: "2099-01-01T00:00:00Z",
};
const warmPage = { items: [{ project_id: "selected", name: "Previously visible project" }], next_cursor: null };
const freshPage = { items: [{ project_id: "fresh", name: "Currently visible project" }], next_cursor: null };
const restoredSelection = { items: [{ project_id: "selected", name: "Revalidated project" }], next_cursor: null };
const pageKey = ["projects"] as const;

afterEach(() => {
  cleanup();
  get.mockReset();
  sessionStorage.clear();
});

function mount(readProjects: (workspaceId: string) => unknown, readSession = () => session) {
  get.mockImplementation(async (path: string, init?: { params: { path: { workspace_id: string } } }) => {
    switch (path) {
      case "/v1/auth/session": return readSession();
      case "/v1/workspaces": return { items: [
        { workspace_id: "workspace-a", name: "First workspace" },
        { workspace_id: "workspace-b", name: "Second workspace" },
      ] };
      case "/v1/workspaces/{workspace_id}": return { role: "member" };
      case projectPath: return readProjects(init!.params.path.workspace_id);
      default: throw new Error("Unexpected fixture request");
    }
  });
  sessionStorage.setItem("aw.workspace_id", "workspace-a");
  sessionStorage.setItem("aw.project_id", "selected");
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={queryClient}>
      <WorkspaceProvider>
        <MemoryRouter>
          <WorkspaceShell />
        </MemoryRouter>
      </WorkspaceProvider>
    </QueryClientProvider>,
  );
  return queryClient;
}

describe("Projects picker disclosure", () => {
  it.each([
    [401, "invalid_credential"], [403, "permission_denied"], [404, "not_found"], [409, "scope_changed"],
  ] as const)("hides cached data on explicit %s %s and waits for a new authorized response", async (status, code) => {
    const payloads = vi.fn().mockResolvedValue(warmPage);
    const queryClient = mount(payloads);
    const picker = screen.getByRole("combobox", { name: "Project" });
    await screen.findByRole("option", { name: "Previously visible project" });
    expect(picker).toHaveValue("selected");
    expect(screen.getByRole("option", { name: "All projects" })).toBeVisible();
    const query = queryClient.getQueryCache().find({ queryKey: pageKey, exact: false })!;

    payloads.mockRejectedValue(new HubRequestError(status, { error: { code } }, `HTTP ${status}`));
    await act(async () => {
      await queryClient.refetchQueries({ queryKey: query.queryKey, exact: true });
    });

    expect(queryClient.getQueryCache().find({ queryKey: query.queryKey })).toBe(query);
    expect(query.state.data).toEqual(warmPage);
    await waitFor(() => expect(picker).toBeDisabled());
    expect(screen.queryByRole("option", { name: "Previously visible project" })).not.toBeInTheDocument();
    expect(screen.queryByRole("option", { name: "All projects" })).not.toBeInTheDocument();
    expect(picker).toHaveValue("");
    expect(sessionStorage.getItem("aw.project_id")).toBeNull();

    let resolveFresh!: (value: typeof freshPage) => void;
    payloads.mockImplementation(() => new Promise(resolve => { resolveFresh = resolve; }));
    let recovery!: Promise<void>;
    act(() => { recovery = queryClient.refetchQueries({ queryKey: query.queryKey, exact: true }); });
    expect(picker).toBeDisabled();
    expect(screen.queryByRole("option", { name: "Previously visible project" })).not.toBeInTheDocument();
    await act(async () => {
      resolveFresh(freshPage);
      await recovery;
    });
    expect(await screen.findByRole("option", { name: "Currently visible project" })).toBeVisible();
    expect(screen.queryByRole("option", { name: "Previously visible project" })).not.toBeInTheDocument();
    expect(picker).toBeEnabled();
    expect(picker).toHaveValue("");
  });

  it.each([
    { kind: "503", error: new HubRequestError(503, undefined, "HTTP 503") },
    { kind: "network failure", error: new TypeError("Connection unavailable") },
  ])("preserves active project intent through a $kind and the Retry button", async ({ error }) => {
    const payloads = vi.fn().mockResolvedValue(warmPage);
    const queryClient = mount(payloads);
    const picker = screen.getByRole("combobox", { name: "Project" });
    await screen.findByRole("option", { name: "Previously visible project" });
    expect(picker).toHaveValue("selected");
    const query = queryClient.getQueryCache().find({ queryKey: pageKey, exact: false })!;

    payloads.mockRejectedValue(error);
    await act(async () => {
      await queryClient.refetchQueries({ queryKey: query.queryKey, exact: true });
    });
    const retry = await screen.findByRole("button", { name: "Retry projects" });
    expect(query.state.data).toEqual(warmPage);
    expect(picker).toBeDisabled();
    expect(screen.queryByRole("option", { name: "Previously visible project" })).not.toBeInTheDocument();
    expect(screen.queryByRole("option", { name: "All projects" })).not.toBeInTheDocument();
    expect(sessionStorage.getItem("aw.project_id")).toBe("selected");

    let resolve!: (value: typeof restoredSelection) => void;
    payloads.mockImplementation(() => new Promise(r => { resolve = r; }));
    fireEvent.click(retry);
    await waitFor(() => expect(resolve).toBeTypeOf("function"));
    expect(picker).toBeDisabled();
    expect(sessionStorage.getItem("aw.project_id")).toBe("selected");
    expect(screen.queryByRole("option", { name: "Previously visible project" })).not.toBeInTheDocument();
    await act(async () => { resolve(restoredSelection); });
    expect(await screen.findByRole("option", { name: "Revalidated project" })).toBeVisible();
    expect(queryClient.getQueryCache().find({ queryKey: query.queryKey })).toBe(query);
    expect(picker).toBeEnabled();
    expect(picker).toHaveValue("selected");
    expect(sessionStorage.getItem("aw.project_id")).toBe("selected");
  });

  it("retains an unseen selection until a complete authorized page proves absence", async () => {
    const payloads = vi.fn().mockResolvedValue(warmPage);
    const queryClient = mount(payloads);
    const picker = screen.getByRole("combobox", { name: "Project" });
    await screen.findByRole("option", { name: "Previously visible project" });

    payloads.mockResolvedValue({ ...freshPage, next_cursor: "fixture-opaque-page-cursor" });
    await act(async () => {
      await queryClient.refetchQueries({ queryKey: pageKey, exact: false });
    });
    expect(await screen.findByRole("option", { name: "Currently visible project" })).toBeVisible();
    expect(screen.queryByRole("option", { name: "Previously visible project" })).not.toBeInTheDocument();
    expect(sessionStorage.getItem("aw.project_id")).toBe("selected");
    expect(picker).toHaveDisplayValue("Current project (not on this page)");

    payloads.mockResolvedValue(freshPage);
    await act(async () => {
      await queryClient.refetchQueries({ queryKey: pageKey, exact: false });
    });
    await waitFor(() => expect(picker).toHaveDisplayValue("All projects"));
    expect(sessionStorage.getItem("aw.project_id")).toBeNull();
    expect(screen.queryByRole("option", { name: "Current project (not on this page)" })).not.toBeInTheDocument();
  });

  it("ignores a late prior workspace response after switching workspaces", async () => {
    let deferPrior = false;
    let resolvePrior!: (value: typeof warmPage) => void;
    const queryClient = mount(id => {
      if (id === "workspace-b") return freshPage;
      if (!deferPrior) return warmPage;
      return new Promise(resolve => { resolvePrior = resolve; });
    });
    await screen.findByRole("option", { name: "Previously visible project" });
    await screen.findByRole("option", { name: "Second workspace" });

    deferPrior = true;
    act(() => { void queryClient.refetchQueries({ queryKey: pageKey, exact: false }); });
    await waitFor(() => expect(resolvePrior).toBeTypeOf("function"));
    fireEvent.change(screen.getByRole("combobox", { name: "Workspace" }), { target: { value: "workspace-b" } });
    expect(await screen.findByRole("option", { name: "Currently visible project" })).toBeVisible();
    expect(sessionStorage.getItem("aw.project_id")).toBeNull();
    await act(async () => { resolvePrior(warmPage); });
    expect(screen.queryByRole("option", { name: "Previously visible project" })).not.toBeInTheDocument();
    expect(screen.getByRole("option", { name: "Currently visible project" })).toBeVisible();
  });

  it.each(["principal_id", "web_session_id", "deployment_incarnation"] as const)(
    "does not reuse a project page after a change of %s",
    async (field) => {
      let identity = session;
      const payloads = vi.fn().mockResolvedValue(warmPage);
      const queryClient = mount(payloads, () => identity);
      await screen.findByRole("option", { name: "Previously visible project" });
      const picker = screen.getByRole("combobox", { name: "Project" });

      let resolveFresh!: (value: typeof freshPage) => void;
      payloads.mockImplementation(() => new Promise(resolve => { resolveFresh = resolve; }));
      identity = { ...session, [field]: "replacement" };
      await act(async () => {
        await queryClient.refetchQueries({ queryKey: ["identity"], exact: true });
      });
      await waitFor(() => expect(payloads).toHaveBeenCalledTimes(2));
      expect(picker).toBeDisabled();
      expect(screen.queryByRole("option", { name: "Previously visible project" })).not.toBeInTheDocument();
      expect(sessionStorage.getItem("aw.project_id")).toBeNull();

      await act(async () => { resolveFresh(freshPage); });
      expect(await screen.findByRole("option", { name: "Currently visible project" })).toBeVisible();
      expect(picker).toBeEnabled();
    },
  );
});

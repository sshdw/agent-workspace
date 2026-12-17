import { HubRequestError } from "../src/api/errors.ts";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, describe, expect, it, vi } from "vitest";
import { TaskReviewRequest } from "../src/components/TaskReviewRequest.tsx";

const mocks = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn() }));
vi.mock("../src/api/client.ts", () => ({ hubGet: mocks.get, hubPost: mocks.post }));
afterEach(() => { cleanup(); sessionStorage.clear(); vi.resetAllMocks(); });
const props = {
  sessionId: "session", workspaceId: "workspace", taskId: "task", projectId: "project",
  revision: "6", resultId: "result", contextVersion: "current-context-version",
  eligibleState: true, hasCurrent: false, refresh: vi.fn(),
};
function setup(role = "owner", visibility = "workspace") {
  mocks.get.mockImplementation(async (url: string) => {
    if (url.endsWith("/session")) return {web_session_id: props.sessionId};
    if (url.endsWith("/{workspace_id}")) return {workspace_id: props.workspaceId, role};
    if (url.endsWith("/projects")) return {items: [{project_id: props.projectId, visibility}]};
    if (url.endsWith("/{task_id}")) return {task_id: props.taskId, project_id: props.projectId,
      result_id: props.resultId, revision: props.revision, status: "working"};
    if (url.endsWith("/context")) return {task_id: props.taskId, task_revision: props.revision, context_version: props.contextVersion};
    if (url.endsWith("/{result_id}")) return {task_id: props.taskId, result_id: props.resultId};
    if (url.endsWith("/reviews")) return {items: []};
    throw Error("Unexpected path");
  });
  const client = new QueryClient({defaultOptions: {queries: {retry: false}}});
  const mounted = render(<QueryClientProvider client={client}><TaskReviewRequest {...props}/></QueryClientProvider>);
  return { ...mounted, button: screen.getByRole("button", {name: "Request review"}) };
}
describe("ordinary review request", () => {
  it("verifies the current result, sends one fenced-by-revision request and refreshes canonical status", async () => {
    const { button } = setup();
    mocks.post.mockResolvedValue({status: "requested"});
    await waitFor(() => expect(button).toBeEnabled());
    expect(mocks.post).not.toHaveBeenCalled();
    fireEvent.click(button); fireEvent.click(button);
    await waitFor(() => expect(props.refresh).toHaveBeenCalledTimes(1));
    expect(mocks.post).toHaveBeenCalledTimes(1);
    expect(mocks.post).toHaveBeenCalledWith("/v1/workspaces/{workspace_id}/tasks/{task_id}/reviews",
      expect.objectContaining({idempotencyKey: expect.stringMatching(/^[0-9a-f-]{36}$/),
        body: {expected_revision: "6", result_id: "result", context_version: props.contextVersion}}));
    expect(await screen.findByText(/Hub accepted the request/)).toBeVisible();
    fireEvent.click(screen.getByRole("button", {name: "Check current review status"}));
    expect(props.refresh).toHaveBeenCalledTimes(2);
    expect(mocks.post).toHaveBeenCalledTimes(1);
  });
  it.each([
    ["lost reply", new TypeError("Connection lost")],
    ["pending conflict", new HubRequestError(409, {error: {code: "operation_pending"}}, "Pending")],
    ["untyped conflict", new HubRequestError(409, undefined, "Conflict")],
  ])("keeps the original intent after %s, reload and empty canonical read", async (_label, error) => {
    const mounted = setup();
    mocks.post.mockRejectedValue(error);
    await waitFor(() => expect(mounted.button).toBeEnabled());
    fireEvent.click(mounted.button);
    await screen.findByText(/outcome is not confirmed/);
    const original = mocks.post.mock.calls[0][1].idempotencyKey;
    expect(sessionStorage.getItem(sessionStorage.key(0)!)).toBe(original);
    mounted.unmount();
    const { button } = setup();
    await screen.findByText(/outcome is not confirmed/);
    expect(button).toBeDisabled();
    fireEvent.click(screen.getByRole("button", {name: "Check current review status"}));
    fireEvent.click(button);
    expect(mocks.post).toHaveBeenCalledTimes(1);
    expect(sessionStorage.getItem(sessionStorage.key(0)!)).toBe(original);
  });
  it("releases a definite pre-write revision conflict", async () => {
    const { button } = setup();
    mocks.post.mockRejectedValue(new HubRequestError(409, {error: {code: "revision_conflict"}}, "Revision changed"));
    await waitFor(() => expect(button).toBeEnabled());
    fireEvent.click(button);
    await screen.findByText(/Hub declined the request/);
    expect(sessionStorage.length).toBe(0);
    expect(mocks.post).toHaveBeenCalledTimes(1);
  });
  it.each([["viewer", "workspace"], ["owner", "restricted"]])("does not offer writes for %s / %s", async (role, visibility) => {
    const { button } = setup(role, visibility);
    await screen.findByText(/require verified coordinator access/);
    expect(button).toBeDisabled(); expect(mocks.post).not.toHaveBeenCalled();
  });
});

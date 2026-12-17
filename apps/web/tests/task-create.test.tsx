import { transferableAbortController } from "node:util";
import { onlineManager, QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { createContext, useContext } from "react";
import { createMemoryRouter, Route, RouterProvider, Routes } from "react-router";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { HubRequestError } from "../src/api/errors.ts";
import { TasksScreen } from "../src/screens/TasksScreen.tsx";

const mocks = vi.hoisted(() => ({ get: vi.fn(), post: vi.fn(), scope: vi.fn() }));
vi.mock("../src/api/client.ts", () => ({ hubGet: mocks.get, hubPost: mocks.post }));
const RenderScope = createContext(0);
vi.mock("../src/context/WorkspaceContext.tsx", () => ({
  useWorkspace: () => {
    useContext(RenderScope);
    return mocks.scope();
  },
}));

const uuid = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
const workspace = uuid(1);
const project = uuid(2);
const principal = uuid(3);
const session = uuid(4);
const incarnation = uuid(5);
const taskId = uuid(6);
const other = uuid(7);
const sessionPath = "/v1/auth/session";
const workspacePath = "/v1/workspaces/{workspace_id}";
const projectPath = `${workspacePath}/projects`;
const taskPath = `${workspacePath}/tasks`;
const recordPath = `${taskPath}/{task_id}`;
const receiptPath = `${workspacePath}/operations/{operation_id}`;
const hubIdentity = {
  principal_id: principal, web_session_id: session, deployment_incarnation: incarnation,
  csrf_token: "a".repeat(64), expires_at: "2099-01-01T00:00:00Z",
};
const scope = {
  workspaceId: workspace, projectId: project,
  identity: { ...hubIdentity, csrf_token: "b".repeat(64) }, identityLoading: false, identityError: null,
};
const projectRecord = { project_id: project, name: "Seed project", visibility: "workspace" };
const showModal = Object.getOwnPropertyDescriptor(HTMLDialogElement.prototype, "showModal");
const closeModal = Object.getOwnPropertyDescriptor(HTMLDialogElement.prototype, "close");
const task = { task_id: taskId, project_id: project, title: "Write the routing checklist" };
const error = (status: number, code: string, retry?: number) =>
  new HubRequestError(status, { error: { code, request_id: uuid(8) } }, "Private detail should not be rendered", retry);

function mount(client = new QueryClient({ defaultOptions: { queries: { retry: false } } })) {
  const router = createMemoryRouter([{ path: "*", element: (
    <Routes><Route path="/tasks/*" element={<TasksScreen />} /></Routes>
  ) }], { initialEntries: ["/tasks"] });
  let scopeVersion = 0;
  const tree = () => <QueryClientProvider client={client}>
    <RenderScope.Provider value={scopeVersion}><RouterProvider router={router} /></RenderScope.Provider>
  </QueryClientProvider>;
  const view = render(tree());
  return { ...view, update: () => { scopeVersion++; view.rerender(tree()); }, client, router };
}

async function fill(title = task.title) {
  fireEvent.change(await screen.findByRole("textbox", { name: "Title" }), { target: { value: title } });
  fireEvent.change(screen.getByRole("textbox", { name: "Description" }), { target: { value: "Create from an empty task list." } });
  fireEvent.change(screen.getByRole("spinbutton", { name: /Priority/ }), { target: { value: "75" } });
  fireEvent.change(screen.getByRole("textbox", { name: /Acceptance criteria/ }),
    { target: { value: "The task is visible.\n\nThe readback matches." } });
}

const submit = () => fireEvent.click(screen.getByRole("button", { name: "Create task", exact: true }));
type Get = (path: string, options?: any) => Promise<any>;
let handle: Get;
beforeEach(() => {
  // Data-router navigations construct native Node Requests in this test
  // runtime, so their controllers need to be from the same implementation.
  vi.stubGlobal("AbortController", transferableAbortController().constructor);
  // jsdom has no native dialog methods. Chromium exercises modality and focus.
  if (!showModal) Object.defineProperty(HTMLDialogElement.prototype, "showModal", {
    configurable: true, value(this: HTMLDialogElement) { this.open = true; },
  });
  if (!closeModal) Object.defineProperty(HTMLDialogElement.prototype, "close", {
    configurable: true, value(this: HTMLDialogElement) { this.open = false; },
  });
  mocks.scope.mockReturnValue(scope);
  mocks.post.mockResolvedValue(task);
  handle = async (path) => {
    if (path === sessionPath) return hubIdentity;
    if (path === projectPath) return { items: [projectRecord], next_cursor: null };
    if (path === workspacePath) return { workspace_id: workspace, role: "member" };
    if (path === taskPath) return { items: [], next_cursor: null };
    if (path === recordPath) return task;
    throw new Error(`Unexpected GET ${path}`);
  };
  mocks.get.mockImplementation((path, options) => handle(path, options));
});
afterEach(() => {
  cleanup();
  window.sessionStorage.clear();
  if (!showModal) Reflect.deleteProperty(HTMLDialogElement.prototype, "showModal");
  if (!closeModal) Reflect.deleteProperty(HTMLDialogElement.prototype, "close");
  onlineManager.setOnline(true);
  vi.unstubAllGlobals();
  vi.resetAllMocks();
});

it("creates from a confirmed empty list, uses current CSRF and one UUID, and waits for canonical readback", async () => {
  const base = handle;
  let release!: (value: typeof task) => void;
  handle = async (path, options) => {
    if (path === recordPath) {
      expect(options.params.path).toEqual({ workspace_id: workspace, task_id: taskId });
      expect(options.cache).toBe("no-store");
      return new Promise(resolve => { release = resolve; });
    }
    return base(path, options);
  };
  mount();
  expect(await screen.findByText("No tasks match these filters.")).toBeVisible();
  await fill();
  const form = screen.getByRole("button", { name: "Create task", exact: true }).closest("form")!;
  fireEvent.submit(form);
  fireEvent.submit(form);
  await waitFor(() => expect(release).toBeTypeOf("function"));
  expect(mocks.post).toHaveBeenCalledTimes(1);
  expect(screen.queryByText("Task created.")).not.toBeInTheDocument();
  expect(mocks.post).toHaveBeenCalledWith(taskPath, expect.objectContaining({
    params: { path: { workspace_id: workspace } }, headers: { "X-AW-CSRF": hubIdentity.csrf_token },
    idempotencyKey: expect.stringMatching(/^[a-f0-9-]{36}$/),
    body: {
      project_id: project, title: task.title, description: "Create from an empty task list.", priority: 75,
      acceptance_criteria: ["The task is visible.", "The readback matches."],
    },
  }));
  await act(async () => release(task));
  expect(await screen.findByText("Task created.")).toBeVisible();
  expect(screen.getByRole("link", { name: "Open created task" })).toHaveAttribute("href", `/tasks/${taskId}`);
});

it("rejects invalid and out-of-range fields and focuses the first invalid control", async () => {
  mount();
  const title = await screen.findByRole("textbox", { name: "Title" });
  fireEvent.change(title, { target: { value: "😀".repeat(201) } });
  submit();
  expect(screen.getByRole("alert")).toHaveTextContent("Enter a title of 1–200 characters.");
  expect(title).toHaveFocus();
  await fill("😀".repeat(200));
  const description = screen.getByRole("textbox", { name: "Description" });
  fireEvent.change(description, { target: { value: "x".repeat(16_001) } });
  submit();
  expect(description).toHaveFocus();
  expect(description).toHaveAttribute("aria-invalid", "true");
  await fill();
  const priority = screen.getByRole("spinbutton", { name: /Priority/ });
  fireEvent.change(priority, { target: { value: "101" } });
  submit();
  expect(priority).toHaveFocus();
  fireEvent.change(priority, { target: { value: "1.5" } });
  submit();
  expect(priority).toHaveFocus();
  fireEvent.change(priority, { target: { value: "0" } });
  const criteria = screen.getByRole("textbox", { name: /Acceptance criteria/ });
  fireEvent.change(criteria, { target: { value: Array(31).fill("Criteria").join("\n") } });
  submit();
  expect(criteria).toHaveFocus();
  expect(screen.getByRole("alert")).toHaveTextContent("Enter 1–30 non-empty criteria");
  expect(mocks.post).not.toHaveBeenCalled();
});

it.each([
  ["viewer", "Your current workspace role does not allow task creation."],
  ["restricted", "Task creation is unavailable here because restricted-project write access cannot be verified."],
  ["missing", "Access to the selected project could not be confirmed."],
])("never enables a create for %s", async (kind, message) => {
  const base = handle;
  handle = async (path, options) => {
    if (kind === "viewer" && path === workspacePath) return { workspace_id: workspace, role: "viewer" };
    if (kind === "restricted" && path === projectPath) {
      return { items: [{ ...projectRecord, visibility: "restricted" }], next_cursor: null };
    }
    if (kind === "missing" && path === projectPath) return { items: [], next_cursor: null };
    return base(path, options);
  };
  mount();
  expect(await screen.findByText(message)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Create task", exact: true })).not.toBeInTheDocument();
  expect(mocks.post).not.toHaveBeenCalled();
});

it("requires explicit owner project selection and a bound session; never default-selects a project", async () => {
  mocks.scope.mockReturnValue({ ...scope, projectId: null });
  const view = mount();
  expect(await screen.findByText("Select a project in the workspace navigation to create a task.")).toBeVisible();
  expect(mocks.get).not.toHaveBeenCalledWith(projectPath, expect.anything());
  mocks.scope.mockReturnValue({ ...scope, identity: null });
  view.update();
  expect(await screen.findByText("Task creation needs a verified workspace session.")).toBeVisible();
  expect(mocks.post).not.toHaveBeenCalled();
});

it("clears a populated draft when the submission preflight sees project access revoked", async () => {
  const base = handle;
  mount();
  await fill();
  handle = async (path, options) => {
    if (path === projectPath) throw error(404, "not_found");
    return base(path, options);
  };
  submit();
  expect(await screen.findByText(/HTTP 404 \(not_found\)/)).toBeVisible();
  expect(screen.queryByRole("textbox", { name: "Title" })).not.toBeInTheDocument();
  expect(mocks.post).not.toHaveBeenCalled();
  handle = base;
  fireEvent.click(screen.getByRole("button", { name: "Check access" }));
  expect(await screen.findByRole("textbox", { name: "Title" })).toHaveValue("");
});

it("never queues an offline write; on reconnect only one explicit unchanged retry is available", async () => {
  mocks.post.mockRejectedValue(error(503, "service_unavailable", 1));
  mount();
  await fill();
  submit();
  expect(await screen.findByText(/Outcome unknown.*503/)).toBeVisible();
  expect(screen.getByRole("button", { name: "Retry same request" })).toBeDisabled();
  act(() => onlineManager.setOnline(false));
  expect(await screen.findByText(/Offline. Reconnect/)).toBeVisible();
  expect(screen.queryByRole("button", { name: "Retry same request" })).not.toBeInTheDocument();
  act(() => onlineManager.setOnline(true));
  const retry = await screen.findByRole("button", { name: "Retry same request" });
  await waitFor(() => expect(retry).toBeEnabled(), { timeout: 2200 });
  expect(mocks.post).toHaveBeenCalledTimes(1);
  fireEvent.click(retry);
  await waitFor(() => expect(mocks.post).toHaveBeenCalledTimes(2));
  expect(mocks.post.mock.calls[1]?.[1].idempotencyKey).toEqual(mocks.post.mock.calls[0]?.[1].idempotencyKey);
  expect(mocks.post.mock.calls[1]?.[1].body).toEqual(mocks.post.mock.calls[0]?.[1].body);
  await waitFor(() => expect(screen.queryByRole("button", { name: "Retry same request" })).not.toBeInTheDocument());
  expect(screen.getByRole("button", { name: "Check creation outcome" })).toBeVisible();
  expect(screen.queryByText("Task created.")).not.toBeInTheDocument();
});

it("does not dispatch a POST when the browser goes offline during preflight", async () => {
  const base = handle;
  mount();
  await fill();
  let release!: (value: typeof hubIdentity) => void;
  handle = async (path, options) => {
    if (path === sessionPath) return new Promise(resolve => { release = resolve; });
    return base(path, options);
  };
  submit();
  await waitFor(() => expect(release).toBeTypeOf("function"));
  await act(async () => {
    onlineManager.setOnline(false);
    handle = base;
    release(hubIdentity);
  });
  expect(await screen.findByText(/No task request was sent/)).toBeVisible();
  act(() => onlineManager.setOnline(true));
  expect(await screen.findByRole("textbox", { name: "Title" })).toHaveValue(task.title);
  expect(mocks.post).not.toHaveBeenCalled();
});

it("discards a delayed response after scope change; reconciles the original on return with only its opaque key", async () => {
  let release!: (value: typeof task) => void;
  let signal!: AbortSignal;
  mocks.post.mockImplementationOnce((_path, options) => {
    signal = options.signal;
    return new Promise(resolve => { release = resolve; });
  });
  const view = mount();
  await fill();
  submit();
  await waitFor(() => expect(release).toBeTypeOf("function"));
  const key = mocks.post.mock.calls[0]?.[1].idempotencyKey;
  mocks.scope.mockReturnValue({ ...scope, projectId: other });
  view.update();
  expect(await screen.findByText("Access to the selected project could not be confirmed.")).toBeVisible();
  expect(signal.aborted).toBe(true);
  await act(async () => release(task));
  expect(screen.queryByText("Task created.")).not.toBeInTheDocument();
  expect(mocks.get).not.toHaveBeenCalledWith(recordPath, expect.anything());
  const base = handle;
  handle = async (path, options) => {
    if (path === receiptPath) {
      expect(options.params.path).toEqual({ workspace_id: workspace, operation_id: key });
      return { operation_id: key, operation_type: "createTask", status: "committed", created_at: "2026-12-17T17:00:00Z",
        target: { kind: "task", id: taskId, project_id: project } };
    }
    return base(path, options);
  };
  mocks.scope.mockReturnValue(scope);
  view.update();
  fireEvent.click(await screen.findByRole("button", { name: "Check creation outcome" }));
  expect(screen.queryByRole("button", { name: "Retry same request" })).not.toBeInTheDocument();
  expect(await screen.findByText("Task created.")).toBeVisible();
  expect(mocks.post).toHaveBeenCalledTimes(1);
});

it("prompts on Graph navigation, preserves the draft on Keep, and discards only after confirmation", async () => {
  const { router } = mount();
  await fill("Unsent task");
  const leave = new Event("beforeunload", { cancelable: true });
  expect(window.dispatchEvent(leave)).toBe(false);
  const graph = screen.getByRole("link", { name: "Graph view" });
  fireEvent.click(graph);
  expect(await screen.findByRole("dialog", { name: "Discard unfinished task?" })).toBeVisible();
  expect(router.state.location.pathname).toBe("/tasks");
  fireEvent.click(screen.getByRole("button", { name: "Keep editing" }));
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(screen.getByRole("textbox", { name: "Title" })).toHaveValue("Unsent task");
  fireEvent.click(graph);
  fireEvent.click(await screen.findByRole("button", { name: "Discard draft" }));
  expect(await screen.findByRole("heading", { name: "Task graph" })).toBeVisible();
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(window.dispatchEvent(new Event("beforeunload", { cancelable: true }))).toBe(true);
  await act(async () => { await router.navigate(-1); });
  expect(await screen.findByRole("textbox", { name: "Title" })).toHaveValue("");
  expect(mocks.post).not.toHaveBeenCalled();
});

it("discarding an invalidated scope never prompts or preserves protected draft fields", async () => {
  const view = mount();
  await fill("Protected unsent task");
  mocks.scope.mockReturnValue({ ...scope, identity: null });
  view.update();
  expect(await screen.findByText("Task creation needs a verified workspace session.")).toBeVisible();
  expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
  expect(screen.queryByDisplayValue("Protected unsent task")).not.toBeInTheDocument();
  expect(window.dispatchEvent(new Event("beforeunload", { cancelable: true }))).toBe(true);
  expect(mocks.post).not.toHaveBeenCalled();
});

it("persists only a lost write's UUID across a fresh client and requires a verified receipt and task readback", async () => {
  mocks.post.mockRejectedValueOnce(new TypeError("Synthetic lost response"));
  const first = mount();
  await fill("Unsent data must not cross reload");
  submit();
  expect(await screen.findByRole("button", { name: "Retry same request" })).toBeVisible();
  const key = mocks.post.mock.calls[0]?.[1].idempotencyKey;
  const storageKey = window.sessionStorage.key(0)!;
  expect(window.sessionStorage.length).toBe(1);
  expect(window.sessionStorage.getItem(storageKey)).toBe(key);
  const base = handle;
  let attempted = 0;
  let releaseReadback!: (value: typeof task) => void;
  handle = async (path, options) => {
    if (path === receiptPath) {
      expect(options.params.path).toEqual({ workspace_id: workspace, operation_id: key });
      expect(options.cache).toBe("no-store");
      attempted++;
      if (attempted === 1) throw error(404, "not_found");
      if (attempted === 2) return undefined;
      if (attempted === 3) return { operation_id: key, operation_type: "createTask", status: "rejected" };
      return { operation_id: key, operation_type: "createTask", status: "committed",
        created_at: "2026-12-17T17:00:00Z", target: { kind: "task", id: taskId, project_id: project } };
    }
    if (path === recordPath) return new Promise(resolve => { releaseReadback = resolve; });
    return base(path, options);
  };
  // A new QueryClient and remount model the reload; only sessionStorage survives.
  first.unmount();
  mount();
  const check = await screen.findByRole("button", { name: "Check creation outcome" });
  expect(screen.queryByRole("button", { name: "Retry same request" })).not.toBeInTheDocument();
  expect(screen.queryByRole("textbox", { name: "Title" })).not.toBeInTheDocument();
  expect(mocks.post).toHaveBeenCalledTimes(1);
  for (const n of [1, 2, 3]) {
    fireEvent.click(check);
    await waitFor(() => {
      expect(attempted).toBe(n);
      expect(check).toBeEnabled();
    });
    expect(window.sessionStorage.getItem(storageKey)).toBe(key);
    expect(screen.queryByRole("button", { name: "Create task", exact: true })).not.toBeInTheDocument();
  }
  fireEvent.click(check);
  await waitFor(() => expect(releaseReadback).toBeTypeOf("function"));
  expect(window.sessionStorage.getItem(storageKey)).toBe(key);
  expect(mocks.post).toHaveBeenCalledTimes(1);
  await act(async () => releaseReadback(task));
  expect(await screen.findByText("Task created.")).toBeVisible();
  expect(window.sessionStorage.getItem(storageKey)).toBeNull();
});

it.each([
  ["bare 400", new HubRequestError(400, undefined, "Untyped response")],
  ["unknown 422 code", error(422, "future_unknown_error")],
  ["mismatched status and code", error(415, "invalid_request")],
  ["missing request ID", new HubRequestError(400, { error: { code: "invalid_request" } }, "Untyped response")],
])("preserves the original key without a resend on %s", async (_case, rejected) => {
  mocks.post.mockRejectedValueOnce(rejected);
  const view = mount();
  await fill();
  submit();
  expect(await screen.findByText(/Outcome unknown.*Check the original Hub receipt/)).toBeVisible();
  const key = mocks.post.mock.calls[0]?.[1].idempotencyKey;
  const storageKey = window.sessionStorage.key(0)!;
  expect(window.sessionStorage.getItem(storageKey)).toBe(key);
  view.unmount();
  mount();
  expect(await screen.findByRole("button", { name: "Check creation outcome" })).toBeVisible();
  expect(screen.queryByRole("button", { name: "Create task", exact: true })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Retry same request" })).not.toBeInTheDocument();
  expect(mocks.post).toHaveBeenCalledTimes(1);
  expect(window.sessionStorage.getItem(storageKey)).toBe(key);
});

it("checks a 409 operation_pending by GET only, using the original operation UUID", async () => {
  mocks.post.mockRejectedValueOnce(error(409, "operation_pending"));
  const base = handle;
  let checked = "";
  handle = async (path, options) => {
    if (path === receiptPath) {
      checked = options.params.path.operation_id;
      return { operation_id: checked, operation_type: "createTask", status: "pending",
        created_at: "2026-12-17T17:00:00Z" };
    }
    return base(path, options);
  };
  mount();
  await fill();
  submit();
  expect(await screen.findByText(/HTTP 409 \(operation_pending\)/)).toBeVisible();
  const key = mocks.post.mock.calls[0]?.[1].idempotencyKey;
  const storageKey = window.sessionStorage.key(0)!;
  const check = screen.getByRole("button", { name: "Check creation outcome" });
  expect(screen.queryByRole("button", { name: "Retry same request" })).not.toBeInTheDocument();
  fireEvent.click(check);
  await waitFor(() => {
    expect(checked).toBe(key);
    expect(check).toBeEnabled();
  });
  expect(screen.queryByRole("button", { name: "Retry same request" })).not.toBeInTheDocument();
  expect(screen.queryByRole("button", { name: "Create task", exact: true })).not.toBeInTheDocument();
  expect(mocks.post).toHaveBeenCalledTimes(1);
  expect(window.sessionStorage.getItem(storageKey)).toBe(key);
});

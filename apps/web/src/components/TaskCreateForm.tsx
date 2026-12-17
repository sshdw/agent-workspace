import { useEffect, useId, useLayoutEffect, useRef, useState, useSyncExternalStore, type ChangeEvent, type FocusEvent, type FormEvent } from "react";
import { onlineManager, useQuery, useQueryClient, type QueryClient } from "@tanstack/react-query";
import { Link, useBlocker } from "react-router";
import { hubGet, hubPost, type SessionIdentity } from "../api/client.ts";
import { HubRequestError } from "../api/errors.ts";
import type { operations } from "../api/schema.d.ts";
import { useWorkspace } from "../context/WorkspaceContext.tsx";
import "./task-create.css";

type Scope = { workspace: string; project: string; principal: string; session: string; incarnation: string };
type Payload = operations["createTask"]["requestBody"]["content"]["application/json"];
type Task = operations["getTask"]["responses"][200]["content"]["application/json"];
type Receipt = operations["getOperation"]["responses"][200]["content"]["application/json"];
type Fields = { title: string; description: string; priority: string; criteria: string };
type Intent = { key: string; payload: Payload };
type Pending = { key: string; notBefore: number };
const blank: Fields = { title: "", description: "", priority: "", criteria: "" };
const idPattern = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;
const validId = (value: unknown): value is string => typeof value === "string" && idPattern.test(value);
const isOnline = () => onlineManager.isOnline() && navigator.onLine;
const subscribeOnline = (listener: () => void) => {
  window.addEventListener("online", listener);
  window.addEventListener("offline", listener);
  const unsubscribe = onlineManager.subscribe(listener);
  return () => {
    window.removeEventListener("online", listener);
    window.removeEventListener("offline", listener);
    unsubscribe();
  };
};

class CreateUnavailable extends Error {}
class OperationStorageUnavailable extends Error {}

const unavailable = "unavailable" as const;
function storedOperation(storageKey: string): string | null {
  try {
    const key = window.sessionStorage.getItem(storageKey);
    return key === null || validId(key) ? key : unavailable;
  } catch {
    return unavailable;
  }
}

function protectOperation(storageKey: string, key: string, first: boolean) {
  try {
    if (first) {
      // Recheck after preflight. Never overwrite a marker already in this tab.
      if (window.sessionStorage.getItem(storageKey) !== null) throw new OperationStorageUnavailable();
      window.sessionStorage.setItem(storageKey, key);
    }
    if (storedOperation(storageKey) !== key) throw new OperationStorageUnavailable();
  } catch {
    throw new OperationStorageUnavailable();
  }
}

// Only these typed, documented create rejections prove that a first attempt
// did not create a task. A status alone (or a later retry rejection) cannot.
const noCreateEffect: Readonly<Record<number, readonly string[]>> = {
  400: ["invalid_request", "version_invalid"],
  406: ["version_unsupported"],
  412: ["precondition_required"],
  413: ["payload_too_large"],
  415: ["media_type_unsupported"],
  422: ["invalid_reference"],
};
function isDefiniteRejection(error: HubRequestError) {
  return validId(error.requestId) && !!error.code && noCreateEffect[error.status]?.includes(error.code);
}

function authorityLost(error: unknown) {
  return error instanceof CreateUnavailable || (error instanceof HubRequestError &&
    ([401, 403, 404].includes(error.status) || error.code === "scope_changed"));
}

function errorReference(error: unknown) {
  if (!(error instanceof HubRequestError)) return "";
  const code = error.code && /^[a-z0-9_.-]{1,100}$/.test(error.code) ? ` (${error.code})` : "";
  const request = validId(error.requestId) ? ` Request ID: ${error.requestId}.` : "";
  return ` HTTP ${error.status}${code}.${request}`;
}

async function currentSession(scope: Scope, signal: AbortSignal): Promise<SessionIdentity> {
  const identity: SessionIdentity = await hubGet("/v1/auth/session", { signal, cache: "no-store" });
  if (!identity || identity.principal_id !== scope.principal || identity.web_session_id !== scope.session ||
      identity.deployment_incarnation !== scope.incarnation || !(Date.parse(identity.expires_at) > Date.now()) ||
      typeof identity.csrf_token !== "string" || identity.csrf_token.length < 32 || identity.csrf_token.length > 512) {
    throw new CreateUnavailable("Workspace session changed or could not be verified.");
  }
  return identity;
}

async function currentAuthority(scope: Scope, signal: AbortSignal) {
  const session = await currentSession(scope, signal);
  const params = { path: { workspace_id: scope.workspace } };
  const [workspace, projects] = await Promise.all([
    hubGet("/v1/workspaces/{workspace_id}", { params, signal, cache: "no-store" }),
    hubGet("/v1/workspaces/{workspace_id}/projects", { params, signal, cache: "no-store" }),
  ]);
  if (workspace?.workspace_id === scope.workspace && workspace.role === "viewer") {
    throw new CreateUnavailable("Your current workspace role does not allow task creation.");
  }
  if (workspace?.workspace_id !== scope.workspace || !["owner", "admin", "member"].includes(workspace?.role)) {
    throw new CreateUnavailable("Your current workspace role could not be verified.");
  }
  const project = Array.isArray(projects?.items) ? projects.items.find(
    (row: { project_id?: string } | null) => row?.project_id === scope.project,
  ) : null;
  if (!project || typeof project.name !== "string" || !project.name.trim()) {
    throw new CreateUnavailable("Access to the selected project could not be confirmed.");
  }
  // listProjects supplies visibility, not effective restricted-project write grants.
  if (project.visibility !== "workspace") {
    throw new CreateUnavailable("Task creation is unavailable here because restricted-project write access cannot be verified.");
  }
  return { name: project.name as string, csrf: session.csrf_token };
}

function validate(fields: Fields): { field: keyof Fields; message: string } | { criteria: string[]; priority: number } {
  const bounded = (value: string, max: number) => !!value.trim() && [...value].length <= max && !value.includes("\0");
  if (!bounded(fields.title, 200)) return { field: "title", message: "Enter a title of 1–200 characters." };
  if (!bounded(fields.description, 16_000)) {
    return { field: "description", message: "Enter a description of 1–16,000 characters." };
  }
  const priority = Number(fields.priority);
  if (!fields.priority.trim() || !Number.isInteger(priority) || priority < 0 || priority > 100) {
    return { field: "priority", message: "Enter a whole-number priority from 0 to 100." };
  }
  const criteria = fields.criteria.split(/\r?\n/).filter(line => line.trim());
  if (criteria.length < 1 || criteria.length > 30 || criteria.some(line => !bounded(line, 16_000))) {
    return { field: "criteria", message: "Enter 1–30 non-empty criteria, at most 16,000 characters each." };
  }
  return { criteria, priority };
}

// Preserve only the opaque operation UUID in this tab across reload. Retry
// timing and the frozen payload stay in memory; a remount can only read the
// receipt. Excluding incarnation from the storage scope keeps an older
// deployment's unresolved operation blocked until authorized reconciliation.
const pendingByClient = new WeakMap<QueryClient, Map<string, Pending>>();
function pendingFor(client: QueryClient) {
  let journal = pendingByClient.get(client);
  if (!journal) {
    journal = new Map();
    pendingByClient.set(client, journal);
  }
  return journal;
}

function revealCriteriaFocus(event: FocusEvent<HTMLTextAreaElement>) {
  const control = event.currentTarget;
  // Some browsers reveal the caret on Tab but leave the rest of the textarea
  // clipped. After native focus scrolling, move only the necessary vertical
  // distance, and only if this is still the keyboard-visible control.
  requestAnimationFrame(() => {
    if (document.activeElement !== control || !control.matches(":focus-visible")) return;
    const { top, bottom, height } = control.getBoundingClientRect();
    const viewport = window.visualViewport;
    const margin = 8;
    const start = (viewport?.offsetTop ?? 0) + margin;
    const end = start - margin * 2 + (viewport?.height ?? window.innerHeight);
    if (height <= 0 || height > end - start) return;
    const delta = top < start ? top - start : bottom > end ? bottom - end : 0;
    if (delta !== 0) window.scrollBy({ top: delta, left: 0, behavior: "instant" });
  });
}

export function TaskCreateForm({ initiallyOpen }: { initiallyOpen: boolean }) {
  const { workspaceId, projectId, identity, identityLoading, identityError } = useWorkspace();
  if (!identity || identityLoading || identityError || !validId(workspaceId) ||
      !validId(identity.principal_id) || !validId(identity.web_session_id) || !validId(identity.deployment_incarnation)) {
    return <p role="status">Task creation needs a verified workspace session.</p>;
  }
  if (!validId(projectId)) return <p>Select a project in the workspace navigation to create a task.</p>;
  const scope: Scope = { workspace: workspaceId, project: projectId, principal: identity.principal_id,
    session: identity.web_session_id, incarnation: identity.deployment_incarnation };
  return <ProjectTaskCreate key={JSON.stringify(scope)} scope={scope} initiallyOpen={initiallyOpen} />;
}

function ProjectTaskCreate({ scope, initiallyOpen }: { scope: Scope; initiallyOpen: boolean }) {
  const client = useQueryClient();
  const journal = pendingFor(client);
  const index = JSON.stringify([scope.workspace, scope.project, scope.principal, scope.session]);
  const storageKey = `aw.task-create.pending:${index}`;
  function readPending(): Pending | typeof unavailable | null {
    const key = storedOperation(storageKey);
    const cached = journal.get(index);
    if (key === unavailable || (cached && cached.key !== key)) return unavailable;
    return cached ?? (key ? { key, notBefore: 0 } : null);
  }
  function releasePending(key: string) {
    try {
      if (storedOperation(storageKey) !== key) return false;
      window.sessionStorage.removeItem(storageKey);
      if (storedOperation(storageKey) !== null) return false;
      journal.delete(index);
      return true;
    } catch {
      return false;
    }
  }
  const currentPending = readPending();
  const [openAtMount] = useState(initiallyOpen || !!currentPending);
  const [fields, setFields] = useState(blank);
  const [invalid, setInvalid] = useState<Extract<ReturnType<typeof validate>, { field: keyof Fields }> | null>(null);
  const [frozen, setFrozen] = useState<Intent | null>(null);
  const [working, setWorking] = useState(false);
  const [delay, setDelay] = useState(currentPending && currentPending !== unavailable ? currentPending.notBefore : 0);
  const [notice, setNotice] = useState("");
  const [rejected, setRejected] = useState<unknown>(null);
  const [created, setCreated] = useState<string | null>(null);
  const form = useRef<HTMLFormElement>(null);
  const active = useRef<AbortController | null>(null);
  const mounted = useRef(false);
  const id = useId();
  const online = useSyncExternalStore(subscribeOnline, isOnline);
  const access = useQuery({
    queryKey: ["task-create-authority", scope], retry: false, staleTime: 0, gcTime: 0,
    refetchOnMount: "always", refetchOnWindowFocus: "always", refetchOnReconnect: "always",
    queryFn: async ({ signal }) => (await currentAuthority(scope, signal)).name,
  });
  const ready = online && access.isSuccess && !access.isPlaceholderData && access.fetchStatus === "idle" && !rejected;
  const lost = authorityLost(rejected) || authorityLost(access.error);
  const dirty = !lost && !working && !journal.has(index) && Object.values(fields).some(Boolean);
  const blocker = useBlocker(({ currentLocation, nextLocation }) =>
    dirty && (currentLocation.pathname !== nextLocation.pathname ||
      currentLocation.search !== nextLocation.search || currentLocation.hash !== nextLocation.hash));
  useLayoutEffect(() => {
    if (!dirty && blocker.state === "blocked") blocker.reset();
  }, [dirty, blocker]);
  useEffect(() => {
    if (!dirty) return;
    const warn = (event: BeforeUnloadEvent) => {
      event.preventDefault();
      event.returnValue = true;
    };
    window.addEventListener("beforeunload", warn);
    return () => window.removeEventListener("beforeunload", warn);
  }, [dirty]);

  useLayoutEffect(() => {
    mounted.current = true;
    const unsubscribe = subscribeOnline(() => { if (!isOnline()) active.current?.abort(); });
    return () => {
      mounted.current = false;
      active.current?.abort();
      unsubscribe();
    };
  }, []);
  useLayoutEffect(() => {
    if (!lost) return;
    active.current?.abort(new CreateUnavailable("Task creation access changed."));
    setFields(blank);
    setInvalid(null);
    setFrozen(null);
    setCreated(null);
  }, [lost]);
  useEffect(() => {
    if (invalid) (form.current?.elements.namedItem(invalid.field) as HTMLElement | null)?.focus();
  }, [invalid]);
  useEffect(() => {
    if (!delay) return;
    let timer: number;
    const tick = () => {
      const remaining = delay - performance.now();
      if (remaining <= 0) setDelay(0);
      else timer = window.setTimeout(tick, Math.min(remaining, 2_147_483_647));
    };
    tick();
    return () => window.clearTimeout(timer);
  }, [delay]);

  async function actOnIntent(action: "create" | "retry" | "check", payload?: Payload) {
    if (!ready || !isOnline() || active.current) return;
    const pending = readPending();
    if (pending === unavailable) {
      setNotice("Task creation is blocked because this tab cannot verify its pending operations.");
      return;
    }
    if (pending && pending.notBefore > performance.now()) return;
    if (action === "create" ? (!!pending || !payload) : !pending) return;
    const intent = action === "create" && payload ? { key: crypto.randomUUID(), payload }
      : action === "retry" && frozen && frozen.key === pending?.key ? frozen : null;
    const operationKey = intent?.key ?? pending?.key;
    if (!operationKey || (action !== "check" && !intent)) return;

    const controller = new AbortController();
    const { signal } = controller;
    active.current = controller;
    const timer = window.setTimeout(() => controller.abort(), 20_000);
    setWorking(true);
    setNotice("");
    let sent = false;
    let replied = false;
    let readingReceipt = false;
    const assertActive = () => {
      if (signal.aborted || !isOnline()) throw new Error("Task creation interrupted");
    };
    const path = { workspace_id: scope.workspace };
    try {
      const authority = await currentAuthority(scope, signal);
      assertActive();
      let taskId: unknown;
      if (intent) {
        protectOperation(storageKey, intent.key, action === "create");
        journal.set(index, { key: intent.key, notBefore: 0 });
        if (action === "retry") setFrozen(null);
        sent = true;
        const task: Task = await hubPost("/v1/workspaces/{workspace_id}/tasks", {
          params: { path }, body: intent.payload, idempotencyKey: intent.key,
          headers: { "X-AW-CSRF": authority.csrf }, signal,
        });
        replied = true;
        if (task?.project_id === scope.project) taskId = task.task_id;
      } else if (pending) {
        readingReceipt = true;
        const receipt: Receipt = await hubGet("/v1/workspaces/{workspace_id}/operations/{operation_id}", {
          params: { path: { ...path, operation_id: pending.key } }, signal, cache: "no-store",
        });
        readingReceipt = false;
        assertActive();
        if (receipt?.operation_id !== pending.key || receipt.operation_type !== "createTask" ||
            typeof receipt.created_at !== "string" || !Number.isFinite(Date.parse(receipt.created_at))) {
          throw new Error("Unexpected creation receipt");
        }
        if (receipt.status === "rejected") {
          await currentSession(scope, signal);
          assertActive();
          setFrozen(null);
          if (!releasePending(pending.key)) {
            setNotice("The Hub rejected this request, but the stored receipt could not be cleared.");
            return;
          }
          const code = receipt.outcome_code;
          setNotice(`The Hub receipt confirms the request was rejected${code && /^[a-z0-9_.-]{1,100}$/.test(code) ? ` (${code})` : ""}.`);
          return;
        }
        if (receipt.status === "committed" && receipt.target?.kind === "task" &&
            receipt.target.project_id === scope.project) taskId = receipt.target.id;
      }
      assertActive();
      if (!validId(taskId)) throw new Error("No confirmed task ID");
      const task: Task = await hubGet("/v1/workspaces/{workspace_id}/tasks/{task_id}", {
        params: { path: { ...path, task_id: taskId } }, signal, cache: "no-store",
      });
      if (task?.task_id !== taskId || task.project_id !== scope.project) throw new Error("Unconfirmed task readback");
      await currentSession(scope, signal);
      assertActive();
      setFrozen(null);
      setFields(blank);
      if (!releasePending(operationKey)) {
        setNotice("Task created, but the stored receipt could not be cleared. Creating another task is blocked.");
        return;
      }
      setCreated(taskId);
      void client.invalidateQueries({ queryKey: ["tasks", scope.workspace] });
    } catch (error) {
      if (!mounted.current || (signal.aborted && signal.reason instanceof CreateUnavailable)) return;
      const response = error instanceof HubRequestError ? error : null;
      if (error instanceof OperationStorageUnavailable) {
        setFrozen(null);
        setNotice("No task request was sent. This tab could not protect the operation key.");
        return;
      }
      const transportAmbiguous = !response || response.status >= 500 || response.status === 429;
      if (action === "create" && sent && !replied && intent && response && isDefiniteRejection(response)) {
        releasePending(intent.key);
      }
      const uncertain = readPending();
      if (uncertain && uncertain !== unavailable && response?.retryAfterSeconds) {
        const notBefore = performance.now() + response.retryAfterSeconds * 1000;
        journal.set(index, { ...uncertain, notBefore });
        setDelay(notBefore);
      }
      if (authorityLost(error) && !(readingReceipt && response?.status === 404)) {
        setRejected(error);
        setNotice(uncertain ? "Access changed. The original outcome is unknown." : "");
      } else if (uncertain) {
        if (replied || response?.code === "operation_pending" ||
            response?.code === "idempotency_expired" || response?.code === "idempotency_conflict") {
          setFrozen(null);
        } else if (action === "create" && sent && transportAmbiguous) setFrozen(intent);
        setNotice(`Outcome unknown. Check the original Hub receipt before creating another task.${errorReference(error)}`);
      } else {
        if (!sent && !signal.aborted) setRejected(error);
        setNotice(sent ? `The Hub rejected the task request.${errorReference(error)}`
          : `No task request was sent. Check your connection and access.${errorReference(error)}`);
      }
    } finally {
      window.clearTimeout(timer);
      if (active.current === controller) active.current = null;
      if (mounted.current) setWorking(false);
    }
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const result = validate(fields);
    if ("field" in result) {
      setInvalid(result);
      return;
    }
    setInvalid(null);
    void actOnIntent("create", { project_id: scope.project, title: fields.title, description: fields.description,
      priority: result.priority, acceptance_criteria: result.criteria });
  }

  const authorityError = rejected ?? access.error;
  const inputProps = (field: keyof Fields) => ({
    name: field, value: fields[field], required: true,
    "aria-invalid": invalid?.field === field ? true : undefined,
    "aria-describedby": invalid?.field === field ? `${id}-error` : undefined,
    onChange: (event: ChangeEvent<HTMLInputElement | HTMLTextAreaElement>) => {
      setFields(values => ({ ...values, [field]: event.target.value }));
      if (invalid?.field === field) setInvalid(null);
    },
  });

  return <>
    {dirty && blocker.state === "blocked" && <DraftNavigationPrompt
      keep={blocker.reset}
      discard={() => {
        setFields(blank);
        setInvalid(null);
        blocker.proceed();
      }}
    />}
    <details className="aw-surface aw-task-create" open={openAtMount}>
      <summary>Create a task</summary>
      {notice && <p role="status">{notice}</p>}
      {!online ? <p role="status">Offline. Reconnect to check access; nothing is sent automatically.</p>
        : authorityError ? <>
          <p role="status">{authorityError instanceof CreateUnavailable ? authorityError.message
            : `Task creation access could not be verified.${errorReference(authorityError)}`}</p>
          <button type="button" disabled={access.isFetching} onClick={() => {
            void client.invalidateQueries({ queryKey: ["identity"], exact: true });
            void access.refetch().then(result => { if (mounted.current && result.isSuccess) setRejected(null); });
          }}>Check access</button>
        </>
        : !ready ? <p role="status">Checking project and task creation access…</p>
        : <>
          <p>Project: <strong>{access.data}</strong></p>
          {currentPending === unavailable ? <p role="status">Task creation is blocked because this tab cannot verify its pending operations.</p>
          : created ? <div>
            <p role="status">Task created.</p>
            <Link className="aw-task-link" to={`/tasks/${created}`}>Open created task</Link>
            <button type="button" onClick={() => setCreated(null)}>Create another task</button>
          </div> : currentPending ? <div>
            {!working && !notice && <p role="status">Outcome unknown. Check the original Hub receipt.</p>}
            <button type="button" disabled={working || !!delay} onClick={() => void actOnIntent("check")}>
              {working ? "Checking or submitting…" : "Check creation outcome"}
            </button>
            {frozen && <button type="button" disabled={working || !!delay}
              onClick={() => void actOnIntent("retry")}>Retry same request</button>}
            {delay !== 0 && <p role="status">The Hub asked you to wait before checking or retrying.</p>}
          </div> : <form ref={form} noValidate onSubmit={submit}>
            <fieldset disabled={working}>
              <legend>Task details</legend>
              {invalid && <p id={`${id}-error`} role="alert">{invalid.message}</p>}
              <label>Title <input {...inputProps("title")} /></label>
              <label>Description <textarea {...inputProps("description")} rows={3} /></label>
              <label>Priority (0–100) <input type="number" min={0} max={100} step={1} {...inputProps("priority")} /></label>
              <label>Acceptance criteria (one per line) <textarea {...inputProps("criteria")} rows={3} onFocus={revealCriteriaFocus} /></label>
              <button type="submit">{working ? "Submitting…" : "Create task"}</button>
            </fieldset>
          </form>}
        </>}
    </details>
  </>;
}

function DraftNavigationPrompt({ keep, discard }: { keep: () => void; discard: () => void }) {
  const id = useId();
  const ref = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const dialog = ref.current!;
    dialog.showModal();
    return () => { if (dialog.open) dialog.close(); };
  }, []);
  return <dialog className="aw-surface aw-task-create-discard" ref={ref}
    aria-labelledby={`${id}-heading`} aria-describedby={`${id}-description`}
    onCancel={event => { event.preventDefault(); keep(); }}>
    <h2 id={`${id}-heading`}>Discard unfinished task?</h2>
    <p id={`${id}-description`}>This draft has not been sent to the Hub.</p>
    <div>
      <button type="button" autoFocus onClick={keep}>Keep editing</button>
      <button type="button" onClick={discard}>Discard draft</button>
    </div>
  </dialog>;
}

import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { Link } from "react-router";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { hubGet, type GetPath } from "../api/client.ts";
import { isTaskUnavailable } from "../api/errors.ts";
import { QueryState } from "../components/QueryState.tsx";
import { TaskRecoveryPanel } from "../components/TaskRecoveryPanel.tsx";
import { TaskReviewRequest } from "../components/TaskReviewRequest.tsx";
import { TaskSyncStatus } from "../components/SyncStatus.tsx";
import { ReviewValidityLabel } from "../components/StatusLabels.tsx";
import { useWorkspace } from "../context/WorkspaceContext.tsx";
import { useEventStream } from "../hooks/useEventStream.ts";
import { useTaskIdParam } from "./TasksScreen.tsx";

const TASK = "/v1/workspaces/{workspace_id}/tasks/{task_id}" as const;

export function TaskDetailScreen() {
  const taskId = useTaskIdParam();
  const { identity, workspaceId } = useWorkspace();
  if (!workspaceId || !taskId || !identity) {
    return <h1>Task</h1>;
  }
  const scope = [identity.web_session_id, workspaceId, taskId] as const;
  return <ScopedTaskDetail key={JSON.stringify(scope)} scope={scope} />;
}

function ScopedTaskDetail({
  scope: [sessionId, workspaceId, taskId],
}: {
  scope: readonly [string, string, string];
}) {
  const client = useQueryClient();
  const [eventsBlocked, setEventsBlocked] = useState(false);
  const [confirming, setConfirming] = useState(false);
  const detailKey = useMemo(
    () => ["task-detail", sessionId, workspaceId, taskId] as const,
    [sessionId, workspaceId, taskId],
  );
  const unavailableKey = useMemo(() => [...detailKey, "unavailable"] as const, [detailKey]);
  const { data: unavailable } = useQuery({
    queryKey: unavailableKey,
    queryFn: () => false,
    enabled: false,
    // Once access is lost, navigation or a late success cannot restore cached data
    // for this task/session. A newly authenticated session validates from scratch.
    gcTime: Infinity,
  });
  const markUnavailable = useCallback(() => {
    client.setQueryData(unavailableKey, true);
  }, [client, unavailableKey]);

  useEffect(() => {
    if (!unavailable) return;
    for (const part of ["record", "reviews", "context"]) {
      const filters = { queryKey: [...detailKey, part], exact: true };
      void client.cancelQueries(filters, { silent: true });
      client.removeQueries(filters);
    }
    // Back can also return to a warm list/graph containing the revoked title.
    const lists = { queryKey: ["tasks", workspaceId] };
    void client.cancelQueries(lists, { silent: true });
    client.removeQueries(lists);
  }, [client, detailKey, unavailable, workspaceId]);

  async function read(path: GetPath, signal: AbortSignal) {
    try {
      const data = await hubGet(path, {
        params: { path: { workspace_id: workspaceId, task_id: taskId } },
        signal,
        cache: "no-store",
      });
      if (signal.aborted || client.getQueryData(unavailableKey)) {
        throw new DOMException("This task read is no longer current", "AbortError");
      }
      if (path === TASK) setConfirming(false);
      return data;
    } catch (error) {
      if (path === TASK && !signal.aborted && isTaskUnavailable(error)) markUnavailable();
      throw error;
    }
  }

  const task = useQuery({
    queryKey: [...detailKey, "record"],
    enabled: !unavailable,
    queryFn: ({ signal }) => read(TASK, signal),
    // Without events, keep checking the task itself, never the denied projection.
    refetchInterval: eventsBlocked && !unavailable ? 30_000 : false,
  });
  const reviews = useQuery({
    queryKey: [...detailKey, "reviews"],
    enabled: !unavailable,
    queryFn: ({ signal }) => read("/v1/workspaces/{workspace_id}/tasks/{task_id}/reviews", signal),
  });
  const context = useQuery({
    queryKey: [...detailKey, "context"],
    enabled: !unavailable,
    queryFn: ({ signal }) => read("/v1/workspaces/{workspace_id}/tasks/{task_id}/context", signal),
  });

  const { refetch: refetchTask } = task;
  const onProjectionDenied = useCallback((status: number) => {
    setEventsBlocked(true);
    if (status === 404) setConfirming(true);
    // The stream starts only after a task record exists. cancelRefetch replaces
    // any in-flight background read instead of accepting a pre-denial response.
    void refetchTask({ cancelRefetch: true });
  }, [refetchTask]);
  const stream = useEventStream(task.data && !unavailable ? taskId : null, onProjectionDenied);

  const partDenied = isTaskUnavailable(context.error) || isTaskUnavailable(reviews.error);
  useEffect(() => {
    if (partDenied && !unavailable) void refetchTask({ cancelRefetch: true });
  }, [partDenied, unavailable, refetchTask]);

  const denied = Boolean(unavailable) || isTaskUnavailable(task.error);
  const showingRecord = Boolean(task.data) && !denied && !confirming && !task.error;
  const previouslyShown = useRef(false);
  const safeHeading = useRef<HTMLHeadingElement>(null);
  useLayoutEffect(() => {
    if (showingRecord) previouslyShown.current = true;
    if (denied && previouslyShown.current) {
      // A confirmed loss replaced a displayed record. Initial concealed links and
      // optional event failures must not take focus from the user's navigation.
      previouslyShown.current = false;
      safeHeading.current?.focus();
    }
  }, [denied, showingRecord]);

  if (denied) {
    return (
      <section aria-labelledby="page-heading">
        <h1 id="page-heading" className="aw-task-safe-heading" ref={safeHeading} tabIndex={-1}>Task</h1>
        <p role="alert" className="aw-banner aw-banner--critical">This task is unavailable.</p>
        <Link className="aw-task-link" to="/tasks">← Tasks</Link>
      </section>
    );
  }

  const loading = task.isLoading || context.isLoading || reviews.isLoading || (confirming && !task.error);
  const error = task.error
    ?? (isTaskUnavailable(context.error) ? null : context.error)
    ?? (isTaskUnavailable(reviews.error) ? null : reviews.error);

  return (
    <QueryState
      heading={confirming || task.error ? "Task" : task.data?.title ?? "Task"}
      isLoading={loading}
      error={error}
      isEmpty={false}
      emptyMessage=""
      onRetry={() => {
        void task.refetch();
        void context.refetch();
        void reviews.refetch();
      }}
    >
      {task.data ? (
        <div className="aw-surface aw-task-detail">
          <TaskSyncStatus stream={stream} />
          <p>
            <Link className="aw-task-link" to="/tasks">← Tasks</Link>
          </p>
          <p>State: {task.data.status}</p>
          {task.data.hold ? <p>Scheduling held: {task.data.hold.reason}</p> : null}
          <p className="aw-mono">Revision {task.data.revision}</p>
          <TaskRecoveryPanel workspaceId={workspaceId} taskId={taskId} />
          <h2>Lease</h2>
          <p className="aw-mono">
            Active lease id: {task.data.active_lease_id ?? "none"}
          </p>
          <h2>Reviews</h2>
          {isTaskUnavailable(reviews.error) ? (
            <p role="status">Reviews are unavailable.</p>
          ) : (
            <ul>
              {(reviews.data?.items ?? []).map((review: any) => (
                <li key={review.review_id}>
                  {review.status}{" "}
                  <ReviewValidityLabel validity={review.validity} />
                </li>
              ))}
            </ul>
          )}
          {task.data.result_id && !context.error && !reviews.error && context.data && reviews.data ? (
            <TaskReviewRequest
              key={JSON.stringify([sessionId, taskId, task.data.revision, task.data.result_id, context.data.context_version])}
              sessionId={sessionId} workspaceId={workspaceId} taskId={taskId}
              projectId={task.data.project_id} revision={task.data.revision}
              resultId={task.data.result_id} contextVersion={context.data.context_version}
              eligibleState={!task.data.hold && ["working", "review"].includes(task.data.status)}
              hasCurrent={reviews.data.items?.some((row: any) => row.validity === "current")}
              refresh={() => { void task.refetch(); void context.refetch(); void reviews.refetch(); }}
            />
          ) : null}
          <h2>Context</h2>
          {isTaskUnavailable(context.error) ? (
            <p role="status">Context is unavailable.</p>
          ) : context.data ? (
            <pre className="aw-mono">{JSON.stringify(context.data, null, 2)}</pre>
          ) : (
            <p role="status">No context loaded.</p>
          )}
        </div>
      ) : null}
    </QueryState>
  );
}
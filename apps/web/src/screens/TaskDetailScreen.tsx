import { useCallback, useEffect, useMemo } from "react";
import { Link } from "react-router";
import { useQuery, useQueryClient } from "@tanstack/react-query";
import { hubGet, type GetPath } from "../api/client.ts";
import { isTaskUnavailable } from "../api/errors.ts";
import { QueryState } from "../components/QueryState.tsx";
import { TaskSyncStatus } from "../components/SyncStatus.tsx";
import { ReviewValidityLabel } from "../components/StatusLabels.tsx";
import { useWorkspace } from "../context/WorkspaceContext.tsx";
import { useTaskIdParam } from "./TasksScreen.tsx";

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
  }, [client, detailKey, unavailable]);

  async function read(path: GetPath, signal: AbortSignal) {
    try {
      return await hubGet(path, {
        params: { path: { workspace_id: workspaceId, task_id: taskId } },
        signal,
      });
    } catch (error) {
      if (!signal.aborted && isTaskUnavailable(error)) markUnavailable();
      throw error;
    }
  }

  const task = useQuery({
    queryKey: [...detailKey, "record"],
    enabled: !unavailable,
    queryFn: ({ signal }) => read("/v1/workspaces/{workspace_id}/tasks/{task_id}", signal),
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

  if (unavailable || [task.error, context.error, reviews.error].some(isTaskUnavailable)) {
    return (
      <section aria-labelledby="page-heading">
        <h1 id="page-heading">Task</h1>
        <p role="alert" className="aw-banner aw-banner--critical">This task is unavailable.</p>
        <Link to="/tasks">← Tasks</Link>
      </section>
    );
  }

  const loading =
    task.isLoading || context.isLoading || reviews.isLoading;
  const error = task.error ?? context.error ?? reviews.error;

  return (
    <QueryState
      heading={task.data?.title ?? "Task"}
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
          {taskId ? <TaskSyncStatus taskId={taskId} onUnavailable={markUnavailable} /> : null}
          <p>
            <Link to="/tasks">← Tasks</Link>
          </p>
          <p>State: {task.data.status}</p>
          {task.data.hold ? <p>Scheduling held: {task.data.hold.reason}</p> : null}
          <p className="aw-mono">Revision {task.data.revision}</p>
          <h2>Lease</h2>
          <p className="aw-mono">
            Active lease id: {task.data.active_lease_id ?? "none"}
          </p>
          <h2>Reviews</h2>
          <ul>
            {(reviews.data?.items ?? []).map((review: any) => (
              <li key={review.review_id}>
                {review.status}{" "}
                <ReviewValidityLabel validity={review.validity} />
              </li>
            ))}
          </ul>
          <h2>Context</h2>
          {context.data ? (
            <pre className="aw-mono">{JSON.stringify(context.data, null, 2)}</pre>
          ) : (
            <p role="status">No context loaded.</p>
          )}
        </div>
      ) : null}
    </QueryState>
  );
}
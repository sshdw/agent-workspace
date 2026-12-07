import { Link } from "react-router";
import { useQuery } from "@tanstack/react-query";
import { hubGet } from "../api/client.ts";
import { QueryState } from "../components/QueryState.tsx";
import { TaskSyncStatus } from "../components/SyncStatus.tsx";
import { ReviewValidityLabel } from "../components/StatusLabels.tsx";
import { useWorkspace } from "../context/WorkspaceContext.tsx";
import { useTaskIdParam } from "./TasksScreen.tsx";

export function TaskDetailScreen() {
  const taskId = useTaskIdParam();
  const { workspaceId } = useWorkspace();

  const task = useQuery({
    queryKey: ["task", workspaceId, taskId],
    enabled: Boolean(workspaceId && taskId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/tasks/{task_id}", {
        params: { path: { workspace_id: workspaceId!, task_id: taskId! } },
      }),
  });

  const reviews = useQuery({
    queryKey: ["task-reviews", workspaceId, taskId],
    enabled: Boolean(workspaceId && taskId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/tasks/{task_id}/reviews", {
        params: { path: { workspace_id: workspaceId!, task_id: taskId! } },
      }),
  });

  const context = useQuery({
    queryKey: ["task-context", workspaceId, taskId],
    enabled: Boolean(workspaceId && taskId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}/tasks/{task_id}/context", {
        params: { path: { workspace_id: workspaceId!, task_id: taskId! } },
      }),
  });

  const loading =
    Boolean(workspaceId && taskId) &&
    (task.isLoading || context.isLoading || reviews.isLoading);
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
        <div className="aw-surface">
          {taskId ? <TaskSyncStatus taskId={taskId} /> : null}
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
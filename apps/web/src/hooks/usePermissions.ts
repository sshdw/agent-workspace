import { useMemo } from "react";
import { useQuery } from "@tanstack/react-query";
import { hubGet } from "../api/client.ts";
import { useWorkspace } from "../context/WorkspaceContext.tsx";

/** Role-derived hints for hiding controls; server responses remain authoritative. */
const ROLE_SCOPES: Record<string, readonly string[]> = {
  owner: ["*"],
  admin: ["*"],
  member: [
    "workspace.read",
    "projects.read",
    "tasks.read",
    "tasks.create",
    "tasks.update",
    "agents.read",
    "events.read",
    "inbox.read",
    "messages.read",
    "knowledge.read",
    "artifacts.read",
    "quota.read",
    "audit.read",
    "git.read",
    "resources.read",
    "recovery.read",
  ],
  viewer: [
    "workspace.read",
    "projects.read",
    "tasks.read",
    "agents.read",
    "events.read",
    "knowledge.read",
    "artifacts.read",
    "quota.read",
    "git.read",
    "resources.read",
    "recovery.read",
  ],
};

export function usePermissions() {
  const { workspaceId, projectId } = useWorkspace();

  const workspaceQuery = useQuery({
    queryKey: ["workspace", workspaceId],
    enabled: Boolean(workspaceId),
    queryFn: () =>
      hubGet("/v1/workspaces/{workspace_id}", {
        params: { path: { workspace_id: workspaceId! } },
      }),
  });

  const role = workspaceQuery.data?.role ?? null;
  const hintedScopes = useMemo(() => {
    if (!role) return new Set<string>();
    const list = ROLE_SCOPES[role] ?? [];
    return new Set(list);
  }, [role]);

  function can(scope: string): boolean {
    if (hintedScopes.has("*")) return true;
    return hintedScopes.has(scope);
  }

  return {
    role,
    workspaceLoading: workspaceQuery.isPending,
    can,
    projectId,
    workspaceId,
  };
}
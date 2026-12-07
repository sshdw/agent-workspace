import {
  createContext,
  useCallback,
  useContext,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import { useQuery } from "@tanstack/react-query";
import { hubGet, setCsrfToken, type SessionIdentity } from "../api/client.ts";
import { HubRequestError } from "../api/errors.ts";

type WorkspaceContextValue = {
  identity: SessionIdentity | null;
  identityLoading: boolean;
  identityError: HubRequestError | null;
  workspaceId: string | null;
  projectId: string | null;
  setWorkspaceId: (id: string | null) => void;
  setProjectId: (id: string | null) => void;
  refreshIdentity: () => void;
};

const WorkspaceContext = createContext<WorkspaceContextValue | null>(null);

const WORKSPACE_KEY = "aw.workspace_id";
const PROJECT_KEY = "aw.project_id";

function readStored(key: string): string | null {
  try {
    return sessionStorage.getItem(key);
  } catch {
    return null;
  }
}

function writeStored(key: string, value: string | null) {
  try {
    if (value) sessionStorage.setItem(key, value);
    else sessionStorage.removeItem(key);
  } catch {
    /* ignore */
  }
}

export function WorkspaceProvider({ children }: { children: ReactNode }) {
  const [workspaceId, setWorkspaceIdState] = useState<string | null>(() => readStored(WORKSPACE_KEY));
  const [projectId, setProjectIdState] = useState<string | null>(() => readStored(PROJECT_KEY));

  const identityQuery = useQuery({
    queryKey: ["identity"],
    queryFn: async () => {
      const data = await hubGet("/v1/auth/session");
      const identity = data as SessionIdentity;
      setCsrfToken(identity.csrf_token);
      return identity;
    },
    retry: false,
  });

  const setWorkspaceId = useCallback((id: string | null) => {
    setWorkspaceIdState(id);
    writeStored(WORKSPACE_KEY, id);
  }, []);

  const setProjectId = useCallback((id: string | null) => {
    setProjectIdState(id);
    writeStored(PROJECT_KEY, id);
  }, []);

  const value = useMemo<WorkspaceContextValue>(
    () => ({
      identity: identityQuery.data ?? null,
      identityLoading: identityQuery.isLoading,
      identityError:
        identityQuery.error instanceof HubRequestError ? identityQuery.error : null,
      workspaceId,
      projectId,
      setWorkspaceId,
      setProjectId,
      refreshIdentity: () => void identityQuery.refetch(),
    }),
    [identityQuery, workspaceId, projectId, setWorkspaceId, setProjectId],
  );

  return <WorkspaceContext.Provider value={value}>{children}</WorkspaceContext.Provider>;
}

export function useWorkspace() {
  const ctx = useContext(WorkspaceContext);
  if (!ctx) throw new Error("useWorkspace must be used within WorkspaceProvider");
  return ctx;
}
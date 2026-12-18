import { useState } from "react";
import { useMutation, useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearchParams } from "react-router";
import { hubGet, hubPost, setCsrfToken } from "../api/client.ts";
import { HubRequestError } from "../api/errors.ts";
import { QueryState } from "../components/QueryState.tsx";
import { PermissionDeniedMessage } from "../components/StatusLabels.tsx";
import { useWorkspace } from "../context/WorkspaceContext.tsx";
import "./entry.css";

export function AccountScreen() {
  const { identity, identityLoading, identityError, refreshIdentity } = useWorkspace();
  const navigate = useNavigate();

  const logout = useMutation({
    mutationFn: () => hubPost("/v1/auth/logout"),
    onSuccess: () => {
      setCsrfToken(null);
      navigate("/account/sign-in", { replace: true });
    },
  });

  const workspaces = useQuery({
    queryKey: ["workspaces"],
    enabled: Boolean(identity),
    queryFn: () => hubGet("/v1/workspaces"),
  });

  return (
    <QueryState
      heading="Account"
      isLoading={identityLoading || workspaces.isLoading}
      error={identityError ?? workspaces.error}
      isEmpty={false}
      emptyMessage=""
      onRetry={() => {
        refreshIdentity();
        void workspaces.refetch();
      }}
    >
      {identity ? (
        <div className="aw-surface">
          <p>Signed in as {identity.display_name}</p>
          <p className="aw-mono">Principal {identity.principal_id}</p>
          <button type="button" onClick={() => logout.mutate()} disabled={logout.isPending}>
            Sign out
          </button>
        </div>
      ) : (
        <p>
          <Link to="/account/sign-in">Sign in to continue</Link>
        </p>
      )}
    </QueryState>
  );
}

export function SignInScreen() {
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [search] = useSearchParams();
  const next = search.get("next") ?? "/";
  const navigate = useNavigate();
  const { refreshIdentity } = useWorkspace();

  const signIn = useMutation({
    mutationFn: () => hubPost("/v1/auth/login", { body: { email, password } as never }),
    onSuccess: (data) => {
      setCsrfToken(data.csrf_token);
      refreshIdentity();
      navigate(next, { replace: true });
    },
  });

  return (
    <section aria-labelledby="sign-in-heading">
      <h1 id="sign-in-heading">Sign in</h1>
      {signIn.error instanceof HubRequestError && signIn.error.permissionDenied ? (
        <PermissionDeniedMessage message={signIn.error.message} />
      ) : null}
      {signIn.error && !(signIn.error instanceof HubRequestError && signIn.error.permissionDenied) ? (
        <p role="alert">{signIn.error instanceof Error ? signIn.error.message : "Sign-in failed"}</p>
      ) : null}
      <form
        className="aw-surface aw-sign-in-form"
        onSubmit={(e) => {
          e.preventDefault();
          signIn.mutate();
        }}
      >
        <label>
          Email
          <input type="email" autoComplete="username" value={email} onChange={(e) => setEmail(e.target.value)} required />
        </label>
        <label>
          Password
          <input
            type="password"
            autoComplete="current-password"
            value={password}
            onChange={(e) => setPassword(e.target.value)}
            required
          />
        </label>
        <button type="submit" disabled={signIn.isPending}>
          {signIn.isPending ? "Signing in…" : "Sign in"}
        </button>
      </form>
    </section>
  );
}
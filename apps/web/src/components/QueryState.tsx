import type { ReactNode } from "react";
import { HubRequestError } from "../api/errors.ts";

type Props = {
  heading: string;
  isLoading: boolean;
  error: unknown;
  isEmpty: boolean;
  emptyMessage: string;
  children: ReactNode;
  onRetry?: () => void;
  retryButtonClassName?: string;
};

export function QueryState({
  heading,
  isLoading,
  error,
  isEmpty,
  emptyMessage,
  children,
  onRetry,
  retryButtonClassName,
}: Props) {
  return (
    <section aria-labelledby="page-heading">
      <h1 id="page-heading">{heading}</h1>
      {isLoading ? (
        <p role="status" aria-busy="true">
          Loading…
        </p>
      ) : null}
      {!isLoading && error ? (
        <div role="alert" className="aw-banner aw-banner--critical">
          {error instanceof HubRequestError && error.permissionDenied ? (
            <p>You don&apos;t have access to this action.</p>
          ) : null}
          <p>{error instanceof Error ? error.message : "Request failed"}</p>
          {error instanceof HubRequestError && error.requestId ? (
            <p className="aw-mono">Request ID: {error.requestId}</p>
          ) : null}
          {onRetry ? (
            <button type="button" className={retryButtonClassName} onClick={onRetry}>
              Retry
            </button>
          ) : null}
        </div>
      ) : null}
      {!isLoading && !error && isEmpty ? <p role="status">{emptyMessage}</p> : null}
      {!isLoading && !error && !isEmpty ? children : null}
    </section>
  );
}
export function GitProvenanceLabel({ state }: { state: string }) {
  const reported = state === "reported";
  const verified = state === "verified";
  const className = verified
    ? "aw-status-pill aw-status-pill--confirmed"
    : reported
      ? "aw-status-pill aw-status-pill--caution"
      : "aw-status-pill aw-status-pill--neutral";
  const text = verified ? "Verified" : reported ? "Reported" : state;
  return (
    <span className={className} data-testid="git-provenance-label">
      {text}
    </span>
  );
}

export function ReviewValidityLabel({ validity }: { validity: "current" | "obsolete" }) {
  const className =
    validity === "current"
      ? "aw-status-pill aw-status-pill--confirmed"
      : "aw-status-pill aw-status-pill--neutral";
  return (
    <span className={className} data-testid="review-validity-label">
      {validity === "current" ? "Current" : "Obsolete"}
    </span>
  );
}

export function UsageAvailabilityLabel({ availability }: { availability: string }) {
  const unknown = availability === "unknown" || availability === "unavailable_source";
  const className = unknown
    ? "aw-status-pill aw-status-pill--neutral"
    : availability === "exhausted"
      ? "aw-status-pill aw-status-pill--caution"
      : "aw-status-pill aw-status-pill--confirmed";
  return (
    <span className={className} data-testid="usage-availability-label">
      {availability === "unknown" ? "Unknown" : availability.replaceAll("_", " ")}
    </span>
  );
}

export function PermissionDeniedMessage({ message }: { message?: string }) {
  return (
    <div role="alert" className="aw-banner aw-banner--critical" data-testid="permission-denied">
      <p>You don&apos;t have access to this action.</p>
      {message ? <p>{message}</p> : null}
    </div>
  );
}
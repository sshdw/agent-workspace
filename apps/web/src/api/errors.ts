export type ApiErrorBody = {
  error?: {
    code?: string;
    message?: string;
    request_id?: string;
  };
};

export class HubRequestError extends Error {
  readonly status: number;
  readonly code?: string;
  readonly requestId?: string;
  readonly retryAfterSeconds?: number;

  constructor(status: number, body: ApiErrorBody | undefined, fallback: string, retryAfterSeconds?: number) {
    const code = body?.error?.code;
    const message = body?.error?.message ?? fallback;
    super(message);
    this.name = "HubRequestError";
    this.status = status;
    this.code = code;
    this.requestId = body?.error?.request_id;
    this.retryAfterSeconds = retryAfterSeconds;
  }

  get permissionDenied(): boolean {
    return this.status === 403;
  }

  get unauthorized(): boolean {
    return this.status === 401;
  }
}

export async function readHubError(response: Response): Promise<HubRequestError> {
  let body: ApiErrorBody | undefined;
  try {
    body = (await response.json()) as ApiErrorBody;
  } catch {
    body = undefined;
  }
  const header = response.headers.get("Retry-After");
  const seconds = header && /^[0-9]+$/.test(header) ? Number(header) : 0;
  return new HubRequestError(response.status, body, `HTTP ${response.status}`,
    Number.isSafeInteger(seconds) && seconds > 0 ? seconds : undefined);
}

// Apply only to reads scoped to the current task, not general network errors.
export function isTaskUnavailable(error: unknown): error is HubRequestError {
  return error instanceof HubRequestError && (error.status === 403 || error.status === 404);
}

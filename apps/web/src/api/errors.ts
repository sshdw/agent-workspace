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

  constructor(status: number, body: ApiErrorBody | undefined, fallback: string) {
    const code = body?.error?.code;
    const message = body?.error?.message ?? fallback;
    super(message);
    this.name = "HubRequestError";
    this.status = status;
    this.code = code;
    this.requestId = body?.error?.request_id;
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
  return new HubRequestError(response.status, body, `HTTP ${response.status}`);
}

// Apply only to reads scoped to the current task, not general network errors.
export function isTaskUnavailable(error: unknown): error is HubRequestError {
  return error instanceof HubRequestError && (error.status === 403 || error.status === 404);
}

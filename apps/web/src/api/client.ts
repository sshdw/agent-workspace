import createClient from "openapi-fetch";
import type { PathsWithMethod } from "openapi-typescript-helpers";
import type { paths } from "./schema.d.ts";
import { HubRequestError, readHubError } from "./errors.ts";

export const AW_CONTRACT_VERSION = "1.0";

export type SessionIdentity = {
  principal_id: string;
  display_name: string;
  csrf_token: string;
  expires_at: string;
  deployment_incarnation: string;
  web_session_id: string;
};

export type GetPath = PathsWithMethod<paths, "get">;
export type PostPath = PathsWithMethod<paths, "post">;

type HubInit = {
  params?: Record<string, unknown>;
  body?: unknown;
  headers?: Record<string, string>;
  idempotencyKey?: string;
  signal?: AbortSignal;
  cache?: RequestCache;
};

const store = {
  csrfToken: null as string | null,
  onUnauthorized: null as (() => void) | null,
};

export function setCsrfToken(token: string | null) {
  store.csrfToken = token;
}

export function onUnauthorized(handler: (() => void) | null) {
  store.onUnauthorized = handler;
}

function baseUrl(): string {
  return import.meta.env.VITE_HUB_ORIGIN ?? "";
}

export const hubClient = createClient<paths>({ baseUrl: baseUrl(), credentials: "include" });

hubClient.use({
  async onResponse({ response }) {
    if (response.ok) return response;
    if (response.status === 401) {
      store.onUnauthorized?.();
    }
    throw await readHubError(response);
  },
});

export function contractHeaders(): Record<string, string> {
  return { "X-AW-Version": AW_CONTRACT_VERSION };
}

export function unsafeHeaders(idempotencyKey?: string): Record<string, string> {
  const headers: Record<string, string> = { ...contractHeaders() };
  if (store.csrfToken) {
    headers["X-AW-CSRF"] = store.csrfToken;
  }
  if (idempotencyKey) {
    headers["Idempotency-Key"] = idempotencyKey;
  }
  return headers;
}

export async function hubGet<Path extends GetPath>(
  path: Path,
  init?: HubInit,
): Promise</* openapi path body */ any> {
  const { data, error, response } = await hubClient.GET(path, {
    params: init?.params,
    signal: init?.signal,
    cache: init?.cache,
    headers: { ...contractHeaders(), ...(init?.headers ?? {}) },
  } as never);
  if (!response.ok) {
    throw await readHubError(response);
  }
  if (error && response.status !== 204) {
    throw await readHubError(response);
  }
  if (data === undefined && response.status !== 204) {
    throw await readHubError(response);
  }
  return data;
}

export async function hubPost<Path extends PostPath>(path: Path, init?: HubInit): Promise<any> {
  const { idempotencyKey, ...rest } = init ?? {};
  const { data, error, response } = await hubClient.POST(path, {
    params: rest.params,
    body: rest.body,
    signal: rest.signal,
    headers: { ...unsafeHeaders(idempotencyKey), ...(rest.headers ?? {}) },
  } as never);
  if (!response.ok) {
    throw await readHubError(response);
  }
  if (error && response.status !== 204) {
    throw await readHubError(response);
  }
  if (data === undefined && response.status !== 204) {
    throw await readHubError(response);
  }
  return data;
}

export function isHubError(error: unknown): error is HubRequestError {
  return error instanceof HubRequestError;
}
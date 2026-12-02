export const sessionExpiredEvent = "inferic-session-expired";

export async function apiFetch(path: string, init?: RequestInit) {
  const response = await fetch(path, { cache: "no-store", ...init });
  if (response.status === 401 && !path.startsWith("/api/auth/")) {
    window.dispatchEvent(new Event(sessionExpiredEvent));
  }
  return response;
}

export function errorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

// The gateway owns the JSON schema. Decode at the transport boundary so that
// the rest of the application can work with typed responses.
function readJson<T>(response: Response): Promise<T> {
  return response.json() as Promise<T>;
}

export class ApiError extends Error {
  constructor(
    public readonly status: number,
    message: string,
  ) {
    super(message);
    this.name = "ApiError";
  }
}

async function requireSuccess(response: Response, description: string, notFound?: string) {
  if (response.ok) return;
  const body = await readJson<unknown>(response).catch(() => null);
  const error = body && typeof body === "object" && "error" in body ? body.error : null;
  const message = error && typeof error === "object" && "message" in error ? error.message : null;
  const fallback =
    response.status === 404 && notFound ? notFound : `${description} (HTTP ${response.status}).`;
  throw new ApiError(response.status, typeof message === "string" && message ? message : fallback);
}

interface GetOptions {
  signal?: AbortSignal;
  description: string;
  notFound?: string;
}

export async function getJson<T>(path: string, { signal, description, notFound }: GetOptions): Promise<T> {
  const response = await apiFetch(path, { signal: signal ?? null });
  await requireSuccess(response, description, notFound);
  return readJson<T>(response);
}

export async function post(path: string, payload: object) {
  const response = await apiFetch(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  });
  await requireSuccess(response, "Request failed");
  return response;
}

export async function postJson<T>(path: string, payload: object) {
  return readJson<T>(await post(path, payload));
}

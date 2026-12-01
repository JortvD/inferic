export async function apiFetch(path: string, init?: RequestInit) {
  const response = await fetch(path, { cache: "no-store", ...init });
  if (response.status === 401 && !path.startsWith("/api/auth/")) {
    window.dispatchEvent(new Event("inferic-session-expired"));
  }
  return response;
}

export function errorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

export async function post(path: string, payload: object) {
  const response = await apiFetch(path, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(payload),
  });
  if (!response.ok) {
    const body = await response.json().catch(() => null);
    throw new Error(body?.error?.message ?? 'Request failed (HTTP ' + response.status + ')');
  }
  return response;
}

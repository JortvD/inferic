export function errorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

export async function post(path: string, payload: object) {
  const response = await fetch(path, {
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

export const key = 'meepo.personal';
export async function personal<T>(path: string, body?: unknown): Promise<T> {
  const token = sessionStorage.getItem(key);
  const res = await fetch('/personal-api/' + path, {
    method: body === undefined ? 'GET' : 'POST',
    cache: 'no-store',
    credentials: 'omit',
    redirect: 'error',
    headers: {
      'content-type': 'application/json',
      ...(token ? { authorization: 'Bearer ' + token } : {}),
    },
    body: JSON.stringify(body),
  });
  if (!res.ok)
    throw new Error('Request declined. Check your account or send /auth again for a new login.');
  return (await res.json()) as T;
}

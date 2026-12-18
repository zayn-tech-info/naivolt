// Thin fetch client for the Naivolt API.
//
// Three credentials, kept apart on purpose:
//   - access token (15 min) as the Bearer, refreshed once on a 401
//   - refresh token (7 days), also set as an HttpOnly cookie by the server
//   - operator session (30 min, from a TOTP code) as x-operator-session,
//     only for writes; the caller passes it explicitly

const API_URL = (process.env.NEXT_PUBLIC_API_URL || "http://localhost:8000/api/v1").replace(/\/$/, "");
const STORAGE_KEY = "naivolt.admin.auth";

type Tokens = { token: string; refreshToken: string };

export class ApiError extends Error {
  constructor(
    readonly status: number,
    readonly code: string,
    message: string,
  ) {
    super(message);
  }
}

let tokens: Tokens | null = null;
let refreshing: Promise<boolean> | null = null;
const signedOutListeners = new Set<() => void>();

function load(): Tokens | null {
  if (tokens || typeof window === "undefined") return tokens;
  try {
    const raw = sessionStorage.getItem(STORAGE_KEY);
    tokens = raw ? (JSON.parse(raw) as Tokens) : null;
  } catch {
    tokens = null;
  }
  return tokens;
}

function save(next: Tokens | null) {
  tokens = next;
  try {
    if (next) sessionStorage.setItem(STORAGE_KEY, JSON.stringify(next));
    else sessionStorage.removeItem(STORAGE_KEY);
  } catch {
    // Private mode: the in-memory copy still works for this tab.
  }
}

export function hasSession() {
  return load() !== null;
}

export function onSignedOut(listener: () => void) {
  signedOutListeners.add(listener);
  return () => {
    signedOutListeners.delete(listener);
  };
}

function signedOut() {
  save(null);
  signedOutListeners.forEach((listener) => listener());
}

async function parseError(res: Response): Promise<ApiError> {
  const text = await res.text().catch(() => "");
  try {
    const body = JSON.parse(text) as { code?: string; message?: string };
    return new ApiError(res.status, body.code ?? "UNKNOWN", body.message ?? res.statusText);
  } catch {
    const fallback =
      res.status === 408 ? "The server took too long. Try again." : text || res.statusText || "Request failed";
    return new ApiError(res.status, "UNKNOWN", fallback);
  }
}

async function refresh(): Promise<boolean> {
  if (!refreshing) {
    refreshing = (async () => {
      const current = load();
      try {
        const res = await fetch(`${API_URL}/auth/refresh`, {
          method: "POST",
          credentials: "include",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(current ? { refreshToken: current.refreshToken } : {}),
        });
        if (!res.ok) return false;
        save((await res.json()) as Tokens);
        return true;
      } catch {
        return false;
      } finally {
        refreshing = null;
      }
    })();
  }
  return refreshing;
}

type RequestOptions = {
  method?: "GET" | "POST" | "PUT" | "DELETE";
  body?: unknown;
  operator?: string;
  idempotencyKey?: string;
};

export async function request<T>(path: string, options: RequestOptions = {}): Promise<T> {
  const send = () => {
    const headers: Record<string, string> = {};
    const current = load();
    if (current) headers.Authorization = `Bearer ${current.token}`;
    if (options.operator) headers["x-operator-session"] = options.operator;
    if (options.idempotencyKey) headers["Idempotency-Key"] = options.idempotencyKey;
    if (options.body !== undefined) headers["Content-Type"] = "application/json";
    return fetch(`${API_URL}${path}`, {
      method: options.method ?? "GET",
      headers,
      credentials: "include",
      body: options.body === undefined ? undefined : JSON.stringify(options.body),
    });
  };

  let res = await send();
  if (res.status === 401 && !path.startsWith("/auth/")) {
    if (await refresh()) {
      res = await send();
    }
    if (res.status === 401) {
      signedOut();
      throw await parseError(res);
    }
  }
  if (!res.ok) throw await parseError(res);
  if (res.status === 204) return undefined as T;
  return (await res.json()) as T;
}

export async function signInWithGoogle(credential: string) {
  const result = await request<Tokens & { user: { email: string | null } }>("/auth/google", {
    method: "POST",
    body: { credential },
  });
  save({ token: result.token, refreshToken: result.refreshToken });
  return result;
}

export async function signOut() {
  try {
    await request("/auth/logout", { method: "POST", body: {} });
  } catch {
    // Signing out locally is what matters; the server session expires anyway.
  }
  signedOut();
}

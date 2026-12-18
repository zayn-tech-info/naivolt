"use client";

import { createContext, useCallback, useContext, useEffect, useRef, useState } from "react";
import { ApiError, hasSession, onSignedOut, request, signOut as apiSignOut } from "./api";
import type { Me, OperatorSession } from "./types";

// The console has two levels of trust. Reading needs a Google admin sign-in.
// Anything that moves money or changes access also needs a 30 minute operator
// session bought with an authenticator code. `withOperator` asks for that
// code only when an action needs it, and once more if the session has lapsed.

const OPERATOR_KEY = "naivolt.admin.operator";

type Status = "loading" | "signed-out" | "not-admin" | "ready";
type StoredOperator = OperatorSession & { email: string };

export class UnlockCancelled extends Error {}

type SessionValue = {
  status: Status;
  me: Me | null;
  operator: StoredOperator | null;
  reloadMe: () => Promise<void>;
  signedIn: () => Promise<void>;
  signOut: () => Promise<void>;
  unlock: () => Promise<string>;
  lock: () => Promise<void>;
  withOperator: <T>(action: (session: string) => Promise<T>) => Promise<T>;
  unlockOpen: boolean;
  completeUnlock: (session: OperatorSession) => void;
  cancelUnlock: () => void;
};

const SessionContext = createContext<SessionValue | null>(null);

function readOperator(): StoredOperator | null {
  try {
    const raw = sessionStorage.getItem(OPERATOR_KEY);
    return raw ? (JSON.parse(raw) as StoredOperator) : null;
  } catch {
    return null;
  }
}

function writeOperator(value: StoredOperator | null) {
  try {
    if (value) sessionStorage.setItem(OPERATOR_KEY, JSON.stringify(value));
    else sessionStorage.removeItem(OPERATOR_KEY);
  } catch {
    // Without storage the unlock lasts for this page load only.
  }
}

function isLive(operator: StoredOperator | null, email: string | undefined): operator is StoredOperator {
  // A minute of slack so a write never leaves with a session about to lapse.
  return !!operator && operator.email === email && new Date(operator.expiresAt).getTime() - Date.now() > 60_000;
}

export function SessionProvider({ children }: { children: React.ReactNode }) {
  const [status, setStatus] = useState<Status>("loading");
  const [me, setMe] = useState<Me | null>(null);
  const [operator, setOperator] = useState<StoredOperator | null>(null);
  const [unlockOpen, setUnlockOpen] = useState(false);
  const waiters = useRef<{ resolve: (token: string) => void; reject: (err: Error) => void }[]>([]);
  const meRef = useRef<Me | null>(null);
  const operatorRef = useRef<StoredOperator | null>(null);

  const setOperatorState = useCallback((value: StoredOperator | null) => {
    operatorRef.current = value;
    writeOperator(value);
    setOperator(value);
  }, []);

  const loadMe = useCallback(async () => {
    if (!hasSession()) {
      setStatus("signed-out");
      return;
    }
    try {
      const next = await request<Me>("/admin/me");
      meRef.current = next;
      setMe(next);
      const stored = readOperator();
      setOperatorState(isLive(stored, next.email) ? stored : null);
      setStatus("ready");
    } catch (err) {
      if (err instanceof ApiError && err.status === 404) setStatus("not-admin");
      else if (err instanceof ApiError && err.status === 401) setStatus("signed-out");
      else throw err;
    }
  }, [setOperatorState]);

  useEffect(() => {
    // Tokens live in sessionStorage, which only exists after hydration.
    Promise.resolve()
      .then(loadMe)
      .catch(() => setStatus("signed-out"));
    return onSignedOut(() => {
      meRef.current = null;
      setMe(null);
      setOperatorState(null);
      setStatus("signed-out");
    });
  }, [loadMe, setOperatorState]);

  // Drop the operator session from the UI the moment it lapses.
  useEffect(() => {
    if (!operator) return;
    const ms = new Date(operator.expiresAt).getTime() - Date.now();
    const timer = setTimeout(() => setOperatorState(null), Math.max(0, ms));
    return () => clearTimeout(timer);
  }, [operator, setOperatorState]);

  const unlock = useCallback(() => {
    return new Promise<string>((resolve, reject) => {
      waiters.current.push({ resolve, reject });
      setUnlockOpen(true);
    });
  }, []);

  const completeUnlock = useCallback(
    (session: OperatorSession) => {
      const email = meRef.current?.email;
      if (!email) return;
      setOperatorState({ ...session, email });
      setUnlockOpen(false);
      waiters.current.splice(0).forEach((w) => w.resolve(session.token));
    },
    [setOperatorState],
  );

  const cancelUnlock = useCallback(() => {
    setUnlockOpen(false);
    waiters.current.splice(0).forEach((w) => w.reject(new UnlockCancelled("unlock cancelled")));
  }, []);

  const withOperator = useCallback(
    async <T,>(action: (session: string) => Promise<T>): Promise<T> => {
      const current = operatorRef.current;
      const token = isLive(current, meRef.current?.email) ? current.token : await unlock();
      try {
        return await action(token);
      } catch (err) {
        // The API answers 404 for a lapsed or revoked operator session so it
        // never confirms the route exists. Ask for a fresh code and retry once.
        if (err instanceof ApiError && err.status === 404 && err.code === "NOT_FOUND") {
          setOperatorState(null);
          return action(await unlock());
        }
        throw err;
      }
    },
    [setOperatorState, unlock],
  );

  const lock = useCallback(async () => {
    const current = operatorRef.current;
    setOperatorState(null);
    if (current) {
      await request("/admin/operator/session", { method: "DELETE", operator: current.token }).catch(() => undefined);
    }
  }, [setOperatorState]);

  const signOut = useCallback(async () => {
    await lock();
    await apiSignOut();
  }, [lock]);

  const signedIn = useCallback(async () => {
    setStatus("loading");
    await loadMe();
  }, [loadMe]);

  return (
    <SessionContext.Provider
      value={{
        status,
        me,
        operator,
        reloadMe: loadMe,
        signedIn,
        signOut,
        unlock,
        lock,
        withOperator,
        unlockOpen,
        completeUnlock,
        cancelUnlock,
      }}
    >
      {children}
    </SessionContext.Provider>
  );
}

export function useSession() {
  const value = useContext(SessionContext);
  if (!value) throw new Error("useSession must be used inside SessionProvider");
  return value;
}

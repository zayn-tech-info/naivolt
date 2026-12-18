"use client";

import { CheckCircle2, X, XCircle } from "lucide-react";
import { createContext, useCallback, useContext, useState } from "react";
import { ApiError } from "@/lib/api";
import { UnlockCancelled } from "@/lib/session";
import { cn } from "@/lib/format";

type Toast = { id: number; tone: "success" | "error"; message: string };

type ToastValue = {
  success: (message: string) => void;
  error: (err: unknown) => void;
};

const ToastContext = createContext<ToastValue | null>(null);

let nextId = 1;

export function errorMessage(err: unknown) {
  if (err instanceof ApiError) return err.message;
  if (err instanceof TypeError) return "Can't reach the Naivolt API. Check your connection.";
  if (err instanceof Error) return err.message;
  return "Something went wrong.";
}

export function ToastProvider({ children }: { children: React.ReactNode }) {
  const [toasts, setToasts] = useState<Toast[]>([]);

  const dismiss = useCallback((id: number) => setToasts((all) => all.filter((t) => t.id !== id)), []);

  const push = useCallback(
    (tone: Toast["tone"], message: string) => {
      const id = nextId++;
      setToasts((all) => [...all.slice(-2), { id, tone, message }]);
      setTimeout(() => dismiss(id), tone === "error" ? 7000 : 4000);
    },
    [dismiss],
  );

  const value: ToastValue = {
    success: (message) => push("success", message),
    error: (err) => {
      if (err instanceof UnlockCancelled) return;
      push("error", errorMessage(err));
    },
  };

  return (
    <ToastContext.Provider value={value}>
      {children}
      <div
        aria-live="polite"
        className="pointer-events-none fixed inset-x-4 bottom-20 z-[100] flex flex-col items-center gap-2 sm:inset-x-auto sm:right-6 sm:bottom-6 sm:items-end"
      >
        {toasts.map((t) => (
          <div
            key={t.id}
            role="status"
            className={cn(
              "pointer-events-auto flex w-full max-w-sm items-start gap-3 rounded-xl border bg-overlay px-4 py-3 text-sm shadow-2xl shadow-black/50",
              t.tone === "success" ? "border-positive/30" : "border-negative/30",
            )}
          >
            {t.tone === "success" ? (
              <CheckCircle2 className="mt-0.5 size-4 shrink-0 text-positive" />
            ) : (
              <XCircle className="mt-0.5 size-4 shrink-0 text-negative" />
            )}
            <p className="flex-1 text-ink">{t.message}</p>
            <button onClick={() => dismiss(t.id)} className="text-ink-3 hover:text-ink" aria-label="Dismiss">
              <X className="size-4" />
            </button>
          </div>
        ))}
      </div>
    </ToastContext.Provider>
  );
}

export function useToast() {
  const value = useContext(ToastContext);
  if (!value) throw new Error("useToast must be used inside ToastProvider");
  return value;
}

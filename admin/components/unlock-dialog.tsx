"use client";

import { KeyRound } from "lucide-react";
import Link from "next/link";
import { useRef, useState } from "react";
import { ApiError, request } from "@/lib/api";
import { useSession } from "@/lib/session";
import type { OperatorSession } from "@/lib/types";
import { Button, Dialog, Input } from "./ui";
import { errorMessage } from "./toast";

// Mounted only while the dialog is open, so every unlock starts blank.
function CodeForm() {
  const { cancelUnlock, completeUnlock } = useSession();
  const [code, setCode] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const input = useRef<HTMLInputElement>(null);

  async function submit(e: React.FormEvent) {
    e.preventDefault();
    if (code.length !== 6) return;
    setBusy(true);
    setError(null);
    try {
      const session = await request<OperatorSession>("/admin/operator/session", {
        method: "POST",
        body: { totp: code },
      });
      completeUnlock(session);
    } catch (err) {
      setError(
        err instanceof ApiError && err.code === "TOTP_LOCKED"
          ? "Too many wrong codes. Wait a few minutes before trying again."
          : errorMessage(err),
      );
      setCode("");
      input.current?.focus();
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={submit} className="space-y-4">
      <Input
        ref={input}
        autoFocus
        inputMode="numeric"
        autoComplete="one-time-code"
        maxLength={6}
        placeholder="000000"
        value={code}
        onChange={(e) => setCode(e.target.value.replace(/\D/g, "").slice(0, 6))}
        className="h-14 text-center font-mono text-2xl tracking-[0.5em] placeholder:tracking-[0.5em]"
        aria-label="Six digit code"
      />
      {error ? <p className="text-sm text-negative">{error}</p> : null}
      <div className="flex gap-2">
        <Button type="button" variant="ghost" className="flex-1" onClick={cancelUnlock}>
          Cancel
        </Button>
        <Button type="submit" variant="primary" className="flex-1" loading={busy} disabled={code.length !== 6}>
          Unlock
        </Button>
      </div>
    </form>
  );
}

export default function UnlockDialog() {
  const { unlockOpen, cancelUnlock, me } = useSession();
  const enrolled = me?.operatorEnrolled;

  return (
    <Dialog
      open={unlockOpen}
      onClose={cancelUnlock}
      title="Confirm it's you"
      description={
        enrolled
          ? "Refunds, supplier changes and team access need a code from your authenticator. You stay unlocked for 30 minutes."
          : "This action needs an authenticator, and you haven't set one up yet."
      }
    >
      {enrolled ? (
        <CodeForm />
      ) : (
        <div className="space-y-4">
          <div className="flex items-start gap-3 rounded-xl bg-raised p-4 text-sm text-ink-2">
            <KeyRound className="mt-0.5 size-4 shrink-0 text-ink" />
            Setting up takes a minute: scan a QR code with Google Authenticator, 1Password or any TOTP app.
          </div>
          <div className="flex gap-2">
            <Button variant="ghost" className="flex-1" onClick={cancelUnlock}>
              Not now
            </Button>
            <Link href="/security" onClick={cancelUnlock} className="flex-1">
              <Button variant="primary" className="w-full">
                Set up authenticator
              </Button>
            </Link>
          </div>
        </div>
      )}
    </Dialog>
  );
}

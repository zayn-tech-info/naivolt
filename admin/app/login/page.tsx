"use client";

import { Activity, Lock, Receipt } from "lucide-react";
import Image from "next/image";
import { useRouter } from "next/navigation";
import Script from "next/script";
import { useCallback, useEffect, useRef, useState } from "react";
import { errorMessage } from "@/components/toast";
import { signInWithGoogle } from "@/lib/api";
import { useSession } from "@/lib/session";

const GOOGLE_CLIENT_ID = process.env.NEXT_PUBLIC_GOOGLE_CLIENT_ID;

type GoogleId = {
  initialize: (config: { client_id: string; callback: (r: { credential: string }) => void; ux_mode?: string }) => void;
  renderButton: (el: HTMLElement, options: Record<string, unknown>) => void;
};

declare global {
  interface Window {
    google?: { accounts: { id: GoogleId } };
  }
}

export default function LoginPage() {
  const router = useRouter();
  const { status, signedIn } = useSession();
  const button = useRef<HTMLDivElement>(null);
  const [scriptReady, setScriptReady] = useState(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (status === "ready" || status === "not-admin") router.replace("/");
  }, [status, router]);

  const onCredential = useCallback(
    async ({ credential }: { credential: string }) => {
      setBusy(true);
      setError(null);
      try {
        await signInWithGoogle(credential);
        await signedIn();
      } catch (err) {
        setError(errorMessage(err));
        setBusy(false);
      }
    },
    [signedIn],
  );

  useEffect(() => {
    const google = window.google?.accounts.id;
    if (!scriptReady || !google || !GOOGLE_CLIENT_ID || !button.current) return;
    google.initialize({ client_id: GOOGLE_CLIENT_ID, callback: onCredential });
    google.renderButton(button.current, {
      theme: "filled_black",
      size: "large",
      shape: "pill",
      text: "signin_with",
      width: 320,
    });
  }, [scriptReady, onCredential]);

  return (
    <div className="grid min-h-dvh bg-canvas lg:grid-cols-[1.1fr_1fr]">
      <Script src="https://accounts.google.com/gsi/client" strategy="afterInteractive" onReady={() => setScriptReady(true)} />

      {/* Brand panel */}
      <section className="relative hidden overflow-hidden border-r border-line bg-surface lg:flex lg:flex-col lg:justify-between lg:p-12">
        <div
          aria-hidden
          className="pointer-events-none absolute -left-40 -top-40 size-[520px] rounded-full bg-accent/[0.06] blur-3xl"
        />
        <div className="relative flex items-center gap-3">
          <Image src="/logo.png" alt="" width={36} height={36} className="rounded-xl" priority />
          <span className="text-lg font-semibold tracking-tight">Naivolt</span>
        </div>
        <div className="relative max-w-md">
          <h1 className="text-4xl font-semibold leading-tight tracking-tight text-ink">
            Every order, top-up and supplier, in one place.
          </h1>
          <ul className="mt-10 space-y-5 text-sm text-ink-2">
            {[
              { icon: Activity, text: "Live view of orders and top-ups as they happen" },
              { icon: Receipt, text: "Recheck stuck numbers and refund with an audit trail" },
              { icon: Lock, text: "Money-moving actions need your authenticator" },
            ].map(({ icon: Icon, text }) => (
              <li key={text} className="flex items-center gap-3">
                <span className="flex size-8 items-center justify-center rounded-lg bg-raised text-ink">
                  <Icon className="size-4" />
                </span>
                {text}
              </li>
            ))}
          </ul>
        </div>
        <p className="relative text-xs text-ink-3">Restricted to Naivolt operators. Access is logged.</p>
      </section>

      {/* Sign in */}
      <section className="flex items-center justify-center px-4 py-16">
        <div className="w-full max-w-sm">
          <div className="mb-10 flex items-center gap-3 lg:hidden">
            <Image src="/logo.png" alt="" width={36} height={36} className="rounded-xl" priority />
            <span className="text-lg font-semibold tracking-tight">Naivolt Admin</span>
          </div>
          <h2 className="text-2xl font-semibold tracking-tight text-ink">Sign in</h2>
          <p className="mt-2 text-sm text-ink-2">Use the Google account an admin invited.</p>

          <div className="mt-8 flex min-h-11 justify-start">
            {GOOGLE_CLIENT_ID ? (
              busy ? (
                <p className="text-sm text-ink-2">Signing you in…</p>
              ) : (
                <div ref={button} />
              )
            ) : (
              <p className="rounded-xl border border-warning/30 bg-warning/10 p-3 text-sm text-warning">
                Google sign-in isn&apos;t configured. Set <code className="font-mono">NEXT_PUBLIC_GOOGLE_CLIENT_ID</code>{" "}
                to the same web client id the API uses.
              </p>
            )}
          </div>

          {error ? <p className="mt-4 text-sm text-negative">{error}</p> : null}

          <p className="mt-10 border-t border-line pt-6 text-xs leading-relaxed text-ink-3">
            After Google, you&apos;ll be asked for an authenticator code before you can refund, change suppliers or
            manage the team.
          </p>
        </div>
      </section>
    </div>
  );
}

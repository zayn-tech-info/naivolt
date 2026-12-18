"use client";

import { CheckCircle2, Copy, ShieldCheck, Smartphone } from "lucide-react";
import QRCode from "qrcode";
import { useEffect, useState } from "react";
import { Badge, Button, Card, CardHeader, PageHeader } from "@/components/ui";
import { useToast } from "@/components/toast";
import { request } from "@/lib/api";
import { duration } from "@/lib/format";
import { UnlockCancelled, useSession } from "@/lib/session";
import type { OperatorEnrolment } from "@/lib/types";

function secretFrom(uri: string) {
  try {
    return new URL(uri).searchParams.get("secret") ?? "";
  } catch {
    return "";
  }
}

function Enrol() {
  const { reloadMe, unlock } = useSession();
  const toast = useToast();
  const [enrolment, setEnrolment] = useState<OperatorEnrolment | null>(null);
  const [qr, setQr] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);

  useEffect(() => {
    if (!enrolment) return;
    QRCode.toDataURL(enrolment.otpauthUri, { margin: 1, width: 440, color: { dark: "#08090a", light: "#ffffff" } }).then(
      setQr,
    );
  }, [enrolment]);

  async function start() {
    setBusy(true);
    try {
      setEnrolment(await request<OperatorEnrolment>("/admin/operators", { method: "POST" }));
    } catch (err) {
      toast.error(err);
    } finally {
      setBusy(false);
    }
  }

  async function finish() {
    await reloadMe();
    try {
      await unlock();
      toast.success("Authenticator confirmed. You're unlocked for 30 minutes.");
    } catch (err) {
      if (!(err instanceof UnlockCancelled)) toast.error(err);
    }
  }

  if (!enrolment) {
    return (
      <Card>
        <CardHeader title="Set up your authenticator" description="Required before you can refund, change suppliers or manage the team." />
        <div className="grid gap-6 p-5 sm:grid-cols-[1fr_auto] sm:items-center">
          <ol className="space-y-3 text-sm text-ink-2">
            {[
              "Install an authenticator app: Google Authenticator, 1Password, Authy or similar.",
              "Generate a QR code below and scan it. It's shown only once.",
              "Enter the six digit code to confirm.",
            ].map((step, i) => (
              <li key={step} className="flex gap-3">
                <span className="flex size-6 shrink-0 items-center justify-center rounded-full bg-raised text-xs font-semibold text-ink">
                  {i + 1}
                </span>
                {step}
              </li>
            ))}
          </ol>
          <Button variant="primary" onClick={start} loading={busy}>
            <Smartphone className="size-4" />
            Generate QR code
          </Button>
        </div>
      </Card>
    );
  }

  const secret = secretFrom(enrolment.otpauthUri);
  return (
    <Card>
      <CardHeader
        title="Scan this with your authenticator"
        description="Don't leave this page until you've scanned it. For security it can't be shown again."
      />
      <div className="grid gap-8 p-5 md:grid-cols-[220px_1fr]">
        <div className="mx-auto aspect-square w-full max-w-[220px] overflow-hidden rounded-xl bg-white p-2">
          {/* A data URL drawn in the browser; next/image has nothing to optimise. */}
          {/* eslint-disable-next-line @next/next/no-img-element */}
          {qr ? <img src={qr} alt="Authenticator QR code" className="size-full" /> : null}
        </div>
        <div className="space-y-5">
          <div>
            <p className="text-[13px] text-ink-2">Can&apos;t scan? Enter this key manually</p>
            <button
              onClick={() => navigator.clipboard.writeText(secret).then(() => toast.success("Key copied"))}
              className="mt-2 flex w-full items-center justify-between gap-3 rounded-xl border border-line-strong bg-well px-3 py-2.5 text-left font-mono text-sm tracking-wider text-ink hover:border-accent/50"
            >
              <span className="break-all">{secret.replace(/(.{4})/g, "$1 ").trim()}</span>
              <Copy className="size-4 shrink-0 text-ink-3" />
            </button>
            <p className="mt-2 text-xs text-ink-3">Account: {enrolment.email} · Time based · 6 digits</p>
          </div>
          <Button variant="primary" onClick={finish}>
            I&apos;ve scanned it, confirm with a code
          </Button>
        </div>
      </div>
    </Card>
  );
}

export default function SecurityPage() {
  const { me, operator, unlock, lock } = useSession();
  const toast = useToast();
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), 15_000);
    return () => clearInterval(timer);
  }, []);
  const left = operator ? (new Date(operator.expiresAt).getTime() - now) / 1000 : 0;

  return (
    <>
      <PageHeader
        title="Authenticator"
        description="Google proves who you are. Your authenticator proves it's still you before money moves."
      />

      {!me?.operatorEnrolled ? (
        <Enrol />
      ) : (
        <Card>
          <CardHeader
            title="Authenticator app"
            description={me.email}
            action={
              <Badge tone="positive" dot>
                Set up
              </Badge>
            }
          />
          <div className="flex flex-col gap-4 p-5 sm:flex-row sm:items-center sm:justify-between">
            <div className="flex items-start gap-3">
              {operator ? (
                <CheckCircle2 className="mt-0.5 size-5 text-positive" />
              ) : (
                <ShieldCheck className="mt-0.5 size-5 text-ink-3" />
              )}
              <div>
                <p className="text-sm font-medium text-ink">{operator ? "Unlocked" : "Locked"}</p>
                <p className="text-[13px] text-ink-2">
                  {operator
                    ? `Protected actions are allowed for another ${duration(left)}.`
                    : "You'll be asked for a code the next time you do something protected."}
                </p>
              </div>
            </div>
            {operator ? (
              <Button onClick={() => lock().then(() => toast.success("Locked"))}>Lock now</Button>
            ) : (
              <Button
                variant="primary"
                onClick={() =>
                  unlock().catch((err) => {
                    if (!(err instanceof UnlockCancelled)) toast.error(err);
                  })
                }
              >
                Unlock for 30 minutes
              </Button>
            )}
          </div>
          <p className="border-t border-line px-5 py-4 text-[13px] text-ink-3">
            Lost your phone? An engineer has to reset your authenticator from the database. Five wrong codes in 15 minutes
            locks you out for a while.
          </p>
        </Card>
      )}
    </>
  );
}

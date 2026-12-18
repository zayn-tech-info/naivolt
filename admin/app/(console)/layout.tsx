"use client";

import { ShieldX } from "lucide-react";
import Image from "next/image";
import { useRouter } from "next/navigation";
import { useEffect } from "react";
import Shell from "@/components/shell";
import { Button } from "@/components/ui";
import { useSession } from "@/lib/session";

function Splash() {
  return (
    <div className="flex min-h-dvh items-center justify-center bg-canvas">
      <Image src="/logo.png" alt="Naivolt" width={44} height={44} className="animate-pulse rounded-xl" priority />
    </div>
  );
}

export default function ConsoleLayout({ children }: { children: React.ReactNode }) {
  const { status, signOut } = useSession();
  const router = useRouter();

  useEffect(() => {
    if (status === "signed-out") router.replace("/login");
  }, [status, router]);

  if (status === "loading" || status === "signed-out") return <Splash />;

  if (status === "not-admin") {
    return (
      <div className="flex min-h-dvh items-center justify-center bg-canvas px-4">
        <div className="w-full max-w-sm text-center">
          <div className="mx-auto mb-5 flex size-12 items-center justify-center rounded-xl bg-negative/10 text-negative">
            <ShieldX className="size-6" />
          </div>
          <h1 className="text-xl font-semibold text-ink">This account isn&apos;t an admin</h1>
          <p className="mt-2 text-sm text-ink-2">
            Ask an existing admin to invite your Google address from the Team page, then sign in again.
          </p>
          <Button className="mt-6 w-full" onClick={() => signOut()}>
            Use a different account
          </Button>
        </div>
      </div>
    );
  }

  return <Shell>{children}</Shell>;
}

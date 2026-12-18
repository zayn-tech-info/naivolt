"use client";

import { useQueryClient } from "@tanstack/react-query";
import {
  Activity,
  ArrowRightLeft,
  LayoutDashboard,
  Lock,
  LogOut,
  MoreHorizontal,
  Receipt,
  RefreshCw,
  Server,
  ShieldCheck,
  Unlock,
  Users,
} from "lucide-react";
import Image from "next/image";
import Link from "next/link";
import { usePathname } from "next/navigation";
import { useEffect, useState } from "react";
import { cn, duration, num } from "@/lib/format";
import { useOverview } from "@/lib/queries";
import { useSession } from "@/lib/session";
import { Dialog } from "./ui";
import UnlockDialog from "./unlock-dialog";

type NavItem = {
  href: string;
  label: string;
  short: string;
  icon: React.ElementType;
  badge?: { value: string; tone: "warning" | "info" | "neutral" };
};

function useNav(): { group: string; items: NavItem[] }[] {
  const { data } = useOverview();
  const review = data?.ordersReviewRequired ?? 0;
  const open = data?.ordersOpen ?? 0;
  const suppliersOn = data ? [data.fivesimEnabled, data.smspoolEnabled].filter(Boolean).length : 0;
  return [
    {
      group: "Operations",
      items: [
        { href: "/", label: "Overview", short: "Overview", icon: LayoutDashboard },
        {
          href: "/orders",
          label: "Orders",
          short: "Orders",
          icon: Receipt,
          badge: review > 0 ? { value: num(review), tone: "warning" } : undefined,
        },
        {
          href: "/activity",
          label: "Live activity",
          short: "Activity",
          icon: Activity,
          badge: open > 0 ? { value: `${num(open)} open`, tone: "info" } : undefined,
        },
      ],
    },
    {
      group: "Configuration",
      items: [
        {
          href: "/suppliers",
          label: "Suppliers",
          short: "Suppliers",
          icon: Server,
          badge: data && suppliersOn === 0 ? { value: "check", tone: "warning" } : undefined,
        },
      ],
    },
    {
      group: "Access",
      items: [
        { href: "/migration", label: "Migration", short: "Migration", icon: ArrowRightLeft },
        { href: "/team", label: "Team", short: "Team", icon: Users },
        { href: "/security", label: "Authenticator", short: "Security", icon: ShieldCheck },
      ],
    },
  ];
}

function isActive(pathname: string, href: string) {
  return href === "/" ? pathname === "/" : pathname === href || pathname.startsWith(href + "/");
}

const BADGE_TONE = {
  warning: "bg-warning/15 text-warning",
  info: "bg-info/15 text-info",
  neutral: "bg-raised text-ink-2",
};

function Brand() {
  return (
    <Link href="/" className="flex items-center gap-2.5">
      <Image src="/logo.png" alt="" width={28} height={28} className="rounded-lg" priority />
      <span className="text-[15px] font-semibold tracking-tight text-ink">Naivolt</span>
      <span className="rounded-md border border-line-strong px-1.5 py-px text-[10px] font-semibold uppercase tracking-wider text-ink-2">
        Admin
      </span>
    </Link>
  );
}

function useCountdown(expiresAt: string | undefined) {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!expiresAt) return;
    const timer = setInterval(() => setNow(Date.now()), 15_000);
    return () => clearInterval(timer);
  }, [expiresAt]);
  return expiresAt ? Math.max(0, (new Date(expiresAt).getTime() - now) / 1000) : 0;
}

function OperatorState({ compact }: { compact?: boolean }) {
  const { operator, unlock, lock } = useSession();
  const left = useCountdown(operator?.expiresAt);
  if (operator) {
    return (
      <button
        onClick={() => lock()}
        title="Lock now"
        className="group flex items-center gap-2 rounded-lg px-2 py-1 text-xs text-positive transition-colors hover:bg-raised"
      >
        <Unlock className="size-3.5" />
        {compact ? null : <span>Unlocked · {duration(left)}</span>}
      </button>
    );
  }
  return (
    <button
      onClick={() => unlock().catch(() => undefined)}
      className="flex items-center gap-2 rounded-lg px-2 py-1 text-xs text-ink-2 transition-colors hover:bg-raised hover:text-ink"
    >
      <Lock className="size-3.5" />
      {compact ? null : <span>Read only · unlock</span>}
    </button>
  );
}

function Identity() {
  const { me } = useSession();
  const email = me?.email ?? "";
  return (
    <div className="flex items-center gap-3 rounded-xl bg-raised/60 p-3">
      <div className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-accent/10 text-sm font-semibold uppercase text-accent">
        {email.charAt(0) || "A"}
      </div>
      <div className="min-w-0 flex-1">
        <p className="truncate text-[13px] font-medium text-ink" title={email}>
          {email}
        </p>
        <div className="-ml-2 mt-0.5">
          <OperatorState />
        </div>
      </div>
    </div>
  );
}

function RefreshButton({ className }: { className?: string }) {
  const queryClient = useQueryClient();
  const [spinning, setSpinning] = useState(false);
  return (
    <button
      onClick={async () => {
        setSpinning(true);
        await queryClient.invalidateQueries();
        setTimeout(() => setSpinning(false), 400);
      }}
      className={className}
      aria-label="Refresh data"
    >
      <RefreshCw className={cn("size-4", spinning && "animate-spin")} />
      <span className="lg:inline hidden">Refresh data</span>
    </button>
  );
}

export default function Shell({ children }: { children: React.ReactNode }) {
  const pathname = usePathname();
  const nav = useNav();
  const { signOut } = useSession();
  const [moreOpen, setMoreOpen] = useState(false);
  const flat = nav.flatMap((g) => g.items);
  const bottom = flat.filter((i) => ["/", "/orders", "/activity", "/suppliers"].includes(i.href));
  const extra = flat.filter((i) => !bottom.includes(i));

  return (
    <div className="min-h-dvh bg-canvas">
      {/* Desktop sidebar */}
      <aside className="fixed inset-y-0 left-0 z-40 hidden w-72 flex-col border-r border-line bg-canvas lg:flex">
        <div className="px-5 pb-4 pt-5">
          <Brand />
          <div className="mt-5">
            <Identity />
          </div>
        </div>

        <nav className="flex-1 overflow-y-auto px-3 pb-4">
          {nav.map((group) => (
            <div key={group.group} className="mt-4 first:mt-1">
              <p className="px-3 pb-1.5 text-[11px] font-medium uppercase tracking-wider text-ink-3">{group.group}</p>
              <div className="space-y-0.5">
                {group.items.map((item) => {
                  const active = isActive(pathname, item.href);
                  const Icon = item.icon;
                  return (
                    <Link
                      key={item.href}
                      href={item.href}
                      className={cn(
                        "relative flex h-10 items-center gap-3 rounded-xl px-3 text-sm transition-colors",
                        active ? "bg-raised font-medium text-ink" : "text-ink-2 hover:bg-surface hover:text-ink",
                      )}
                    >
                      {active ? <span className="absolute inset-y-2.5 left-0 w-0.5 rounded-full bg-accent" /> : null}
                      <Icon className={cn("size-[18px]", active ? "text-accent" : "text-ink-3")} />
                      <span className="flex-1">{item.label}</span>
                      {item.badge ? (
                        <span
                          className={cn(
                            "tabular rounded-md px-1.5 py-0.5 text-[11px] font-medium",
                            BADGE_TONE[item.badge.tone],
                          )}
                        >
                          {item.badge.value}
                        </span>
                      ) : null}
                    </Link>
                  );
                })}
              </div>
            </div>
          ))}
        </nav>

        <div className="space-y-0.5 border-t border-line p-3">
          <RefreshButton className="flex h-9 w-full items-center gap-3 rounded-xl px-3 text-[13px] text-ink-2 transition-colors hover:bg-surface hover:text-ink" />
          <button
            onClick={() => signOut()}
            className="flex h-9 w-full items-center gap-3 rounded-xl px-3 text-[13px] text-ink-2 transition-colors hover:bg-negative/10 hover:text-negative"
          >
            <LogOut className="size-4" />
            Sign out
          </button>
        </div>
      </aside>

      {/* Mobile header */}
      <header className="fixed inset-x-0 top-0 z-40 flex h-14 items-center justify-between border-b border-line bg-canvas/85 px-4 backdrop-blur-xl lg:hidden">
        <Brand />
        <div className="flex items-center gap-1">
          <OperatorState compact />
          <RefreshButton className="flex size-9 items-center justify-center rounded-lg text-ink-2 hover:bg-raised hover:text-ink" />
        </div>
      </header>

      {/* Mobile bottom navigation */}
      <nav className="fixed inset-x-0 bottom-0 z-40 flex h-16 items-stretch border-t border-line bg-canvas/95 px-1 pb-[env(safe-area-inset-bottom)] backdrop-blur-xl lg:hidden">
        {bottom.map((item) => {
          const active = isActive(pathname, item.href);
          const Icon = item.icon;
          return (
            <Link
              key={item.href}
              href={item.href}
              className={cn(
                "relative flex flex-1 flex-col items-center justify-center gap-1 text-[11px]",
                active ? "text-ink" : "text-ink-3",
              )}
            >
              <span className="relative">
                <Icon className={cn("size-5", active && "text-accent")} />
                {item.badge?.tone === "warning" ? (
                  <span className="absolute -right-1 -top-0.5 size-2 rounded-full bg-warning ring-2 ring-canvas" />
                ) : null}
              </span>
              {item.short}
            </Link>
          );
        })}
        <button
          onClick={() => setMoreOpen(true)}
          className={cn(
            "flex flex-1 flex-col items-center justify-center gap-1 text-[11px]",
            extra.some((i) => isActive(pathname, i.href)) ? "text-ink" : "text-ink-3",
          )}
        >
          <MoreHorizontal className="size-5" />
          More
        </button>
      </nav>

      <Dialog open={moreOpen} onClose={() => setMoreOpen(false)} title="More">
        <div className="space-y-4">
          <Identity />
          <div className="space-y-1">
            {extra.map((item) => {
              const Icon = item.icon;
              return (
                <Link
                  key={item.href}
                  href={item.href}
                  onClick={() => setMoreOpen(false)}
                  className="flex h-12 items-center gap-3 rounded-xl px-3 text-sm text-ink hover:bg-raised"
                >
                  <Icon className="size-[18px] text-ink-3" />
                  {item.label}
                </Link>
              );
            })}
            <button
              onClick={() => signOut()}
              className="flex h-12 w-full items-center gap-3 rounded-xl px-3 text-sm text-negative hover:bg-negative/10"
            >
              <LogOut className="size-[18px]" />
              Sign out
            </button>
          </div>
        </div>
      </Dialog>

      <main className="min-h-dvh pb-24 pt-14 lg:ml-72 lg:pb-12 lg:pt-0">
        <div className="mx-auto w-full max-w-[1320px] space-y-6 px-4 py-6 sm:px-6 lg:px-10 lg:py-10">{children}</div>
      </main>

      <UnlockDialog />
    </div>
  );
}


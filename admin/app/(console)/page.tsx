"use client";

import {
  AlertTriangle,
  ArrowUpRight,
  Clock,
  Landmark,
  Receipt,
  ServerCrash,
  TrendingUp,
  Users,
  Wallet,
} from "lucide-react";
import Link from "next/link";
import { useMemo, useState } from "react";
import { Bar, BarChart, CartesianGrid, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { Badge, Card, CardHeader, ErrorState, PageHeader, Skeleton, StatusBadge } from "@/components/ui";
import { errorMessage } from "@/components/toast";
import { ago, cn, dateTime, duration, humanise, ngn, ngnCompact, num } from "@/lib/format";
import { useActivity, useOverview } from "@/lib/queries";
import type { ActivityRow, Overview } from "@/lib/types";

// ── Stat cards ───────────────────────────────────────────────────────

function StatCard({
  label,
  value,
  hint,
  icon: Icon,
  tone,
}: {
  label: string;
  value: string;
  hint: React.ReactNode;
  icon: React.ElementType;
  tone: string;
}) {
  return (
    <Card className="p-4 sm:p-5">
      <div className="flex items-center justify-between gap-2">
        <span className="truncate text-[13px] font-medium text-ink-2">{label}</span>
        <span className={cn("flex size-8 shrink-0 items-center justify-center rounded-lg", tone)}>
          <Icon className="size-4" />
        </span>
      </div>
      <p className="tabular mt-4 truncate text-xl font-semibold leading-none tracking-tight text-ink sm:text-[26px]">{value}</p>
      <div className="mt-3 truncate text-xs text-ink-2 sm:text-[13px]">{hint}</div>
    </Card>
  );
}

function StatCards({ data }: { data: Overview }) {
  const deliveryRate = data.ordersTotal > 0 ? Math.round((data.ordersDelivered / data.ordersTotal) * 100) : null;
  return (
    <div className="grid grid-cols-2 gap-3 sm:gap-4 xl:grid-cols-4">
      <StatCard
        label="Revenue"
        value={ngn(data.revenueNgn)}
        icon={TrendingUp}
        tone="bg-positive/10 text-positive"
        hint={
          <>
            <span className="tabular text-ink">{ngn(data.pendingNgn)}</span> on hold
          </>
        }
      />
      <StatCard
        label="Owed to users"
        value={ngn(data.userBalancesNgn)}
        icon={Wallet}
        tone="bg-info/10 text-info"
        hint={
          <>
            Float <span className="tabular text-ink">{ngn(data.floatNgn)}</span>
          </>
        }
      />
      <StatCard
        label="Orders"
        value={num(data.ordersTotal)}
        icon={Receipt}
        tone="bg-warning/10 text-warning"
        hint={
          deliveryRate === null ? (
            "No orders yet"
          ) : (
            <>
              <span className="tabular text-ink">{deliveryRate}%</span> delivered
            </>
          )
        }
      />
      <StatCard
        label="Users"
        value={num(data.users)}
        icon={Users}
        tone="bg-raised text-ink"
        hint={
          <>
            <span className="tabular text-ink">{num(data.topupsSucceeded)}</span> top-ups paid
          </>
        }
      />
    </div>
  );
}

function StatSkeleton() {
  return (
    <div className="grid grid-cols-2 gap-3 sm:gap-4 xl:grid-cols-4">
      {Array.from({ length: 4 }).map((_, i) => (
        <Card key={i} className="p-5">
          <Skeleton className="h-4 w-24" />
          <Skeleton className="mt-5 h-7 w-36" />
          <Skeleton className="mt-4 h-4 w-28" />
        </Card>
      ))}
    </div>
  );
}

// ── Attention ────────────────────────────────────────────────────────

function Attention({ data }: { data: Overview }) {
  const items: { icon: React.ElementType; title: string; detail: string; href: string }[] = [];
  if (data.ordersReviewRequired > 0) {
    items.push({
      icon: AlertTriangle,
      title: `${num(data.ordersReviewRequired)} ${data.ordersReviewRequired === 1 ? "order needs" : "orders need"} review`,
      detail: "The supplier outcome is unknown. Recheck or refund.",
      href: "/activity?status=review_required",
    });
  }
  if (data.oldestOpenAgeSeconds !== null && data.oldestOpenAgeSeconds > 30 * 60) {
    items.push({
      icon: Clock,
      title: `Oldest open order is ${duration(data.oldestOpenAgeSeconds)} old`,
      detail: "Orders normally settle within 20 minutes.",
      href: "/activity?status=open",
    });
  }
  if (data.lastProviderErrorCategory) {
    items.push({
      icon: ServerCrash,
      title: "A supplier returned an error",
      detail: `Last category: ${humanise(data.lastProviderErrorCategory)}`,
      href: "/suppliers",
    });
  }
  if (items.length === 0) return null;
  return (
    <div className="grid gap-3 md:grid-cols-2 xl:grid-cols-3">
      {items.map(({ icon: Icon, title, detail, href }) => (
        <Link
          key={title}
          href={href}
          className="group flex items-start gap-3 rounded-2xl border border-warning/25 bg-warning/[0.06] p-4 transition-colors hover:bg-warning/10"
        >
          <Icon className="mt-0.5 size-4 shrink-0 text-warning" />
          <div className="min-w-0 flex-1">
            <p className="text-sm font-medium text-ink">{title}</p>
            <p className="mt-0.5 text-[13px] text-ink-2">{detail}</p>
          </div>
          <ArrowUpRight className="size-4 shrink-0 text-ink-3 transition-colors group-hover:text-ink" />
        </Link>
      ))}
    </div>
  );
}

// ── Volume chart ─────────────────────────────────────────────────────

type Range = 7 | 14 | 30;

function dayKey(d: Date) {
  return `${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`;
}

function useVolume(rows: ActivityRow[] | undefined, days: Range) {
  return useMemo(() => {
    const buckets = new Map<string, { label: string; sales: number; topups: number }>();
    const today = new Date();
    for (let i = days - 1; i >= 0; i--) {
      const d = new Date(today.getFullYear(), today.getMonth(), today.getDate() - i);
      buckets.set(dayKey(d), {
        label: d.toLocaleDateString("en-NG", { day: "numeric", month: "short" }),
        sales: 0,
        topups: 0,
      });
    }
    let earliest: Date | null = null;
    for (const row of rows ?? []) {
      const at = new Date(row.at);
      if (!earliest || at < earliest) earliest = at;
      const bucket = buckets.get(dayKey(at));
      if (!bucket) continue;
      const amount = Number(row.amountNgn) || 0;
      if (row.kind === "order" && row.status === "delivered") bucket.sales += amount;
      if (row.kind === "topup" && row.status === "succeeded") bucket.topups += amount;
    }
    const points = [...buckets.values()];
    const sales = points.reduce((s, p) => s + p.sales, 0);
    const topups = points.reduce((s, p) => s + p.topups, 0);
    // Activity is capped at 200 rows, so a busy window may be only partly covered.
    const windowStart = new Date(today.getFullYear(), today.getMonth(), today.getDate() - (days - 1));
    const partial = (rows?.length ?? 0) >= 200 && earliest !== null && earliest > windowStart;
    return { points, sales, topups, partial, earliest };
  }, [rows, days]);
}

function VolumeChart() {
  const [days, setDays] = useState<Range>(14);
  const { data, isLoading } = useActivity(200);
  const volume = useVolume(data, days);

  return (
    <Card className="xl:col-span-2">
      <CardHeader
        title="Volume"
        description={
          volume.partial && volume.earliest
            ? `From the latest 200 events, back to ${dateTime(volume.earliest.toISOString())}`
            : "Delivered orders and paid top-ups per day"
        }
        action={
          <div className="flex rounded-lg border border-line bg-well p-0.5">
            {([7, 14, 30] as Range[]).map((r) => (
              <button
                key={r}
                onClick={() => setDays(r)}
                className={cn(
                  "h-7 rounded-md px-2.5 text-xs font-medium transition-colors",
                  days === r ? "bg-raised text-ink" : "text-ink-3 hover:text-ink",
                )}
              >
                {r}d
              </button>
            ))}
          </div>
        }
      />
      <div className="grid grid-cols-2 gap-4 px-5 pt-4">
        <div>
          <p className="flex items-center gap-2 text-[13px] text-ink-2">
            <span className="size-2 rounded-sm bg-accent" /> Sales
          </p>
          <p className="tabular mt-1 text-lg font-semibold text-ink">{ngn(volume.sales)}</p>
        </div>
        <div>
          <p className="flex items-center gap-2 text-[13px] text-ink-2">
            <span className="size-2 rounded-sm bg-info" /> Top-ups
          </p>
          <p className="tabular mt-1 text-lg font-semibold text-ink">{ngn(volume.topups)}</p>
        </div>
      </div>
      <div className="h-64 px-2 pb-4 pt-2">
        {isLoading ? (
          <Skeleton className="mx-3 mt-4 h-52" />
        ) : (
          <ResponsiveContainer width="100%" height="100%">
            <BarChart data={volume.points} barGap={2} margin={{ top: 16, right: 12, left: 0, bottom: 0 }}>
              <CartesianGrid vertical={false} stroke="#1c2126" />
              <XAxis
                dataKey="label"
                tickLine={false}
                axisLine={false}
                tick={{ fill: "#5b636b", fontSize: 11 }}
                interval="preserveStartEnd"
                minTickGap={16}
              />
              <YAxis
                tickLine={false}
                axisLine={false}
                width={56}
                tick={{ fill: "#5b636b", fontSize: 11 }}
                tickFormatter={(v: number) => ngnCompact(v)}
              />
              <Tooltip
                cursor={{ fill: "rgba(255,255,255,0.03)" }}
                contentStyle={{
                  background: "#1f242a",
                  border: "1px solid #2a3037",
                  borderRadius: 12,
                  fontSize: 12,
                  color: "#f2f4f5",
                }}
                labelStyle={{ color: "#8b939c", marginBottom: 4 }}
                formatter={(value, name) => [ngn(Number(value)), name === "sales" ? "Sales" : "Top-ups"]}
              />
              <Bar dataKey="sales" fill="#aaff00" radius={[4, 4, 0, 0]} maxBarSize={22} />
              <Bar dataKey="topups" fill="#63a0ff" radius={[4, 4, 0, 0]} maxBarSize={22} />
            </BarChart>
          </ResponsiveContainer>
        )}
      </div>
    </Card>
  );
}

// ── Order mix ────────────────────────────────────────────────────────

function OrderMix({ data }: { data: Overview }) {
  const rows = [
    { label: "Delivered", value: data.ordersDelivered, color: "bg-positive" },
    { label: "Open", value: data.ordersOpen, color: "bg-info" },
    { label: "Needs review", value: data.ordersReviewRequired, color: "bg-warning" },
    { label: "Refunded or failed", value: data.ordersRefunded, color: "bg-ink-3" },
  ];
  const total = Math.max(1, rows.reduce((s, r) => s + r.value, 0));
  return (
    <Card>
      <CardHeader title="Order health" description={`${num(data.ordersTotal)} orders all time`} />
      <div className="space-y-5 p-5">
        <div className="flex h-2 overflow-hidden rounded-full bg-raised">
          {rows.map((r) =>
            r.value > 0 ? (
              <div key={r.label} className={r.color} style={{ width: `${(r.value / total) * 100}%` }} />
            ) : null,
          )}
        </div>
        <dl className="space-y-3">
          {rows.map((r) => (
            <div key={r.label} className="flex items-center justify-between text-sm">
              <dt className="flex items-center gap-2.5 text-ink-2">
                <span className={cn("size-2 rounded-full", r.color)} />
                {r.label}
              </dt>
              <dd className="tabular font-medium text-ink">
                {num(r.value)}
                <span className="ml-2 inline-block w-10 text-right text-xs font-normal text-ink-3">
                  {Math.round((r.value / total) * 100)}%
                </span>
              </dd>
            </div>
          ))}
        </dl>
        <div className="grid grid-cols-2 gap-3 border-t border-line pt-4 text-sm">
          <div>
            <p className="text-[13px] text-ink-2">Refunds by operators, 24h</p>
            <p className="tabular mt-0.5 font-medium text-ink">{num(data.operatorRefundsLast24h)}</p>
          </div>
          <div>
            <p className="text-[13px] text-ink-2">Oldest open</p>
            <p className="tabular mt-0.5 font-medium text-ink">
              {data.oldestOpenAgeSeconds === null ? "None" : duration(data.oldestOpenAgeSeconds)}
            </p>
          </div>
        </div>
      </div>
    </Card>
  );
}

// ── Secondary metrics ────────────────────────────────────────────────

function Metrics({ data }: { data: Overview }) {
  const items = [
    { label: "Top-ups pending", value: num(data.topupsPending) },
    {
      label: "Supplier cost, their units",
      value: Number(data.supplierCost).toLocaleString("en-US", { maximumFractionDigits: 2 }),
    },
    { label: "Catalogue", value: `${num(data.catalogueProducts)} products · ${num(data.catalogueInStock)} in stock` },
    { label: "Catalogue synced", value: data.catalogueSyncedAt ? ago(data.catalogueSyncedAt) : "Never" },
  ];
  return (
    <div className="grid grid-cols-2 gap-px overflow-hidden rounded-2xl border border-line bg-line lg:grid-cols-4">
      {items.map((item) => (
        <div key={item.label} className="bg-surface p-5">
          <p className="text-[13px] text-ink-2">{item.label}</p>
          <p className="tabular mt-1 text-base font-semibold text-ink">{item.value}</p>
        </div>
      ))}
    </div>
  );
}

// ── Recent activity ──────────────────────────────────────────────────

function Recent() {
  const { data, isLoading } = useActivity(200);
  const rows = (data ?? []).slice(0, 8);
  return (
    <Card>
      <CardHeader
        title="Recent activity"
        description="Newest orders and top-ups"
        action={
          <Link href="/activity" className="text-[13px] font-medium text-ink-2 hover:text-ink">
            View all
          </Link>
        }
      />
      {isLoading ? (
        <div className="space-y-3 p-5">
          {Array.from({ length: 5 }).map((_, i) => (
            <Skeleton key={i} className="h-10" />
          ))}
        </div>
      ) : rows.length === 0 ? (
        <p className="px-5 py-10 text-center text-sm text-ink-2">Nothing has happened yet.</p>
      ) : (
        <ul className="divide-y divide-line">
          {rows.map((row) => (
            <li key={`${row.kind}-${row.id}`}>
              <Link
                href={row.kind === "order" ? `/orders/${row.id}` : "/activity"}
                className="flex items-center gap-4 px-5 py-3.5 transition-colors hover:bg-raised/50"
              >
                <span
                  className={cn(
                    "flex size-9 shrink-0 items-center justify-center rounded-lg",
                    row.kind === "order" ? "bg-raised text-ink" : "bg-info/10 text-info",
                  )}
                >
                  {row.kind === "order" ? <Receipt className="size-4" /> : <Landmark className="size-4" />}
                </span>
                <div className="min-w-0 flex-1">
                  <p className="truncate text-sm font-medium text-ink">
                    {row.kind === "order" ? row.what : `Top-up via ${humanise(row.what)}`}
                  </p>
                  <p className="truncate text-[13px] text-ink-3">
                    {row.who ?? "Unknown user"} · {ago(row.at)}
                  </p>
                </div>
                <div className="flex shrink-0 flex-col items-end gap-1">
                  <span className="tabular text-sm font-medium text-ink">{ngn(row.amountNgn)}</span>
                  <StatusBadge status={row.status} />
                </div>
              </Link>
            </li>
          ))}
        </ul>
      )}
    </Card>
  );
}

// ── Page ─────────────────────────────────────────────────────────────

export default function OverviewPage() {
  const { data, isLoading, error, refetch } = useOverview();

  return (
    <>
      <PageHeader
        title="Overview"
        description="Live figures, refreshed every minute"
        action={
          data ? (
            <Badge tone={data.fivesimEnabled || data.smspoolEnabled ? "positive" : "warning"} dot>
              {data.fivesimEnabled || data.smspoolEnabled ? "Selling" : "Check suppliers"}
            </Badge>
          ) : null
        }
      />

      {error ? (
        <Card>
          <ErrorState message={errorMessage(error)} onRetry={() => refetch()} />
        </Card>
      ) : isLoading || !data ? (
        <StatSkeleton />
      ) : (
        <>
          <Attention data={data} />
          <StatCards data={data} />
          <div className="grid gap-4 xl:grid-cols-3">
            <VolumeChart />
            <OrderMix data={data} />
          </div>
          <Metrics data={data} />
          <Recent />
        </>
      )}
    </>
  );
}

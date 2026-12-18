"use client";

import { Activity, ChevronRight, Search } from "lucide-react";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import { Suspense, useMemo, useState } from "react";
import { Card, EmptyState, ErrorState, Input, PageHeader, Skeleton, StatusBadge } from "@/components/ui";
import { errorMessage } from "@/components/toast";
import { cn, dateTime, humanise, ngn, num, shortId } from "@/lib/format";
import { useActivity } from "@/lib/queries";
import type { ActivityRow } from "@/lib/types";

const FILTERS = [
  { id: "all", label: "All", match: () => true },
  { id: "orders", label: "Orders", match: (r: ActivityRow) => r.kind === "order" },
  { id: "topups", label: "Top-ups", match: (r: ActivityRow) => r.kind === "topup" },
  {
    id: "open",
    label: "Open",
    match: (r: ActivityRow) => r.kind === "order" && (r.status === "reserved" || r.status === "awaiting_code"),
  },
  { id: "review_required", label: "Needs review", match: (r: ActivityRow) => r.status === "review_required" },
  {
    id: "problems",
    label: "Failed",
    match: (r: ActivityRow) => r.status === "failed" || r.status === "abandoned",
  },
] as const;

type FilterId = (typeof FILTERS)[number]["id"];

function ActivityView() {
  const params = useSearchParams();
  const router = useRouter();
  const initial = (FILTERS.find((f) => f.id === params.get("status"))?.id ?? "all") as FilterId;
  const [filter, setFilter] = useState<FilterId>(initial);
  const [query, setQuery] = useState("");
  const { data, isLoading, error, refetch } = useActivity(200);

  const counts = useMemo(() => {
    const out = {} as Record<FilterId, number>;
    for (const f of FILTERS) out[f.id] = (data ?? []).filter(f.match).length;
    return out;
  }, [data]);

  const rows = useMemo(() => {
    const match = FILTERS.find((f) => f.id === filter)!.match;
    const q = query.trim().toLowerCase();
    return (data ?? []).filter(
      (r) =>
        match(r) &&
        (!q || (r.who ?? "").toLowerCase().includes(q) || r.what.toLowerCase().includes(q) || r.id.startsWith(q)),
    );
  }, [data, filter, query]);

  function choose(id: FilterId) {
    setFilter(id);
    router.replace(id === "all" ? "/activity" : `/activity?status=${id}`, { scroll: false });
  }

  return (
    <>
      <PageHeader title="Live activity" description="The latest 200 orders and top-ups, newest first. Refreshes every minute." />

      <div className="flex flex-col gap-3 lg:flex-row lg:items-center lg:justify-between">
        <div className="-mx-4 flex gap-1.5 overflow-x-auto px-4 pb-1 lg:mx-0 lg:px-0 lg:pb-0">
          {FILTERS.map((f) => (
            <button
              key={f.id}
              onClick={() => choose(f.id)}
              className={cn(
                "flex h-8 shrink-0 items-center gap-1.5 rounded-lg border px-3 text-[13px] font-medium transition-colors",
                filter === f.id
                  ? "border-line-strong bg-raised text-ink"
                  : "border-transparent text-ink-2 hover:bg-surface hover:text-ink",
              )}
            >
              {f.label}
              {data ? <span className="tabular text-xs text-ink-3">{num(counts[f.id])}</span> : null}
            </button>
          ))}
        </div>
        <div className="relative lg:w-72">
          <Search className="pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 text-ink-3" />
          <Input
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder="Filter by email, product or ID"
            className="pl-9"
          />
        </div>
      </div>

      <Card className="overflow-hidden">
        {error ? (
          <ErrorState message={errorMessage(error)} onRetry={() => refetch()} />
        ) : isLoading ? (
          <div className="space-y-3 p-5">
            {Array.from({ length: 8 }).map((_, i) => (
              <Skeleton key={i} className="h-11" />
            ))}
          </div>
        ) : rows.length === 0 ? (
          <EmptyState icon={Activity} title="Nothing here" description="No events match this filter." />
        ) : (
          <>
            {/* Desktop table */}
            <table className="hidden w-full text-sm md:table">
              <thead>
                <tr className="border-b border-line text-left text-xs font-medium uppercase tracking-wider text-ink-3">
                  <th className="px-5 py-3 font-medium">Event</th>
                  <th className="px-5 py-3 font-medium">Customer</th>
                  <th className="px-5 py-3 font-medium">Status</th>
                  <th className="px-5 py-3 text-right font-medium">Amount</th>
                  <th className="px-5 py-3 text-right font-medium">When</th>
                  <th className="w-10" />
                </tr>
              </thead>
              <tbody className="divide-y divide-line">
                {rows.map((row) => {
                  const href = row.kind === "order" ? `/orders/${row.id}` : undefined;
                  return (
                    <tr
                      key={`${row.kind}-${row.id}`}
                      onClick={href ? () => router.push(href) : undefined}
                      className={cn("transition-colors", href && "cursor-pointer hover:bg-raised/50")}
                    >
                      <td className="px-5 py-3.5">
                        <p className="font-medium text-ink">
                          {row.kind === "order" ? row.what : `Top-up · ${humanise(row.what)}`}
                        </p>
                        <p className="font-mono text-xs text-ink-3">{shortId(row.id)}</p>
                      </td>
                      <td className="max-w-56 truncate px-5 py-3.5 text-ink-2">{row.who ?? "—"}</td>
                      <td className="px-5 py-3.5">
                        <StatusBadge status={row.status} />
                      </td>
                      <td className="tabular px-5 py-3.5 text-right font-medium text-ink">{ngn(row.amountNgn)}</td>
                      <td className="tabular whitespace-nowrap px-5 py-3.5 text-right text-ink-2">{dateTime(row.at)}</td>
                      <td className="pr-4 text-ink-3">{href ? <ChevronRight className="size-4" /> : null}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>

            {/* Mobile list */}
            <ul className="divide-y divide-line md:hidden">
              {rows.map((row) => {
                const inner = (
                  <div className="flex items-start justify-between gap-3 px-4 py-3.5">
                    <div className="min-w-0">
                      <p className="truncate text-sm font-medium text-ink">
                        {row.kind === "order" ? row.what : `Top-up · ${humanise(row.what)}`}
                      </p>
                      <p className="truncate text-[13px] text-ink-3">{row.who ?? "—"}</p>
                      <p className="mt-0.5 text-xs text-ink-3">{dateTime(row.at)}</p>
                    </div>
                    <div className="flex shrink-0 flex-col items-end gap-1.5">
                      <span className="tabular text-sm font-medium text-ink">{ngn(row.amountNgn)}</span>
                      <StatusBadge status={row.status} />
                    </div>
                  </div>
                );
                return (
                  <li key={`${row.kind}-${row.id}`}>
                    {row.kind === "order" ? <Link href={`/orders/${row.id}`}>{inner}</Link> : inner}
                  </li>
                );
              })}
            </ul>
          </>
        )}
      </Card>
    </>
  );
}

export default function ActivityPage() {
  return (
    <Suspense>
      <ActivityView />
    </Suspense>
  );
}

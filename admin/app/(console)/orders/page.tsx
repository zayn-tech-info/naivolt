"use client";

import { useQuery } from "@tanstack/react-query";
import { ChevronRight, Receipt, Search } from "lucide-react";
import Link from "next/link";
import { useRouter, useSearchParams } from "next/navigation";
import { Suspense, useState } from "react";
import { Button, Card, EmptyState, ErrorState, Input, PageHeader, Skeleton, StatusBadge } from "@/components/ui";
import { errorMessage } from "@/components/toast";
import { request } from "@/lib/api";
import { dateTime, ngn, shortId, supplierName } from "@/lib/format";
import { useActivity } from "@/lib/queries";
import { useSession } from "@/lib/session";
import type { OrderSummary } from "@/lib/types";

const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;

function NeedsReview() {
  const { data } = useActivity(200);
  const rows = (data ?? []).filter((r) => r.kind === "order" && r.status === "review_required");
  if (rows.length === 0) return null;
  return (
    <Card className="border-warning/25">
      <div className="flex items-center justify-between border-b border-line px-5 py-4">
        <div>
          <h2 className="text-[15px] font-semibold text-ink">Needs review</h2>
          <p className="mt-0.5 text-[13px] text-ink-2">Recent orders where the supplier outcome is unknown.</p>
        </div>
      </div>
      <ul className="divide-y divide-line">
        {rows.map((r) => (
          <li key={r.id}>
            <Link href={`/orders/${r.id}`} className="flex items-center gap-4 px-5 py-3 hover:bg-raised/50">
              <div className="min-w-0 flex-1">
                <p className="truncate text-sm font-medium text-ink">{r.what}</p>
                <p className="truncate text-[13px] text-ink-3">
                  {r.who ?? "—"} · {dateTime(r.at)}
                </p>
              </div>
              <span className="tabular text-sm font-medium text-ink">{ngn(r.amountNgn)}</span>
              <ChevronRight className="size-4 text-ink-3" />
            </Link>
          </li>
        ))}
      </ul>
    </Card>
  );
}

function OrdersView() {
  const router = useRouter();
  const params = useSearchParams();
  const { status } = useSession();
  const q = params.get("q") ?? "";
  const [draft, setDraft] = useState(q);
  const [shownQ, setShownQ] = useState(q);
  if (q !== shownQ) {
    setShownQ(q);
    setDraft(q);
  }

  const isRef = UUID.test(q.trim());
  const { data, isFetching, error, refetch } = useQuery({
    queryKey: ["orders", q],
    queryFn: () =>
      request<OrderSummary[]>(
        `/admin/orders?${new URLSearchParams(isRef ? { reference: q.trim() } : { email: q.trim() })}`,
      ),
    enabled: status === "ready" && q.trim().length > 0,
  });

  function submit(e: React.FormEvent) {
    e.preventDefault();
    const value = draft.trim();
    router.replace(value ? `/orders?q=${encodeURIComponent(value)}` : "/orders");
  }

  return (
    <>
      <PageHeader title="Orders" description="Find an order by its reference, or every order for a customer." />

      <Card className="p-4 sm:p-5">
        <form onSubmit={submit} className="flex flex-col gap-3 sm:flex-row">
          <div className="relative flex-1">
            <Search className="pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 text-ink-3" />
            <Input
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              placeholder="Order reference or customer email"
              className="pl-9"
              autoFocus
            />
          </div>
          <Button type="submit" variant="primary" loading={isFetching}>
            Search
          </Button>
        </form>
        <p className="mt-3 text-xs text-ink-3">Emails must match exactly. Results show the 50 newest orders.</p>
      </Card>

      {q ? (
        <Card className="overflow-hidden">
          {error ? (
            <ErrorState message={errorMessage(error)} onRetry={() => refetch()} />
          ) : !data ? (
            <div className="space-y-3 p-5">
              {Array.from({ length: 4 }).map((_, i) => (
                <Skeleton key={i} className="h-11" />
              ))}
            </div>
          ) : data.length === 0 ? (
            <EmptyState
              icon={Receipt}
              title="No orders found"
              description={isRef ? "No order has that reference." : `No orders for ${q}. Check the spelling of the email.`}
            />
          ) : (
            <>
              <div className="border-b border-line px-5 py-3 text-[13px] text-ink-2">
                {data.length} {data.length === 1 ? "order" : "orders"}
              </div>
              <ul className="divide-y divide-line">
                {data.map((o) => (
                  <li key={o.id}>
                    <Link href={`/orders/${o.id}`} className="flex items-center gap-4 px-5 py-3.5 hover:bg-raised/50">
                      <div className="min-w-0 flex-1">
                        <div className="flex items-center gap-2">
                          <span className="font-mono text-sm text-ink">{shortId(o.id)}</span>
                          <StatusBadge status={o.status} />
                        </div>
                        <p className="mt-1 truncate text-[13px] text-ink-3">
                          {o.email} · {supplierName(o.provider)} · {dateTime(o.createdAt)}
                        </p>
                      </div>
                      <span className="tabular text-sm font-medium text-ink">{ngn(o.priceNgn)}</span>
                      <ChevronRight className="size-4 text-ink-3" />
                    </Link>
                  </li>
                ))}
              </ul>
            </>
          )}
        </Card>
      ) : (
        <NeedsReview />
      )}
    </>
  );
}

export default function OrdersPage() {
  return (
    <Suspense>
      <OrdersView />
    </Suspense>
  );
}

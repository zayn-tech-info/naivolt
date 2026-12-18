"use client";

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { ArrowLeft, Copy, RotateCw, Undo2 } from "lucide-react";
import Link from "next/link";
import { useParams } from "next/navigation";
import { useState } from "react";
import { Button, Card, CardHeader, Dialog, ErrorState, Input, Label, Skeleton, StatusBadge } from "@/components/ui";
import { errorMessage, useToast } from "@/components/toast";
import { ApiError, request } from "@/lib/api";
import { dateLong, humanise, ngn, supplierName } from "@/lib/format";
import { useSession } from "@/lib/session";
import type { OrderDetail } from "@/lib/types";

const REFUNDABLE = new Set(["reserved", "awaiting_code", "review_required"]);
const RECHECKABLE = new Set(["reserved", "awaiting_code", "review_required"]);

function Row({ label, children, mono }: { label: string; children: React.ReactNode; mono?: boolean }) {
  return (
    <div className="flex flex-col gap-1 py-3 sm:flex-row sm:items-center sm:justify-between sm:gap-6">
      <dt className="text-[13px] text-ink-2">{label}</dt>
      <dd className={mono ? "break-all font-mono text-[13px] text-ink sm:text-right" : "text-sm text-ink sm:text-right"}>
        {children ?? <span className="text-ink-3">—</span>}
      </dd>
    </div>
  );
}

function Copyable({ value }: { value: string }) {
  const toast = useToast();
  return (
    <button
      onClick={() => navigator.clipboard.writeText(value).then(() => toast.success("Copied"))}
      className="inline-flex items-center gap-1.5 text-left hover:text-accent"
    >
      {value}
      <Copy className="size-3.5 shrink-0 text-ink-3" />
    </button>
  );
}

function RefundDialog({ order, open, onClose }: { order: OrderDetail; open: boolean; onClose: () => void }) {
  const { withOperator } = useSession();
  const queryClient = useQueryClient();
  const toast = useToast();
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  // One key per refund the operator means to make, reused if they retry.
  const [key] = useState(() => crypto.randomUUID());

  async function confirm() {
    setBusy(true);
    try {
      const next = await withOperator((session) =>
        request<OrderDetail>(`/admin/orders/${order.id}/refund`, {
          method: "POST",
          operator: session,
          idempotencyKey: key,
          body: reason.trim() ? { reason: reason.trim() } : {},
        }),
      );
      queryClient.setQueryData(["order", order.id], next);
      queryClient.invalidateQueries({ queryKey: ["overview"] });
      queryClient.invalidateQueries({ queryKey: ["activity"] });
      toast.success(`Refunded ${ngn(order.priceNgn)} to ${order.email}`);
      onClose();
    } catch (err) {
      if (err instanceof ApiError && err.code === "REFUND_CAP") {
        toast.error(new Error("This order is over the refund cap. It needs to be handled by an engineer."));
      } else toast.error(err);
    } finally {
      setBusy(false);
    }
  }

  return (
    <Dialog
      open={open}
      onClose={onClose}
      title="Refund this order?"
      description="The reserved amount goes back to the customer's wallet and the order is cancelled. This can't be undone."
    >
      <div className="space-y-4">
        <div className="flex items-center justify-between rounded-xl bg-raised p-4">
          <div className="min-w-0">
            <p className="truncate text-sm text-ink">{order.email}</p>
            <p className="text-[13px] text-ink-3">{supplierName(order.provider)}</p>
          </div>
          <p className="tabular text-lg font-semibold text-ink">{ngn(order.priceNgn, true)}</p>
        </div>
        <div>
          <Label htmlFor="reason">Reason for the audit log (optional)</Label>
          <Input
            id="reason"
            maxLength={200}
            value={reason}
            onChange={(e) => setReason(e.target.value)}
            placeholder="e.g. Code never arrived, customer contacted support"
          />
        </div>
        <div className="flex gap-2 pt-1">
          <Button variant="ghost" className="flex-1" onClick={onClose}>
            Cancel
          </Button>
          <Button variant="danger" className="flex-1" loading={busy} onClick={confirm}>
            Refund {ngn(order.priceNgn)}
          </Button>
        </div>
      </div>
    </Dialog>
  );
}

export default function OrderPage() {
  const { id } = useParams<{ id: string }>();
  const { status, withOperator } = useSession();
  const queryClient = useQueryClient();
  const toast = useToast();
  const [refunding, setRefunding] = useState(false);
  const [rechecking, setRechecking] = useState(false);

  const { data: order, error, refetch, isLoading } = useQuery({
    queryKey: ["order", id],
    queryFn: () => request<OrderDetail>(`/admin/orders/${id}`),
    enabled: status === "ready",
  });

  async function recheck() {
    if (!order) return;
    setRechecking(true);
    try {
      const next = await withOperator((session) =>
        request<OrderDetail>(`/admin/orders/${order.id}/recheck`, { method: "POST", operator: session }),
      );
      queryClient.setQueryData(["order", order.id], next);
      queryClient.invalidateQueries({ queryKey: ["overview"] });
      queryClient.invalidateQueries({ queryKey: ["activity"] });
      toast.success(
        next.status === order.status
          ? "Checked with the supplier. Nothing changed yet."
          : `Order is now ${humanise(next.status).toLowerCase()}`,
      );
    } catch (err) {
      toast.error(err);
    } finally {
      setRechecking(false);
    }
  }

  return (
    <>
      <Link href="/orders" className="inline-flex items-center gap-2 text-[13px] text-ink-2 hover:text-ink">
        <ArrowLeft className="size-4" />
        Orders
      </Link>

      {error ? (
        <Card>
          <ErrorState
            message={error instanceof ApiError && error.status === 404 ? "No order has this reference." : errorMessage(error)}
            onRetry={() => refetch()}
          />
        </Card>
      ) : isLoading || !order ? (
        <Card className="space-y-4 p-6">
          <Skeleton className="h-7 w-48" />
          <Skeleton className="h-4 w-72" />
          <Skeleton className="h-40" />
        </Card>
      ) : (
        <>
          <div className="flex flex-col gap-4 sm:flex-row sm:items-end sm:justify-between">
            <div className="min-w-0">
              <div className="flex flex-wrap items-center gap-3">
                <h1 className="tabular text-3xl font-semibold tracking-tight text-ink">{ngn(order.priceNgn, true)}</h1>
                <StatusBadge status={order.status} />
              </div>
              <p className="mt-1.5 truncate text-sm text-ink-2">
                {order.email} · {supplierName(order.provider)}
              </p>
            </div>
            <div className="flex gap-2">
              {RECHECKABLE.has(order.status) ? (
                <Button onClick={recheck} loading={rechecking} disabled={order.status === "review_required" && !order.providerOrderId}>
                  <RotateCw className="size-4" />
                  Recheck supplier
                </Button>
              ) : null}
              {REFUNDABLE.has(order.status) && !order.refundedJournalId ? (
                <Button variant="danger" onClick={() => setRefunding(true)}>
                  <Undo2 className="size-4" />
                  Refund
                </Button>
              ) : null}
            </div>
          </div>

          {order.status === "review_required" ? (
            <div className="rounded-2xl border border-warning/25 bg-warning/[0.06] p-4 text-sm">
              <p className="font-medium text-ink">Needs a decision</p>
              <p className="mt-1 text-ink-2">
                {order.reviewReason ? `${humanise(order.reviewReason)}. ` : ""}
                {order.providerOrderId
                  ? "Recheck asks the supplier what happened. Refund if the customer never got a number."
                  : "There is no supplier order to recheck. Refund if the customer was charged for nothing."}
              </p>
            </div>
          ) : null}

          <div className="grid gap-4 lg:grid-cols-2">
            <Card>
              <CardHeader title="Order" />
              <dl className="divide-y divide-line px-5">
                <Row label="Reference" mono>
                  <Copyable value={order.id} />
                </Row>
                <Row label="Customer">{order.email}</Row>
                <Row label="Phone number" mono>
                  {order.phoneNumber}
                </Row>
                <Row label="Created">{dateLong(order.createdAt)}</Row>
                <Row label="Last updated">{dateLong(order.updatedAt)}</Row>
                <Row label="Expires">{order.expiresAt ? dateLong(order.expiresAt) : null}</Row>
              </dl>
            </Card>

            <Card>
              <CardHeader title="Supplier" />
              <dl className="divide-y divide-line px-5">
                <Row label="Supplier">{supplierName(order.provider)}</Row>
                <Row label="Supplier order" mono>
                  {order.providerOrderId ? <Copyable value={order.providerOrderId} /> : null}
                </Row>
                <Row label="Last sync error">
                  {order.reconcileLastErrorCategory ? humanise(order.reconcileLastErrorCategory) : "None"}
                </Row>
                <Row label="Review reason">{order.reviewReason ? humanise(order.reviewReason) : null}</Row>
              </dl>
            </Card>

            <Card className="lg:col-span-2">
              <CardHeader title="Ledger" description="Journal entries that moved this order's money." />
              <dl className="divide-y divide-line px-5">
                <Row label="Reserved" mono>
                  {order.reservedJournalId}
                </Row>
                <Row label="Settled" mono>
                  {order.settledJournalId}
                </Row>
                <Row label="Refunded" mono>
                  {order.refundedJournalId}
                </Row>
              </dl>
            </Card>
          </div>

          {refunding ? <RefundDialog order={order} open onClose={() => setRefunding(false)} /> : null}
        </>
      )}
    </>
  );
}

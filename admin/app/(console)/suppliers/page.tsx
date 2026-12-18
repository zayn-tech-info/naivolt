"use client";

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { AlertTriangle, Server } from "lucide-react";
import { useMemo, useState } from "react";
import { Badge, Button, Card, CardHeader, ErrorState, PageHeader, Skeleton, Switch } from "@/components/ui";
import { errorMessage, useToast } from "@/components/toast";
import { request } from "@/lib/api";
import { ago, cn, humanise, SUPPLIERS, supplierName } from "@/lib/format";
import { useOverview } from "@/lib/queries";
import { useSession } from "@/lib/session";
import type { SellSettings } from "@/lib/types";

export default function SuppliersPage() {
  const { status, withOperator } = useSession();
  const queryClient = useQueryClient();
  const toast = useToast();
  const { data: overview } = useOverview();
  const { data, error, refetch, isLoading } = useQuery({
    queryKey: ["sell-settings"],
    queryFn: () => request<SellSettings>("/admin/sell-settings"),
    enabled: status === "ready",
  });

  // Only the switches the operator has flipped; everything else shows what is stored.
  const [edits, setEdits] = useState<Record<string, boolean>>({});
  const [saving, setSaving] = useState(false);
  const draft = useMemo(
    () => Object.fromEntries(SUPPLIERS.map((id) => [id, edits[id] ?? data?.providers[id] ?? false])),
    [data, edits],
  );

  const changed = useMemo(
    () => (data ? SUPPLIERS.filter((id) => (data.providers[id] ?? false) !== draft[id]) : []),
    [data, draft],
  );
  const onCount = SUPPLIERS.filter((id) => draft[id]).length;

  async function save() {
    setSaving(true);
    try {
      const next = await withOperator((session) =>
        request<SellSettings>("/admin/sell-settings", {
          method: "PUT",
          operator: session,
          body: {
            fivesimEnabled: draft.fivesim,
            smspoolEnabled: draft.smspool,
            providers: Object.fromEntries(changed.map((id) => [id, draft[id]])),
          },
        }),
      );
      queryClient.setQueryData(["sell-settings"], next);
      setEdits({});
      queryClient.invalidateQueries({ queryKey: ["overview"] });
      toast.success("Supplier settings saved. The shop uses them from the next request.");
    } catch (err) {
      toast.error(err);
    } finally {
      setSaving(false);
    }
  }

  return (
    <>
      <PageHeader
        title="Suppliers"
        description="Choose which suppliers the shop buys numbers from. Turning one off hides its stock straight away."
      />

      {overview?.lastProviderErrorCategory ? (
        <div className="flex items-start gap-3 rounded-2xl border border-warning/25 bg-warning/[0.06] p-4 text-sm">
          <AlertTriangle className="mt-0.5 size-4 shrink-0 text-warning" />
          <div>
            <p className="font-medium text-ink">A supplier returned an error recently</p>
            <p className="mt-0.5 text-ink-2">Last category: {humanise(overview.lastProviderErrorCategory)}</p>
          </div>
        </div>
      ) : null}

      <Card>
        <CardHeader
          title="Sources"
          description={
            overview?.catalogueSyncedAt
              ? `At least one supplier must stay on · catalogue synced ${ago(overview.catalogueSyncedAt)}`
              : "At least one supplier must stay on."
          }
          action={data ? <Badge tone={onCount > 0 ? "positive" : "warning"}>{onCount} on</Badge> : null}
        />
        {error ? (
          <ErrorState message={errorMessage(error)} onRetry={() => refetch()} />
        ) : isLoading || !data ? (
          <div className="space-y-4 p-5">
            {SUPPLIERS.map((id) => (
              <Skeleton key={id} className="h-12" />
            ))}
          </div>
        ) : (
          <ul className="divide-y divide-line">
            {SUPPLIERS.map((id) => {
              const on = draft[id] ?? false;
              const pending = changed.includes(id);
              return (
                <li key={id} className="flex items-center gap-4 px-5 py-4">
                  <div
                    className={cn(
                      "flex size-10 shrink-0 items-center justify-center rounded-xl",
                      on ? "bg-positive/10 text-positive" : "bg-raised text-ink-3",
                    )}
                  >
                    <Server className="size-[18px]" />
                  </div>
                  <div className="min-w-0 flex-1">
                    <div className="flex items-center gap-2">
                      <p className="text-sm font-medium text-ink">{supplierName(id)}</p>
                      {pending ? <Badge tone="info">Unsaved</Badge> : null}
                    </div>
                    <p className="mt-0.5 text-[13px] text-ink-2">
                      {on ? "The shop lists and buys its numbers." : "Hidden from the shop."}
                    </p>
                  </div>
                                    <Switch
                    checked={on}
                    label={`Sell from ${supplierName(id)}`}
                    onChange={(next) => setEdits((e) => ({ ...e, [id]: next }))}
                  />
                </li>
              );
            })}
          </ul>
        )}
        {data ? (
          <div className="flex flex-col-reverse gap-3 border-t border-line px-5 py-4 sm:flex-row sm:items-center sm:justify-between">
            <p className="text-[13px] text-ink-2">
              {onCount === 0
                ? "Turn at least one supplier on before saving."
                : changed.length > 0
                  ? `${changed.length} unsaved ${changed.length === 1 ? "change" : "changes"}. Saving asks for your authenticator.`
                  : "Every change is recorded in the audit log."}
            </p>
            <div className="flex gap-2">
              <Button
                variant="ghost"
                disabled={changed.length === 0 || saving}
                onClick={() => setEdits({})}
              >
                Discard
              </Button>
              <Button variant="primary" onClick={save} loading={saving} disabled={changed.length === 0 || onCount === 0}>
                Save changes
              </Button>
            </div>
          </div>
        ) : null}
      </Card>
    </>
  );
}

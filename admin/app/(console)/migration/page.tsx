"use client";

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { AlertTriangle, ArrowRightLeft, CheckCircle2, Search } from "lucide-react";
import { useState } from "react";
import { Badge, Button, Card, CardHeader, EmptyState, ErrorState, Input, PageHeader, Skeleton, type Tone } from "@/components/ui";
import { errorMessage, useToast } from "@/components/toast";
import { request } from "@/lib/api";
import { ago, cn, dateTime, humanise, ngn, num } from "@/lib/format";
import { UnlockCancelled, useSession } from "@/lib/session";
import type { LegacyAlert, LegacyOverview, LegacyState, LegacyUser, LegacyUsersPage } from "@/lib/types";

const STATES: { value: LegacyState | ""; label: string }[] = [
  { value: "", label: "All" },
  { value: "synced", label: "Not moved" },
  { value: "deferred", label: "Waiting" },
  { value: "locked", label: "In progress" },
  { value: "migrated", label: "Moved" },
];

const STATE_TONE: Record<LegacyState, Tone> = {
  synced: "neutral",
  deferred: "warning",
  locked: "info",
  migrated: "positive",
};

const STATE_LABEL: Record<LegacyState, string> = {
  synced: "Not moved",
  deferred: "Waiting",
  locked: "In progress",
  migrated: "Moved",
};

export default function MigrationPage() {
  const [state, setState] = useState<LegacyState | "">("");
  const [search, setSearch] = useState("");

  const overview = useQuery({
    queryKey: ["legacy", "overview"],
    queryFn: () => request<LegacyOverview>("/admin/legacy/overview"),
    refetchInterval: 30_000,
  });

  return (
    <>
      <PageHeader
        title="Migration"
        description="Users moving from the old Naivolt website. Each balance moves once, the first time the person signs into the new app."
      />
      {overview.error ? (
        <ErrorState message={errorMessage(overview.error)} onRetry={() => overview.refetch()} />
      ) : !overview.data ? (
        <Skeleton className="h-40" />
      ) : (
        <Summary data={overview.data} />
      )}

      <Alerts />

      <Card className="mt-6">
        <CardHeader title="People" description="Newest change first." />
        <div className="flex flex-wrap items-center gap-2 border-b border-line px-5 py-3">
          {STATES.map((s) => (
            <Button key={s.value} size="sm" variant={state === s.value ? "primary" : "ghost"} onClick={() => setState(s.value)}>
              {s.label}
            </Button>
          ))}
          <div className="relative ml-auto w-full sm:w-64">
            <Search className="pointer-events-none absolute left-3 top-1/2 size-4 -translate-y-1/2 text-ink-3" />
            <Input className="pl-9" placeholder="Email or name" value={search} onChange={(e) => setSearch(e.target.value)} />
          </div>
        </div>
        <People state={state} search={search.trim()} />
      </Card>
    </>
  );
}

function Summary({ data }: { data: LegacyOverview }) {
  const total = data.counts.synced + data.counts.deferred + data.counts.locked + data.counts.migrated;
  const moved = total ? Math.round((data.counts.migrated / total) * 100) : 0;
  const lagging = data.syncLagSeconds !== null && data.syncLagSeconds > 120;
  const balanced = data.snapshotTotal === data.creditedTotal || Number(data.creditedTotal) >= Number(data.snapshotTotal);

  return (
    <Card className="p-5">
      <div className="flex flex-wrap items-center gap-2">
        {!data.configured ? (
          <Badge tone="neutral">Sync not configured</Badge>
        ) : data.movesEnabled ? (
          <Badge tone="positive" dot>
            Moves on
          </Badge>
        ) : (
          <Badge tone="warning" dot>
            Sync only, moves off
          </Badge>
        )}
        {data.openAlertsCritical > 0 ? (
          <Badge tone="negative" dot>
            {num(data.openAlertsCritical)} critical alert{data.openAlertsCritical === 1 ? "" : "s"}
          </Badge>
        ) : null}
        {lagging ? <Badge tone="warning">Sync behind by {Math.round((data.syncLagSeconds ?? 0) / 60)} min</Badge> : null}
      </div>

      <div className="mt-5 grid grid-cols-2 gap-4 sm:grid-cols-4">
        <Stat label="Moved" value={`${num(data.counts.migrated)} of ${num(total)}`} hint={`${moved}%`} />
        <Stat label="Waiting" value={num(data.counts.deferred)} hint="Something still in flight on the old site" />
        <Stat label="Naira moved" value={ngn(data.creditedTotal)} hint={balanced ? "Matches what was locked" : "Below what was locked"} warn={!balanced} />
        <Stat
          label="Last full check"
          value={data.lastFullReconcileAt ? ago(data.lastFullReconcileAt) : "Not yet"}
          hint={data.syncLagSeconds !== null ? `Synced ${data.syncLagSeconds}s ago` : undefined}
        />
      </div>

      <div className="mt-5 h-2 overflow-hidden rounded-full bg-raised" aria-hidden>
        <div className="h-full rounded-full bg-positive" style={{ width: `${moved}%` }} />
      </div>
    </Card>
  );
}

function Stat({ label, value, hint, warn }: { label: string; value: string; hint?: string; warn?: boolean }) {
  return (
    <div>
      <p className="text-[13px] text-ink-3">{label}</p>
      <p className="mt-1 text-xl font-semibold tabular-nums text-ink">{value}</p>
      {hint ? <p className={cn("mt-0.5 text-xs", warn ? "text-negative" : "text-ink-3")}>{hint}</p> : null}
    </div>
  );
}

function People({ state, search }: { state: LegacyState | ""; search: string }) {
  const { withOperator } = useSession();
  const toast = useToast();
  const queryClient = useQueryClient();
  const [retrying, setRetrying] = useState<string | null>(null);

  const params = new URLSearchParams();
  if (state) params.set("state", state);
  if (search) params.set("q", search);
  const query = useQuery({
    queryKey: ["legacy", "users", state, search],
    queryFn: () => request<LegacyUsersPage>(`/admin/legacy/users?${params}`),
  });

  async function retry(user: LegacyUser) {
    setRetrying(user.legacyUserId);
    try {
      const result = await withOperator((session) =>
        request<{ state: LegacyState }>(`/admin/legacy/users/${user.legacyUserId}/retry`, { method: "POST", operator: session }),
      );
      toast.success(`${user.email}: ${STATE_LABEL[result.state] ?? result.state}`);
      queryClient.invalidateQueries({ queryKey: ["legacy"] });
    } catch (err) {
      if (!(err instanceof UnlockCancelled)) toast.error(err);
    } finally {
      setRetrying(null);
    }
  }

  if (query.error) return <ErrorState message={errorMessage(query.error)} onRetry={() => query.refetch()} />;
  if (!query.data)
    return (
      <div className="space-y-3 p-5">
        {Array.from({ length: 4 }).map((_, i) => (
          <Skeleton key={i} className="h-12" />
        ))}
      </div>
    );
  if (query.data.items.length === 0)
    return <EmptyState icon={ArrowRightLeft} title="Nobody here" description="No one matches this filter yet." />;

  return (
    <ul className="divide-y divide-line">
      {query.data.items.map((u) => {
        const canRetry = u.state === "deferred" || (u.state === "locked" && !!u.lockedAt && query.dataUpdatedAt - Date.parse(u.lockedAt) > 10 * 60_000);
        return (
          <li key={u.legacyUserId} className="flex flex-wrap items-center gap-x-4 gap-y-2 px-5 py-4">
            <div className="min-w-0 flex-1">
              <div className="flex items-center gap-2">
                <p className="truncate text-sm font-medium text-ink">{u.fullName || u.email}</p>
                <Badge tone={STATE_TONE[u.state]}>{STATE_LABEL[u.state]}</Badge>
                {u.deletedInLegacy ? <Badge tone="neutral">Deleted on old site</Badge> : null}
              </div>
              <p className="truncate text-[13px] text-ink-3">
                {u.fullName ? `${u.email} · ` : ""}
                {u.state === "migrated" && u.migratedAt
                  ? `Moved ${dateTime(u.migratedAt)}`
                  : u.state === "deferred" && u.deferReason
                    ? u.deferReason
                    : `Updated ${ago(u.updatedAt)}`}
              </p>
            </div>
            <div className="text-right">
              <p className="text-sm font-semibold tabular-nums text-ink">
                {u.state === "migrated" || u.state === "locked" ? ngn(u.creditedTotal) : ngn(u.lastSeenBalance ?? "0")}
              </p>
              <p className="text-xs text-ink-3">{u.state === "migrated" ? "credited" : "on old site"}</p>
            </div>
            {canRetry ? (
              <Button
                size="sm"
                variant="ghost"
                loading={retrying === u.legacyUserId}
                onClick={() => retry(u)}
              >
                Retry
              </Button>
            ) : null}
          </li>
        );
      })}
      {query.data.nextCursor ? (
        <li className="px-5 py-3 text-center text-xs text-ink-3">Showing the 50 most recent. Narrow the filter to find someone.</li>
      ) : null}
    </ul>
  );
}

function Alerts() {
  const { withOperator } = useSession();
  const toast = useToast();
  const queryClient = useQueryClient();
  const [busy, setBusy] = useState<string | null>(null);
  const query = useQuery({
    queryKey: ["legacy", "alerts"],
    queryFn: () => request<LegacyAlert[]>("/admin/legacy/alerts?open=true"),
    refetchInterval: 60_000,
  });

  async function resolve(alert: LegacyAlert) {
    setBusy(alert.id);
    try {
      await withOperator((session) => request(`/admin/legacy/alerts/${alert.id}/resolve`, { method: "POST", operator: session }));
      queryClient.invalidateQueries({ queryKey: ["legacy"] });
      toast.success("Alert resolved");
    } catch (err) {
      if (!(err instanceof UnlockCancelled)) toast.error(err);
    } finally {
      setBusy(null);
    }
  }

  if (query.error || !query.data || query.data.length === 0) return null;

  return (
    <Card className="mt-6">
      <CardHeader title="Needs attention" description="Raised by the sync and the daily check. Resolve once handled." />
      <ul className="divide-y divide-line">
        {query.data.map((a) => (
          <li key={a.id} className="flex items-start gap-3 px-5 py-4">
            {a.severity === "critical" ? (
              <AlertTriangle className="mt-0.5 size-4 shrink-0 text-negative" />
            ) : (
              <CheckCircle2 className="mt-0.5 size-4 shrink-0 text-info" />
            )}
            <div className="min-w-0 flex-1">
              <p className="text-sm font-medium text-ink">{humanise(a.kind)}</p>
              <p className="break-words text-[13px] text-ink-3">
                {dateTime(a.createdAt)} · {Object.entries(a.detail)
                  .map(([k, v]) => `${humanise(k)}: ${String(v)}`)
                  .join(" · ")}
              </p>
            </div>
            <Button size="sm" variant="ghost" loading={busy === a.id} onClick={() => resolve(a)}>
              Resolve
            </Button>
          </li>
        ))}
      </ul>
    </Card>
  );
}

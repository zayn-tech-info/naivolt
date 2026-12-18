"use client";

import { useQuery, useQueryClient } from "@tanstack/react-query";
import { Lock, UserPlus, Users } from "lucide-react";
import { useState } from "react";
import { Badge, Button, Card, CardHeader, Dialog, EmptyState, ErrorState, Input, Label, PageHeader, Skeleton } from "@/components/ui";
import { errorMessage, useToast } from "@/components/toast";
import { request } from "@/lib/api";
import { dateTime } from "@/lib/format";
import { UnlockCancelled, useSession } from "@/lib/session";
import type { AdminMember } from "@/lib/types";

export default function TeamPage() {
  const { me, operator, withOperator, unlock } = useSession();
  const queryClient = useQueryClient();
  const toast = useToast();
  const [inviting, setInviting] = useState(false);
  const [email, setEmail] = useState("");
  const [busy, setBusy] = useState(false);
  const [revoking, setRevoking] = useState<AdminMember | null>(null);

  // Listing members is an operator action too, so the list only loads once unlocked.
  const { data, error, refetch, isLoading } = useQuery({
    queryKey: ["members", operator?.token],
    queryFn: () => withOperator((session) => request<AdminMember[]>("/admin/members", { operator: session })),
    enabled: !!operator,
  });

  async function invite(e: React.FormEvent) {
    e.preventDefault();
    setBusy(true);
    try {
      const member = await withOperator((session) =>
        request<AdminMember>("/admin/members", { method: "POST", operator: session, body: { email: email.trim() } }),
      );
      queryClient.invalidateQueries({ queryKey: ["members"] });
      toast.success(`${member.email} can now sign in with Google`);
      setEmail("");
      setInviting(false);
    } catch (err) {
      toast.error(err);
    } finally {
      setBusy(false);
    }
  }

  async function revoke(member: AdminMember) {
    setBusy(true);
    try {
      await withOperator((session) =>
        request(`/admin/members/${encodeURIComponent(member.email)}`, { method: "DELETE", operator: session }),
      );
      queryClient.invalidateQueries({ queryKey: ["members"] });
      toast.success(`${member.email} no longer has access`);
      setRevoking(null);
    } catch (err) {
      toast.error(err);
    } finally {
      setBusy(false);
    }
  }

  return (
    <>
      <PageHeader
        title="Team"
        description="People who can sign in to this dashboard. Each one also sets up their own authenticator."
        action={
          <Button variant="primary" onClick={() => setInviting(true)}>
            <UserPlus className="size-4" />
            Invite
          </Button>
        }
      />

      <Card>
        <CardHeader title="Admins" description="Owners set on the server aren't listed here and can't be removed from the dashboard." />
        {!operator ? (
          <EmptyState
            icon={Lock}
            title="Unlock to see the team"
            description="The member list is protected by your authenticator."
            action={
              <Button
                variant="primary"
                onClick={() =>
                  unlock().catch((err) => {
                    if (!(err instanceof UnlockCancelled)) toast.error(err);
                  })
                }
              >
                Unlock
              </Button>
            }
          />
        ) : error ? (
          <ErrorState message={errorMessage(error)} onRetry={() => refetch()} />
        ) : isLoading || !data ? (
          <div className="space-y-3 p-5">
            {Array.from({ length: 3 }).map((_, i) => (
              <Skeleton key={i} className="h-12" />
            ))}
          </div>
        ) : data.length === 0 ? (
          <EmptyState icon={Users} title="No invited admins yet" description="Invite a teammate by their Google email." />
        ) : (
          <ul className="divide-y divide-line">
            {data.map((m) => (
              <li key={m.email} className="flex items-center gap-4 px-5 py-4">
                <div className="flex size-9 shrink-0 items-center justify-center rounded-lg bg-raised text-sm font-semibold uppercase text-ink">
                  {m.email.charAt(0)}
                </div>
                <div className="min-w-0 flex-1">
                  <div className="flex items-center gap-2">
                    <p className="truncate text-sm font-medium text-ink">{m.email}</p>
                    {m.email === me?.email ? <Badge>You</Badge> : null}
                  </div>
                  <p className="truncate text-[13px] text-ink-3">
                    Invited by {m.invitedBy} · {dateTime(m.createdAt)}
                  </p>
                </div>
                <Button size="sm" variant="ghost" onClick={() => setRevoking(m)} className="hover:text-negative">
                  Remove
                </Button>
              </li>
            ))}
          </ul>
        )}
      </Card>

      <Dialog
        open={inviting}
        onClose={() => setInviting(false)}
        title="Invite an admin"
        description="They sign in with Google using this exact address, then set up an authenticator on first visit."
      >
        <form onSubmit={invite} className="space-y-4">
          <div>
            <Label htmlFor="invite-email">Google email</Label>
            <Input
              id="invite-email"
              type="email"
              required
              autoFocus
              value={email}
              onChange={(e) => setEmail(e.target.value)}
              placeholder="teammate@gmail.com"
            />
          </div>
          <div className="flex gap-2">
            <Button type="button" variant="ghost" className="flex-1" onClick={() => setInviting(false)}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" className="flex-1" loading={busy}>
              Send invite
            </Button>
          </div>
        </form>
      </Dialog>

      <Dialog
        open={!!revoking}
        onClose={() => setRevoking(null)}
        title="Remove this admin?"
        description={
          revoking
            ? `${revoking.email} loses access immediately and any unlocked session they have ends.`
            : undefined
        }
      >
        <div className="flex gap-2">
          <Button variant="ghost" className="flex-1" onClick={() => setRevoking(null)}>
            Cancel
          </Button>
          <Button variant="danger" className="flex-1" loading={busy} onClick={() => revoking && revoke(revoking)}>
            Remove access
          </Button>
        </div>
      </Dialog>
    </>
  );
}

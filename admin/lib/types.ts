// Shapes returned by the Rust admin API (backend-rs/crates/api/src/admin_*.rs).
// Money is a decimal string; times are RFC3339.

export type Me = { email: string; operatorEnrolled: boolean };

export type Overview = {
  users: number;
  ordersTotal: number;
  ordersDelivered: number;
  ordersRefunded: number;
  ordersOpen: number;
  ordersReviewRequired: number;
  topupsSucceeded: number;
  topupsPending: number;
  userBalancesNgn: string;
  floatNgn: string;
  revenueNgn: string;
  pendingNgn: string;
  supplierCost: string;
  catalogueProducts: number;
  catalogueInStock: number;
  oldestOpenAgeSeconds: number | null;
  catalogueSyncedAt: string | null;
  operatorRefundsLast24h: number;
  lastProviderErrorCategory: string | null;
  fivesimEnabled: boolean;
  smspoolEnabled: boolean;
};

export type OrderStatus =
  | "reserved"
  | "awaiting_code"
  | "delivered"
  | "expired"
  | "cancelled"
  | "failed"
  | "review_required";

export type TopupStatus = "pending" | "succeeded" | "failed" | "abandoned";

export type ActivityRow = {
  kind: "order" | "topup";
  id: string;
  who: string | null;
  what: string;
  amountNgn: string;
  status: OrderStatus | TopupStatus | string;
  at: string;
};

export type OrderSummary = {
  id: string;
  email: string;
  status: OrderStatus | string;
  priceNgn: string;
  createdAt: string;
  provider: string;
};

export type OrderDetail = OrderSummary & {
  updatedAt: string;
  expiresAt: string | null;
  providerOrderId: string | null;
  reconcileLastErrorCategory: string | null;
  phoneNumber: string | null;
  reviewReason: string | null;
  reservedJournalId: string | null;
  refundedJournalId: string | null;
  settledJournalId: string | null;
};

export type SellSettings = {
  fivesimEnabled: boolean;
  smspoolEnabled: boolean;
  providers: Record<string, boolean>;
};

export type AdminMember = { email: string; invitedBy: string; createdAt: string };

export type OperatorEnrolment = { id: string; email: string; otpauthUri: string };

export type OperatorSession = { token: string; expiresAt: string };

// Spec 0006: users moving in from the legacy Supabase app.
export type LegacyState = "synced" | "deferred" | "locked" | "migrated";

export type LegacyOverview = {
  configured: boolean;
  movesEnabled: boolean;
  counts: Record<LegacyState, number>;
  snapshotTotal: string;
  creditedTotal: string;
  openAlertsInfo: number;
  openAlertsCritical: number;
  syncLagSeconds: number | null;
  lastFullReconcileAt: string | null;
};

export type LegacyUser = {
  legacyUserId: string;
  userId: string;
  email: string;
  fullName: string | null;
  state: LegacyState;
  balanceSnapshot: string | null;
  creditedTotal: string;
  lastSeenBalance: string | null;
  deferReason: string | null;
  lockedAt: string | null;
  migratedAt: string | null;
  deletedInLegacy: boolean;
  updatedAt: string;
};

export type LegacyUsersPage = { items: LegacyUser[]; nextCursor: string | null };

export type LegacyAlert = {
  id: string;
  severity: "info" | "critical";
  kind: string;
  legacyUserId: string | null;
  detail: Record<string, unknown>;
  createdAt: string;
  resolvedAt: string | null;
  resolvedBy: string | null;
};

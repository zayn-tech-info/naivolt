import { clsx, type ClassValue } from "clsx";
import { twMerge } from "tailwind-merge";

export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs));
}

const naira = new Intl.NumberFormat("en-NG", {
  style: "currency",
  currency: "NGN",
  maximumFractionDigits: 0,
});

const nairaExact = new Intl.NumberFormat("en-NG", {
  style: "currency",
  currency: "NGN",
  minimumFractionDigits: 2,
  maximumFractionDigits: 2,
});

const compact = new Intl.NumberFormat("en-NG", { notation: "compact", maximumFractionDigits: 1 });
const count = new Intl.NumberFormat("en-NG");

export function ngn(value: string | number, exact = false) {
  const n = typeof value === "string" ? Number(value) : value;
  if (!Number.isFinite(n)) return "—";
  return (exact ? nairaExact : naira).format(n);
}

export function ngnCompact(value: string | number) {
  const n = typeof value === "string" ? Number(value) : value;
  if (!Number.isFinite(n)) return "—";
  return `₦${compact.format(n)}`;
}

export function num(value: number) {
  return count.format(value);
}

export function dateTime(value: string) {
  return new Date(value).toLocaleString("en-NG", {
    day: "numeric",
    month: "short",
    hour: "2-digit",
    minute: "2-digit",
  });
}

export function dateLong(value: string) {
  return new Date(value).toLocaleString("en-NG", {
    day: "numeric",
    month: "short",
    year: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
  });
}

export function ago(value: string) {
  const seconds = Math.round((Date.now() - new Date(value).getTime()) / 1000);
  return duration(seconds) + " ago";
}

export function duration(totalSeconds: number) {
  const s = Math.max(0, Math.round(totalSeconds));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 48) return `${h}h ${m % 60}m`;
  return `${Math.floor(h / 24)}d`;
}

export function shortId(id: string) {
  return id.slice(0, 8);
}

export function humanise(value: string) {
  const text = value.replace(/_/g, " ");
  return text.charAt(0).toUpperCase() + text.slice(1);
}

const SUPPLIER_NAMES: Record<string, string> = {
  fivesim: "5SIM",
  smspool: "SMSPool",
  smsactivate: "SMS-Activate",
  daisysms: "DaisySMS",
  smshub: "SMSHub",
  tigersms: "TigerSMS",
  stub: "Stub",
};

export function supplierName(id: string) {
  return SUPPLIER_NAMES[id] ?? id;
}

export const SUPPLIERS = ["fivesim", "smspool", "smsactivate", "daisysms", "smshub", "tigersms"] as const;

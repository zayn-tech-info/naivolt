"use client";

import { useQuery } from "@tanstack/react-query";
import { request } from "./api";
import { useSession } from "./session";
import type { ActivityRow, Overview } from "./types";

export function useOverview() {
  const { status } = useSession();
  return useQuery({
    queryKey: ["overview"],
    queryFn: () => request<Overview>("/admin/overview"),
    enabled: status === "ready",
    refetchInterval: 60_000,
  });
}

export function useActivity(limit = 200) {
  const { status } = useSession();
  return useQuery({
    queryKey: ["activity", limit],
    queryFn: () => request<ActivityRow[]>(`/admin/activity?limit=${limit}`),
    enabled: status === "ready",
    refetchInterval: 60_000,
  });
}

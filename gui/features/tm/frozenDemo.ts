import type { FixtureRows } from "./fixtureRows";
import type { ApiAccountsResponse } from "./api";
import type { TeamMachineViewModel } from "./types";

export type FrozenDemo = {
  schema: "team-machine-frozen-demo-v1";
  nowMs: number;
  rows: FixtureRows;
  model: TeamMachineViewModel;
  assets: Record<string, string>;
  accounts: ApiAccountsResponse | null;
  // daemon GET bodies keyed by the exact request path and query the client sends.
  reads?: Record<string, string>;
};

declare global {
  var __TEAM_MACHINE_FROZEN_DEMO__: FrozenDemo | undefined;
}

export const frozenDemo = globalThis.__TEAM_MACHINE_FROZEN_DEMO__ ?? null;

export function requireLiveTransport() {
  if (frozenDemo) throw new Error("frozen demo has no live transport");
}

export function frozenResponse(path: string, method: string) {
  const body = method === "GET" ? frozenDemo?.reads?.[path] : undefined;
  if (body === undefined)
    throw new Error(`frozen demo did not capture ${method} ${path}`);
  return new Response(body, { status: 200 });
}

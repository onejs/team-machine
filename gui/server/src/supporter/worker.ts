import { supporterResponse, type SupporterEnv } from "./fulfillment";

export default {
  async fetch(request, env): Promise<Response> {
    return (await supporterResponse(request, env)) ?? Response.json({ error: "not found" }, { status: 404 });
  },
} satisfies ExportedHandler<SupporterEnv>;

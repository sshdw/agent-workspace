import createClient from "openapi-fetch";
import type { paths } from "../target/api.js";

export async function readProbe(baseUrl: string, signal?: AbortSignal) {
  const { data, response } = await createClient<paths>({ baseUrl }).GET("/probe", { signal });
  if (!response.ok || !data) {
    throw new Error(`Probe returned HTTP ${response.status}`);
  }
  return data;
}

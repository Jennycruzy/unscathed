import { afterEach, expect, test } from "bun:test";
import { connect, type Client } from "virtax";
import { control, type Control } from "virtax/testing";

// A list of every machine is one answer: a cluster of a few thousand machines answers more than grpc-js's default
// 4 MiB, and the list is read whole all the same.

let cluster: Control | undefined;
let client: Client | undefined;

afterEach(async () => {
  await client?.close();
  await cluster?.close();
});

test("a list past 4 MiB is read whole", async () => {
  const count = 3_000;
  const machines = Array.from({ length: count }, (_, at) => ({
    id: `mch_${String(at).padStart(20, "0")}`,
    name: "web",
    on: "worker-1",
    phase: "PHASE_STOPPED",
    wanted: "PHASE_STOPPED",
    made: { seconds: 1_796_000_000, nanos: 0 },
    shape: { cpus: 1, memory: 1 << 30, kind: "KIND_OCI", devices: [] },
    labels: { note: "x".repeat(2048) },
  }));
  cluster = await control({ handlers: { "Machine.List": () => ({ machines }) } });
  client = await connect({ endpoint: "api.virtax.example", apiKey: "key-1" });
  const listed = await client.machine.list();
  expect(listed.length).toBe(count);
});

test("a message past what a side reads is exhausted, as in every SDK", async () => {
  // gRPC gives a message past what a side reads as OUT_OF_RANGE, which the control API itself never sends.
  const grpc = await import("@grpc/grpc-js");
  cluster = await control({
    handlers: {
      "Machine.List": () => {
        throw Object.assign(new Error("Received message larger than max (4194305 vs 4194304)"), { code: grpc.status.OUT_OF_RANGE, details: "Received message larger than max (4194305 vs 4194304)", metadata: new grpc.Metadata() });
      },
    },
  });
  client = await connect({ endpoint: "api.virtax.example", apiKey: "key-1" });
  const refused = await client.machine.list().then(
    () => undefined,
    (error: unknown) => (error as { failure?: { class?: string } }).failure?.class,
  );
  expect(refused).toBe("exhausted");
});

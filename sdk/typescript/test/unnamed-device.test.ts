import { afterEach, expect, test } from "bun:test";
import { connect, type Client } from "virtax";
import { fake, type Fake } from "../src/testing/fake.js";

let server: Fake | undefined;
let client: Client | undefined;

afterEach(async () => {
  await client?.close();
  await server?.close();
  client = undefined;
  server = undefined;
});

const shape = { cpus: 1, memory: 1 << 30, kind: "KIND_OCI", devices: [{ block: { name: "boot", disk: "dsk_frozen" } }, { net: { name: "net0", network: "net_n1" } }] };

/** What Machine.Create is sent: each device's name, in order. */
async function sent(make: (c: Client) => Promise<unknown>): Promise<string[]> {
  let names: string[] = [];
  server = await fake({
    "Machine.Create": ({ request }) => {
      names = (request.devices ?? []).map((device: { block?: { name: string }; net?: { name: string } }) => (device.block ?? device.net)!.name);
      return { id: "mch_m1", shape, phase: "PHASE_RUNNING", wanted: "PHASE_RUNNING", on: "worker-0" };
    },
    "Point.Get": () => ({ id: "pnt_p1", of: "mch_m0", shape, disks: [{ name: "boot", disk: "dsk_frozen" }], ready: true }),
  });
  client = await connect({ endpoint: "api.virtax.example" });
  await make(client);
  await client.close();
  await server.close();
  client = undefined;
  server = undefined;
  return names;
}

/** A device given no name where a machine is made takes the next free name of its kind among the names the caller gave the others and those given before it, as addDevice does (client/client.ts), in either order. */
test("a device given no name takes a name no other device of the machine has, in either order", async () => {
  const from = { kind: "oci", disk: "dsk_d1", defaults: { command: ["/bin/sh"], args: [], env: {} } } as const;
  const create = (devices: (c: Client) => ReturnType<Client["machine"]["device"]["net"]>[]) => (c: Client) => c.machine.create({ from, devices: devices(c) });
  expect(await sent(create((c) => [c.machine.device.net({ network: "net_n1", name: "net1" }), c.machine.device.net({ network: "net_n1" })]))).toEqual(["net1", "net0"]);
  expect(await sent(create((c) => [c.machine.device.net({ network: "net_n1" }), c.machine.device.net({ network: "net_n1", name: "net0" })]))).toEqual(["net1", "net0"]);
  expect(await sent(create((c) => [c.machine.device.net({ network: "net_n1" }), c.machine.device.net({ network: "net_n1" })]))).toEqual(["net0", "net1"]);
});

/** A machine made from a point has the point's devices as well: a device given no name takes none of their names. */
test("a device given no name on a machine from a point takes none of the point's names", async () => {
  const from = { kind: "oci", disk: "dsk_frozen", point: "pnt_p1" } as const;
  expect(await sent((c) => c.machine.create({ from, devices: [c.machine.device.net({ network: "net_n1" })] }))).toEqual(["net1"]);
});

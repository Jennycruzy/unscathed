import { afterEach, expect, test } from "bun:test";
import * as grpc from "@grpc/grpc-js";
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

const encoder = new TextEncoder();

/** A command or a guest's service that writes the first part of its answer and then nothing more, until the call is cut. */
const writesPart = (answer: object) => (call: grpc.ServerDuplexStream<any, any>) =>
  new Promise<void>((resolve) => {
    call.once("data", () => {
      call.sendMetadata(new grpc.Metadata());
      call.write(answer);
    });
    call.on("cancelled", () => resolve());
    call.on("finish", () => resolve());
  });

/** A call to a command or a guest's service that the caller gives up fails as given up, and never answers as if it had ended or were whole (client/client.ts). */
test("an exec, a process and a guest's service given up by their signal fail with its reason, never answering what had come", async () => {
  server = await fake({
    "Inside.Exec": writesPart({ output: encoder.encode("part of a dump") }),
    "Inside.Call": writesPart({ bytes: encoder.encode("part of an answer") }),
  });
  client = await connect({ endpoint: "api.virtax.example" });
  const given = (stop: AbortController, call: Promise<unknown>) => {
    setTimeout(() => stop.abort(new Error("enough")), 200);
    return Promise.race([call.then((answer) => ({ answer }), (error: unknown) => error), new Promise((resolve) => setTimeout(() => resolve("still going"), 3_000))]);
  };

  let stop = new AbortController();
  expect(((await given(stop, client.machine.exec("mch_m1", ["pg_dump", "app"], { signal: stop.signal }))) as Error).message).toBe("enough");

  stop = new AbortController();
  const process = await client.machine.spawn("mch_m1", ["pg_dump", "app"], { signal: stop.signal });
  const exit = given(stop, process.exit);
  const output = (async () => {
    for await (const _ of process.output) void _;
  })().then(() => "ended", (error: unknown) => (error as Error).message);
  expect(((await exit) as Error).message).toBe("enough");
  expect(await output).toBe("enough");

  stop = new AbortController();
  const metrics = client.machine.service("mch_m1", "metrics");
  expect(((await given(stop, metrics.unary("Read", new Uint8Array(), { signal: stop.signal }))) as Error).message).toBe("enough");
});

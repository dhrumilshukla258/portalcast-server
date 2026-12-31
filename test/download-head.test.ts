// Checking a portal's download link reads the start of the answer, and that answer is then the download
// (infra/headOf.ts).
import { test } from "node:test";
import assert from "node:assert/strict";
import { Readable } from "stream";
import { headOf } from "../src/infra/headOf";

test("the start is read and the whole answer still comes", async () => {
  const sent = [Buffer.alloc(40_000, "a"), Buffer.alloc(40_000, "b"), Buffer.alloc(40_000, "c")];
  const { head, whole } = await headOf(Readable.from(sent, { objectMode: false }));
  assert.ok(head.length < sent.length * 40_000);
  const got: Buffer[] = [];
  for await (const piece of whole) got.push(piece);
  assert.deepEqual(Buffer.concat(got), Buffer.concat(sent));
});

test("an answer without end is not read through, and ends when it is not wanted", async () => {
  const film = new Readable({ read() { this.push(Buffer.alloc(16_384, "x")); } });
  const { head, whole } = await headOf(film);
  assert.ok(head.length < 200_000);
  const closed = new Promise((resolve) => film.once("close", resolve));
  whole.destroy();
  await closed;
  assert.equal((await headOf(Readable.from(["nothing_to_play"]))).head, "nothing_to_play");
});

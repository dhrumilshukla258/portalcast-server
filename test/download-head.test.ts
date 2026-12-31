// Checking a portal's download link reads the start of the answer, never the film (infra/headOf.ts).
import { test } from "node:test";
import assert from "node:assert/strict";
import { Readable } from "stream";
import { headOf } from "../src/infra/headOf";

test("an answer without end is read no further than its start", async () => {
  const film = new Readable({ read() { this.push(Buffer.alloc(16_384, "x")); } });
  assert.ok((await headOf(film)).length < 200_000);
  assert.ok(film.destroyed);
  assert.equal(await headOf(Readable.from(["nothing_to_play"])), "nothing_to_play");
});

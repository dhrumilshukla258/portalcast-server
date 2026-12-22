// A test without a data folder of its own opens no database (src/db/refuseInTests.ts).
import test from "node:test";
import assert from "node:assert/strict";
import { refuseInTests } from "@/db/refuseInTests";

test("a test must name its data folder", () => {
  assert.throws(() => refuseInTests({ NODE_TEST_CONTEXT: "child-v8" }), /SQLITE_DB_PATH/);
  refuseInTests({ NODE_TEST_CONTEXT: "child-v8", SQLITE_DB_PATH: "/tmp/x" });
  refuseInTests({}); // the server itself
});

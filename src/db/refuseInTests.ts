/**
 * A test that names no data folder would open the database of whoever runs it, in the working folder. test/setup.ts names
 * one for every test; a file run by hand without it stops here, before anything is opened.
 */
export function refuseInTests(env: NodeJS.ProcessEnv = process.env): void {
  if (env.NODE_TEST_CONTEXT && !env.SQLITE_DB_PATH) {
    throw new Error("A test without SQLITE_DB_PATH would open the database in the working folder. Run it with: npx tsx --import ./test/setup.ts --test <file>");
  }
}

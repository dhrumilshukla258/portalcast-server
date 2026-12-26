// The version picker's labels (content/versionLabel.ts): what tells one copy from another, never
// the film's name, which is the same for every copy.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "fs";
import os from "os";
import path from "path";

process.env.SQLITE_DB_PATH = fs.mkdtempSync(path.join(os.tmpdir(), "pc-version-label-"));

test("a copy whose category and title name no language gets the title's original language", async () => {
  const { iptvVersionLabel } = await import("../src/content/versionLabel");
  const cases: [string, string | undefined, string | undefined, string | null, string][] = [
    // One film as a provider lists it (found by the owner, 2026-12-26: the first said "Home Alone").
    ["Home Alone", "KIDS | MOVIES", undefined, "en", "English"],
    ["Home Alone UHD", "KIDS | MOVIES", undefined, "en", "English UHD"],
    ["Home Alone", "ENGLISH | COLLECTION", undefined, "en", "English"],
    ["Home Alone - Eng Dub", "HINDI | DUBBED", undefined, "en", "Hindi Dub"],
    ["Home Alone", "KIDS | MOVIES", "1080p", "en", "English 1080p"],
    // A dubbed copy is not in the original language.
    ["Film", "SOUTH | DUBBED", undefined, "ta", "Hindi"],
    ["Film", "KIDS | DUBBED", undefined, "en", "Dubbed"],
    ["Film Dual Audio", "KIDS | MOVIES", undefined, "en", "Dual Audio"],
    ["Film Dual Audio", "KIDS | MOVIES", "1080p", "en", "Dual Audio 1080p"],
    // Nothing known about it.
    ["Film", undefined, undefined, null, "Original Audio"],
    ["Film", "KIDS | MOVIES", undefined, "xx", "Original Audio"],
  ];
  for (const [name, category, measured, original, want] of cases) assert.equal(iptvVersionLabel(name, category, measured, original), want, `${name} in ${category}`);
});

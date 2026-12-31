import { test } from "node:test";
import assert from "node:assert/strict";
import { contentDisposition, endingOf } from "../src/infra/downloadName";

test("a download is only ever saved as a film", () => {
  assert.equal(endingOf("http://f.invalid/a.MKV?x=.exe"), "MKV");
  for (const url of ["http://f.invalid/a.exe", "http://f.invalid/a.html", "http://f.invalid/play.php?stream=1.mkv", "http://f.invalid/a", "http://f.invalid/a.b/c"]) {
    assert.equal(endingOf(url), "mp4", url);
  }
});

test("its name is one a header and a disk take", () => {
  assert.equal(
    contentDisposition("Amber Tide (2019)", false, 5, "mp4"),
    "attachment; filename=\"Amber Tide (2019).mp4\"; filename*=UTF-8''Amber%20Tide%20%282019%29.mp4",
  );
  assert.equal(
    contentDisposition('Zwölf 100%\u202e"', false, 5, "mp4"),
    "attachment; filename=\"Zw_lf 100_.mp4\"; filename*=UTF-8''Zw%C3%B6lf%20100%25.mp4",
  );
  assert.match(contentDisposition("", true, "7", "ts"), /^attachment; filename="episode_7\.ts"/);
});

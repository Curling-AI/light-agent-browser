import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { hasSealedPart } from "../src/lib/sealed-address.ts";

test("an address with the daemon's mark has a sealed part", () => {
  const source = readFileSync(
    new URL("../../../cli/src/native/sealed.rs", import.meta.url),
    "utf8",
  );
  const mark = source.match(/const REDACTED: &str = "(.+)";/)[1];
  assert.equal(hasSealedPart(`https://a.test/?p=${mark}&q=1`), true);
  assert.equal(hasSealedPart("https://a.test/?p=sealed"), false);
});

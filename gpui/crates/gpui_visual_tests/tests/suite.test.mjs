import assert from "node:assert/strict";
import test from "node:test";
import { comparisons, query } from "../site/suite.js";

const sources = ["latest", "baseline"].flatMap((kind) =>
  ["linux", "macos", "windows"].map((os) => ({ kind, os, id: `${kind}:${os}` })),
);

function pairs(search) {
  return comparisons(sources, new URLSearchParams(search)).pairs;
}

test("platform selection determines the unique pairs, not a reference platform", () => {
  const [linux, mac, win, oldLinux, oldMac, oldWin] = sources;
  assert.deepEqual(pairs(""), [[linux, mac], [linux, win], [mac, win]]);
  assert.deepEqual(pairs("source=baseline&hide=macos"), [[oldLinux, oldWin]]);
  assert.deepEqual(pairs("source=against"), [[oldLinux, linux], [oldMac, mac], [oldWin, win]]);
  assert.deepEqual(pairs("source=custom&a=latest:windows&b=baseline:linux"), [[win, oldLinux]]);
});

const images = ["small", "large", "same"].map((file) => ({ file, scene: "text", scale: 2, backdrop: "dark" }));
function sample(width, histogram) {
  return {
    sizes: { "latest:linux": [width, 1], "latest:macos": [width, 1], "latest:windows": [width, 1] },
    pairs: {
      "latest:linux|latest:macos": [width],
      "latest:linux|latest:windows": histogram,
      "latest:macos|latest:windows": histogram,
    },
  };
}
const data = { small: sample(2, [1, 0, 0, 1]), large: sample(10, [7, 0, 3]), same: sample(10, [10]) };

function files(options) {
  return query(images, data, pairs(""), { tolerance: 1, sort: "scene", ...options }).map((row) => row.image.file);
}

test("filtering uses strict tolerance and the worst selected pair", () => {
  assert.deepEqual(files({ filter: "different", tolerance: 2 }), ["small"]);
  assert.deepEqual(files({ filter: "identical", tolerance: 2 }), ["large", "same"]);
  assert.deepEqual(files({ filter: "identical", tolerance: 255 }), ["small", "large", "same"]);
  assert.deepEqual(files({ scale: "1" }), []);
  assert.deepEqual(files({ backdrop: "light" }), []);
  assert.deepEqual(files({ scene: "other" }), []);
  assert.deepEqual(files({ sort: "count" }), ["large", "small", "same"]);
  assert.deepEqual(files({ sort: "share" }), ["small", "large", "same"]);
  assert.deepEqual(files({ sort: "max" }), ["small", "large", "same"]);
});

test("missing and mismatched images are never marked identical", () => {
  const mismatch = sample(10, [10]);
  delete mismatch.pairs["latest:linux|latest:windows"];
  const rows = query(images, { same: mismatch }, pairs(""), { tolerance: 255, filter: "different", sort: "scene" });
  assert.equal(rows[0].stats[0].error, "Missing image");
  assert.equal(rows[2].stats[1].error, "Different sizes");
});

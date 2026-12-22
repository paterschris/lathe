export function comparisons(sources, params) {
  const kinds = [...new Set(sources.map((source) => source.kind))];
  if (kinds.length > 1) kinds.push("against");
  if (sources.length > 1) kinds.push("custom");
  const kind = kinds.includes(params.get("source")) ? params.get("source") : kinds[0];
  const available = sources.filter((source) => kind === "against" || kind === source.kind);
  const platforms = [...new Set(available.map((source) => source.os))].sort();
  const enabled = platforms.filter((os) => !params.getAll("hide").includes(os));
  const selected = enabled.length ? enabled : platforms;
  const byKind = (kind) => selected.map((os) => sources.find((source) => source.kind === kind && source.os === os));

  if (kind === "custom") {
    const a = sources.find((source) => source.id === params.get("a")) ?? sources[0];
    const b = sources.find((source) => source.id === params.get("b") && source !== a)
      ?? sources.find((source) => source.os === a.os && source !== a)
      ?? sources.find((source) => source !== a);
    return { kinds, kind, platforms, selected, groups: [[a, b]], pairs: [[a, b]] };
  }
  if (kind === "against") {
    const latest = byKind("latest");
    const baseline = byKind("baseline");
    return { kinds, kind, platforms, selected, groups: [latest, baseline], pairs: baseline.map((a, i) => [a, latest[i]]) };
  }
  const group = byKind(kind);
  const pairs = group.flatMap((a, i) => group.slice(i + 1).map((b) => [a, b]));
  return { kinds, kind, platforms, selected, groups: [group], pairs };
}

function measure(data, [a, b], tolerance) {
  if (!a || !b || !data?.sizes[a.id] || !data.sizes[b.id]) return { error: "Missing image" };
  const histogram = data.pairs[[a.id, b.id].sort().join("|")];
  if (!histogram) return { error: "Different sizes" };
  const [width, height] = data.sizes[a.id];
  let count = 0;
  let max = 0;
  for (let delta = tolerance + 1; delta < histogram.length; delta++) {
    count += histogram[delta];
    if (histogram[delta]) max = delta;
  }
  return { count, max, share: count / (width * height) };
}

export function query(images, data, pairs, { scene, scale, backdrop, tolerance, filter, sort }) {
  const rows = [];
  for (const image of images) {
    if (scene && image.scene !== scene) continue;
    if (scale && String(image.scale) !== scale) continue;
    if (backdrop && image.backdrop !== backdrop) continue;
    const stats = pairs.map((pair) => measure(data[image.file], pair, tolerance));
    const different = stats.some((stat) => stat.error || stat.count);
    if (filter === "different" && !different) continue;
    if (filter === "identical" && different) continue;
    const score = sort === "scene" ? 0 : Math.max(...stats.map((stat) => stat[sort] ?? -1));
    rows.push({ image, stats, score });
  }
  return rows.sort((a, b) => b.score - a.score);
}

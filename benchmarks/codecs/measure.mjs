import assert from "node:assert/strict";

// Each timed loop has its own call site, with setup and checks outside timing.
export function specialize(entry, items, countId) {
  return new Function(
    "entry",
    "items",
    "sink",
    `
    "use strict";
    return function (passes) {
      let checksum = 0;
      for (let p = 0; p < passes; p++) {
        for (let i = 0; i < items.length; i++) {
          const result = entry(items[i]);
          sink[i & 15] = result;
          checksum += ${countId ? "result & 255" : "1"};
        }
      }
      return checksum;
    };
  `,
  )(entry, items, new Array(16));
}

export function measure(methods, { rounds, passes, operationsPerPass }) {
  const expected = methods[0].run(1) * passes;
  const samples = methods.map(() => []);
  for (const method of methods) {
    assert.equal(method.run(passes * 2), expected * 2, method.name);
  }
  for (let round = 0; round < rounds; round++) {
    for (let slot = 0; slot < methods.length; slot++) {
      const index = (round + slot) % methods.length;
      const start = performance.now();
      const result = methods[index].run(passes);
      const duration = performance.now() - start;
      assert.equal(result, expected, methods[index].name);
      samples[index].push((duration * 1e6) / (operationsPerPass * passes));
    }
  }
  return new Map(
    methods.map(({ name }, index) => {
      const sorted = samples[index].sort((a, b) => a - b);
      const lo = Math.floor((sorted.length - 1) / 2);
      const hi = Math.floor(sorted.length / 2);
      return [name, (sorted[lo] + sorted[hi]) / 2];
    }),
  );
}

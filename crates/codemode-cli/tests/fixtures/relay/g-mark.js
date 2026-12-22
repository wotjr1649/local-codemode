// G mark (long-parallel-runs spec S11): with seven g-compute in its Worker, this one passes the heap mark and ends
// with js_heap.
await tools.call("synth", "slow", { meet: 8, ms: 10000 });
"x".repeat(80 << 20).length;

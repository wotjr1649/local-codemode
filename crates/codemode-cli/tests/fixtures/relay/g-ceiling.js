// G ceiling (long-parallel-runs spec S11): with seven g-wait in its Worker, this one passes the heap ceiling after
// their second calls are out, which ends this run alone.
await tools.call("synth", "slow", { meet: 8, ms: 10000 });
await tools.call("synth", "slow", { ms: 2000 });
"x".repeat(100 << 20).length;

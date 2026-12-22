// G open (long-parallel-runs spec S11): eight runs, then a call that stays open while the Worker or the Gateway is
// ended.
await tools.call("synth", "slow", { meet: 8, ms: 10000 });
await tools.call("synth", "slow", { ms: 60000 });

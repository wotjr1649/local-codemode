// G wait (long-parallel-runs spec S11): a neighbour of g-ceiling; its second call is still open when that one passes
// the ceiling, and it ends normally.
await tools.call("synth", "slow", { meet: 8, ms: 10000 });
await tools.call("synth", "slow", { ms: 10000 });
499999;

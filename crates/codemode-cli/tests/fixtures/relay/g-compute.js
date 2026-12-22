// G compute (long-parallel-runs spec S11): a neighbour of g-mark; it computes while that one allocates.
await tools.call("synth", "slow", { meet: 8, ms: 10000 });
let x = 0;
for (let i = 0; i < 500000; i++) x = (x + i * i) % 1000003;
x;

// G full (long-parallel-runs spec S11): 64 of these, in 8 Workers, all wait for each other, so all run at once.
const token = Math.floor(Math.random() * 2 ** 48);
const met = await tools.call("synth", "slow", { meet: 64, ms: 120000 });
const echoed = await tools.call("synth", "echo", { token });
({ token, met: met.isError !== true, own: echoed.structuredContent.token === token });

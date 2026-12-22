// G slow (m2-run-code spec R1): synth/slow outlasts the 5 s run deadline, so the run ends timed_out.
await tools.call("synth", "slow", {});

// G slow (m2-run-code spec R1): synth/slow waits 7 s; the row passes a timeout_seconds below that, so the run ends
// timed_out.
await tools.call("synth", "slow", {});

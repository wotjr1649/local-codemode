// G echo (m2-run-code spec R1): calls the allowed synth/echo once; its result is the completion value.
await tools.call("synth", "echo", { message: "synthetic" });

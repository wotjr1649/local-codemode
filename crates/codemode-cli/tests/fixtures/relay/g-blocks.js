// G blocks (m2-run-code spec R1): returns synth/blocks content as explicit output blocks through tools.result.
const r = await tools.call("synth", "blocks", {});
tools.result(r.content);

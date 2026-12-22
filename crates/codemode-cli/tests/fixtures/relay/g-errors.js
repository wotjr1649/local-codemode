// G errors (m2-run-code spec R1): a tool error result is returned, a JSON-RPC error is thrown.
const failed = await tools.call("synth", "fail", {});
let rpc = null;
try {
  await tools.call("synth", "rpc-error", {});
} catch (e) {
  rpc = [e.name, e.status, e.code, e.detail.rpc_code];
}
({ fail_is_error: failed.isError === true, rpc });

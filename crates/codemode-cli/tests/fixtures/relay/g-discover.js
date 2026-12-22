// G discover (m2-run-code spec R1): in-code search and definition, then one call to the found tool.
const found = await tools.search("echo");
const definition = await tools.describe("synth", "echo");
const echoed = await tools.call("synth", "echo", { message: "found" });
({
  has_echo: found.structuredContent.items.some((t) => t.server_id === "synth" && t.tool_id === "echo"),
  has_ts: typeof definition.structuredContent.ts === "string",
  echoed: echoed.structuredContent,
});

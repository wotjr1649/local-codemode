// C-17 surface: 모듈·파일·네트워크·프로세스 API가 전역에 없어야 한다(AC-5). 모든 탐침이 "undefined"여야 한다.
const names = [
  "require", "module", "exports", "process", "Deno", "Bun", "std", "os", "scriptArgs", "print",
  "console", "fetch", "XMLHttpRequest", "WebSocket", "navigator", "Worker", "setTimeout",
  "setInterval", "queueMicrotask", "performance", "DOMException", "WebAssembly", "FFI", "ffi",
];
const probes = {};
for (const name of names) probes[name] = typeof globalThis[name];
probes;

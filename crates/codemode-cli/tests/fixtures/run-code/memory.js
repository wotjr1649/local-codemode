// C-17 memory: 엔진 메모리 한도(64 MiB)를 넘겨 ResourceLimitExceeded로 끝나야 한다(AC-4).
const chunks = [];
for (;;) chunks.push(new Array(4096).fill(chunks.length));

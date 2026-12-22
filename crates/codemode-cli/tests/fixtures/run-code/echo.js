// C-17 echo: 허용된 mock 도구를 한 번 부르고 그 결과를 완료 값으로 돌려준다(AC-2).
await tools.call("mock", "echo", { message: "synthetic" });

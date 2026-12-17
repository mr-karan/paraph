import { expect, test } from "bun:test";
import { authorAttribution, isAgentActor } from "../web/src/utils/presentation";
import { toolIcon } from "../web/src/utils/tool-icons";

test("only an agent actor can split a name, and only at the final separator", () => {
  const name = "Claude · via proxy · via Maya Ferreira";
  expect(authorAttribution(name, isAgentActor("user:maya"))).toEqual({ person: name, tool: "", label: name });
  expect(authorAttribution(name, isAgentActor("user:maya/token:42"))).toEqual({
    person: "Maya Ferreira", tool: "Claude · via proxy", label: "Maya Ferreira via Claude · via proxy",
  });
});

test("a token without an owner name shows its tool alone", () => {
  for (const name of ["Claude", "Claude · via "]) {
    expect(authorAttribution(name, true)).toEqual({ person: "", tool: "Claude", label: "Claude" });
  }
});

test("tool icons match whole words and prefer the product over CLI", () => {
  const marks = ["Claude Code", "Codex", "CURSOR", "Gemini CLI", "GitHub Copilot"].map(toolIcon);
  expect(new Set(marks).size).toBe(5);
  for (const path of marks) expect(path).toMatch(/^[Mm]/);
  expect(toolIcon("claude")).toBe(marks[0]);
  expect(toolIcon("OpenAI")).toBe(marks[1]);
  expect(toolIcon("ChatGPT")).toBe(marks[1]);
  for (const name of ["My CLI", "Terminal", "script"]) expect(toolIcon(name)).toBe("terminal");
  for (const name of ["Claudette", "precursor", "JavaScript", "client"]) expect(toolIcon(name)).toBe("bot");
});

import { describe, expect, it } from "bun:test";
import { subagentErrorText } from "@psyche-agent-runtime/coding-agent/task/subagent-error";

describe("subagentErrorText", () => {
	it.each([
		// No provider or model is put before the text.
		["Connect error invalid_argument: Error", "Connect error invalid_argument: Error"],
		[undefined, "Subagent failed"],
		["   ", "Subagent failed"],
		// The provider's original text is preserved verbatim.
		["  first line\nsecond line  ", "  first line\nsecond line  "],
		["Codex stream ended before terminal completion event", "Codex stream ended before terminal completion event"],
	])("%p → %p", (message, expected) => {
		expect(subagentErrorText(message)).toBe(expected);
	});
});

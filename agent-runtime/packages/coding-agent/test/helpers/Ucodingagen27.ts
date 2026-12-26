import type { AgentToolResult } from "@psyche-agent-runtime/agent-core";
import { Settings } from "@psyche-agent-runtime/coding-agent/config/settings";
import type { ToolSession } from "@psyche-agent-runtime/coding-agent/tools";

export function toolSession(cwd: string, overrides: Partial<ToolSession> = {}): ToolSession {
	return {
		cwd,
		hasUI: false,
		enableLsp: false,
		getSessionFile: () => null,
		getSessionSpawns: () => "*",
		getArtifactsDir: () => null,
		getSessionId: () => null,
		settings: Settings.isolated(),
		...overrides,
	};
}

export function resultText(result: AgentToolResult<unknown>): string {
	return result.content.flatMap(block => (block.type === "text" ? [block.text] : [])).join("\n");
}

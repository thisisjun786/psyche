import type { ToolResultMessage } from "@psyche-agent-runtime/ai";
import type { AgentMessage, AgentToolCallingOptions } from "./types";

export function transformToolResultMessage(
	message: ToolResultMessage,
	transformResult: AgentToolCallingOptions["transformToolResult"],
): ToolResultMessage {
	const transformed = transformResult?.(message, message.toolName) ?? message;
	if (transformed === message) return message;
	return {
		...message,
		content: transformed.content,
		details: transformed.details,
		providerMetadata: transformed.providerMetadata,
		isError: transformed.isError ?? message.isError,
		useless: transformed.useless,
		noop: transformed.noop,
	};
}

export function isNonBlankContext(value: unknown): value is string {
	return typeof value === "string" && value.trim().length > 0;
}

export function joinAdditionalContext(values: Iterable<string | undefined>): string | undefined {
	const seen = new Set<string>();
	const kept: string[] = [];
	for (const value of values) {
		if (!isNonBlankContext(value)) continue;
		const key = value.trim();
		if (seen.has(key)) continue;
		seen.add(key);
		kept.push(value);
	}
	return kept.length > 0 ? kept.join("\n\n") : undefined;
}

export function createAdditionalContextMessage(text: string): AgentMessage {
	return { role: "developer", content: [{ type: "text", text }], attribution: "agent", timestamp: Date.now() };
}

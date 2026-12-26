import { describe, expect, it } from "bun:test";
import * as fs from "node:fs/promises";
import * as os from "node:os";
import * as path from "node:path";
import { buildModel } from "@psyche-agent-runtime/catalog/build";
import {
	collapseBuiltVariants,
	collapseVariants,
	deriveThinkingPairFamilies,
	getVariantAliasSources,
	isCollapsedVariantSpec,
	resolveBareVariantSelector,
	resolveVariantSelector,
} from "@psyche-agent-runtime/catalog/compat/collapse";
import { stripThinkingVariantSuffix } from "@psyche-agent-runtime/catalog/compat/taxonomy";
import { Effort } from "@psyche-agent-runtime/catalog/effort";
import { resolveProviderModels } from "@psyche-agent-runtime/catalog/model-manager";
import { resolveWireModelId } from "@psyche-agent-runtime/catalog/model-thinking";
import type { Api, ModelSpec } from "@psyche-agent-runtime/catalog/types";

const ZERO_COST = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 };

function specBuilder<TApi extends Api>(
	api: TApi,
	provider: string,
	baseUrl: string,
	defaults: Partial<ModelSpec<TApi>>,
) {
	return (id: string, overrides: Partial<ModelSpec<TApi>> = {}): ModelSpec<TApi> => ({
		id,
		name: id,
		api,
		provider,
		baseUrl,
		reasoning: false,
		input: ["text"],
		cost: ZERO_COST,
		contextWindow: 200_000,
		maxTokens: 64_000,
		...defaults,
		...overrides,
	});
}

const pairSpec = specBuilder("openai-completions", "venice", "https://api.venice.ai/api/v1", {
	cost: { input: 1, output: 2, cacheRead: 0.1, cacheWrite: 0 },
});

const PAIR_THINKING = { mode: "budget", efforts: [Effort.Minimal, Effort.Low, Effort.Medium, Effort.High] } as const;
const thinkingTwin = (id: string, overrides: Partial<ModelSpec<"openai-completions">> = {}) =>
	pairSpec(id, { reasoning: true, thinking: PAIR_THINKING, ...overrides });

function byId<T extends { id: string }>(items: readonly T[], id: string): T {
	const found = items.find(item => item.id === id);
	if (!found) throw new Error(`${id} did not collapse`);
	return found;
}

const ids = (items: readonly { id: string }[]) => items.map(item => item.id).sort();
const wire = (spec: ModelSpec, effort: Effort | undefined) => resolveWireModelId(buildModel(spec), effort);

describe("stripThinkingVariantSuffix", () => {
	it.each([
		["kimi-k2-thinking", "kimi-k2"],
		["hf:moonshotai/Kimi-K2-Thinking", "hf:moonshotai/Kimi-K2"],
		["xiaomi/mimo-v2-flash-thinking-original", "xiaomi/mimo-v2-flash-original"],
		["[Kiro] claude-opus-4-8-thinking [X]", "[Kiro] claude-opus-4-8 [X]"],
		// Infix `reasoning` pairs live siblings and dated `-thinking-2507` forms keep pairing.
		["perplexity/sonar-reasoning-pro", "perplexity/sonar-pro"],
		["qwen3-235b-a22b-thinking-2507", "qwen3-235b-a22b-2507"],
		["kimi-k2", undefined],
		// OpenRouter route variants use `:thinking` — a different mechanism.
		["anthropic/claude-3.7-sonnet:thinking", undefined],
		["thinkingcap-1", undefined],
		// `non-thinking` names the NON-thinking SKU.
		["deepseek-non-thinking-v3.2-exp", undefined],
	])("%s -> %s", (id, expected) => {
		expect(stripThinkingVariantSuffix(id)).toBe(expected);
	});
});

describe("deriveThinkingPairFamilies", () => {
	it("derives a pair family routing off to bare and efforts to -thinking", () => {
		const specs = [pairSpec("kimi-k2"), thinkingTwin("kimi-k2-thinking")];
		const families = deriveThinkingPairFamilies(specs);
		expect(families).toHaveLength(1);
		expect(families[0]?.id).toBe("kimi-k2");
		expect(families[0]?.members).toEqual(["kimi-k2", "kimi-k2-thinking"]);
		expect(families[0]?.routing).toEqual({
			off: "kimi-k2",
			minimal: "kimi-k2-thinking",
			low: "kimi-k2-thinking",
			medium: "kimi-k2-thinking",
			high: "kimi-k2-thinking",
		});

		const out = collapseVariants(specs, { table: { families } });
		expect(out).toHaveLength(1);
		expect(out[0]?.id).toBe("kimi-k2");
		expect(out[0]?.requestModelId).toBeUndefined();
		expect(out[0]?.reasoning).toBe(true);
		expect(out[0]?.thinking?.effortRouting?.[Effort.High]).toBe("kimi-k2-thinking");
		expect(out[0]?.thinking?.effortRouting?.off).toBe("kimi-k2");
	});

	it("collapses metadata-poor twins using the bare member's surface", () => {
		// Aggregators routinely ship the twin with reasoning:false, no
		// thinking config, and zero (unknown) pricing — name wins.
		const base = pairSpec("xiaomi/mimo-v2-flash", {
			reasoning: true,
			cost: { input: 0.09, output: 0.29, cacheRead: 0.045, cacheWrite: 0 },
			thinking: { mode: "effort", efforts: [Effort.Minimal, Effort.Low, Effort.Medium, Effort.High, Effort.XHigh] },
		});
		const twin = pairSpec("xiaomi/mimo-v2-flash-thinking", { cost: ZERO_COST });
		const families = deriveThinkingPairFamilies([base, twin]);
		expect(families).toHaveLength(1);
		expect(families[0]?.thinking?.mode).toBe("effort");

		const out = collapseVariants([base, twin], { table: { families } });
		expect(out).toHaveLength(1);
		expect(out[0]?.reasoning).toBe(true);
		expect(out[0]?.cost.input).toBe(0.09);
		expect(out[0]?.thinking?.effortRouting?.[Effort.XHigh]).toBe("xiaomi/mimo-v2-flash-thinking");
		expect(out[0]?.thinking?.effortRouting?.off).toBe("xiaomi/mimo-v2-flash");
	});

	it("collapses zero-cost metadata-less twins with a derived surface", () => {
		const base = pairSpec("TEE/kimi-k2.5", { cost: ZERO_COST });
		const twin = pairSpec("TEE/kimi-k2.5-thinking", { cost: ZERO_COST });
		const families = deriveThinkingPairFamilies([base, twin]);
		expect(families).toHaveLength(1);
		expect(families[0]?.thinking?.efforts.length).toBeGreaterThan(0);

		const out = collapseVariants([base, twin], { table: { families } });
		expect(out.map(m => m.id)).toEqual(["TEE/kimi-k2.5"]);
		// Effort routing to a live thinking id forces reasoning even though upstream marked neither member.
		expect(out[0]?.reasoning).toBe(true);
		expect(out[0]?.thinking?.effortRouting?.off).toBe("TEE/kimi-k2.5");
	});

	it.each([
		[
			"price-divergent twins",
			[
				pairSpec("kimi-k2"),
				thinkingTwin("kimi-k2-thinking", { cost: { input: 3, output: 6, cacheRead: 0.1, cacheWrite: 0 } }),
			],
		],
		["orphan thinking ids", [thinkingTwin("moonshot.kimi-k2-thinking")]],
		[
			"api-mismatched twins",
			[
				pairSpec("kimi-k2"),
				{
					...thinkingTwin("kimi-k2-thinking"),
					api: "anthropic-messages",
				} as unknown as ModelSpec<"openai-completions">,
			],
		],
	])("never merges %s", (_label, specs) => {
		expect(deriveThinkingPairFamilies(specs)).toEqual([]);
	});

	it("applies derived pairs per provider", () => {
		const out = collapseVariants([
			pairSpec("claude-opus-5", { provider: "openrouter" }),
			thinkingTwin("claude-opus-5-thinking", { provider: "openrouter" }),
			pairSpec("kimi-k2"),
			thinkingTwin("kimi-k2-thinking"),
			// An orphan thinking id on another provider stays independent.
			thinkingTwin("qwen3-vl-32b-thinking", { provider: "aimlapi" }),
		]);
		expect(out.map(m => `${m.provider}/${m.id}`).sort()).toEqual([
			"aimlapi/qwen3-vl-32b-thinking",
			"openrouter/claude-opus-5",
			"venice/kimi-k2",
		]);
	});
});

describe("live thinking pairs", () => {
	it("dedupes live siblings beside matching collapsed static rows", () => {
		const raw = ["review-merged-9237", "review-merged-9237-fast"].flatMap(id => [
			buildModel(pairSpec(id)),
			buildModel(thinkingTwin(`${id}-thinking`)),
		]);
		const merged = collapseBuiltVariants([...collapseBuiltVariants(raw), ...raw]);
		expect(ids(merged)).toEqual(["review-merged-9237", "review-merged-9237-fast"]);
		expect(resolveWireModelId(byId(merged, "review-merged-9237"), Effort.High)).toBe("review-merged-9237-thinking");
	});

	it("retargets internal model references whose destination sibling collapses", () => {
		const sourceOverrides = {
			contextPromotionTarget: "venice/review-promotion-target-thinking",
			compactionModel: "review-promotion-target-thinking",
		};
		const collapsed = collapseVariants([
			pairSpec("review-promotion-target"),
			pairSpec("review-promotion-target-thinking"),
			pairSpec("review-promotion-source", sourceOverrides),
			pairSpec("review-promotion-source-thinking", sourceOverrides),
		]);
		const source = byId(collapsed, "review-promotion-source");
		expect(source.contextPromotionTarget).toBe("venice/review-promotion-target");
		expect(source.compactionModel).toBe("review-promotion-target");
	});

	it("preserves references to live siblings after an earlier family becomes unsafe", () => {
		collapseVariants([pairSpec("review-changing-target"), pairSpec("review-changing-target-thinking")]);
		const collapsed = collapseVariants([
			pairSpec("review-changing-target-thinking", { cost: { input: 3, output: 6, cacheRead: 0.1, cacheWrite: 0 } }),
			pairSpec("review-changing-target"),
			pairSpec("review-changing-source", {
				contextPromotionTarget: "venice/review-changing-target-thinking",
				compactionModel: "review-changing-target",
			}),
		]);
		const source = byId(collapsed, "review-changing-source");
		expect(source.contextPromotionTarget).toBe("venice/review-changing-target-thinking");
		expect(source.compactionModel).toBe("review-changing-target");
	});
});

describe("variant aliases", () => {
	it("resolves members per provider, in bare lookups, and in reverse", () => {
		for (const sibling of ["example-thinking", "example-reasoning"]) {
			collapseVariants([pairSpec("example"), thinkingTwin(sibling)]);
		}
		expect(resolveVariantSelector("venice", "example-thinking")).toBe("example");
		expect(resolveVariantSelector("venice", "example-reasoning")).toBe("example");
		expect(resolveVariantSelector("anthropic", "example-thinking")).toBeUndefined();
		const hit = resolveBareVariantSelector("EXAMPLE-THINKING");
		expect(hit?.id).toBe("example");
		expect(hit?.providers).toContain("venice");
		expect(resolveBareVariantSelector("gpt-4o")).toBeUndefined();
		const sources = getVariantAliasSources("venice", "example");
		expect(sources).toContain("example-thinking");
		expect(sources).toContain("example-reasoning");
		expect(getVariantAliasSources("openai", "gpt-4o")).toEqual([]);
	});

	it("registers selector aliases for dynamically collapsed thinking pairs", () => {
		const collapsed = collapseVariants(
			["review-model", "review-model-fast"].flatMap(id => [pairSpec(id), thinkingTwin(id + "-thinking")]),
		);
		expect(ids(collapsed)).toEqual(["review-model", "review-model-fast"]);
		expect(resolveVariantSelector("venice", "review-model-thinking")).toBe("review-model");
		expect(resolveVariantSelector("VENICE", "review-model-fast-thinking")).toBe("review-model-fast");
		expect(resolveBareVariantSelector("review-model-thinking")).toEqual({
			id: "review-model",
			providers: ["venice"],
		});
		expect(getVariantAliasSources("venice", "review-model")).toEqual(["review-model-thinking"]);
		expect(getVariantAliasSources("venice", "review-model-fast")).toEqual(["review-model-fast-thinking"]);
	});

	it("keeps provider-scoped aliases out of bare-id and reverse lookups", () => {
		expect(resolveVariantSelector("openai-codex", "GPT-IMAGE-1")).toBe("gpt-image-2");
		expect(resolveVariantSelector("openai-codex", "gpt-image-1")).toBe("gpt-image-2");
		expect(resolveBareVariantSelector("gpt-image-1")).toBeUndefined();
		expect(resolveVariantSelector("openai", "gpt-image-1")).toBeUndefined();
		expect(getVariantAliasSources("openai-codex", "gpt-image-2")).not.toContain("gpt-image-1");
	});

	it("scopes collapsed-spec detection to routed families", () => {
		const [collapsed] = collapseVariants([pairSpec("kimi-k2"), thinkingTwin("kimi-k2-thinking")]);
		expect(collapsed && isCollapsedVariantSpec(collapsed)).toBe(true);
		expect(isCollapsedVariantSpec(thinkingTwin("kimi-k2-thinking"))).toBe(false);
		// Copilot long-context variants carry requestModelId but are NOT
		// collapsed specs — the generator rebake must not skip them.
		expect(
			isCollapsedVariantSpec(
				pairSpec("claude-opus-4.7-1m", { provider: "github-copilot", requestModelId: "claude-opus-4.7" }),
			),
		).toBe(false);
	});
});

describe("resolveWireModelId", () => {
	it("survives buildModel and routes per effort with requestModelId fallback", () => {
		const [collapsed] = collapseVariants([
			pairSpec("claude-opus-5"),
			thinkingTwin("claude-opus-5-thinking", {
				thinking: { mode: "effort", efforts: [Effort.High, Effort.Max] },
			}),
		]);
		if (!collapsed) throw new Error("claude-opus-5 did not collapse");
		const model = buildModel(collapsed);
		expect(model.thinking?.effortRouting).toEqual(collapsed.thinking?.effortRouting);
		expect(resolveWireModelId(model, Effort.High)).toBe("claude-opus-5-thinking");
		expect(resolveWireModelId(model, Effort.Max)).toBe("claude-opus-5-thinking");

		// A partial routing map falls back to requestModelId.
		const partial = pairSpec("claude-opus-5", {
			requestModelId: "claude-opus-5-low",
			thinking: { ...PAIR_THINKING, effortRouting: { low: "claude-opus-5-low" } },
		});
		expect(partial && wire(partial, Effort.High)).toBe("claude-opus-5-low");
		// Models without routing serialize their own id.
		expect(wire(pairSpec("kimi-k2"), Effort.High)).toBe("kimi-k2");
	});
});

describe("merge-point collapsing (resolveProviderModels)", () => {
	async function tempDb(): Promise<string> {
		const dir = await fs.mkdtemp(path.join(os.tmpdir(), "variant-collapse-"));
		return path.join(dir, "models.db");
	}

	it("converges stale static raw ids with collapsed dynamic results", async () => {
		const cacheDbPath = await tempDb();
		const staticModels = [
			pairSpec("claude-opus-5"),
			thinkingTwin("claude-opus-5-thinking"),
			pairSpec("standalone-model"),
		];
		const liveCollapsed = collapseVariants(staticModels.slice(0, 2));
		const resolve = (dynamic: ModelSpec[] | null) =>
			resolveProviderModels(
				{ providerId: "venice", staticModels, fetchDynamicModels: () => Promise.resolve(dynamic), cacheDbPath },
				"online",
			);

		expect(ids((await resolve(liveCollapsed)).models)).toEqual(["claude-opus-5", "standalone-model"]);
		// The cache snapshot written above is collapsed too: a later resolve
		// whose dynamic fetch fails must not resurrect raw ids.
		const offline = await resolve(null);
		expect(offline.models.filter(m => m.id.startsWith("claude-opus-5")).map(m => m.id)).toEqual(["claude-opus-5"]);
	});

	it("collapses X/X-thinking pairs for providers without a hand table", async () => {
		const result = await resolveProviderModels(
			{
				providerId: "venice",
				staticModels: [pairSpec("kimi-k2"), thinkingTwin("kimi-k2-thinking")],
				cacheDbPath: await tempDb(),
			},
			"offline",
		);
		expect(result.models.map(m => m.id)).toEqual(["kimi-k2"]);
		const model = result.models[0];
		expect(model?.reasoning).toBe(true);
		expect(model && resolveWireModelId(model, Effort.High)).toBe("kimi-k2-thinking");
		expect(model && resolveWireModelId(model, undefined)).toBe("kimi-k2");
	});
});

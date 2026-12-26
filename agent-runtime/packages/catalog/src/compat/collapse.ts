/**
 * Effort-tier variant collapsing.
 *
 * Some providers expose one logical model as several effort- or
 * thinking-suffixed upstream ids (e.g. `X`/`X-thinking` twins). Collapsing replaces the member specs
 * with one logical spec whose `thinking.effortRouting` records the per-effort
 * upstream wire id; request-time code resolves the outbound id via
 * `resolveWireModelId` and everything local (selection, caching, usage
 * attribution) keys on the logical `id`.
 *
 * The automatic rule combines a bare id with its thinking sibling only
 * when both use the same API and their known prices agree.
 * The collapsed spec inherits non-tier fields from the first present member.
 *
 * `collapseVariants` is pure, deterministic, and idempotent:
 * `collapse(collapse(x))` equals `collapse(x)`, and mixed raw+collapsed input
 * (stale cache rows, previous-snapshot fallbacks) dedupes to the collapsed
 * entry. That makes it safe at every source — discovery, the catalog
 * generator, and the model-manager merge point.
 */
import { buildModel } from "../build";
import { Effort, THINKING_EFFORTS } from "../effort";
import type { Api, Model, ModelSpec, Provider, ThinkingConfig } from "../types";
import { resolveModelPolicy } from "./resolve";
import { collapseVariantId, collapseVocabulary, stripThinkingVariantSuffix } from "./taxonomy";

const VARIANT_ROUTING_KEYS: readonly (Effort | "off")[] = ["off", ...THINKING_EFFORTS];
const DEFAULT_PAIR_EFFORTS: readonly Effort[] = [Effort.Minimal, Effort.Low, Effort.Medium, Effort.High];

/**
 * Structural bound for collapse inputs: both raw `ModelSpec`s and built
 * `Model`s qualify. (`Model.compat` is the resolved record, not the sparse
 * config, so the two are not mutually assignable — collapsing never touches
 * `compat`.)
 */
export type VariantSpecLike = Omit<ModelSpec<Api>, "compat"> & { compat?: unknown };

/** One collapsed family: logical id + member wire ids + per-effort routing. */
export interface EffortVariantFamily {
	/** Collapsed logical id (may equal a member id — e.g. bare/thinking pairs). */
	id: string;
	/** Final display name, no tier marker. */
	name: string;
	/**
	 * Member wire ids in priority order. The first member present in the input
	 * becomes the collapsed spec's default wire id (`requestModelId`; omitted
	 * when it equals the logical id).
	 */
	members: readonly string[];
	/**
	 * Per-effort upstream wire id; `"off"` applies when thinking is disabled.
	 * Entries whose target member is absent from the input are dropped — those
	 * efforts fall back to `requestModelId ?? id`.
	 */
	routing: Readonly<Partial<Record<Effort | "off", string>>>;
	thinking: Readonly<Omit<ThinkingConfig, "effortRouting" | "suppressWhenOff">>;
}

export interface VariantCollapseTable {
	families: readonly EffortVariantFamily[];
}

/**
 * The global automatic rule: derive an `X` + `X-thinking` family for every
 * pair where both ids are live in `specs` (trailing or infix token). Gates:
 * - both members share the same `api`,
 * - known pricing must match — all-zero cost rows count as unknown
 *   (aggregators routinely ship them), but twins that BOTH carry real,
 *   differing prices are distinct SKUs and never merge.
 * The capability surface prefers the thinking member's metadata, then the
 * bare member's, then the canonical deriver (aggregators often ship
 * `reasoning: false` and no thinking config on the twin), then a budget
 * default. `off` routes to the bare id; every supported effort routes to the
 * thinking id.
 */
export function deriveThinkingPairFamilies<TSpec extends VariantSpecLike>(
	specs: readonly TSpec[],
	provider?: string,
): EffortVariantFamily[] {
	const byId = new Map<string, TSpec>();
	for (const spec of specs) {
		if (!byId.has(spec.id)) byId.set(spec.id, spec);
	}
	const families: EffortVariantFamily[] = [];
	for (const spec of specs) {
		const collapsed = provider === undefined ? undefined : collapseVariantId(provider, spec.id);
		const baseId = collapsed?.thinkingVariant ? collapsed.logicalId : stripThinkingVariantSuffix(spec.id);
		if (baseId === undefined || baseId === spec.id) continue;
		const base = byId.get(baseId);
		if (!base) continue;
		if (spec.api !== base.api) continue;
		const specPriced = spec.cost.input !== 0 || spec.cost.output !== 0;
		const basePriced = base.cost.input !== 0 || base.cost.output !== 0;
		if (
			specPriced &&
			basePriced &&
			(spec.cost.input !== base.cost.input ||
				spec.cost.output !== base.cost.output ||
				spec.cost.cacheRead !== base.cost.cacheRead ||
				spec.cost.cacheWrite !== base.cost.cacheWrite)
		) {
			continue;
		}
		const surface = derivePairThinkingSurface(spec, base);
		const routing: Partial<Record<Effort | "off", string>> = { off: base.id };
		for (const effort of surface.efforts) {
			routing[effort] = spec.id;
		}
		families.push({
			id: base.id,
			name: base.name,
			members: [base.id, spec.id],
			routing,
			thinking: surface,
		});
	}
	return families;
}

function derivePairThinkingSurface(
	thinkingSpec: VariantSpecLike,
	baseSpec: VariantSpecLike,
): Omit<ThinkingConfig, "effortRouting" | "suppressWhenOff" | "requiresEffort"> {
	const baked = thinkingSpec.thinking ?? baseSpec.thinking;
	if (baked && baked.efforts.length > 0) {
		const { effortRouting: _routing, suppressWhenOff: _suppress, requiresEffort: _required, ...surface } = baked;
		return surface;
	}
	const { compat: _compat, ...policySpec } = thinkingSpec;
	const derived = resolveModelPolicy({
		...policySpec,
		reasoning: true,
		thinking: undefined,
	}).thinking;
	if (derived && derived.efforts.length > 0) {
		const { effortRouting: _dRouting, suppressWhenOff: _dSuppress, requiresEffort: _dRequired, ...surface } = derived;
		return surface;
	}
	return { mode: "budget", efforts: DEFAULT_PAIR_EFFORTS };
}

/**
 * True when `spec` is the output of collapsing rather than a raw upstream
 * member. A requestModelId alone can also describe a context variant.
 */
export function isCollapsedVariantSpec(spec: VariantSpecLike): boolean {
	return spec.thinking?.effortRouting !== undefined;
}

/**
 * Collapse every family in `table` found in `specs`. Non-member specs pass
 * through verbatim (by reference), order preserved; the collapsed spec
 * replaces the first occurrence of its family.
 */
function collapseWithTable<TSpec extends VariantSpecLike>(
	specs: readonly TSpec[],
	table: VariantCollapseTable,
): TSpec[] {
	const byId = new Map<string, TSpec>();
	for (const spec of specs) {
		if (!byId.has(spec.id)) byId.set(spec.id, spec);
	}

	/** family id → spec to emit at the family's first occurrence. */
	const replacement = new Map<string, TSpec>();
	/** spec ids that belong to a touched family (members + logical id). */
	const familyIdBySpecId = new Map<string, string>();

	for (const family of table.families) {
		const existing = byId.get(family.id);
		const existingCollapsed =
			existing !== undefined &&
			(existing.requestModelId !== undefined || existing.thinking?.effortRouting !== undefined);
		const rawPresent = family.members.filter(id => byId.has(id) && !(id === family.id && existingCollapsed));
		if (rawPresent.length === 0) continue;

		for (const id of rawPresent) familyIdBySpecId.set(id, family.id);
		if (existing) familyIdBySpecId.set(family.id, family.id);

		const memberSpecs: TSpec[] = [];
		for (const id of rawPresent) {
			const member = byId.get(id);
			if (member !== undefined) memberSpecs.push(member);
		}

		if (existingCollapsed) {
			// A collapsed snapshot wins over stale raw members in the same list.
			replacement.set(family.id, existing);
			continue;
		}

		const firstMember = memberSpecs[0];
		if (firstMember === undefined) continue;
		const presentSet = new Set(rawPresent);
		const routing: Partial<Record<Effort | "off", string>> = {};
		let hasRouting = false;
		let hasEffortRoute = false;
		for (const effort of VARIANT_ROUTING_KEYS) {
			const target = family.routing[effort];
			if (target !== undefined && presentSet.has(target)) {
				routing[effort] = target;
				hasRouting = true;
				if (effort !== "off") hasEffortRoute = true;
			}
		}

		// A family that routes efforts to a live thinking backing id reasons
		// even when upstream metadata forgot to mark the members.
		const reasoning = memberSpecs.some(spec => spec.reasoning) || hasEffortRoute;
		const thinking: ThinkingConfig = { ...family.thinking };
		if (hasRouting) thinking.effortRouting = routing;

		const input: ("text" | "image")[] = [];
		if (memberSpecs.some(spec => spec.input.includes("text"))) input.push("text");
		if (memberSpecs.some(spec => spec.input.includes("image"))) input.push("image");

		const collapsed: TSpec = {
			...firstMember,
			id: family.id,
			name: family.name,
			reasoning,
			input,
			contextWindow: maxOrNull(memberSpecs.map(spec => spec.contextWindow)),
			maxTokens: maxOrNull(memberSpecs.map(spec => spec.maxTokens)),
		};
		if (firstMember.id === family.id) delete collapsed.requestModelId;
		else collapsed.requestModelId = firstMember.id;
		if (reasoning) {
			collapsed.thinking = thinking;
		} else {
			delete collapsed.thinking;
		}
		replacement.set(family.id, collapsed);
	}

	if (replacement.size === 0) return [...specs];

	const emitted = new Set<string>();
	const out: TSpec[] = [];
	for (const spec of specs) {
		const familyId = familyIdBySpecId.get(spec.id);
		if (familyId === undefined) {
			out.push(spec);
			continue;
		}
		if (emitted.has(familyId)) continue;
		emitted.add(familyId);
		const familySpec = replacement.get(familyId);
		if (familySpec !== undefined) out.push(familySpec);
	}
	return out;
}

/**
 * Re-key model-to-model configuration after collapse removes a referenced
 * member id. Qualified targets keep their provider; bare targets remain bare.
 */
function retargetCollapsedModelReferences<TSpec extends VariantSpecLike>(specs: TSpec[]): void {
	const liveIdsByProvider = new Map<string, Set<string>>();
	for (const spec of specs) {
		const provider = spec.provider.toLowerCase();
		let liveIds = liveIdsByProvider.get(provider);
		if (!liveIds) {
			liveIds = new Set<string>();
			liveIdsByProvider.set(provider, liveIds);
		}
		liveIds.add(spec.id.toLowerCase());
	}

	for (let index = 0; index < specs.length; index++) {
		const spec = specs[index];
		if (!spec) continue;
		const contextPromotionTarget = resolveCollapsedModelReference(
			spec.contextPromotionTarget,
			spec.provider,
			liveIdsByProvider,
		);
		const compactionModel = resolveCollapsedModelReference(spec.compactionModel, spec.provider, liveIdsByProvider);
		const webSearchModel = resolveCollapsedModelReference(spec.webSearchModel, spec.provider, liveIdsByProvider);
		const imageModel = resolveCollapsedModelReference(spec.imageModel, spec.provider, liveIdsByProvider);
		if (
			contextPromotionTarget === spec.contextPromotionTarget &&
			compactionModel === spec.compactionModel &&
			webSearchModel === spec.webSearchModel &&
			imageModel === spec.imageModel
		) {
			continue;
		}
		specs[index] = { ...spec, contextPromotionTarget, compactionModel, webSearchModel, imageModel };
	}
}

function resolveCollapsedModelReference(
	target: string | undefined,
	currentProvider: Provider,
	liveIdsByProvider: ReadonlyMap<string, ReadonlySet<string>>,
): string | undefined {
	if (target === undefined) return undefined;
	const separator = target.indexOf("/");
	const provider = separator >= 0 ? target.slice(0, separator) : currentProvider;
	const providerId = provider.toLowerCase();
	const modelId = separator >= 0 ? target.slice(separator + 1) : target;
	const normalizedModelId = modelId.trim().toLowerCase();
	const liveIds = liveIdsByProvider.get(providerId);
	if (liveIds?.has(normalizedModelId)) return target;
	const alias = resolveRegisteredVariantAlias(provider, normalizedModelId);
	if (alias === undefined || !liveIds?.has(alias.toLowerCase())) return target;
	return separator >= 0 ? `${provider}/${alias}` : alias;
}

/**
 * Collapse live thinking pairs per provider. Callers re-sort the grouped output.
 */
export function collapseVariants<TSpec extends VariantSpecLike>(
	specs: readonly TSpec[],
	opts?: { table?: VariantCollapseTable },
): TSpec[] {
	if (opts?.table !== undefined) return collapseWithTable(specs, opts.table);
	const byProvider = new Map<string, TSpec[]>();
	for (const spec of specs) {
		const slice = byProvider.get(spec.provider);
		if (slice) {
			slice.push(spec);
		} else {
			byProvider.set(spec.provider, [spec]);
		}
	}
	const out: TSpec[] = [];
	for (const [provider, slice] of byProvider) {
		const derived = deriveThinkingPairFamilies(slice, provider);
		const result = derived.length ? collapseWithTable(slice, { families: derived }) : slice;
		registerCollapsedVariantAliases(provider, result);
		out.push(...result);
	}
	retargetCollapsedModelReferences(out);
	return out;
}

/**
 * Runtime entry point for already-built `Model` lists (the model-manager
 * merge point, coding-agent registry custom providers): collapses derived
 * pairs, then re-runs `buildModel` on freshly created
 * logical specs so thinking wire defaults stay resolved. Untouched entries
 * pass through by reference.
 */
export function collapseBuiltVariants<TApi extends Api>(models: readonly Model<TApi>[]): Model<TApi>[] {
	const collapsed = collapseVariants(models);
	const inputRefs = new Set<Model<TApi>>(models);
	return collapsed.map(model => (inputRefs.has(model) ? model : buildModel(projectModelSpec(model))));
}

function projectModelSpec<TApi extends Api>(model: Model<TApi>): ModelSpec<TApi> {
	const {
		compat: _resolvedCompat,
		compatConfig,
		identity: _identity,
		requiresGlyphTokenization: _requiresGlyphTokenization,
		supportsComputerUseConfig: _supportsComputerUseConfig,
		...spec
	} = model;
	return { ...spec, compat: compatConfig };
}

/** Alias index over the live families observed at runtime. */
class VariantAliasIndex {
	/** lowercased retired id → replacement model id. */
	readonly #forward = new Map<string, string>();
	/** replacement model id → retired ids that resolve to it. */
	readonly #reverse = new Map<string, string[]>();
	/** Register a wire id only once, preserving the first discovered family. */
	add(from: string, to: string): void {
		if (from === to || this.#forward.has(from.toLowerCase())) return;
		this.#forward.set(from.toLowerCase(), to);
		const sources = this.#reverse.get(to);
		if (sources) {
			sources.push(from);
		} else {
			this.#reverse.set(to, [from]);
		}
	}

	/** Replacement model id for a retired/member id (case-insensitive). */
	resolve(id: string): string | undefined {
		return this.#forward.get(id.toLowerCase());
	}

	/** Retired ids that resolve to logical `id`. */
	sourcesOf(id: string): readonly string[] | undefined {
		return this.#reverse.get(id);
	}
}

const dynamicAliasIndexes = new Map<string, VariantAliasIndex>();

function registerCollapsedVariantAliases(provider: Provider, specs: readonly VariantSpecLike[]): void {
	const providerId = provider.toLowerCase();
	let index = dynamicAliasIndexes.get(providerId);
	for (const spec of specs) {
		const routing = spec.thinking?.effortRouting;
		if (!routing) continue;
		for (const effort of VARIANT_ROUTING_KEYS) {
			const source = routing[effort];
			if (!source || source === spec.id) continue;
			index ??= new VariantAliasIndex();
			index.add(source, spec.id);
		}
		if (spec.requestModelId && spec.requestModelId !== spec.id) {
			index ??= new VariantAliasIndex();
			index.add(spec.requestModelId, spec.id);
		}
	}
	if (index) dynamicAliasIndexes.set(providerId, index);
}

function resolveRegisteredVariantAlias(provider: Provider, normalizedModelId: string): string | undefined {
	return dynamicAliasIndexes.get(provider.toLowerCase())?.resolve(normalizedModelId);
}

/**
 * Resolve a retired effort-tier variant id, registered live alias, or
 * provider-scoped native alias to its replacement model id for `provider`.
 * Returns `undefined` when the id is unknown. Callers must try an exact model
 * lookup first because a live model always wins over an alias.
 */
export function resolveVariantSelector(provider: Provider, modelId: string): string | undefined {
	const normalized = modelId.trim().toLowerCase();
	const registered = resolveRegisteredVariantAlias(provider, normalized);
	if (registered !== undefined) return registered;
	const aliases = collapseVocabulary().providerAliases[provider.toLowerCase()];
	return aliases && Object.hasOwn(aliases, normalized) ? aliases[normalized] : undefined;
}

/** Bare-id alias hit: replacement id plus the providers declaring it. */
export interface BareVariantAliasHit {
	id: string;
	/** Providers declaring the alias — candidates from these win ties. */
	providers: readonly Provider[];
}

/**
 * Provider-agnostic alias lookup for bare-id selectors. Returns the declaring
 * providers so callers can prefer their models when the replacement id exists
 * on unrelated providers too.
 */
export function resolveBareVariantSelector(modelId: string): BareVariantAliasHit | undefined {
	const normalized = modelId.trim().toLowerCase();
	const providerIds = new Set(dynamicAliasIndexes.keys());
	for (const provider of providerIds) {
		const hit = resolveRegisteredVariantAlias(provider, normalized);
		if (hit === undefined) continue;
		const providers: Provider[] = [];
		for (const candidate of providerIds) {
			if (resolveRegisteredVariantAlias(candidate, normalized) === hit) {
				providers.push(candidate);
			}
		}
		return { id: hit, providers };
	}
	return undefined;
}

/**
 * Reverse alias lookup: the retired ids that resolve to `modelId` for
 * `provider` via registered live aliases. Used to re-key config
 * keyed by raw member ids (models.yml `modelOverrides`, suppressed selectors)
 * onto the collapsed model.
 */
export function getVariantAliasSources(provider: Provider, modelId: string): readonly string[] {
	return dynamicAliasIndexes.get(provider.toLowerCase())?.sourcesOf(modelId) ?? [];
}

function maxOrNull(values: ReadonlyArray<number | null>): number | null {
	const known = values.filter((v): v is number => v != null);
	return known.length ? Math.max(...known) : null;
}

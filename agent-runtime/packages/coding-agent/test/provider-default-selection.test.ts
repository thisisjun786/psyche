import { describe, expect, test } from "bun:test";
import { getBundledModels } from "@psyche-agent-runtime/catalog/models";
import { DEFAULT_MODEL_PER_PROVIDER } from "@psyche-agent-runtime/catalog/provider-models";
import { pickDefaultAvailableModel } from "@psyche-agent-runtime/coding-agent/config/model-resolver";

// The old default was absent from Synthetic's catalog, so availability order won.
describe("provider default selection", () => {
	test("picks Synthetic's declared default over availability order", () => {
		const bundled = getBundledModels("synthetic");
		const id = DEFAULT_MODEL_PER_PROVIDER.synthetic;
		const declared = bundled.find(model => model.id === id);
		const other = bundled.find(model => model.id !== id);
		if (!declared || !other) throw new Error("expected a choice of Synthetic models");
		expect(pickDefaultAvailableModel([other, declared])?.id).toBe(id);
	});
});

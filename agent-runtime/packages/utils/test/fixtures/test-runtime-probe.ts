import { isBunTestRuntime } from "@psyche-agent-runtime/utils/env";

process.stdout.write(JSON.stringify(isBunTestRuntime()));

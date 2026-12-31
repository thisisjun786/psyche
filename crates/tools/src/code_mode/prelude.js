// SPDX-License-Identifier: AGPL-3.0-only
// The only globals a script gets beside the language itself.
((send, print, size) => {
  const show = (value) => {
    if (typeof value === "string") return value;
    if (value instanceof Error) return `${value}`;
    try {
      return JSON.stringify(value) ?? String(value);
    } catch {
      return String(value);
    }
  };
  const proposal = (call) => {
    const { tool, name, args = {} } = Object(call);
    const chosen = tool ?? name;
    if (typeof chosen !== "string") {
      throw new TypeError('A tool call needs a tool name, as in {tool: "read", args: {path: "a.txt"}}');
    }
    if (args === null || typeof args !== "object" || Array.isArray(args)) {
      throw new TypeError(`The arguments of ${chosen} must be an object`);
    }
    return { tool: chosen, args };
  };
  const parallel = (calls) => {
    if (!Array.isArray(calls)) throw new TypeError("tools.parallel takes an array of {tool, args}");
    const all = calls.map(proposal);
    const results = [];
    for (let at = 0; at < all.length; at += size) {
      results.push(...JSON.parse(send(JSON.stringify(all.slice(at, at + size)))));
    }
    return results;
  };
  globalThis.tools = Object.freeze({ call: (tool, args) => parallel([{ tool, args }])[0], parallel });
  const log = (...values) => print(values.map(show).join(" "));
  globalThis.console = Object.freeze({ log, info: log, debug: log, warn: log, error: log });
  return show;
})

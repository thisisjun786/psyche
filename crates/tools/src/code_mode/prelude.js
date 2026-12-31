// SPDX-License-Identifier: AGPL-3.0-only
// The only globals a script gets beside the language itself.
((send, print, size, share, most) => {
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
    const sent = JSON.stringify({ tool: chosen, args });
    if (sent.length > most) throw new RangeError(`The arguments of ${chosen} are too large`);
    return sent;
  };
  const parallel = (calls) => {
    if (!Array.isArray(calls)) throw new TypeError("tools.parallel takes an array of {tool, args}");
    const all = calls.map(proposal);
    const results = [];
    for (let at = 0; at < all.length; ) {
      // Large arguments go in smaller groups, at least one call at a time.
      const group = [all[at++]];
      let room = share - group[0].length;
      while (at < all.length && group.length < size && all[at].length <= room) {
        room -= all[at].length;
        group.push(all[at++]);
      }
      results.push(...JSON.parse(send(`[${group.join()}]`)));
    }
    return results;
  };
  globalThis.tools = Object.freeze({ call: (tool, args) => parallel([{ tool, args }])[0], parallel });
  const log = (...values) => print(values.map(show).join(" "));
  globalThis.console = Object.freeze({ log, info: log, debug: log, warn: log, error: log });
  return show;
})

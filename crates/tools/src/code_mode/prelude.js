// SPDX-License-Identifier: AGPL-3.0-only
// The only globals a script gets beside the language itself.
((send, print, size, stored, limits) => {
  const bytes = (text) => size(text.toWellFormed());
  const show = (value) => {
    if (typeof value === "string") return value.toWellFormed();
    if (value instanceof Error) return `${value}`;
    try {
      return JSON.stringify(value) ?? String(value);
    } catch {
      return String(value);
    }
  };

  const log = (...values) => print(values.map(show).join(" "));
  globalThis.console = Object.freeze({ log, info: log, debug: log, warn: log, error: log });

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
    if (sent.length > limits.most) throw new RangeError(`The arguments of ${chosen} are too large`);
    return sent;
  };
  const received = (reply) => {
    // Data can stand for its own text. Hidden, it is not printed twice.
    if (reply.ok && reply.text === undefined) {
      Object.defineProperty(reply, "text", { get: () => JSON.stringify(reply.data) });
    }
    return reply;
  };
  const run = (all) => {
    const results = [];
    for (let at = 0; at < all.length; ) {
      // Large arguments go in smaller groups, at least one call at a time.
      const group = [all[at++]];
      let room = limits.share - group[0].length;
      while (at < all.length && group.length < limits.batch && all[at].length <= room) {
        room -= all[at].length;
        group.push(all[at++]);
      }
      results.push(...JSON.parse(send(`[${group.join()}]`)).map(received));
    }
    return results;
  };
  // Calls wait until the script has nothing else to do, so those that
  // `Promise.all` awaits are sent together.
  let waiting = [];
  const flush = () => {
    if (waiting.length === 0) return false;
    const calls = waiting;
    waiting = [];
    run(calls.map((call) => call.sent)).forEach((reply, at) => calls[at].settle(reply));
    return true;
  };
  // A promise of a reply. Looking at a field without `await` sends it at once.
  const call = (tool, args) => {
    const sent = proposal({ tool, args });
    let reply;
    let resolve;
    const promise = new Promise((done) => (resolve = done));
    waiting.push({ sent, settle: (value) => resolve((reply = value)) });
    const now = () => {
      if (!reply) flush();
      return reply;
    };
    return new Proxy(promise, {
      get: (_, key) => (["then", "catch", "finally"].includes(key) ? promise[key].bind(promise) : now()[key]),
      has: (_, key) => key in now(),
      ownKeys: () => Reflect.ownKeys(now()),
      getOwnPropertyDescriptor: (_, key) => {
        const own = Object.getOwnPropertyDescriptor(now(), key);
        return own && { ...own, configurable: true };
      },
    });
  };
  const parallel = (calls) => {
    if (!Array.isArray(calls)) throw new TypeError("tools.parallel takes an array of {tool, args}");
    const all = calls.map(proposal);
    flush();
    return run(all);
  };
  globalThis.tools = Object.freeze({ call, parallel });

  // What the session keeps for later scripts. The host takes the changes only
  // when this one succeeds.
  const kept = new Map(Object.entries(JSON.parse(stored)));
  const before = new Set(kept.keys());
  const read = new Set();
  const set = new Map();
  const known = (key) => {
    if (typeof key !== "string" || key === "" || bytes(key) > limits.key) {
      throw new TypeError(`A store key is a string of 1 to ${limits.key} bytes`);
    }
    return key;
  };
  const look = (key) => {
    if (before.has(key) && !set.has(key)) read.add(key);
  };
  globalThis.store = Object.freeze({
    get: (key) => {
      look(known(key));
      const text = kept.get(key);
      return text === undefined ? undefined : JSON.parse(text);
    },
    set: (key, value) => {
      known(key);
      const text = JSON.stringify(value);
      if (text === undefined) throw new TypeError(`The store takes only JSON values, unlike the one for ${key}`);
      const length = bytes(text);
      if (length > limits.value) {
        throw new RangeError(`The value of ${key} has ${length} bytes. The store takes up to ${limits.value}, so keep only the fields you need`);
      }
      let total = bytes(key) + length;
      for (const [name, value] of kept) if (name !== key) total += bytes(name) + bytes(value);
      if (total > limits.store) throw new RangeError(`The store is full at ${limits.store} bytes. Delete keys first`);
      kept.set(key, text);
      set.set(key, text);
    },
    delete: (key) => {
      look(known(key));
      set.set(key, null);
      return kept.delete(key);
    },
    keys: () => {
      before.forEach(look);
      return [...kept.keys()];
    },
  });
  const changes = () => JSON.stringify({ set: Object.fromEntries(set), read: [...read] });

  // A summary in place of a value over the limit. It is always whole JSON.
  const HINT = "Too large to return. Filter or select fewer fields inside JS before returning, or aggregate.";
  const object = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
  const kind = (value) => {
    if (Array.isArray(value)) return `array(${value.length})`;
    return value === null ? "null" : typeof value;
  };
  const short = (text, most) => {
    if (bytes(text) <= most) return text;
    let cut = "";
    let room = most - 3;
    for (const c of text) {
      room -= bytes(c);
      if (room < 0) break;
      cut += c;
    }
    return `${cut}…`;
  };
  // The fields of one object, or of the first rows of a list.
  const fields = (rows) => {
    const found = new Map();
    let more = 0;
    for (const row of rows) {
      for (const [name, value] of Object.entries(row)) {
        const key = short(name, 80);
        if (!found.has(key) && found.size === 40) more++;
        else if (!found.has(key)) found.set(key, [kind(value)]);
        else if (!found.get(key).includes(kind(value)) && found.get(key).length < 3) found.get(key).push(kind(value));
      }
    }
    if (more > 0) found.set("…", ["more fields"]);
    return Object.fromEntries([...found].map(([name, kinds]) => [name, kinds.join(" | ")]));
  };
  const brief = (value, depth) => {
    if (typeof value === "string") return short(value, 200);
    if (value === null || typeof value !== "object") return value;
    if (depth === 0) return kind(value);
    if (Array.isArray(value)) return value.slice(0, 3).map((item) => brief(item, depth - 1));
    const some = Object.entries(value).slice(0, 20);
    return Object.fromEntries(some.map(([name, item]) => [short(name, 80), brief(item, depth - 1)]));
  };
  const overflow = (text, room) => {
    // The value as it was written, so a date or a `toJSON` counts as its text.
    let value = text;
    try {
      value = JSON.parse(text);
    } catch {}
    const about = { truncated: true, total_bytes: bytes(text), type: kind(value).split("(")[0] };
    const fits = (more) => bytes(JSON.stringify({ ...about, ...more, hint: HINT })) <= room;
    const add = (more) => fits(more) && Object.assign(about, more);
    if (Array.isArray(value)) {
      about.item_count = value.length;
      const rows = value.slice(0, 50).filter(object);
      if (rows.length > 0) add({ keys: fields(rows) });
      const whole = [3, 2, 1].some((count) => add({ sample: value.slice(0, count) }));
      if (!whole) add({ sample: brief(value, 3), sample_shortened: true });
    } else if (object(value)) {
      about.item_count = Object.keys(value).length;
      add({ keys: fields([value]) });
      // Small fields come whole, and long lists with their first items.
      let sample = {};
      const share = room / 4;
      let shortened = about.item_count > 50;
      for (const [name, item] of Object.entries(value).slice(0, 50)) {
        const whole = (part) => bytes(JSON.stringify(part)) <= share;
        let part = item;
        if (!whole(part) && Array.isArray(item)) part = [3, 2, 1].map((n) => item.slice(0, n)).find(whole);
        if (part === undefined || !whole(part)) part = brief(item, 3);
        const next = { ...sample, [name]: part };
        if (!fits({ sample: next, sample_shortened: true })) {
          shortened = true;
          break;
        }
        shortened ||= part !== item;
        sample = next;
      }
      add({ sample, ...(shortened && { sample_shortened: true }) });
    } else {
      const start = String(value);
      about.line_count = start.split("\n").length;
      for (let most = room / 2; most >= 50; most /= 2) if (add({ sample: short(start, most) })) break;
    }
    return JSON.stringify({ ...about, hint: HINT });
  };
  return { show, flush, changes, overflow };
})

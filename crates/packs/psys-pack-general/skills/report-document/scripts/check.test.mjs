import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import * as fs from "node:fs";
import { test } from "node:test";

import { check, visible } from "./check.mjs";

const read = (rel) => fs.readFileSync(new URL(rel, import.meta.url), "utf8");
const BOX = "```psyche:callout note 결론\n배포 완료\n```\n";

test("the script counts what a person sees as the core does", () => {
  for (const { name, body, visible: expected } of JSON.parse(read("./length-cases.json"))) assert.equal(visible(body), expected, name);
});

test("a report in the frame passes, and each broken rule is named", () => {
  const good = `${BOX}\n## 근거\n\n금요일까지 회신 필요\n\n\`\`\`psyche:fold 부록\n${"가".repeat(9000)}\n\`\`\``;
  assert.deepEqual(check(good).problems, []);
  assert.match(check(`${BOX}${"가".repeat(8001)}`).problems.join(), /^shows 8008 characters, over 8000$/);
  assert.match(check("## 근거\n\n배포 완료").problems.join(), /conclusion box/);
  assert.match(check(`${BOX}\n## 부록\n\n출처`).problems.join(), /appendix outside/);
});

test("endings are measured in the prose only", () => {
  const found = check(`${BOX}\n배포를 마쳤다. 회신 필요.\n\n\`\`\`text\n세션을 열었다.\n\`\`\`\n\n원인 \`판정\` 미확인`);
  assert.equal(found.da_endings, 0.25);
});

test("the guide and its check hold no word list of one product", () => {
  // The host names the states of its own screens. These came from the first product.
  const words = ["준 기다림", "한도 도달", "검증 안 됨", "일꾼", "심박", "OCX", "BlockView"];
  for (const file of ["../SKILL.md", "../references/maintaining.md", "./check.mjs", "./trial.mjs"]) {
    assert.deepEqual(words.filter((word) => read(file).includes(word)), [], file);
  }
  assert.deepEqual(Object.keys(check(BOX)), ["problems", "visible", "da_endings"]);
});

test("the Korean Protocol copy is the one its source record names", () => {
  const { files } = JSON.parse(read("../references/korean-protocol/source.json"));
  assert.deepEqual(fs.readdirSync(new URL("../references/korean-protocol/", import.meta.url)).sort(), [...Object.keys(files), "source.json"].sort());
  for (const [name, { sha256 }] of Object.entries(files)) {
    assert.equal(createHash("sha256").update(read(`../references/korean-protocol/${name}`)).digest("hex"), sha256, name);
  }
});

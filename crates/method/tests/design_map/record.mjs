// Record what the pinned design-map toolkit says about this fixture.
// Usage: node record.mjs <toolkit checkout at 2a935767973ed2a197b73e2ef9b2da1b78d09f30>
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { fileURLToPath, pathToFileURL } from 'node:url';

const here = dirname(fileURLToPath(import.meta.url));
const load = (name) => import(pathToFileURL(resolve(process.argv[2], 'src', name)));
const [{ checkLoadedDesignMap }, { listSummary, renderBrief }, { renderDesignMapDoc }, { loadDesignMap }] =
  await Promise.all(['check.mjs', 'brief.mjs', 'build.mjs', 'schema.mjs'].map(load));

const root = mkdtempSync(join(tmpdir(), 'harbor-'));
try {
  for (const dir of ['docs', 'apps/desk', 'crates/berths', 'crates/tides', '.design-map']) {
    mkdirSync(join(root, dir), { recursive: true });
  }
  for (const crate of ['crates/berths', 'crates/tides']) writeFileSync(join(root, crate, 'Cargo.toml'), '');
  writeFileSync(join(root, 'Cargo.toml'), readFileSync(join(here, 'workspace.txt')));
  for (const part of ['map.json', 'decisions.json', 'evidence']) {
    cpSync(join(here, part), join(root, '.design-map', part), { recursive: true });
  }
  const save = (name, text) => writeFileSync(join(here, 'expected', name), text);
  const loaded = () => loadDesignMap(root);
  checkLoadedDesignMap(loaded());
  save('summary.md', renderDesignMapDoc(loaded()));
  save('list.txt', listSummary(root));
  for (const { id } of loaded().map.items) {
    for (const format of ['issue', 'agent']) {
      save(`${id.replace('/', '.')}.${format}.md`, renderBrief(id, { root, format }));
    }
  }
  const cases = JSON.parse(readFileSync(join(here, 'refusals.json')));
  for (const edit of cases) {
    const parts = loaded();
    const files = { ...parts, evidence: Object.fromEntries(parts.evidence) };
    const path = edit.at.split('/');
    const key = path.pop();
    const owner = path.reduce((at, step) => at[step], files);
    if ('set' in edit) owner[key] = edit.set;
    else delete owner[key];
    try {
      checkLoadedDesignMap({ ...files, evidence: new Map(Object.entries(files.evidence)) });
      throw new Error(`accepted: ${JSON.stringify(edit)}`);
    } catch (error) {
      if (!error.issues) throw error;
      edit.errors = error.issues;
    }
  }
  writeFileSync(join(here, 'refusals.json'), `[\n${cases.map((c) => JSON.stringify(c)).join(',\n')}\n]\n`);
} finally {
  rmSync(root, { recursive: true, force: true });
}

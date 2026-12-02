const fs = require('node:fs');
const vm = require('node:vm');
const crypto = require('node:crypto');
const path = require('node:path');
const source = path.join(__dirname, 'evidence/stashapp--stash-box/remaining-pinned/frontend/src/pages/performers/performerForm/merge.ts');
const raw = fs.readFileSync(source);
const sha256 = value => crypto.createHash('sha256').update(value).digest('hex');
const audit = JSON.parse(fs.readFileSync(path.join(__dirname, 'stashbox357-source-review-v176-20261103.json')));
const pin = audit.reads.find(r => r.path === 'frontend/src/pages/performers/performerForm/merge.ts');
if (sha256(raw) !== pin.sha256) throw Error('Source pin changed');
const signature = 'const bodyModKey = (mod: { location: string; description?: string | null }) =>';
const start = raw.toString().indexOf(signature);
if (start < 0) throw Error('Original signature missing');
const end = raw.toString().indexOf(';', start + signature.length);
const excerpt = raw.toString().slice(start, end + 1);
const js = excerpt.replace(signature, 'const bodyModKey = (mod) =>');
const key = vm.runInNewContext(js + '\nbodyModKey;');
const cases = [
  {location: 'a-b', description: 'c'},
  {location: 'a', description: 'b-c'},
  {location: 'arm', description: null},
  {location: 'arm', description: ''},
  {location: 'arm', description: 'rose'},
];
const results = cases.map(input => ({input, actual_key: key(input), tuple_key: JSON.stringify([input.location, input.description])}));
if (results[0].actual_key !== results[1].actual_key || results[0].tuple_key === results[1].tuple_key) throw Error('Collision not reproduced');
const receipt = {
  repository: audit.repository, commit: audit.commit,
  source: pin.local, source_sha256: pin.sha256,
  harness: path.relative(process.cwd(), __filename), harness_sha256: sha256(fs.readFileSync(__filename)),
  excerpt_sha256: sha256(excerpt), node_version: process.version,
  scope: 'Original bodyModKey expression executed with only parameter type removed. Full buildPerformerMerge, lodash uniqBy, React and upstream suites were not executed.',
  results, distinct_tuple_collision_reproduced: true,
  upstream_tests_run: false,
};
console.log(JSON.stringify(receipt, null, 2));
